use super::*;

/// The config tool's pack commands: it admits what the calling agent names,
/// asks the node's pack owner ([`NodePacks`]) for each decision and renders
/// the answer with the call to make next.
pub struct PackInstaller {
    pub core: SelfConfigCore,
    pub node: Arc<EmbeddedNode>,
    pub actor: Option<Arc<dyn NodeIdentity>>,
    /// The writer of the runtime's plugin home; `None` resolves from the
    /// registry in memory and installs no plugins.
    pub store: Option<gents_pack::plugin::store::StoreWriter>,
    /// The config tool call these commands serve.
    pub envelope: gents_loop::tool::ToolCallEnvelope,
}

impl PackInstaller {
    /// The runtime's plugin home, when it has one.
    pub fn home(&self) -> Option<&std::path::Path> {
        self.store
            .as_ref()
            .map(gents_pack::plugin::store::StoreWriter::home)
    }

    /// This agent's pack operations on its node, through `access`.
    pub fn packs<'a>(
        &'a self,
        access: &'a gents_store::config_client::ConfigAccess,
    ) -> NodePacks<'a> {
        NodePacks {
            access,
            node_did: self.core.node_did(),
            registry_url: self.core.registry_url(),
            store: self.store.as_ref(),
            grants_authority: self.core.held_grants().pack_authority,
            runtime: self.core.runtime_identity().ok(),
        }
    }

    pub async fn resolve(
        &self,
        operation: &str,
        args: &PackChangeInput,
    ) -> anyhow::Result<Distribution> {
        gents_pack::operations::pack::admit_input(args)?;
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let Some(requested_path) = node_packs::local_path(args) else {
            return packs
                .resolve_named(operation, args)
                .await
                .map_err(|error| match error {
                    LocalPackError::NotStored(digest) => command::CommandGuidance {
                        message: format!(
                            "{digest} is not in this node's pack store. A digest opens only a pack the store already holds: one that is installed, or was previewed from its file. A pack that pack build just wrote is a file: name the .pack path the build returned as `out`, spelled ./FILE.pack, in pack preview install or pack preview update. pack list shows what the store holds"
                        ),
                        next_call: json!({"argv":["pack","list"]}),
                    }
                    .into(),
                    other => anyhow::Error::from(other),
                });
        };
        anyhow::ensure!(
            self.home().is_some(),
            "local packs require a runtime plugin home"
        );
        // Effective authority, not the process ceiling alone: a narrower
        // agent selection (or WorkspaceRoot policy) must bound what this
        // inspection can read.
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
        anyhow::ensure!(
            mode != gents_documents::FileToolMode::Off,
            "local pack inspection requires effective file read permission on the invoking agent"
        );
        let root = effective
            .pointer("/runtime_effective/effective/root")
            .and_then(Value::as_str)
            .context("local pack inspection requires an effective tool root")?;
        let context = crate::native::ToolContext::new(root.into(), false)
            .map(|context| context.for_call(&self.envelope))?;
        let requested = requested_path.to_str().context("pack path is not UTF-8")?;
        let admitted = context.locate(requested, gents_fs_runner::beneath::Intent::Existing)?;
        let path = admitted.path();
        // Local built artifacts flow through the same installers as
        // registry-resolved packs. Plugin authority follows the agent's pack
        // authority grant: without it preview reports installation_blockers
        // and commit refuses them; with it the install grants what the pack
        // asks for and the receipt lists it.
        packs
            .open_path(requested_path, &admitted)
            .map_err(|error| match error {
                LocalPackError::PluginSource { sources, built } => {
                    let (step, next_call) = match built {
                        Some(built) => {
                            let built = context.display_path(&built);
                            (
                                format!("install the pack it was built into, {built}; build again first if the source changed since"),
                                json!({"argv":["pack","preview","install",built]}),
                            )
                        }
                        None => (
                            "build it, then preview the .pack the build names".to_owned(),
                            json!({"argv":["pack","build",context.display_path(&path)]}),
                        ),
                    };
                    command::CommandGuidance {
                        message: format!(
                            "{requested} has plugin source ({}), which a directory install does not compile: {step}",
                            sources.join(", ")
                        ),
                        next_call,
                    }
                    .into()
                }
                other => anyhow::Error::from(other),
            })
    }

    /// Pack slots have no current backend: each bound profile must be
    /// account-free or on its provider's default account.
    pub async fn fence_bindings(&self, bindings: &BTreeMap<String, String>) -> anyhow::Result<()> {
        let owner = self.core.node_did();
        self.core
            .access()?
            .transact_write("self_config.pack_profile_choice", |txn| {
                Box::pin(async move {
                    for profile in bindings.values() {
                        let backend = ops::profile_backend_id(txn, owner, profile).await?;
                        gents_inference::operations::admit_backend_choice_in_txn(
                            txn, owner, None, &backend,
                        )
                        .await?;
                    }
                    Ok(())
                })
            })
            .await
    }

    /// What a preview says about documents edited since the install: which
    /// they are and what each `options.edited` choice does to them. Absent
    /// when nothing was edited.
    pub async fn edited_documents(
        &self,
        coordinate: &str,
        removal: bool,
    ) -> anyhow::Result<Option<Value>> {
        let access = self.core.access()?;
        let edited = self
            .packs(&access)
            .edited_documents(coordinate, removal)
            .await?;
        Ok((!edited.is_empty()).then(|| {
            json!({
                "documents": edited,
                "decide_with": "options.edited",
                "overwrite": if removal { "deletes them with the rest of the pack" } else { "replaces them with the pack's versions; the live edits are lost" },
                "keep": if removal { "leaves them on the node; the rest of the pack is removed" } else { "leaves them as edited; the rest of the pack is installed" },
            })
        }))
    }

    /// The selections whose pins refuse the plugins `distribution` publishes.
    pub async fn pin_conflicts(
        &self,
        distribution: &Distribution,
    ) -> anyhow::Result<Vec<PluginPinConflict>> {
        let access = self.core.access()?;
        self.packs(&access).pin_conflicts(distribution).await
    }

    /// Classifies every conflicting plugin pin through `gents_pack`'s
    /// `PinMigration` owner (`plan_archive_pins_for_home`), separating pins
    /// eligible for atomic `options["move-pin-tools"]` from custom/surviving
    /// pins that `move-pin-tools` cannot migrate (Lean `PackPinMigration`).
    pub(super) async fn classify_pin_conflicts(
        &self,
        distribution: &Distribution,
    ) -> anyhow::Result<ClassifiedPinConflicts> {
        let conflicts = self.pin_conflicts(distribution).await?;
        if conflicts.is_empty() {
            return Ok(ClassifiedPinConflicts::default());
        }
        let access = self.core.access()?;
        let plan = gents_pack::pack::plan_archive_pins_for_home(
            &access,
            self.core.node_did(),
            distribution.archive(),
            self.home(),
            gents_pack::pack::PinsToMove::EveryPrevious,
        )
        .await?;
        let staged: rapidhash::RapidHashSet<(&str, &str)> = plan
            .found()
            .iter()
            .filter(|found| found.observation.staged())
            .map(|found| (found.tools.as_str(), found.plugin.as_str()))
            .collect();
        let mut rows = Vec::with_capacity(conflicts.len());
        let mut movable_tools_set = BTreeSet::new();
        let mut movable = Vec::new();
        let mut blocking = Vec::new();
        for conflict in conflicts {
            let is_movable = staged.contains(&(conflict.tools.as_str(), conflict.plugin.as_str()));
            rows.push(json!({
                "tools": conflict.tools,
                "agent": conflict.agent,
                "plugin": conflict.plugin,
                "pin": conflict.pin,
                "replacement": conflict.replacement,
                "movable": is_movable,
            }));
            if is_movable {
                movable_tools_set.insert(conflict.tools.clone());
                movable.push(conflict);
            } else {
                blocking.push(conflict);
            }
        }
        Ok(ClassifiedPinConflicts {
            rows,
            movable_tools: movable_tools_set.into_iter().collect(),
            blocking,
            movable,
        })
    }

    /// Refuses an install that replaces a plugin some Tools pins to another
    /// digest. When every conflicting pin is eligible under Lean
    /// `Pack.PinMigration`, returns the atomic `pack` call with
    /// `options["move-pin-tools"]`; when any surviving/custom pin cannot be
    /// migrated, refuses without promising an impossible `move-pin-tools` call.
    async fn require_pins_follow(
        &self,
        operation: PackOperation,
        args: &PackChangeInput,
        distribution: &Distribution,
        edited: EditedDocuments,
        move_pin_tools: &[String],
    ) -> anyhow::Result<()> {
        let classified = self.classify_pin_conflicts(distribution).await?;
        if let Some(first) = classified.blocking.first() {
            let others = classified
                .blocking
                .iter()
                .skip(1)
                .filter(|conflict| conflict.tools != first.tools)
                .map(|conflict| format!("Tools {:?} of agent {}", conflict.tools, conflict.agent))
                .collect::<BTreeSet<_>>();
            return Err(command::CommandGuidance {
                message: format!(
                    "nothing was installed: Tools {:?} of agent {} pins {} at {}, and this install replaces it with {}.{} That pin does not match a replaced installation digest and cannot be moved by options[\"move-pin-tools\"]; inspect and update those Tools first, then repeat this call.",
                    first.tools,
                    first.agent,
                    first.plugin,
                    first.pin,
                    first.replacement,
                    if others.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " Also pinned by {}.",
                            others.into_iter().collect::<Vec<_>>().join(", ")
                        )
                    },
                ),
                next_call: json!({"argv": ["tools", "get"], "options": {"agent": first.agent}}),
            }
            .into());
        }
        let unmoved: Vec<_> = classified
            .movable
            .into_iter()
            .filter(|conflict| !move_pin_tools.iter().any(|tools| tools == &conflict.tools))
            .collect();
        let Some(first) = unmoved.first() else {
            return Ok(());
        };
        let others = unmoved
            .iter()
            .skip(1)
            .filter(|conflict| conflict.tools != first.tools)
            .map(|conflict| format!("Tools {:?} of agent {}", conflict.tools, conflict.agent))
            .collect::<BTreeSet<_>>();
        let all_tools: Vec<String> = move_pin_tools
            .iter()
            .cloned()
            .chain(unmoved.iter().map(|conflict| conflict.tools.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let next_call = pack_apply_call(operation, distribution, args, edited, &all_tools);
        Err(command::CommandGuidance {
            message: format!(
                "nothing was installed: Tools {:?} of agent {} pins {} at {}, and this install replaces it with {}.{} Repeat the pack {} with options[\"move-pin-tools\"] = {} to migrate those pins atomically in the install transaction without pre-editing Tools.",
                first.tools,
                first.agent,
                first.plugin,
                first.pin,
                first.replacement,
                if others.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Also pinned by {}.",
                        others.into_iter().collect::<Vec<_>>().join(", ")
                    )
                },
                operation.as_str(),
                json!(all_tools),
            ),
            next_call,
        }
        .into())
    }

    /// The model's rendering of a refused pack operation: what happened and
    /// the call its error names, on `package` as `words` called it.
    pub fn refusal(
        operation: PackOperation,
        package: &str,
        words: &[String],
        error: PackOperationError,
    ) -> anyhow::Error {
        use gents_protocol::operations::NextCall;
        let repeat = |decision: &str| {
            let mut argv = vec!["pack".to_owned()];
            argv.extend(words.iter().cloned());
            json!({"argv": argv, "options": {"edited": decision}})
        };
        let (message, next_call) = match &error {
            PackOperationError::EditedUndecided { .. } => (
                format!(
                    "{error}. Repeat the call with options.edited: the call below keeps them; to overwrite: {}",
                    repeat("overwrite")
                ),
                repeat("keep"),
            ),
            PackOperationError::Passthrough(_) => return anyhow::Error::new(error),
            _ => (
                error.to_string(),
                match error.recovery(operation) {
                    NextCall::Preview { resource, verb } => {
                        json!({"argv": [resource, "preview", verb, package]})
                    }
                    NextCall::List { resource } => json!({"argv": [resource, "list"]}),
                    NextCall::Verb { resource, verb } => json!({"argv": [resource, verb]}),
                    NextCall::VerbHelp { resource, .. }
                    | NextCall::ResourceHelp { resource }
                    | NextCall::Inspect { resource } => json!({"argv": ["help", resource]}),
                },
            ),
        };
        command::CommandGuidance { message, next_call }.into()
    }

    pub async fn preview(
        &self,
        operation: PackOperation,
        args: PackChangeInput,
        edited: EditedDocuments,
    ) -> anyhow::Result<String> {
        let verb = operation.as_str();
        let distribution = self.resolve(verb, &args).await?;
        gents_pack::operations::pack::admit_digest(
            PackActor::Agent,
            operation,
            false,
            args.expected_digest.as_deref(),
            distribution.digest(),
        )
        .map_err(|error| Self::refusal(operation, &args.package, &[], error))?;
        if distribution.is_documents() {
            self.documents(operation, &args, &distribution, false, edited, &[])
                .await
        } else {
            self.plugins_pack(operation, &args, &distribution, false, &[])
                .await
        }
    }

    pub async fn apply(
        &self,
        operation: PackOperation,
        args: PackChangeInput,
        edited: EditedDocuments,
        move_pin_tools: &[String],
        words: &[String],
    ) -> anyhow::Result<String> {
        let verb = operation.as_str();
        let distribution = self.resolve(verb, &args).await?;
        gents_pack::operations::pack::admit_digest(
            PackActor::Agent,
            operation,
            true,
            args.expected_digest.as_deref(),
            distribution.digest(),
        )
        .map_err(|error| Self::refusal(operation, &args.package, words, error))?;
        self.require_pins_follow(operation, &args, &distribution, edited, move_pin_tools)
            .await?;
        if distribution.is_documents() {
            let access = self.core.access()?;
            gents_pack::operations::pack::admit_edited(
                &access,
                self.core.node_did(),
                &distribution.coordinate(),
                false,
                edited,
            )
            .await
            .map_err(|error| Self::refusal(operation, &args.package, words, error))?;
            self.documents(
                operation,
                &args,
                &distribution,
                true,
                edited,
                move_pin_tools,
            )
            .await
        } else {
            self.plugins_pack(operation, &args, &distribution, true, move_pin_tools)
                .await
        }
    }
}

