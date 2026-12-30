use super::*;
use gents_session::session::output_render::ordered;

impl ConfigCommandTool {
    async fn caller_authorized_plugins(&self) -> Result<Option<rapidhash::RapidHashSet<String>>> {
        if self.caller_is_node_admin().await?
            || (self.core.held_grants().pack_install && self.caller_is_node_tier().await?)
        {
            return Ok(None);
        }
        let access = self.core.access()?;
        let installations =
            gents_pack::pack::readable_pack_installations(&access, &self.node_did).await?;
        let mut allowed = rapidhash::RapidHashSet::default();
        for inst in installations {
            for plugin in inst.plugins {
                allowed.insert(plugin);
            }
        }
        for selected in &self.selected_plugins {
            allowed.insert(selected.plugin.clone());
        }
        Ok(Some(allowed))
    }

    pub(super) async fn plugin(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            self.core.held_grants().pack_install || self.categories.contains("tools"),
            "plugin inspection requires the pack or tools grant"
        );
        let allowed_plugins = self.caller_authorized_plugins().await?;
        match argv.first().map(String::as_str) {
            Some("list") => {
                let parsed = ParsedArgs::parse(&argv[1..])?;
                parsed.reject_mutation_flags()?;
                anyhow::ensure!(
                    parsed.positionals.is_empty()
                        && parsed
                            .options
                            .keys()
                            .all(|name| matches!(name.as_str(), "limit" | "cursor")),
                    "plugin list accepts options.limit and options.cursor only"
                );
                let limit = parse_limit(&parsed)?;
                let cursor = parsed.one("cursor")?;
                let mut records = self.plugins.installed()?;
                if let Some(allowed) = allowed_plugins.as_ref() {
                    records.retain(|record| {
                        let coord = format!("{}/{}", record.namespace, record.name);
                        allowed.contains(&coord)
                    });
                }
                records.sort_by_key(|record| format!("{}/{}", record.namespace, record.name));
                let mut items = records.into_iter().filter(|record| cursor.is_none_or(|cursor| format!("{}/{}", record.namespace, record.name).as_str() > cursor)).take(limit + 1).map(|record| json!({"plugin":format!("{}/{}",record.namespace,record.name),"version":record.version,"digest":record.digest,"owner_pack_coordinate":record.owner_pack_coordinate})).collect::<Vec<_>>();
                let truncated = items.len() > limit;
                items.truncate(limit);
                let next_cursor = truncated
                    .then(|| {
                        items
                            .last()
                            .and_then(|item| item["plugin"].as_str())
                            .map(ToOwned::to_owned)
                    })
                    .flatten();
                ordered! {"items": items, "next_cursor": next_cursor, "next_call": json!({"argv":["plugin","get","<PLUGIN>"]})}.pretty()
            }
            Some("get") if argv.len() == 2 => {
                if let Some(allowed) = allowed_plugins.as_ref() {
                    if !allowed.contains(&argv[1]) {
                        bail!("plugin {:?} is not installed", argv[1]);
                    }
                }
                let record = self.plugins.installed_record(&argv[1])?;
                let (next_call, guidance) = plugin_get_next_step(
                    self.core.held_grants().pack_install,
                    record.owner_pack_coordinate.as_deref(),
                );
                ordered! {
                    "plugin": argv[1],
                    "selection": json!({"plugin":argv[1],"digest":record.digest}),
                    "next_call": next_call,
                    "guidance": guidance,
                    "installed": record,
                }
                .pretty()
            }
            _ => bail!("plugin supports build, list, get and run; call [\"help\",\"plugin\"]"),
        }
    }

    /// `plugin run`: one call of an installed plugin as a tool call of the
    /// calling agent makes it, through the plugin tool owner.
    pub(super) async fn plugin_run(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            self.core.held_grants().pack_install || self.categories.contains("tools"),
            "plugin run requires the pack or tools grant"
        );
        let parsed = ParsedArgs::parse(argv)?;
        let [coordinate] = parsed.positionals.as_slice() else {
            bail!("plugin run requires exactly one NAMESPACE/NAME; see [\"plugin\",\"list\"]");
        };
        anyhow::ensure!(
            parsed.switches.is_empty() && parsed.options.keys().all(|name| name == "input"),
            "plugin run takes NAMESPACE/NAME and options.input, the plugin's JSON input"
        );
        let input = match parsed.one("input")? {
            Some(raw) => {
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
            }
            None => Value::Null,
        };
        let tool_name = coordinate
            .split_once('/')
            .map_or(coordinate.as_str(), |(_, name)| name);
        if let Some(allowed) = self
            .ceiling_plugins
            .as_ref()
            .filter(|allowed| !allowed.contains(tool_name))
        {
            return Err(CommandGuidance {
                message: format!(
                    "plugin {coordinate} was not run: this runtime's process tool ceiling does not admit the plugin tool {tool_name:?}; it admits {}. An installed plugin runs with its installed filesystem, environment and network grants whether or not your Tools select it, so plugin run stays inside the ceiling. No config call widens the ceiling: the operator who starts the runtime sets it.",
                    if allowed.is_empty() {
                        "no plugin tools".to_owned()
                    } else {
                        allowed.iter().cloned().collect::<Vec<_>>().join(", ")
                    }
                ),
                next_call: json!({"argv":["plugin","list"]}),
            }
            .into());
        }
        let (output, unserved, binding_note) = self
            .plugins
            .clone()
            .run_plugin_once(
                coordinate,
                &self.selected_plugins,
                crate::plugin_host::PluginRunAgent {
                    node: self.node.clone(),
                    node_did: &self.node_did,
                    agent_did: Some(self.core.agent_did()),
                },
                input,
                &self.envelope,
            )
            .await
            .with_context(|| format!("calling plugin {coordinate}"))?;
        ordered! {"output": output, "unserved": unserved, "plugin": coordinate, "binding_note": binding_note}.pretty()
    }

    pub(super) async fn pack(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            self.core.held_grants().pack_install,
            "pack installation is not granted"
        );
        let installer = PackInstaller {
            core: self.core.clone(),
            node: self.node.clone(),
            actor: self.identity.clone(),
            store: self.plugins.store_writer(),
            envelope: self.envelope.clone(),
        };
        let verb = argv
            .first()
            .map(String::as_str)
            .context("pack command is required; see [\"help\",\"pack\"]")?;
        if matches!(
            verb,
            "scaffold" | "add" | "export" | "check" | "verify" | "build" | "test"
        ) {
            return self.authoring(verb, &argv[1..]).await;
        }
        match verb {
            "search" => {
                let parsed = ParsedArgs::parse(&argv[1..])?;
                anyhow::ensure!(
                    parsed.switches.is_empty() && parsed.positionals.len() <= 1,
                    "pack search takes an optional query and options.page; see [\"help\",\"pack\"]"
                );
                for name in parsed.options.keys() {
                    anyhow::ensure!(
                        matches!(name.as_str(), "query" | "page"),
                        "unknown pack search option {name:?}; use options.query and options.page"
                    );
                }
                let option_query = parsed.one("query")?;
                anyhow::ensure!(
                    option_query.is_none() || parsed.positionals.is_empty(),
                    "supply the search query in argv or options.query, not both"
                );
                let query = option_query
                    .or_else(|| parsed.positionals.first().map(String::as_str))
                    .unwrap_or("");
                let page = parsed
                    .one("page")?
                    .unwrap_or("1")
                    .parse::<u32>()
                    .context("pack search options.page must be a positive integer")?;
                anyhow::ensure!(page > 0, "pack search options.page starts at 1");
                installer.search(query, page).await
            }
            "list" => {
                let parsed = ParsedArgs::parse(&argv[1..])?;
                parsed.reject_mutation_flags()?;
                let allow_node_store = self.caller_is_node_admin().await?
                    || (self.core.held_grants().pack_install && self.caller_is_node_tier().await?);
                installer
                    .list(
                        allow_node_store,
                        parse_limit(&parsed)?,
                        parsed.one("cursor")?,
                    )
                    .await
            }
            "get" => {
                anyhow::ensure!(argv.len() == 2, "pack get requires exactly one PACKAGE");
                installer.get(&argv[1]).await
            }
            "preview" => {
                let operation = argv
                    .get(1)
                    .context("pack preview requires install, update, remove or wire")?;
                if operation == "remove" {
                    let (package, with_collections, edited) =
                        parse_pack_remove(&argv[2..], "pack preview remove")?;
                    return installer
                        .preview_remove(&package, with_collections, edited.as_deref())
                        .await;
                }
                if operation == "wire" {
                    let (package, agent, remove) = self.parse_pack_wire(&argv[2..])?;
                    return installer
                        .wire(
                            &package,
                            agent.as_deref(),
                            remove,
                            false,
                            self.holds_catalog_grant(),
                        )
                        .await;
                }
                let operation = PackOperation::for_verb(operation)
                    .filter(|operation| {
                        matches!(operation, PackOperation::Install | PackOperation::Update)
                    })
                    .context("pack preview supports install, update, remove and wire")?;
                let (change, edited, _) = parse_pack_change(operation, &argv[2..])?;
                installer.preview(operation, change, edited).await
            }
            "install" | "update" => {
                let operation = if verb == "install" {
                    PackOperation::Install
                } else {
                    PackOperation::Update
                };
                let (change, edited, move_pin_tools) = parse_pack_change(operation, &argv[1..])?;
                self.execution.enter_mutation();
                installer
                    .apply(operation, change, edited, &move_pin_tools, argv)
                    .await
            }
            "remove" => {
                let (package, with_collections, edited) =
                    parse_pack_remove(&argv[1..], "pack remove")?;
                self.execution.enter_mutation();
                installer
                    .remove(&package, with_collections, edited.as_deref(), argv)
                    .await
            }
            "wire" => {
                let (package, agent, remove) = self.parse_pack_wire(&argv[1..])?;
                self.execution.enter_mutation();
                installer
                    .wire(
                        &package,
                        agent.as_deref(),
                        remove,
                        true,
                        self.holds_catalog_grant(),
                    )
                    .await
            }
            other => bail!("unknown pack command {other:?}; see [\"help\",\"pack\"]"),
        }
    }

    /// `PACKAGE [--remove]` with `options.agent`: another agent's Tools take
    /// the agent catalog grant, as every edit of them does.
    fn parse_pack_wire(&self, argv: &[String]) -> Result<(String, Option<String>, bool)> {
        let usage =
            "pack wire takes one PACKAGE, optionally --remove, and options.agent (default: you)";
        let parsed =
            ParsedArgs::parse_allowed(argv, PACK_WIRE_SWITCHES, Some((&["agent"], usage)))?;
        anyhow::ensure!(parsed.positionals.len() == 1, "{usage}");
        let remove = parsed.switches.contains("remove");
        let agent = parsed.one("agent")?.map(ToOwned::to_owned);
        anyhow::ensure!(
            agent
                .as_deref()
                .is_none_or(|agent| agent == self.core.agent_did())
                || self.holds_catalog_grant(),
            "wiring a pack into another agent's Tools needs the agent catalog grant (category node); without options.agent the pack is wired into your own Tools"
        );
        Ok((parsed.positionals[0].clone(), agent, remove))
    }
}

