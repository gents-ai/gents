use std::path::Path;

use super::*;
use gents_fs_runner::beneath::{Intent, Located};
use gents_pack::pack::authoring::{
    built_pack_name, check_dir, export::collection_sdl, export_pack, pack_built, pack_name,
    plugins_with_source, read_manifest, scaffold, selectable_kind, source as source_pack,
    verify_located_pack, CheckReport, ExportReport, ExportSelection, Kind, PackAddition, PackEdit,
    ScaffoldInput, Template, SELECTABLE_KINDS,
};
use gents_session::session::output_render::ordered;

mod plugin_source;
#[cfg(any(test, feature = "test-fixtures"))]
pub use plugin_source::{RebuildTestPause, REBUILD_TEST_PAUSE};

const PACK_PARTS: &str = "agent, task, trigger, schema, skill, plugin, page";
const UNDECLARED_NOTE: &str =
    "present in directory but not declared in manifest.json assets; pack build ignores them unless you add them to assets";

enum AuthoringCall {
    Scaffold {
        name: String,
        input: ScaffoldInput,
    },
    Check {
        dir: Option<String>,
    },
    Verify {
        pack: String,
    },
    Add {
        dir: Option<String>,
        addition: PackAddition,
        /// The file a skill or prebuilt plugin is added from, resolved
        /// beneath the tool root before the addition reads it.
        file: Option<String>,
    },
    Build {
        dir: Option<String>,
    },
    Test {
        dir: Option<String>,
        case: Option<String>,
    },
    Export {
        name: String,
        namespace: String,
        dir: Option<String>,
        version: Option<String>,
        selection: ExportSelection,
    },
}

