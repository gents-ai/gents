//! `config plugin build NAME`: a plugin compiled, tested and installed from
//! source the node holds as a `PluginSource` document. The document is the
//! only input; the scratch pack directory under the home is the build owner's
//! working copy, never the agent's tool root. Compilation runs in the command
//! sandbox through `run_plugin_build`, the cases through the pack case
//! runner, and the install through the plugins-pack installer, so a plugin
//! built here is the same artifact `pack build` and `pack install` produce.

use super::*;
use gents_session::session::output_render::ordered;

use gents_documents::PluginSourceDocument;

impl ConfigCommandTool {
    /// The plugin source document `id` on this node, as the calling agent may
    /// read it.
    async fn plugin_source_document(&self, id: &str) -> Result<PluginSourceDocument> {
        let owner = self.node_did.clone();
        let lookup = id.to_owned();
        let target = SelfConfigTarget::PluginSource;
        let document = gents_store::config_client::ConfigAccess::transact_local_readonly(
            &self.node,
            Some(self.core.identity()?),
            "self_config.plugin_source_read",
            |txn| {
                let owner = owner.clone();
                let lookup = lookup.clone();
                Box::pin(async move { ops::read_owned_doc(txn, target, &owner, &lookup).await })
            },
        )
        .await?
        .map(|(_, document)| document)
        .ok_or(super::ops::MissingConfigDocument {
            target,
            id: id.to_owned(),
        })?;
        serde_json::from_value(Value::Object(document))
            .context("decoding the plugin source document")
    }

    /// The node's SDL for each collection the plugin's `data` names. A plugin
    /// built from a source document has no pack to declare them, so they must
    /// be application collections already on this node.
    async fn plugin_source_data_schemas(
        &self,
        id: &str,
        document: &PluginSourceDocument,
    ) -> Result<BTreeMap<String, String>> {
        let Some(data) = &document.data else {
            return Ok(BTreeMap::new());
        };
        let access = self.core.access()?;
        let mut schemas = BTreeMap::new();
        let mut managed = Vec::new();
        let mut absent = Vec::new();
        for collection in &data.collections {
            if gents_store::schema::catalog::is_runtime_collection(collection) {
                managed.push(collection.as_str());
            } else if access
                .collection_version(collection)
                .await
                .with_context(|| format!("plugin {id} was not built: its data.collections names {collection}, and this agent cannot read collection definitions; that takes the schema tool or a datastore tool on its Tools. The source document is saved"))?
                .is_none()
            {
                absent.push(collection.as_str());
            } else {
                schemas.insert(
                    collection.clone(),
                    collection_sdl(&access, collection).await?,
                );
            }
        }
        if managed.is_empty() && absent.is_empty() {
            return Ok(schemas);
        }
        let mut reasons = Vec::new();
        if !absent.is_empty() {
            reasons.push(format!(
                "Not on this node: {} (create it with the schema tool, or correct the name)",
                absent.join(", ")
            ));
        }
        if !managed.is_empty() {
            reasons.push(format!(
                "Gents-managed, which a plugin's data calls cannot use: {} (read those documents with config)",
                managed.join(", ")
            ));
        }
        Err(anyhow!(
            "plugin {id} was not built: data.collections takes application collections on this node. {}. The source document is saved; set data.collections with [\"plugin\",\"build\",{id:?}] and build again.",
            reasons.join(". ")
        ))
    }

