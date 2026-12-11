//! `source build` and `source run`. The build is the pack owner's
//! (`gents_pack::source::build_plugin_workspace`); this module gives it the
//! sandboxed compiler and the executor's case runner, has the Node attest
//! what it returned, and says what to call next.

use super::install::Presented;
use super::receipts::Attestation;
use super::*;
use crate::builtin::self_config::source_install::{build_grants, install_chain, Chain, Step};
use futures::future::BoxFuture;
use gents_documents::source_workspace::StoredReceipt;
use gents_pack::pack::authoring::export::collection_sdl;
use gents_pack::source::{
    build_plugin_workspace, snapshot, CaseOutcome, CaseResult, CompileFailure, PluginBuild,
    PluginBuildRequest, SealedPlugin, SourceBuildError, SourceCase, SourceCaseRunner,
    SourceCompiler, SourceSnapshot, Target, Verdict,
};
use gents_store::local::scratch::ScratchRoot;

/// The name a scratch lease of this process is held under.
pub(super) fn scratch_holder() -> String {
    format!("runtime:{}", std::process::id())
}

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
            json!({"argv":["source","file","write",id,path]}),
        ),
        SourceBuildError::CaseMissing { name } => (
            format!("source {id} has no case {name:?}; cases are files under tests/."),
            json!({"argv":["source","file","list",id]}),
        ),
        _ => return anyhow::Error::new(error).context(format!("source {id} was not built")),
    };
    CommandGuidance { message, next_call }.into()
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
                    self.source_put_files(&workspace.doc_id, &fields.files()?)
                        .await?;
                    self.source_workspace(id).await?
                }
                None if fields.is_empty() => self.source_workspace(id).await?,
                None => {
                    self.source_create_from(id, &fields).await?;
                    self.source_workspace(id).await?
                }
            };
        let kind = workspace.document.kind;
        if kind != SourceKind::Plugin {
            return Err(CommandGuidance {
                message: format!(
                    "{id} is a {kind} workspace; this runtime builds plugin workspaces."
                ),
                next_call: json!({"argv":["source","list"],"options":{"kind":"plugin"}}),
            }
            .into());
        }
        if !self.source_holds(&build_grants(Target::Plugin)) {
            return Err(CommandGuidance {
                message: format!(
                    "source {id} was not built: compiling a plugin runs a host compiler, which needs self_config.enable_pack_authority on this agent's Tools. The files are saved."
                ),
                next_call: json!({"argv":["tools","get"]}),
            }
            .into());
        }
        let (node_access, node) = self.source_node()?;
        let snapshot = snapshot(&node_access, &node, &workspace.doc_id)
            .await
            .map_err(|error| snapshot_refusal(id, error))?;
        let schemas = self.source_data_schemas(id, &snapshot).await?;
        let home = self.source_home()?;
        let scratch_home = home.clone();
        let scratch = nuclei::task::spawn_blocking(move || ScratchRoot::open(&scratch_home))
            .join()
            .await
            .map_err(|error| anyhow!("opening the scratch root did not finish: {error}"))??;
        self.execution.enter_mutation();
        let holder = scratch_holder();
        let build = build_plugin_workspace(PluginBuildRequest {
            scratch: &scratch,
            home: &home,
            snapshot: &snapshot,
            holder: &holder,
            schemas: &schemas,
            single_case,
            compiler: &SandboxCompiler {
                envelope: &self.envelope,
                builder: self.plugin_builder.as_deref(),
            },
            runner: &HostCases(self.plugins.as_ref()),
        })
        .await
        .map_err(|error| snapshot_refusal(id, error))?;
        let receipt = self
            .source_attest(Attestation {
                workspace: &workspace,
                phase: "build",
                outcome: build.verdict.as_str(),
                source_digest: &build.source_digest,
                inputs: json!({"files": file_index(&snapshot.tree)}),
                toolchain: json!({
                    "builder": "gents",
                    "place": "host_compiler_child",
                    "compiler": snapshot.tree.header.spec["language"],
                    "target": "afb",
                    "version": build.version,
                    "generation": build.generation,
                }),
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
        self.source_build_answer(id, kind, &build, &receipt, install)
            .await
    }

    async fn source_build_answer(
        &self,
        id: &str,
        kind: SourceKind,
        build: &PluginBuild,
        receipt: &StoredReceipt,
        install: bool,
    ) -> Result<String> {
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
                if install && install_chain(kind) == Chain::InstallNow {
                    return self
                        .source_install_admitted(id, Presented::Build(&receipt.doc_id))
                        .await;
                }
                return ordered! {
                    "verified": true,
                    "id": id,
                    "receipt_id": receipt_id,
                    "source_digest": build.source_digest,
                    "digest": build.archive_digest,
                    "artifact_digest": build.artifact_digest,
                    "passed": build.cases.len(),
                    "checks": build.checks,
                    "next_call": json!({"argv":["source","preview","install",id]}),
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
                next_call: json!({"argv":["source","file","write",id,"tests/first.json"],"set":{"text":"{\"input\":{},\"expect\":{}}"}}),
            },
            Verdict::CompileFailed => CommandGuidance {
                message: format!(
                    "source {id} did not compile; the build receipt records the failure. The files are saved.\n{}",
                    build.diagnostics.as_deref().unwrap_or_default()
                ),
                next_call: json!({"argv":["source","file","list",id]}),
            },
            Verdict::ChecksFailed => CommandGuidance {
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
                next_call: json!({"argv":["source","show",id]}),
            },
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

    /// Runs the verified build once without installing it.
    pub(super) async fn source_run(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["input"],
                "source run takes options.input, the plugin's JSON input",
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
        let (step, observed) = self
            .source_admission(id, SourceKind::Plugin, true, Presented::Nothing)
            .await?;
        let Some(sealed) = observed
            .sealed
            .as_ref()
            .filter(|_| step == Step::ComparePreview)
        else {
            return Err(CommandGuidance {
                message: format!(
                    "source {id} has no verified build of its files as they are now on this host; nothing ran."
                ),
                next_call: json!({"argv":["source","build",id]}),
            }
            .into());
        };
        let coordinate = install::coordinate_of(id);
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
            "next_call": json!({"argv":["source","preview","install",id]}),
        }
        .pretty()
    }
}