fn parse_authoring_args(verb: &str, argv: &[String]) -> Result<AuthoringCall> {
    let parsed = ParsedArgs::parse(argv)?;
    match verb {
        "scaffold" => {
            anyhow::ensure!(
                parsed.switches.is_empty(),
                "pack scaffold takes no switches"
            );
            anyhow::ensure!(
                parsed.positionals.len() == 1,
                "pack scaffold requires exactly one snake_case NAME; the pack is created at <NAME> inside the effective tool root"
            );
            for option in parsed.options.keys() {
                anyhow::ensure!(
                    matches!(
                        option.as_str(),
                        "namespace" | "kind" | "template" | "language" | "page"
                    ),
                    "unknown pack scaffold option --{option}; accepted: --namespace, --kind, --template, --language, --page"
                );
            }
            let page = match parsed.one("page")? {
                None | Some("false") => false,
                Some("true") => true,
                Some(other) => bail!("--page takes true or false, not {other:?}"),
            };
            let kind = parsed
                .one("kind")?
                .map(|kind| match kind {
                    "documents" => Ok(Kind::Documents),
                    "assets" => Ok(Kind::Assets),
                    "plugins" => Ok(Kind::Plugins),
                    other => Err(anyhow::anyhow!(
                        "unknown pack kind {other:?}; accepted: documents, assets, plugins"
                    )),
                })
                .transpose()?;
            let template = parsed
                .one("template")?
                .map(|slug| match slug {
                    "minimal" => Ok(Template::Minimal),
                    "automation" => Ok(Template::Automation),
                    "plugin-tool" => Ok(Template::PluginTool),
                    "assets" => Ok(Template::Assets),
                    "workflow" => Ok(Template::Workflow),
                    other => Err(anyhow::anyhow!(
                        "unknown pack template {other:?}; accepted: minimal, automation, plugin-tool, assets, workflow"
                    )),
                })
                .transpose()?;
            Ok(AuthoringCall::Scaffold {
                name: parsed.positionals[0].clone(),
                input: ScaffoldInput {
                    namespace: parsed.one("namespace")?.unwrap_or("gents").to_owned(),
                    template,
                    kind,
                    language: parsed.one("language")?.map(ToOwned::to_owned),
                    ux: page,
                },
            })
        }
        "check" => {
            anyhow::ensure!(
                parsed.switches.is_empty() && parsed.options.is_empty(),
                "pack check takes only an optional DIR; it accepts no options"
            );
            anyhow::ensure!(
                parsed.positionals.len() <= 1,
                "pack check accepts at most one DIR"
            );
            Ok(AuthoringCall::Check {
                dir: parsed.positionals.first().cloned(),
            })
        }
        "verify" => {
            anyhow::ensure!(
                parsed.switches.is_empty() && parsed.options.is_empty(),
                "pack verify takes only one PACK path; it accepts no options"
            );
            anyhow::ensure!(
                parsed.positionals.len() == 1,
                "pack verify requires exactly one built .pack path"
            );
            Ok(AuthoringCall::Verify {
                pack: parsed.positionals[0].clone(),
            })
        }
        "add" => {
            anyhow::ensure!(parsed.switches.is_empty(), "pack add takes no switches");
            let [part, id] = parsed.positionals.as_slice() else {
                bail!("pack add requires PART and ID; parts: {PACK_PARTS}");
            };
            let accepted: &[&str] = match part.as_str() {
                "agent" => &["slot"],
                "task" => &["agent"],
                "trigger" => &["task", "on"],
                "schema" | "page" => &[],
                "skill" => &["from"],
                "plugin" => &["language", "prebuilt"],
                other => bail!("unknown pack part {other:?}; parts: {PACK_PARTS}"),
            };
            for option in parsed.options.keys() {
                anyhow::ensure!(
                    option == "dir" || accepted.contains(&option.as_str()),
                    "pack add {part} does not take --{option}; it takes --dir{}",
                    accepted.iter().map(|name| format!(", --{name}")).collect::<String>()
                );
            }
            let id = id.clone();
            let optional = |name: &str| Ok::<_, anyhow::Error>(parsed.one(name)?.map(ToOwned::to_owned));
            let required = |name: &str| {
                optional(name)?.with_context(|| format!("pack add {part} requires options.{name}"))
            };
            let addition = match part.as_str() {
                "agent" => PackAddition::Agent { id, slot: optional("slot")? },
                "task" => PackAddition::Task { id, agent: required("agent")? },
                "trigger" => PackAddition::Trigger { id, task: required("task")?, on: required("on")? },
                "schema" => PackAddition::Schema { collection: id },
                "skill" => PackAddition::Skill { id, from: None },
                "plugin" => PackAddition::Plugin {
                    name: id,
                    language: optional("language")?,
                    prebuilt: None,
                },
                _ => PackAddition::Page { name: id },
            };
            let file = match part.as_str() {
                "skill" => optional("from")?,
                "plugin" => optional("prebuilt")?,
                _ => None,
            };
            Ok(AuthoringCall::Add { dir: optional("dir")?, addition, file })
        }
        "build" | "test" => {
            let case = if verb == "test" {
                parsed.one("case")?.map(str::to_owned)
            } else {
                None
            };
            anyhow::ensure!(
                parsed.switches.is_empty()
                    && parsed
                        .options
                        .keys()
                        .all(|name| verb == "test" && name == "case"),
                "pack build takes only an optional DIR; pack test also takes options.case, one case file name"
            );
            anyhow::ensure!(
                parsed.positionals.len() <= 1,
                "pack {verb} accepts at most one DIR"
            );
            let dir = parsed.positionals.first().cloned();
            Ok(if verb == "build" {
                AuthoringCall::Build { dir }
            } else {
                AuthoringCall::Test { dir, case }
            })
        }
        "export" => {
            anyhow::ensure!(parsed.switches.is_empty(), "pack export takes no switches");
            let [name] = parsed.positionals.as_slice() else {
                bail!("pack export requires exactly one snake_case NAME; the pack is written to options.dir or <NAME> inside the effective tool root");
            };
            let mut selection = ExportSelection::default();
            for (option, values) in &parsed.options {
                match (option.as_str(), selectable_kind(option)) {
                    ("namespace" | "dir" | "version", _) => {}
                    ("tag", _) => selection.tags.extend(values.iter().cloned()),
                    ("collection", _) => selection.collections.extend(values.iter().cloned()),
                    (_, Some(kind)) => selection
                        .documents
                        .extend(values.iter().map(|id| (kind, id.clone()))),
                    _ => bail!(
                        "unknown pack export option --{option}; it takes --namespace, --dir, --version, --tag, --collection and IDs per kind: {}",
                        SELECTABLE_KINDS
                            .iter()
                            .map(|(word, _)| format!("--{word}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                }
            }
            Ok(AuthoringCall::Export {
                name: name.clone(),
                namespace: parsed.one("namespace")?.unwrap_or("gents").to_owned(),
                dir: parsed.one("dir")?.map(ToOwned::to_owned),
                version: parsed.one("version")?.map(ToOwned::to_owned),
                selection,
            })
        }
        other => Err(CommandGuidance {
            message: format!(
                "unknown pack authoring command {other:?}; authoring verbs are scaffold, add, export, check, build, test and verify"
            ),
            next_call: json!({"argv":["help","pack"]}),
        }
        .into()),
    }
}

fn ensure_mode(mode: gents_documents::FileToolMode, write: bool, operation: &str) -> Result<()> {
    use gents_documents::FileToolMode;
    match (write, mode) {
        (_, FileToolMode::Off) => bail!(
            "pack {operation} requires effective file permission on the invoking agent; the effective file tools are Off"
        ),
        (true, FileToolMode::ReadOnly) => bail!(
            "pack {operation} writes inside the tool root, so it requires readwrite file tools, not the current read-only mode"
        ),
        _ => Ok(()),
    }
}

fn admit_scaffold_dir(context: &crate::native::ToolContext, name: &str) -> Result<Located> {
    context.locate(name, Intent::Create)
}

/// Runs pack authoring filesystem work on the blocking pool.
async fn blocking<T>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .context("the pack authoring task did not finish")?
}

fn check_outcome_fields(report: &CheckReport) -> (bool, String) {
    let validated = report.problems.is_empty() && report.unverified.is_empty();
    let note = if !report.problems.is_empty() {
        "Fix each named problem before installing; this call made no change."
    } else if !report.unverified.is_empty() {
        "unverified lists checks this call could not run. An empty problems list is not full validation; report the unverified items honestly (full validation of those checks requires an operator running the host CLI `gents config pack check`; use config [\"pack\",\"test\",DIR] to run plugin test cases)."
    } else {
        "Every validation available in this call passed."
    };
    (validated, note.to_owned())
}

fn render_export_response(report: &ExportReport, relative: &str) -> Result<String> {
    let (validated, note) = check_outcome_fields(&report.check);
    ordered! {
        "completed": true,
        "pack": report.pack,
        "version": report.version,
        "dir": relative,
        "selected": report.selected,
        "by_reference": report.by_reference,
        "agents": report.agents,
        "bind_agents": (!report.agents.is_empty()).then(|| json!({
            "var": report.agents.iter().map(|(slot, agent)| format!("{}={agent}", node_packs::agent_binding_variable(slot))).collect::<Vec<_>>(),
            "cli": report.agents.iter().map(|(slot, agent)| format!("--bind-agent {slot}={agent}")).collect::<Vec<_>>(),
            "note": "Installing this pack makes a new agent for each slot. To install it on this node onto the agents it was exported from, pass var as options.var to pack preview install and pack install, or cli to gents config pack install. A binding is read only from the install it is given to: never from the environment, and not by a dependency's slot of the same name.",
        })),
        "inference_slots": report.inference_slots,
        "schemas": report.schemas,
        "plugins": (!report.plugins.is_empty()).then_some(&report.plugins),
        "files": report.files,
        "problems": report.check.problems,
        "undeclared": (!report.check.undeclared.is_empty()).then_some(&report.check.undeclared),
        "undeclared_note": (!report.check.undeclared.is_empty()).then_some(UNDECLARED_NOTE),
        "unverified": report.check.unverified,
        "validated": validated,
        "next_call": json!({"argv":["pack","build",relative]}),
        "note": format!("Exported from the live documents; the node is unchanged and the pack is not installed. {note}"),
    }
    .pretty()
}

fn render_check_response(report: &CheckReport, relative: &str) -> Result<String> {
    let (validated, note) = check_outcome_fields(report);
    ordered! {
        "pack": report.pack,
        "dir": relative,
        "digest": report.digest,
        "problems": report.problems,
        "undeclared": (!report.undeclared.is_empty()).then_some(&report.undeclared),
        "undeclared_note": (!report.undeclared.is_empty()).then_some(UNDECLARED_NOTE),
        "unverified": report.unverified,
        "validated": validated,
        "next_call": (!report.unbuilt.is_empty()).then(|| json!({"argv":["pack","build",relative]})),
        "note": note,
    }
    .pretty()
}

impl ConfigCommandTool {
    pub(super) async fn authoring(&self, verb: &str, argv: &[String]) -> Result<String> {
        match parse_authoring_args(verb, argv)? {
            AuthoringCall::Scaffold { name, input } => self.scaffold(&name, &input).await,
            AuthoringCall::Check { dir } => self.check(dir.as_deref()).await,
            AuthoringCall::Verify { pack } => self.verify(&pack).await,
            AuthoringCall::Add {
                dir,
                addition,
                file,
            } => self.add_part(dir.as_deref(), addition, file).await,
            AuthoringCall::Build { dir } => self.build(dir.as_deref()).await,
            AuthoringCall::Test { dir, case } => self.test(dir.as_deref(), case.as_deref()).await,
            AuthoringCall::Export {
                name,
                namespace,
                dir,
                version,
                selection,
            } => {
                self.export(
                    &name,
                    &namespace,
                    dir.as_deref(),
                    version.as_deref(),
                    &selection,
                )
                .await
            }
        }
    }

    /// Pack authoring reads and writes as the invoking agent, so a refusal for
    /// its file mode says which of its saved Tools and this process's ceiling
    /// narrows it, and names the call that shows both.
    fn file_mode_refusal(&self, error: &anyhow::Error, effective: &Value) -> anyhow::Error {
        let mode = |pointer: &str| {
            effective
                .pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or("Off")
        };
        let saved = mode("/runtime_effective/agent_narrowing/requested_file_mode");
        let effective_mode = mode("/runtime_effective/effective/file_mode");
        let cause = if saved == effective_mode {
            format!(
                "This agent's own Tools save host.files.mode {saved}; a folder granted to it or to another agent does not select file tools. Its Tools must select host.root and the host.files.mode this needs (ReadWrite to scaffold, add, build or test; ReadOnly to check or verify)"
            )
        } else {
            format!(
                "This agent's Tools save host.files.mode {saved}, which this process's ceiling narrows to {effective_mode}; only the person who starts the node widens the ceiling"
            )
        };
        let next = if self.categories.contains("tools") {
            json!({"argv": ["tools", "get"]})
        } else {
            json!({"argv": ["agent", "get"]})
        };
        CommandGuidance {
            message: format!(
                "{error:#}. {cause}. A person can instead run pack authoring from the operator CLI"
            ),
            next_call: next,
        }
        .into()
    }

    pub(super) async fn authoring_paths(
        &self,
        operation: &str,
        write: bool,
    ) -> Result<crate::native::ToolContext> {
        let effective = self
            .core
            .read_effective_config(&BTreeSet::new(), false, false)
            .await?;
        let mode = effective
            .pointer("/runtime_effective/effective/file_mode")
            .and_then(Value::as_str)
            .map(gents_documents::FileToolMode::parse)
            .transpose()?
            .unwrap_or_default();
        if let Err(error) = ensure_mode(mode, write, operation) {
            return Err(self.file_mode_refusal(&error, &effective));
        }
        let root = effective
            .pointer("/runtime_effective/effective/root")
            .and_then(Value::as_str)
            .with_context(|| format!("pack {operation} requires an effective tool root"))?;
        crate::native::ToolContext::new(root.into(), false)
            .map(|context| context.for_call(&self.envelope))
    }

    async fn scaffold(&self, name: &str, input: &ScaffoldInput) -> Result<String> {
        let context = self.authoring_paths("scaffold", true).await?;
        let dir = admit_scaffold_dir(&context, &pack_name(name))?;
        let (name_owned, input) = (name.to_owned(), input.clone());
        let report = blocking(move || scaffold(&dir, &name_owned, &input)).await?;
        let relative = context.display_path(&report.dir);
        let renamed = report.renamed_from.as_ref().map(|requested| {
            format!(
                "Pack names are snake_case: {requested:?} was created as {:?}.",
                report.pack
            )
        });
        ordered! {
            "completed": true,
            "pack": report.pack,
            "renamed": renamed,
            "namespace": report.namespace,
            "kind": report.kind,
            "template": report.template,
            "dir": relative,
            "files": report.files,
            "next_call": json!({"argv":["pack","check",relative]}),
            "note": "Scaffolded inside the effective tool root. The pack is not installed and nothing runs; check it, then pack build.",
        }
        .pretty()
    }

    /// Reads as the invoking agent, so the pack holds only what that agent
    /// can read; nothing on the node changes.
    async fn export(
        &self,
        name: &str,
        namespace: &str,
        dir: Option<&str>,
        version: Option<&str>,
        selection: &ExportSelection,
    ) -> Result<String> {
        let context = self.authoring_paths("export", true).await?;
        let target_dir = dir.map(str::to_owned).unwrap_or_else(|| pack_name(name));
        let dir = admit_scaffold_dir(&context, &target_dir)?;
        let report = export_pack(
            &self.core.access()?,
            self.core.node_did(),
            &dir,
            name,
            namespace,
            version,
            selection,
        )
        .await?;
        let relative = context.display_path(&report.dir);
        render_export_response(&report, &relative)
    }

    async fn check(&self, dir: Option<&str>) -> Result<String> {
        let context = self.authoring_paths("check", false).await?;
        let dir = context.locate_existing_dir(dir)?.subroot()?;
        let report = check_dir(&dir).await;
        let relative = context.display_path(&report.dir);
        render_check_response(&report, &relative)
    }

    async fn add_part(
        &self,
        dir: Option<&str>,
        mut addition: PackAddition,
        file: Option<String>,
    ) -> Result<String> {
        let context = self.authoring_paths("add", true).await?;
        let dir = context.locate_existing_dir(dir)?;
        if let Some(file) = file {
            let located = Some(context.locate_existing_file(&file)?);
            match &mut addition {
                PackAddition::Skill { from, .. } => *from = located,
                PackAddition::Plugin { prebuilt, .. } => *prebuilt = located,
                _ => {}
            }
        }
        let pack_dir = dir.subroot()?;
        let added = tokio::task::spawn_blocking(move || {
            let mut pack = PackEdit::load(&pack_dir)?;
            let before = pack.manifest["assets"].clone();
            pack.add(addition)?;
            pack.save()?;
            let before = before.as_array().map(Vec::as_slice).unwrap_or_default();
            anyhow::Ok(
                pack.manifest["assets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|asset| !before.contains(asset))
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .context("pack add task did not finish")??;
        let relative = context.display_path(&dir.path());
        ordered! {
            "completed": true,
            "dir": relative,
            "added": added,
            "next_call": json!({"argv":["pack","check",relative]}),
            "note": "Edit the added files with the file tools, then check the pack. The manifest lists every asset.",
        }
        .pretty()
    }

    /// Compiling runs the pack's build scripts, so it takes the pack authority
    /// grant as well as the pack grant, even in the sandbox.
    fn ensure_compile_grant(&self, operation: &str, plugins: &[&str]) -> Result<()> {
        anyhow::ensure!(
            self.core.held_grants().pack_authority,
            "pack {operation} would compile plugin source ({}), which needs self_config.enable_pack_authority on this agent's Tools; the operator can grant it or run `gents config pack {operation}`",
            plugins.join(", ")
        );
        Ok(())
    }

    async fn build(&self, dir: Option<&str>) -> Result<String> {
        let context = self.authoring_paths("build", true).await?;
        let located = context.locate_existing_dir(dir)?;
        anyhow::ensure!(
            !located.relative().as_os_str().is_empty(),
            "pack build writes the .pack beside the pack directory, which would be outside the tool root; put the pack in a subdirectory"
        );
        let dir = located.subroot()?;
        let manifest = read_manifest(&dir)?;
        let sources = plugins_with_source(&manifest);
        let sandbox = if sources.is_empty() {
            None
        } else {
            self.ensure_compile_grant("build", &sources)?;
            self.execution.enter_mutation();
            Some(
                crate::native::run_plugin_build(
                    &self.envelope,
                    &context.root(),
                    dir.path(),
                    false,
                    self.plugin_builder.as_deref(),
                )
                .await?
                .sandbox,
            )
        };
        let out = located
            .parent_root()
            .locate_relative(Path::new(&built_pack_name(&manifest)), Intent::Create)?;
        let report = blocking(move || pack_built(&dir, Some(&out))).await?;
        let out = context.display_path(&report.out);
        ordered! {
            "completed": true,
            "pack": report.pack,
            "namespace": report.namespace,
            "version": report.version,
            "digest": report.digest,
            "out": out,
            "size_bytes": report.size_bytes,
            "sandbox": sandbox,
            "next_call": json!({"argv":["pack","preview","install",out]}),
        }
        .pretty()
    }

    async fn test(&self, dir: Option<&str>, case: Option<&str>) -> Result<String> {
        let context = self.authoring_paths("test", true).await?;
        let dir = context.locate_existing_dir(dir)?.subroot()?;
        let manifest = read_manifest(&dir)?;
        let sources = plugins_with_source(&manifest);
        let relative = context.display_path(dir.path());
        if sources.is_empty() {
            return ordered! {
                "passed": 0,
                "failed": 0,
                "plugins": Vec::<Value>::new(),
                "note": "This pack has no plugin source, so it has no plugin cases to run.",
                "next_call": json!({"argv":["pack","build",relative]}),
            }
            .pretty();
        }
        self.ensure_compile_grant("test", &sources)?;
        self.execution.enter_mutation();
        let build = crate::native::run_plugin_build(
            &self.envelope,
            &context.root(),
            dir.path(),
            true,
            self.plugin_builder.as_deref(),
        )
        .await?;
        let mut plugins = build.output["cases"].clone();
        let mut passed = 0;
        let mut failed = 0;
        let mut shortened = Vec::new();
        for plugin in plugins.as_array_mut().into_iter().flatten() {
            passed += plugin["passed"].as_u64().unwrap_or(0);
            failed += plugin["failures"]
                .as_array()
                .map_or(0, |list| list.len() as u64);
            let name = plugin["plugin"].clone();
            if let Some(Value::Array(cases)) = plugin
                .as_object_mut()
                .and_then(|fields| fields.remove("shortened"))
            {
                shortened.extend(cases.into_iter().map(|case| (name.clone(), case)));
            }
        }
        if let Some(case) = case {
            let file = if case.ends_with(".json") {
                case.to_owned()
            } else {
                format!("{case}.json")
            };
            let rerun = json!({"argv":["pack","test",relative]});
            if let Some((plugin, whole)) = shortened
                .iter()
                .find(|(_, whole)| whole["case"] == file.as_str())
            {
                return ordered! {
                    "case": file,
                    "plugin": plugin,
                    "passed": false,
                    "returned": whole["returned"],
                    "expect": whole["expect"],
                    "sandbox": build.sandbox,
                    "next_call": rerun,
                }
                .pretty();
            }
            let prefix = format!("{file}: ");
            let failure = plugins.as_array().into_iter().flatten().find_map(|plugin| {
                let text = plugin["failures"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|text| text.starts_with(&prefix))?;
                Some((plugin["plugin"].clone(), text.to_owned()))
            });
            if let Some((plugin, failure)) = failure {
                return ordered! {
                    "case": file,
                    "plugin": plugin,
                    "passed": false,
                    "failure": failure,
                    "sandbox": build.sandbox,
                    "next_call": rerun,
                }
                .pretty();
            }
            let exists = manifest
                .metadata
                .plugins
                .iter()
                .filter_map(|plugin| plugin.source.as_ref())
                .any(|source| dir.is_file(Path::new(source).join("tests").join(&file)));
            if !exists {
                return Err(CommandGuidance {
                    message: format!("no plugin case {file:?} in this pack; cases are the tests/*.json files beside each plugin's source"),
                    next_call: rerun,
                }
                .into());
            }
            return ordered! {
                "case": file,
                "passed": true,
                "sandbox": build.sandbox,
                "next_call": rerun,
            }
            .pretty();
        }
        let next_call = match shortened.first() {
            Some((_, whole)) => {
                json!({"argv":["pack","test",relative],"options":{"case":whole["case"]}})
            }
            None if failed == 0 => json!({"argv":["pack","build",relative]}),
            None => json!({"argv":["help","pack"]}),
        };
        ordered! {
            "passed": passed,
            "failed": failed,
            "plugins": plugins,
            "note": (!shortened.is_empty()).then_some("A long mismatch names the paths that differ; options.case with the case file name returns that case's whole returned output and expect."),
            "sandbox": build.sandbox,
            "next_call": next_call,
        }
        .pretty()
    }

    async fn verify(&self, pack: &str) -> Result<String> {
        let context = self.authoring_paths("verify", false).await?;
        let located = context.locate_existing_file(pack)?;
        let path = located.path();
        anyhow::ensure!(
            path.extension()
                .is_some_and(|extension| extension == gents_pack::pack::archive::EXTENSION),
            "pack verify accepts a built .pack artifact; {} is not one",
            context.display_path(&path)
        );
        let header = blocking(move || verify_located_pack(&located)).await?;
        let resolved = context.display_path(&path);
        ordered! {
            "verified": true,
            "header": serde_json::to_value(&header)?,
            "next_call": json!({"argv":["pack","preview","install",resolved]}),
            "note": "Verified the archive in place; nothing was stored or installed.",
        }
        .pretty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_accepts_the_workflow_template_and_a_language() {
        let argv: Vec<String> = ["rome_debate", "--template", "workflow", "--language", "js"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let AuthoringCall::Scaffold { name, input } =
            parse_authoring_args("scaffold", &argv).unwrap()
        else {
            panic!("scaffold parses to a scaffold call");
        };
        assert_eq!(name, "rome_debate");
        assert_eq!(input.template, Some(Template::Workflow));
        assert_eq!(input.language.as_deref(), Some("js"));
        let bad: Vec<String> = ["x", "--template", "nope"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let error = match parse_authoring_args("scaffold", &bad) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("an unknown template is refused"),
        };
        assert!(
            error.contains("workflow"),
            "the refusal lists every template: {error}"
        );
    }

    #[test]
    fn add_parses_each_part_and_names_what_it_accepts() {
        let argv = |words: &[&str]| {
            words
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        let AuthoringCall::Add { dir, addition, .. } = parse_authoring_args(
            "add",
            &argv(&["task", "review", "--agent", "worker", "--dir", "p"]),
        )
        .unwrap_or_else(|error| panic!("{error:#}")) else {
            panic!("add parses to an add call");
        };
        assert_eq!(dir.as_deref(), Some("p"));
        assert!(matches!(addition, PackAddition::Task { .. }));
        for (words, expected) in [
            (vec!["task", "review"], "requires options.agent"),
            (vec!["page", "board", "--slot", "x"], "does not take --slot"),
            (vec!["gizmo", "board"], "agent, task, trigger"),
        ] {
            let error = match parse_authoring_args("add", &argv(&words)) {
                Err(error) => format!("{error:#}"),
                Ok(_) => panic!("{words:?} is refused"),
            };
            assert!(error.contains(expected), "{words:?}: {error}");
        }
    }

    #[test]
    fn export_accepts_dir_and_version_options() {
        let argv: Vec<String> = [
            "fees",
            "--namespace",
            "harbor",
            "--dir",
            "harbor_fees",
            "--version",
            "1.2.3",
            "--collection",
            "FeeSchedule",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let AuthoringCall::Export {
            name,
            namespace,
            dir,
            version,
            selection,
        } = parse_authoring_args("export", &argv).unwrap()
        else {
            panic!("export parses to an export call");
        };
        assert_eq!(name, "fees");
        assert_eq!(namespace, "harbor");
        assert_eq!(dir.as_deref(), Some("harbor_fees"));
        assert_eq!(version.as_deref(), Some("1.2.3"));
        assert!(selection.collections.contains("FeeSchedule"));
    }

    #[test]
    fn the_caller_path_never_expands_authority() {
        let root = tempfile::tempdir().unwrap();
        let context = crate::native::ToolContext::new(root.path().to_path_buf(), false).unwrap();
        let inside = admit_scaffold_dir(&context, "review_toolkit").unwrap();
        // ToolContext::new canonicalizes the root, so containment is judged
        // against the canonical root, not the caller alias (e.g. /var is a
        // symlink to /private/var on macOS).
        let canonical_root = std::fs::canonicalize(root.path()).unwrap();
        assert!(inside.path().starts_with(&canonical_root));
        for escape in ["../escape", "/etc/gents_escape"] {
            let error = admit_scaffold_dir(&context, escape).unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains("outside the allowed tool root"),
                "{message}"
            );
        }
    }

    #[test]
    fn authoring_file_mode_admission_matches_the_lean_model() {
        gents_lean_vocab::families::authoring_file_mode_admission::replay(|i| {
            let mode = gents_documents::FileToolMode::parse(&i.mode)
                .expect("the family emits production file tool mode names");
            let result = ensure_mode(mode, i.write, &i.operation);
            let refusal = result.as_ref().err().map(|error| {
                let message = format!("{error:#}");
                if message.contains("file permission") {
                    "file_permission".to_owned()
                } else if message.contains("readwrite") {
                    "readwrite".to_owned()
                } else {
                    format!("unnamed: {message}")
                }
            });
            gents_lean_vocab::families::authoring_file_mode_admission::AdmissionOutput {
                admitted: result.is_ok(),
                refusal,
            }
        });
    }

    #[test]
    fn an_unverified_check_never_reports_full_validation() {
        let report = |problems: Vec<String>, unverified: Vec<&'static str>| CheckReport {
            dir: std::path::PathBuf::from("review_toolkit"),
            pack: Some("review_toolkit".into()),
            digest: Some("sha256:x".into()),
            problems,
            undeclared: Vec::new(),
            unverified,
            unbuilt: Vec::new(),
        };
        let (validated, note) = check_outcome_fields(&report(Vec::new(), Vec::new()));
        assert!(validated);
        assert!(note.contains("Every validation"), "{note}");

        let (validated, note) =
            check_outcome_fields(&report(Vec::new(), vec!["experiment_scenario"]));
        assert!(!validated, "an empty problems list is not full validation");
        assert!(note.contains("unverified"), "{note}");
        assert!(note.contains("not full validation"), "{note}");

        let (validated, note) = check_outcome_fields(&report(
            vec!["declares x, which is missing".into()],
            Vec::new(),
        ));
        assert!(!validated);
        assert!(note.contains("Fix each named problem"), "{note}");
    }

    #[test]
    fn check_and_export_responses_omit_undeclared_when_empty_and_include_when_non_empty() {
        let check_report = |undeclared: Vec<String>| CheckReport {
            dir: std::path::PathBuf::from("review_toolkit"),
            pack: Some("review_toolkit".into()),
            digest: Some("sha256:x".into()),
            problems: Vec::new(),
            undeclared,
            unverified: Vec::new(),
            unbuilt: Vec::new(),
        };
        let export_report = |undeclared: Vec<String>| ExportReport {
            pack: "review_toolkit".into(),
            namespace: "acme".into(),
            version: "0.1.0".into(),
            dir: std::path::PathBuf::from("review_toolkit"),
            selected: Vec::new(),
            by_reference: Vec::new(),
            agents: std::collections::BTreeMap::new(),
            inference_slots: Vec::new(),
            schemas: Vec::new(),
            plugins: Vec::new(),
            files: Vec::new(),
            check: check_report(undeclared),
        };

        let clean_check: Value = serde_json::from_str(
            &render_check_response(&check_report(Vec::new()), "review_toolkit").unwrap(),
        )
        .unwrap();
        assert!(clean_check.get("undeclared").is_none(), "{clean_check}");
        assert!(
            clean_check.get("undeclared_note").is_none(),
            "{clean_check}"
        );

        let dirty_check: Value = serde_json::from_str(
            &render_check_response(&check_report(vec!["notes.md".into()]), "review_toolkit")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(dirty_check["undeclared"], json!(["notes.md"]));
        assert_eq!(dirty_check["undeclared_note"], json!(UNDECLARED_NOTE));

        let clean_export: Value = serde_json::from_str(
            &render_export_response(&export_report(Vec::new()), "review_toolkit").unwrap(),
        )
        .unwrap();
        assert!(clean_export.get("undeclared").is_none(), "{clean_export}");
        assert!(
            clean_export.get("undeclared_note").is_none(),
            "{clean_export}"
        );

        let dirty_export: Value = serde_json::from_str(
            &render_export_response(&export_report(vec!["notes.md".into()]), "review_toolkit")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(dirty_export["undeclared"], json!(["notes.md"]));
        assert_eq!(dirty_export["undeclared_note"], json!(UNDECLARED_NOTE));
    }
}