pub(super) const PACK_REMOVE_SWITCHES: &[&str] = &["with-collections"];
pub(super) const PACK_WIRE_SWITCHES: &[&str] = &["remove"];

fn parse_pack_remove(argv: &[String], command: &str) -> Result<(String, bool, Option<String>)> {
    let usage = format!(
        "{command} takes one PACKAGE and optionally --with-collections and options.edited (overwrite or keep)"
    );
    let parsed =
        ParsedArgs::parse_allowed(argv, PACK_REMOVE_SWITCHES, Some((&["edited"], &usage)))?;
    anyhow::ensure!(parsed.positionals.len() == 1, "{usage}");
    let with_collections = parsed.switches.contains("with-collections");
    let edited = parsed.one("edited")?.map(ToOwned::to_owned);
    Ok((parsed.positionals[0].clone(), with_collections, edited))
}

fn parse_pack_change(
    operation: PackOperation,
    argv: &[String],
) -> Result<(PackChangeInput, EditedDocuments, Vec<String>)> {
    let package = argv
        .first()
        .context("pack operation requires PACKAGE")?
        .clone();
    let parsed = ParsedArgs::parse(&argv[1..])?;
    anyhow::ensure!(
        parsed.positionals.is_empty() && parsed.switches.is_empty(),
        "unexpected pack argument; see [\"help\",\"pack\"]"
    );
    for name in parsed.options.keys() {
        anyhow::ensure!(
            matches!(
                name.as_str(),
                "var" | "inference-slot" | "digest" | "edited" | "move-pin-tools"
            ),
            "unknown pack option --{name}; accepted: --inference-slot, --var, --digest, --edited, --move-pin-tools"
        );
    }
    let refusal = |error| PackInstaller::refusal(operation, &package, &[], error);
    let values = |name: &str| parsed.options.get(name).cloned().unwrap_or_default();
    Ok((
        PackChangeInput {
            variables: gents_pack::operations::pack::parse_variables(&values("var"))
                .map_err(refusal)?,
            inference_slots: gents_pack::operations::pack::parse_inference_slots(&values(
                "inference-slot",
            ))
            .map_err(refusal)?,
            expected_digest: parsed.one("digest")?.map(ToOwned::to_owned),
            package: package.clone(),
        },
        EditedDocuments::decision(parsed.one("edited")?).map_err(refusal)?,
        values("move-pin-tools"),
    ))
}