    pub(in crate::builtin::self_config::command) async fn plugin_build(
        &self,
        argv: &[String],
    ) -> Result<String> {
        self.ensure_resource("tools")?;
        let grants = self.core.held_grants();
        anyhow::ensure!(
            grants.pack_install,
            "plugin build installs into the plugin store, which needs self_config.enable_pack_install on this agent's Tools"
        );
        anyhow::ensure!(
            grants.pack_authority,
            "plugin build compiles source, which needs self_config.enable_pack_authority on this agent's Tools"
        );
        let id = required_resource_id(argv.first(), "plugin name")?.clone();
        let target = SelfConfigTarget::PluginSource;
        // No fields rebuilds the saved document.
        let patch = match &argv[1..] {
            [] => Vec::new(),
            fields => parse_patch(fields, target)?,
        };
        if !patch.is_empty() {
            let mut request = ApplyRequest::new(target, patch);
            request.allow_create = true;
            let unique = id.clone();
            request.resolve_unique = Box::new(move |_| Ok(unique.clone()));
            let owner = self.node_did.clone();
            request.on_create = Box::new(move |id, doc| {
                doc.insert(target.unique_field().into(), json!(id));
                doc.insert("node_did".into(), json!(owner));
                Ok(())
            });
            self.patch(&self.core, "edit", request).await?;
        }
        let document = self.plugin_source_document(&id).await?;
        let coordinate = document.coordinate();
        let store = self
            .plugins
            .store_writer()
            .context("this runtime has no plugin home")?;
        let home = store.home().to_owned();
        let schemas = self.plugin_source_data_schemas(&id, &document).await?;
        let prepare_home = home.clone();
        let has_cases = !document.cases().is_empty();
        let warnings: Vec<String> = source_pack::missing_data_grant_warning(&document)
            .into_iter()
            .collect();
        let prepared = nuclei::task::spawn_blocking(move || {
            source_pack::prepare_plugin_source(&prepare_home, &document, &schemas)
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("the plugin source task did not finish: {error}"))??;
        anyhow::ensure!(
            has_cases,
            "plugin {coordinate} was not built: plugin build requires at least 1 test case in set.tests (got 0); nothing was installed. Its source document is saved; add at least one {{\"name\": ..., \"input\": ..., \"expect\": ...}} case with [\"plugin\",\"build\",{id:?}] and build again."
        );

        self.execution.enter_mutation();
        let build = crate::native::run_plugin_build(
            &self.envelope,
            &prepared.root,
            &prepared.dir,
            true,
            self.plugin_builder.as_deref(),
        )
        .await
            .map_err(|error| {
                anyhow!(
                    "plugin {coordinate} did not build; nothing was installed. Its source document is saved: fix it with [\"plugin\",\"build\",{id:?}] and set.source, or read it with [\"plugin-source\",\"get\",{id:?}].\n{error:#}"
                )
            })?;
        let cases = build.output["cases"]
            .as_array()
            .and_then(|plugins| plugins.first())
            .cloned()
            .unwrap_or_default();
        let passed = cases["passed"].as_u64().unwrap_or(0);
        let failures = cases["failures"]
            .as_array()
            .map(|failures| {
                failures
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let returned_data_calls = cases["returned_data_calls"].as_bool().unwrap_or(false);
        anyhow::ensure!(
            failures.is_empty(),
            "{}",
            format_case_failure_message(&coordinate, passed, &failures, returned_data_calls)
        );
        anyhow::ensure!(
            passed > 0,
            "plugin {coordinate} compiled, but 0 test cases ran; nothing was installed. Its source document is saved; add at least 1 test case in set.tests with [\"plugin\",\"build\",{id:?}] and build again."
        );

        let open_home = home.clone();
        let built = prepared.clone();
        let distribution = Distribution::resolved(
            nuclei::task::spawn_blocking(move || {
                source_pack::open_built_plugin_source(&open_home, &built)
            })
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("the plugin pack task did not finish: {error}"))??,
        );
        let installer = PackInstaller {
            core: self.core.clone(),
            node: self.node.clone(),
            actor: self.identity.clone(),
            store: Some(store),
            envelope: gents_loop::tool::ToolCallEnvelope::default(),
        };
        // A dropped request (an interrupt cancels the tool call's future)
        // must not stop between a pin move and the install it waits for, so
        // the moves, the install and their compensation run as one owned
        // task that finishes whether or not this call is still awaited. The
        // task serves no call: it carries none, so nothing in it observes the
        // call's cancellation.
        let owned = Self {
            envelope: gents_loop::tool::ToolCallEnvelope::default(),
            ..self.clone()
        };
        let update = prepared.installed;
        let (owned_coordinate, owned_id) = (coordinate.clone(), id.clone());
        let (tx, rx) = nuclei::sync::oneshot::channel();
        nuclei::spawn(async move {
            let outcome = owned
                .install_following_pins(
                    installer,
                    distribution,
                    &owned_coordinate,
                    &owned_id,
                    update,
                )
                .await;
            #[cfg(any(test, feature = "test-fixtures"))]
            if let Some(pause) = REBUILD_TEST_PAUSE.lock().unwrap().clone() {
                pause.finished.notify_one();
            }
            let _ = tx.send(outcome);
        })
        .detach();
        let (receipt, followed) = rx
            .await
            .context("the plugin install task did not finish")??;
        let receipt: Value =
            serde_json::from_str(&receipt).context("reading the install receipt")?;
        let digest = receipt["plugins"][0]["digest"].clone();
        let (next_call, guidance) = plugin_build_next_step(&coordinate, !followed.is_empty());
        ordered! {
            "installed": true,
            "plugin": coordinate,
            "digest": digest,
            "version": prepared.version,
            "passed": passed,
            "failed": 0,
            "sandbox": build.sandbox,
            "selection": json!({"plugin": coordinate, "digest": digest}),
            "selections_moved": (!followed.is_empty()).then_some(&followed),
            "warnings": (!warnings.is_empty()).then_some(&warnings),
            "next_call": next_call,
            "guidance": guidance,
        }
        .pretty()
    }

    /// A pin edit through the Tools edit path. The declared `Send` future is
    /// what lets the owned install task hold a call back into `dispatch`.
    fn pin_edit_call(&self, argv: Vec<String>) -> futures::future::BoxFuture<'_, Result<String>> {
        Box::pin(async move { self.dispatch(&argv).await })
    }

    /// Installs the built `distribution` of `coordinate`, moving the pins of
    /// the Tools that select it. Returns the install receipt and the moves.
    ///
    /// The builder is who selected node/NAME, so its pinned selections follow
    /// the rebuild: each pin moves to the new digest through the Tools edit
    /// path, with that path's authority, before the install's pin check (Lean
    /// `Configuration.pluginReplacementSafe`) reads them. The plugin store
    /// holds one build of a plugin, and that check refuses a replacement
    /// while a pin names another digest, so the pins move first. A moved pin
    /// names a digest that is installed only once the install publishes it,
    /// so a refused move or an install whose publication was rolled back
    /// puts every moved pin back: a Tools pinned to a digest that is not
    /// installed fails to build its tool surface. An install that failed
    /// after its publication became final
    /// ([`node_packs::InstallError::Retained`]) keeps the moved pins, which
    /// name the build that is installed.
    async fn install_following_pins(
        &self,
        installer: PackInstaller,
        distribution: Distribution,
        coordinate: &str,
        id: &str,
        update: bool,
    ) -> Result<(String, Vec<Value>)> {
        let mut followed = Vec::new();
        let mut moved: Vec<gents_pack::pack::node_packs::PluginPinConflict> = Vec::new();
        let installed = async {
            for conflict in installer.pin_conflicts(&distribution).await? {
                if moved.iter().any(|done| done.tools == conflict.tools) {
                    continue;
                }
                let call = pin_move_call(&conflict);
                self.pin_edit_call(pin_edit(&conflict, &conflict.integrations))
                    .await
                    .map_err(|error| anyhow::Error::from(CommandGuidance {
                        message: format!(
                            "plugin {coordinate} built and passed its cases, but nothing was installed: Tools {:?} of agent {} pins the previous build ({}) and could not be moved to {}: {error:#}. Move the pin with the tools update below, then repeat [\"plugin\",\"build\",{id:?}] with no set: the saved source builds to that same digest.",
                            conflict.tools, conflict.agent, conflict.pin, conflict.replacement
                        ),
                        next_call: call,
                    }))?;
                followed.push(json!({"tools": conflict.tools, "agent": conflict.agent, "from": conflict.pin, "to": conflict.replacement}));
                moved.push(conflict);
                #[cfg(any(test, feature = "test-fixtures"))]
                {
                    let pause = REBUILD_TEST_PAUSE.lock().unwrap().clone();
                    if let Some(pause) = pause {
                        pause.moved.notify_one();
                        pause.release.notified().await;
                    }
                }
            }
            installer
                .plugins_pack_final(
                    if update { "update" } else { "install" },
                    &PackChangeInput {
                        expected_digest: Some(distribution.digest().to_owned()),
                        ..PackChangeInput::of(coordinate)
                    },
                    &distribution,
                    true,
                )
                .await
        }
        .await;
        match installed {
            Ok(receipt) => Ok((receipt, followed)),
            Err(retained @ node_packs::InstallError::Retained(_)) => {
                Err(anyhow::Error::new(retained).context(if moved.is_empty() {
                    "the new build is installed; no selection's pin was moved".to_owned()
                } else {
                    format!(
                        "the new build is installed and the {} pin(s) this build moved name it; repeat [\"plugin\",\"build\",{id:?}] with no set to reconcile the node record",
                        moved.len()
                    )
                }))
            }
            Err(node_packs::InstallError::NotInstalled(error)) => {
                let error = error.into_anyhow();
                let mut stranded = Vec::new();
                for conflict in moved.iter().rev() {
                    if let Err(restore) = self
                        .pin_edit_call(pin_edit(conflict, &conflict.previous_integrations))
                        .await
                    {
                        stranded.push(format!(
                            "Tools {:?} of agent {} still pins {}, which is not installed ({restore:#}); set its pin back to {} with tools update",
                            conflict.tools, conflict.agent, conflict.replacement, conflict.pin
                        ));
                    }
                }
                Err(error.context(if moved.is_empty() {
                    "no selection's pin was moved".to_owned()
                } else if stranded.is_empty() {
                    format!(
                        "the {} pin(s) this build had moved were put back to the installed build",
                        moved.len()
                    )
                } else {
                    stranded.join("; ")
                }))
            }
        }
    }
}

fn format_case_failure_message(
    coordinate: &str,
    passed: u64,
    failures: &[String],
    returned_data_calls: bool,
) -> String {
    let lines = failures
        .iter()
        .map(|failure| format!("- {failure}"))
        .collect::<Vec<_>>()
        .join("\n");
    let data_calls_hint = if returned_data_calls {
        "\nHint: plugin build unit tests are single-round and do not query DefraDB; pass mocked input.data_results to test post-query logic, or assert on data_calls directly."
    } else {
        ""
    };
    format!(
        "plugin {coordinate} compiled, but {} of {} test cases failed; nothing was installed. Its source document is saved.\n{lines}{data_calls_hint}",
        failures.len(),
        passed + failures.len() as u64,
    )
}

/// A test's hold on a rebuild between a pin move and the install.
#[cfg(any(test, feature = "test-fixtures"))]
pub struct RebuildTestPause {
    pub moved: nuclei::sync::Notify,
    pub release: nuclei::sync::Notify,
    pub finished: nuclei::sync::Notify,
}

#[cfg(any(test, feature = "test-fixtures"))]
pub static REBUILD_TEST_PAUSE: std::sync::Mutex<Option<Arc<RebuildTestPause>>> =
    std::sync::Mutex::new(None);

fn plugin_build_next_step(coordinate: &str, selections_moved: bool) -> (Value, String) {
    if selections_moved {
        return (
            json!({"argv": ["plugin", "run", coordinate], "options": {"input": {}}}),
            format!(
                "Rebuilt {coordinate} and moved the pinned digest on every Tools document that already selected it (listed in selections_moved). Try it once with next_call or call it on your next top-level tool call (not later lines inside the same script call); return from the script and call the tool next without ending your reply. The source and cases are the PluginSource document; build again after editing it."
            ),
        );
    }
    (
        json!({"argv": ["pack", "preview", "wire", coordinate]}),
        format!(
            "Installed is not selected: pack wire {coordinate} selects this plugin on your Tools in one call (or try it once first with [\"plugin\",\"run\",{coordinate:?}]). The source and cases are the PluginSource document; build again after editing it. A rebuild moves the pins of Tools that already select it; selections_moved lists them."
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::{format_case_failure_message, plugin_build_next_step};
    use serde_json::json;

    #[test]
    fn plugin_build_next_step_distinguishes_fresh_build_from_rebuild_with_moved_pins() {
        let (fresh_call, fresh_guidance) = plugin_build_next_step("node/demo", false);
        assert_eq!(
            fresh_call,
            json!({"argv": ["pack", "preview", "wire", "node/demo"]})
        );
        assert!(
            fresh_guidance.contains("Installed is not selected: pack wire node/demo"),
            "{fresh_guidance}"
        );

        let (rebuild_call, rebuild_guidance) = plugin_build_next_step("node/demo", true);
        assert_eq!(
            rebuild_call,
            json!({"argv": ["plugin", "run", "node/demo"], "options": {"input": {}}})
        );
        assert!(
            rebuild_guidance.contains("selections_moved")
                && !rebuild_guidance.contains("Installed is not selected")
                && !rebuild_guidance.contains("pack wire"),
            "{rebuild_guidance}"
        );
    }

    #[test]
    fn case_failure_appends_single_round_hint_when_data_calls_returned() {
        let with_data_calls = format_case_failure_message(
            "node/turn_engine",
            0,
            &[
                r#"01_turn.json: returned {"data_calls":{"requests":[]}} instead of {"ok":true}"#
                    .into(),
            ],
            true,
        );
        assert!(
            with_data_calls.contains("single-round")
                && with_data_calls.contains("input.data_results")
                && with_data_calls.contains("assert on data_calls"),
            "{with_data_calls}"
        );

        let ordinary = format_case_failure_message(
            "node/double",
            0,
            &[r#"01_two.json: returned {"n":3} instead of {"n":4}"#.into()],
            false,
        );
        assert!(!ordinary.contains("data_results"), "{ordinary}");
    }
}
