//! `source build` and `source run`. Each build is the pack owner's
//! (`gents_pack::source`); this module gives a plugin build the sandboxed
//! compiler and the executor's case runner, gives a view build its source
//! collections and its lens, has the Node attest what the build returned,
//! and says what to call next.

use super::install::Presented;
use super::receipts::Attestation;
use super::*;
use crate::builtin::self_config::source_admission::{
    coordinate_of, scratch_holder, SealedBuild, SourceReads,
};
use crate::builtin::self_config::source_install::{
    build_grants, install_chain, lenses_admission, published_alone, Chain, Plan, Step,
};
use futures::future::BoxFuture;
use gents_documents::source_workspace::{
    LensBinding, LensUse, SourceSpec, StoredReceipt, ViewSpec,
};
use gents_pack::source::lens::{build_lens_workspace, lens_modules, run_lens, LensBuildRequest};
use gents_pack::source::page::{build_page_workspace, PageBuildRequest};
use gents_pack::source::view::{
    build_view_workspace, view_source_collection, BoundLens, ViewBuildRequest,
};
use gents_pack::source::{
    build_plugin_workspace, snapshot, target_of, CaseOutcome, CaseResult, CheckResult,
    CompileFailure, PluginBuildRequest, SealedPlugin, SourceBuild, SourceBuildError, SourceCase,
    SourceCaseRunner, SourceCompiler, SourceSnapshot, Target, Verdict,
};
use gents_store::local::scratch::ScratchRoot;
use gents_store::schema::export::{collection_sdl, collection_sdl_without_policy};

/// The host compiler, run in the command sandbox with no network and writes
/// confined to the attempt directory. It runs no case.
struct SandboxCompiler<'a> {
    envelope: &'a gents_loop::tool::ToolCallEnvelope,
    builder: Option<&'a std::path::Path>,
}

impl SourceCompiler for SandboxCompiler<'_> {
    fn compile<'a>(
        &'a self,
        root: &'a std::path::Path,
        pack_dir: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<(), CompileFailure>> {
        Box::pin(async move {
            crate::native::run_plugin_build(self.envelope, root, pack_dir, false, self.builder)
                .await
                .map(|_| ())
                .map_err(|error| CompileFailure {
                    diagnostics: format!("{error:#}"),
                })
        })
    }
}

struct HostCases<'a>(&'a dyn crate::plugin_host::PluginHost);

impl SourceCaseRunner for HostCases<'_> {
    fn run<'a>(
        &'a self,
        plugin: SealedPlugin<'a>,
        case: &'a SourceCase,
    ) -> BoxFuture<'a, CaseResult> {
        self.0.run_source_case(plugin, case)
    }
}

fn case_rows(cases: &[CaseResult], whole_output: bool) -> Value {
    Value::Array(
        cases
            .iter()
            .map(|case| {
                json!({
                    "name": case.name,
                    "outcome": case.outcome,
                    "detail": case.detail,
                    "output": whole_output.then_some(&case.output),
                })
            })
            .collect(),
    )
}

fn snapshot_refusal(id: &str, error: SourceBuildError) -> anyhow::Error {
    let (message, next_call) = match &error {
        SourceBuildError::Tree { check } => (
            format!("source {id} was not built: its files are refused together ({check:?}): two paths are one name spelled two ways, one is both a file and a directory, or a path is not admitted."),
            json!({"argv":["source","file","list",id]}),
        ),
        SourceBuildError::Budget { budget } => (
            format!("source {id} was not built: it is over a budget ({budget:?})."),
            json!({"argv":["source","file","list",id]}),
        ),
        SourceBuildError::UntrustedWriter { path } => (
            format!("source {id} was not built: {path} was created by an actor who can no longer change this workspace. Delete it and write it again."),
            json!({"argv":["source","file","delete",id,path]}),
        ),
        SourceBuildError::EntryMissing { path } => (
            format!("source {id} was not built: it has no entry file {path}."),
            json!({"argv":["source","file","write",id,path],"set":{"text":""}}),
        ),
        SourceBuildError::CaseMissing { name } => (
            format!("source {id} has no case {name:?}; cases are files under tests/."),
            json!({"argv":["source","file","list",id]}),
        ),
        _ => return anyhow::Error::new(error).context(format!("source {id} was not built")),
    };
    CommandGuidance { message, next_call }.into()
}