fn plugin_get_next_step(pack_install_granted: bool, owner_pack: Option<&str>) -> (Value, String) {
    if pack_install_granted {
        if let Some(pack) = owner_pack {
            return (
                json!({"argv": ["pack", "preview", "wire", pack]}),
                format!(
                    "Installed is not selected: pack wire {pack} selects this pack's plugins on your Tools in one call without hand-editing Tools.integrations.plugins. Run next_call to preview or [\"pack\",\"wire\",{pack:?}] to select them."
                ),
            );
        }
    }
    (
        json!({"argv": ["tools", "get"]}),
        "Read the target Tools document and preserve its other integration settings and plugin entries. Explicitly update integrations.plugins with the pinned selection, then read tools get and effective config get for resolved readback. For your own Tools, call the tool on your next top-level tool call (not later lines inside the same script call); return from the script and call the tool next without ending your reply (installation alone does not expose it).".to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_get_steers_to_pack_wire_when_pack_install_granted_and_owner_pack_present() {
        let (next_call, guidance) = plugin_get_next_step(true, Some("acme/demo"));
        assert_eq!(
            next_call,
            json!({"argv": ["pack", "preview", "wire", "acme/demo"]})
        );
        assert!(
            guidance.contains("pack wire acme/demo")
                && guidance.contains(r#"["pack","wire","acme/demo"]"#),
            "{guidance}"
        );
    }

    #[test]
    fn plugin_get_falls_back_to_tools_get_without_pack_install_or_owner_pack() {
        for (granted, owner) in [(false, Some("acme/demo")), (true, None)] {
            let (next_call, guidance) = plugin_get_next_step(granted, owner);
            assert_eq!(next_call, json!({"argv": ["tools", "get"]}));
            assert!(
                guidance.contains("integrations.plugins") && !guidance.contains("pack wire"),
                "{guidance}"
            );
        }
    }

    #[test]
    fn parse_pack_remove_accepts_with_collections_and_edited_for_preview_and_apply() {
        let words = |raw: &[&str]| {
            raw.iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        for command in ["pack preview remove", "pack remove"] {
            assert_eq!(
                parse_pack_remove(&words(&["acme/demo"]), command).unwrap(),
                ("acme/demo".to_owned(), false, None)
            );
            assert_eq!(
                parse_pack_remove(&words(&["acme/demo", "--with-collections"]), command).unwrap(),
                ("acme/demo".to_owned(), true, None)
            );
            assert_eq!(
                parse_pack_remove(
                    &words(&["acme/demo", "--with-collections", "--edited", "keep"]),
                    command
                )
                .unwrap(),
                ("acme/demo".to_owned(), true, Some("keep".to_owned()))
            );
            let error = parse_pack_remove(&words(&["acme/demo", "extra"]), command)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(command) && error.contains("--with-collections"),
                "{error}"
            );
            let missing_edited_value = parse_pack_remove(
                &words(&["acme/demo", "--edited", "--with-collections", "keep"]),
                command,
            )
            .unwrap_err()
            .to_string();
            assert!(
                missing_edited_value.contains("--edited requires a value"),
                "{missing_edited_value}"
            );
            let duplicate_flag = parse_pack_remove(
                &words(&["acme/demo", "--with-collections", "--with-collections"]),
                command,
            )
            .unwrap_err()
            .to_string();
            assert!(
                duplicate_flag.contains("--with-collections may be supplied once"),
                "{duplicate_flag}"
            );
            let duplicate_edited = parse_pack_remove(
                &words(&["acme/demo", "--edited", "keep", "--edited", "overwrite"]),
                command,
            )
            .unwrap_err()
            .to_string();
            assert!(
                duplicate_edited.contains("--edited may be supplied once"),
                "{duplicate_edited}"
            );
            let unknown_flag = parse_pack_remove(&words(&["acme/demo", "--force"]), command)
                .unwrap_err()
                .to_string();
            assert!(
                unknown_flag.contains(command) && unknown_flag.contains("--with-collections"),
                "{unknown_flag}"
            );
        }
    }

    #[test]
    fn pack_options_var_accepts_object_and_rejects_non_scalar_values() {
        let params: ConfigCommandParams = serde_json::from_value(json!({
            "argv": ["pack", "preview", "install", "./demo"],
            "options": {
                "var": {
                    "AGENT_DID": "did:key:z123",
                    "acme/dep:SLOT_DID": "did:key:z999",
                    "RETRIES": 3,
                    "ENABLED": true
                }
            }
        }))
        .unwrap();
        let argv = params.into_argv().unwrap();
        let (change, _, _) = parse_pack_change(PackOperation::Install, &argv[3..]).unwrap();
        assert_eq!(
            change.variables.shared.get("AGENT_DID").map(String::as_str),
            Some("did:key:z123")
        );
        assert_eq!(
            change
                .variables
                .scoped
                .get("acme/dep")
                .and_then(|vars| vars.get("SLOT_DID"))
                .map(String::as_str),
            Some("did:key:z999")
        );
        assert_eq!(
            change.variables.shared.get("RETRIES").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            change.variables.shared.get("ENABLED").map(String::as_str),
            Some("true")
        );

        for bad_key in ["", "   ", "FOO=BAR"] {
            let invalid: ConfigCommandParams = serde_json::from_value(json!({
                "argv": ["pack", "install", "./demo"],
                "options": {
                    "var": {
                        bad_key: "val"
                    }
                }
            }))
            .unwrap();
            let error = invalid.into_argv().unwrap_err().to_string();
            assert!(
                error.contains("invalid options.var key"),
                "{bad_key:?}: {error}"
            );
        }

        let nested: ConfigCommandParams = serde_json::from_value(json!({
            "argv": ["pack", "install", "./demo"],
            "options": {
                "var": {
                    "BAD": {"nested": 1}
                }
            }
        }))
        .unwrap();
        let error = nested.into_argv().unwrap_err().to_string();
        assert!(
            error.contains("options.var.BAD") && error.contains("NAME=VALUE"),
            "{error}"
        );
    }
}