#[derive(Default)]
pub(super) struct ClassifiedPinConflicts {
    pub(super) rows: Vec<Value>,
    pub(super) movable_tools: Vec<String>,
    pub(super) blocking: Vec<PluginPinConflict>,
    pub(super) movable: Vec<PluginPinConflict>,
}

/// The supplied variables as the `--var` values that repeat them.
pub(super) fn repeat_variables(
    variables: &gents_protocol::operations::pack::PackVariables,
) -> Vec<String> {
    let shared = variables
        .shared
        .iter()
        .map(|(name, value)| format!("{name}={value}"));
    let scoped = variables.scoped.iter().flat_map(|(coordinate, values)| {
        values
            .iter()
            .map(move |(name, value)| format!("{coordinate}:{name}={value}"))
    });
    shared.chain(scoped).collect()
}

/// Directly callable `config` tool payload for `pack install` / `pack update`,
/// omitting empty option arrays so `ConfigCommandTool` forwards every field
/// verbatim.
pub(super) fn pack_apply_call(
    operation: PackOperation,
    distribution: &Distribution,
    args: &PackChangeInput,
    edited: EditedDocuments,
    move_pin_tools: &[String],
) -> Value {
    let PackChangeInput {
        package,
        inference_slots,
        variables,
        expected_digest: _,
    } = args;
    let mut options = serde_json::Map::new();
    options.insert("digest".to_owned(), json!(distribution.digest()));
    if !inference_slots.is_empty() {
        options.insert(
            "inference-slot".to_owned(),
            json!(inference_slots
                .iter()
                .map(|(name, profile)| format!("{name}={profile}"))
                .collect::<Vec<_>>()),
        );
    }
    let vars = repeat_variables(variables);
    if !vars.is_empty() {
        options.insert("var".to_owned(), json!(vars));
    }
    match edited {
        EditedDocuments::Keep => {
            options.insert("edited".to_owned(), json!("keep"));
        }
        EditedDocuments::Overwrite => {
            options.insert("edited".to_owned(), json!("overwrite"));
        }
        EditedDocuments::Refuse => {}
    }
    if !move_pin_tools.is_empty() {
        options.insert("move-pin-tools".to_owned(), json!(move_pin_tools));
    }
    json!({
        "argv": ["pack", operation.as_str(), distribution.pinned_spec(package)],
        "options": options,
    })
}