/// The binding step for a verified lens, which `source install` never
/// publishes alone (`source_install::published_alone`).
fn lens_next_step(id: &str, lens_use: LensUse, artifact_digest: Option<&str>) -> (Value, String) {
    match lens_use {
        LensUse::Migration => (
            json!({
                "tool": gents_protocol::tool_names::DB_TOOL_NAME,
                "args": {"argv": ["help", "schema", "collection", "update"]},
            }),
            format!(
                "A verified lens is not installed by its build or by source install: bind it in db schema collection update with options.migration {{\"lenses\":[{{\"source\":{id:?}}}]}}."
            ),
        ),
        LensUse::View => (
            json!({"argv": ["help", "source", "view"]}),
            format!(
                "A verified lens is not installed by its build or by source install: bind it in a view workspace's spec.lens {{\"source\":{id:?},\"cid\":{cid:?}}}.",
                cid = artifact_digest.unwrap_or("<artifact_digest>")
            ),
        ),
    }
}

/// A first case of a workspace of `kind`, as `tests/first.json` holds it.
fn first_case(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Lens => r#"{"input":[{"name":"a"}],"expect":[{"name":"a"}]}"#,
        SourceKind::View => {
            r#"{"documents":{"Collection":[{"name":"a"}]},"expect":[{"name":"a"}]}"#
        }
        SourceKind::Plugin | SourceKind::Page => r#"{"input":{},"expect":{}}"#,
    }
}

impl ConfigCommandTool {
    /// The node's SDL for each application collection the plugin's
    /// `spec.data` names.
    async fn source_data_schemas(
        &self,
        id: &str,
        snapshot: &SourceSnapshot,
    ) -> Result<BTreeMap<String, String>> {
        let collections = snapshot.tree.header.spec["data"]["collections"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let access = self.core.access()?;
        let mut schemas = BTreeMap::new();
        for collection in collections.iter().filter_map(Value::as_str) {
            anyhow::ensure!(
                !gents_store::schema::catalog::is_runtime_collection(collection)
                    && access.collection_version(collection).await?.is_some(),
                "source {id} was not built: spec.data.collections names {collection}, which is not an application collection on this node. Create it with the schema tool, or correct the name with [\"source\",\"update\",{id:?}]"
            );
            schemas.insert(
                collection.to_owned(),
                collection_sdl(&access, collection).await?,
            );
        }
        Ok(schemas)
    }

    /// The SDL of the collection a view's query reads, or why it cannot be
    /// read: a runtime collection, or none by that name. None when DefraDB
    /// refuses the query, which the build reports.
    async fn source_view_sources(
        &self,
        view: &ViewSpec,
    ) -> Result<BTreeMap<String, std::result::Result<String, String>>> {
        let access = self.core.access()?;
        let mut sources = BTreeMap::new();
        if let Ok(collection) = view_source_collection(&view.query) {
            let sdl = if gents_store::schema::catalog::is_runtime_collection(&collection) {
                Err(format!(
                    "{collection} is a runtime collection; a view reads application collections"
                ))
            } else if access.collection_version(&collection).await?.is_none() {
                Err(format!("{collection} is not a collection on this node"))
            } else {
                match collection_sdl_without_policy(&access, &collection).await {
                    Ok(sdl) => Ok(sdl),
                    Err(error)
                        if gents_store::config_client::is_transaction_step_unavailable(&error) =>
                    {
                        return Err(error);
                    }
                    Err(error) => Err(format!("{error:#}")),
                }
            };
            sources.insert(collection, sdl);
        }
        Ok(sources)
    }

    /// Runs the node's `SchemaView` check against live collections so a view
    /// over a `@policy` collection fails fast at build time rather than passing
    /// build and failing at install.
    async fn source_view_admitted(&self, view: &ViewSpec) -> Result<CheckResult> {
        use gents_store::config_client::{SchemaViewError, ViewStorage};
        let access = self.core.access()?;
        let outcome = match access.check_schema_view(&view.query, &view.sdl).await {
            Ok(()) => Ok(()),
            Err(SchemaViewError::ConfigClient(error)) => return Err(error.into()),
            Err(SchemaViewError::Refused(refused)) => {
                let help = if refused.storage == ViewStorage::Downsample {
                    r#"db {"argv":["help","schema","collections","downsample"]}"#
                } else {
                    r#"db {"argv":["help","schema","views","virtual"]}"#
                };
                Err(format!("{refused} (see {help})"))
            }
            Err(error) => Err(error.to_string()),
        };
        Ok(CheckResult {
            name: "view_admitted".to_owned(),
            advisory: false,
            passed: outcome.is_ok(),
            detail: outcome.err(),
        })
    }

    /// The lens a view binds, as an install of the view would bind it, by a
    /// caller that holds (`grant_held`) the grants of the build that runs it.
    async fn source_bound_lens(
        &self,
        binding: &LensBinding,
        grant_held: bool,
    ) -> Result<BoundLens> {
        let access = self.core.access()?;
        let (_, node) = self.source_node()?;
        let home = self.source_home()?;
        let read = SourceReads {
            access: &access,
            node: &node,
            home: &home,
        }
        .lens(&binding.source, grant_held)
        .await?;
        let admitted = lenses_admission(
            Step::Admit,
            Plan::View(Some(binding)),
            std::slice::from_ref(&read.observed),
        );
        let detail = match read.observed.admission {
            _ if admitted => None,
            Step::Admit => Some(format!(
                "spec.lens pins {} built for use view; lens {}'s verified build is {} for use {}",
                binding.cid,
                binding.source,
                read.observed.cid,
                read.observed.lens_use.as_str()
            )),
            _ => Some(read.refusal()),
        };
        Ok(BoundLens {
            check: CheckResult {
                name: "lenses_admitted".to_owned(),
                advisory: false,
                passed: admitted,
                detail,
            },
            modules: admitted.then(|| read.modules()).flatten(),
        })
    }

    pub(super) async fn source_build(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &["install"],
            Some((
                &["set", "clear", "case"],
                "source build takes one workspace ID, set, clear and options case and install",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source build takes one workspace ID");
        };
        let single_case = parsed.one("case")?;
        let install = parsed.switches.contains("install");
        anyhow::ensure!(
            single_case.is_none() || !install,
            "a run of one case is not a verified build and installs nothing; drop options.case or options.install"
        );
        let fields = SourceFields::of(
            &parsed,
            &[
                "kind",
                "spec",
                "description",
                "display_name",
                "tags",
                "files",
            ],
        )?;
        let workspace =
            match self.source_workspace_if_present(id).await? {
                Some(workspace) if fields.is_empty() => workspace,
                Some(workspace) => {
                    anyhow::ensure!(
                    fields.kind()?.is_none_or(|kind| kind == workspace.document.kind),
                    "{id} is a {} workspace and its kind does not change; make another workspace",
                    workspace.document.kind
                );
                    self.source_update_from(&workspace, &fields).await?;
                    self.source_workspace(id).await?
                }
                None if fields.is_empty() => self.source_workspace(id).await?,
                None => {
                    self.source_create_from(id, &fields).await?;
                    self.source_workspace(id).await?
                }
            };
        let kind = workspace.document.kind;
        let (node_access, node) = self.source_node()?;
        let snapshot = snapshot(&node_access, &node, &workspace.doc_id)
            .await
            .map_err(|error| snapshot_refusal(id, error))?;
        let spec = SourceSpec::decode(kind, &snapshot.tree.header.spec)
            .with_context(|| format!("source {id}'s spec does not decode"))?;
        let target = target_of(&spec);
        if !self.source_holds(&build_grants(target)) {
            return Err(CommandGuidance {
                message: format!(
                    "source {id} was not built: building a {} runs a host compiler, which needs self_config.enable_pack_authority on this agent's Tools. The files are saved.",
                    json!(target).as_str().unwrap_or_default()
                ),
                next_call: json!({"argv":["tools","get"]}),
            }
            .into());
        }
        let home = self.source_home()?;
        let scratch_home = home.clone();
        let scratch = nuclei::task::spawn_blocking(move || ScratchRoot::open(&scratch_home))
            .join()
            .await
            .map_err(|error| anyhow!("opening the scratch root did not finish: {error}"))??;
        let holder = scratch_holder();
        let (scratch, snapshot_ref, holder) = (&scratch, &snapshot, holder.as_str());
        let toolchain = |build: &SourceBuild| match &spec {
            SourceSpec::Plugin(plugin) => match target {
                Target::PluginScript => json!({
                    "builder": "gents",
                    "place": "in_process",
                    "compiler": plugin.language,
                    "runtime": "oxc, afterburner-quickjs-wasm",
                    "target": "afb",
                    "version": build.version,
                    "generation": build.generation,
                }),
                _ => json!({
                    "builder": "gents",
                    "place": "host_compiler_child",
                    "compiler": plugin.language,
                    "target": "afb",
                    "version": build.version,
                    "generation": build.generation,
                }),
            },
            SourceSpec::Lens(lens) => json!({
                "builder": "gents",
                "place": "in_process",
                "target": target,
                "preset": lens.preset,
                "runtime": "defradb lens, wasmtime",
                "generation": build.generation,
            }),
            SourceSpec::Page(_) => json!({
                "builder": "gents",
                "place": "in_process",
                "target": target,
                "generation": build.generation,
            }),
            SourceSpec::View(_) => json!({
                "builder": "gents",
                "place": "unserved_store",
                "target": target,
                "generation": build.generation,
            }),
        };
        let build = match &spec {
            SourceSpec::Plugin(_) => {
                let schemas = self.source_data_schemas(id, &snapshot).await?;
                self.execution.enter_mutation();
                build_plugin_workspace(PluginBuildRequest {
                    scratch,
                    home: &home,
                    snapshot: snapshot_ref,
                    holder,
                    schemas: &schemas,
                    single_case,
                    compiler: &SandboxCompiler {
                        envelope: &self.envelope,
                        builder: self.plugin_builder.as_deref(),
                    },
                    runner: &HostCases(self.plugins.as_ref()),
                })
                .await
            }
            SourceSpec::Lens(_) => {
                self.execution.enter_mutation();
                build_lens_workspace(LensBuildRequest {
                    scratch,
                    snapshot: snapshot_ref,
                    holder,
                    single_case,
                })
                .await
            }
            SourceSpec::Page(_) => {
                self.execution.enter_mutation();
                build_page_workspace(PageBuildRequest {
                    scratch,
                    snapshot: snapshot_ref,
                    holder,
                    single_case,
                })
                .await
            }
            SourceSpec::View(view) => {
                let view_admitted = self.source_view_admitted(view).await?;
                let sources = self.source_view_sources(view).await?;
                let lens = match &view.lens {
                    Some(binding) => Some(
                        self.source_bound_lens(binding, self.source_holds(&build_grants(target)))
                            .await?,
                    ),
                    None => None,
                };
                self.execution.enter_mutation();
                build_view_workspace(ViewBuildRequest {
                    scratch,
                    snapshot: snapshot_ref,
                    holder,
                    single_case,
                    sources: &sources,
                    lens,
                    view_admitted: Some(view_admitted),
                })
                .await
            }
        }
        .map_err(|error| snapshot_refusal(id, error))?;
        let receipt = self
            .source_attest(Attestation {
                workspace: &workspace,
                phase: "build",
                outcome: build.verdict.as_str(),
                source_digest: &build.source_digest,
                inputs: json!({"files": file_index(&snapshot.tree)}),
                toolchain: toolchain(&build),
                cases: case_rows(&build.cases, false),
                checks: serde_json::to_value(&build.checks)?,
                archive_digest: build.archive_digest.as_deref(),
                artifact_digest: build.artifact_digest.as_deref(),
                artifact_bytes: build.artifact_bytes,
                build_receipt_id: None,
                installed_ref: None,
                attempt_id: None,
                sequence: build.generation,
            })
            .await?;
        self.source_build_answer(id, &spec, &build, &receipt, install)
            .await
    }

    async fn source_build_answer(
        &self,
        id: &str,
        spec: &SourceSpec,
        build: &SourceBuild,
        receipt: &StoredReceipt,
        install: bool,
    ) -> Result<String> {
        let kind = spec.kind();
        let receipt_id = &receipt.document.receipt_id;
        let failing: Vec<&CaseResult> = build
            .cases
            .iter()
            .filter(|case| case.outcome != CaseOutcome::Passed)
            .collect();
        let lines = |rows: &[&CaseResult]| {
            rows.iter()
                .map(|case| {
                    format!(
                        "\n{}: {}",
                        case.name,
                        case.detail.as_deref().unwrap_or("failed")
                    )
                })
                .collect::<String>()
        };
        let guidance = match build.verdict {
            Verdict::Verified => {
                match (install, install_chain(kind)) {
                    (true, Chain::InstallNow) => {
                        return self
                            .source_install_admitted(id, Presented::Build(&receipt.doc_id))
                            .await;
                    }
                    (true, Chain::ReturnPreview) => {
                        return self
                            .source_install_admitted(id, Presented::Nothing)
                            .await;
                    }
                    (false, _) | (true, Chain::Nothing) => {}
                }
                let (next_call, note) = if published_alone(kind) {
                    (json!({"argv":["source","preview","install",id]}), None)
                } else {
                    let lens_use = match spec {
                        SourceSpec::Lens(lens) => lens.lens_use,
                        _ => LensUse::Migration,
                    };
                    let (next_call, note) =
                        lens_next_step(id, lens_use, build.artifact_digest.as_deref());
                    (next_call, Some(note))
                };
                return ordered! {
                    "verified": true,
                    "id": id,
                    "receipt_id": receipt_id,
                    "source_digest": build.source_digest,
                    "digest": build.archive_digest,
                    "artifact_digest": build.artifact_digest,
                    "passed": build.cases.len(),
                    "failed": 0,
                    "checks": build.checks,
                    "next_call": next_call,
                    "note": note,
                }
                .pretty();
            }
            Verdict::Restricted => {
                return ordered! {
                    "verified": false,
                    "id": id,
                    "receipt_id": receipt_id,
                    "cases": case_rows(&build.cases, true),
                    "note": "A run of one case is not a verified build.",
                    "next_call": json!({"argv":["source","build",id]}),
                }
                .pretty();
            }
            Verdict::NoCases => CommandGuidance {
                message: format!(
                    "source {id} compiled and passed its checks, but has no case in tests/. It is not verified and cannot be installed."
                ),
                next_call: json!({"argv":["source","file","write",id,"tests/first.json"],"set":{"text":first_case(kind)}}),
            },
            Verdict::CompileFailed => CommandGuidance {
                message: format!(
                    "source {id} did not compile; the build receipt records the failure. The files are saved.\n{}",
                    build.diagnostics.as_deref().unwrap_or_default()
                ),
                next_call: json!({"argv":["source","file","list",id]}),
            },
            Verdict::ChecksFailed => {
                let view_refusal = build
                    .checks
                    .iter()
                    .find(|check| check.name == "view_admitted" && !check.passed)
                    .and_then(|check| check.detail.as_deref());
                let next_call = match view_refusal {
                    Some(detail) if detail.contains("downsample") => json!({
                        "tool": gents_protocol::tool_names::DB_TOOL_NAME,
                        "args": {"argv": ["help", "schema", "collections", "downsample"]},
                    }),
                    Some(detail) if detail.contains("virtual") => json!({
                        "tool": gents_protocol::tool_names::DB_TOOL_NAME,
                        "args": {"argv": ["help", "schema", "views", "virtual"]},
                    }),
                    _ => json!({"argv":["source","get",id]}),
                };
                CommandGuidance {
                    message: format!(
                        "source {id} compiled, but a check failed; the build receipt records it.{}",
                        build
                            .checks
                            .iter()
                            .filter(|check| !check.passed && !check.advisory)
                            .map(|check| format!(
                                "\n{}: {}",
                                check.name,
                                check.detail.as_deref().unwrap_or("failed")
                            ))
                            .collect::<String>()
                    ),
                    next_call,
                }
            }
            Verdict::CasesFailed => CommandGuidance {
                message: format!(
                    "source {id} compiled, but {} of {} cases failed; the build receipt records them.{}",
                    failing.len(),
                    build.cases.len(),
                    lines(&failing)
                ),
                next_call: json!({"argv":["source","build",id],"options":{"case":failing.first().map(|case| case.name.as_str())}}),
            },
        };
        Err(guidance.into())
    }

    /// Runs the verified build once without installing it: a plugin on
    /// `options.input`, a lens over the documents in `options.input`.
    pub(super) async fn source_run(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &["inverse"],
            Some((
                &["input"],
                "source run takes options.input: a plugin's JSON input, or the documents a lens reads",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source run takes one workspace ID");
        };
        let input: Value = match parsed.one("input")? {
            Some(raw) => {
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
            }
            None => json!({}),
        };
        let wanted = self
            .source_workspace_if_present(id)
            .await?
            .map_or(SourceKind::Plugin, |found| found.document.kind);
        let admission = self
            .source_admission(id, wanted, true, Presented::Nothing)
            .await?;
        let Some(sealed) = admission
            .observed
            .sealed
            .as_ref()
            .filter(|_| admission.step == Step::ComparePreview)
        else {
            return Err(CommandGuidance {
                message: format!(
                    "source {id} has no verified build of its files as they are now on this host; nothing ran."
                ),
                next_call: json!({"argv":["source","build",id]}),
            }
            .into());
        };
        match sealed {
            SealedBuild::Plugin(sealed) => {
                let coordinate = coordinate_of(id);
                let ran = self
                    .plugins
                    .run_source_case(
                        SealedPlugin {
                            coordinate: &coordinate,
                            plugin: sealed.archive.plugin(id)?,
                            artifact: sealed.archive.plugin_artifact(id)?,
                        },
                        &SourceCase {
                            name: "run".to_owned(),
                            text: json!({ "input": input }).to_string(),
                        },
                    )
                    .await;
                anyhow::ensure!(
                    ran.outcome == CaseOutcome::Passed,
                    "source {id} did not run: {}",
                    ran.detail.as_deref().unwrap_or("the plugin failed")
                );
                ordered! {
                    "output": ran.output,
                    "plugin": coordinate,
                    "digest": sealed.artifact_digest,
                    "installed": false,
                    "dry_run": true,
                    "writes_applied": false,
                    "note": "Dry-run against the workspace artifact only: writes were NOT applied to DefraDB and no execution receipt was recorded. Install via next_call, then call the wired tool directly to execute live.",
                    "next_call": json!({"argv":["source","preview","install",id]}),
                }
                .pretty()
            }
            SealedBuild::Lens(sealed) => {
                let lens_spec = admission
                    .observed
                    .workspace
                    .as_ref()
                    .and_then(|found| {
                        match SourceSpec::decode(found.document.kind, &found.document.spec) {
                            Ok(SourceSpec::Lens(spec)) => Some(spec),
                            _ => None,
                        }
                    });
                let arguments = lens_spec.as_ref().and_then(|spec| spec.arguments.clone());
                let lens_use = lens_spec
                    .as_ref()
                    .map_or(LensUse::Migration, |spec| spec.lens_use);
                let documents = match input {
                    Value::Array(documents) => documents,
                    document @ Value::Object(_) => vec![document],
                    _ => bail!("source run of a lens takes options.input as a JSON document or an array of them"),
                };
                let inverse = parsed.switches.contains("inverse");
                let output = run_lens(
                    &lens_modules(&sealed.bytes, arguments.as_ref()),
                    documents,
                    inverse,
                )
                .await
                .map_err(|error| anyhow!("source {id} did not run: {error}"))?;
                let (next_call, bind_note) =
                    lens_next_step(id, lens_use, Some(&sealed.artifact_digest));
                ordered! {
                    "output": output,
                    "lens": id,
                    "inverse": inverse,
                    "lens_cid": sealed.artifact_digest,
                    "installed": false,
                    "dry_run": true,
                    "writes_applied": false,
                    "note": format!("Dry-run against the workspace artifact only: no collection documents were modified. {bind_note} See next_call."),
                    "next_call": next_call,
                }
                .pretty()
            }
            SealedBuild::Page(_) | SealedBuild::View(_) => Err(CommandGuidance {
                message: format!(
                    "source run runs a plugin or a lens; {id} is a {wanted}, whose build already ran it. Preview its install."
                ),
                next_call: json!({"argv":["source","preview","install",id]}),
            }
            .into()),
        }
    }
}
