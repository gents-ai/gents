use super::*;
use gents_session::session::output_render::ordered;

impl ConfigCommandTool {
    pub(super) async fn bound_document(&self, resource: &str, argv: &[String]) -> Result<String> {
        self.ensure_resource(resource)?;
        let verb = argv.first().map(String::as_str).with_context(|| {
            format!("{resource} command is required; see [\"help\",\"{resource}\"]")
        })?;
        let target = match resource {
            "tools" => SelfConfigTarget::Tools,
            "backend" => SelfConfigTarget::InferenceBackend,
            _ => unreachable!("bound resource"),
        };
        match verb {
            "list" if resource == "backend" => {
                let parsed = ParsedArgs::parse(&argv[1..])?;
                parsed.reject_mutation_flags()?;
                self.inference_inventory(target, parse_limit(&parsed)?, parsed.one("cursor")?)
                    .await
            }
            "list" => bail!(
                "{resource} has no list: each agent has one; read it with {{\"argv\":[\"{resource}\",\"get\"],\"options\":{{\"agent\":\"AGENT_DID\"}}}} and find agents with [\"agent\",\"list\"]"
            ),
            "get" => {
                let (agent_did, rest) = extract_agent_target(&argv[1..])?;
                anyhow::ensure!(
                    rest.len() <= 1,
                    "{resource} get accepts at most one ID and --agent AGENT_DID"
                );
                let core = self.target_core(agent_did.as_deref(), Some(resource)).await?;
                match rest.first() {
                    Some(id) => self.exact_read(target, id).await,
                    None => self.bound_read(&core, target).await,
                }
            }
            "create" | "preview"
                if target == SelfConfigTarget::Tools
                    && (verb == "create" || argv.get(1).is_some_and(|word| word == "create")) =>
            {
                bail!(
                "tools are created with their agent (agent create); change an agent's tools with {{\"argv\":[\"tools\",\"update\"],\"options\":{{\"agent\":\"AGENT_DID\"}},\"set\":{{\"GROUP\":VALUE}}}}"
                )
            }
            "preview" | "edit" => {
                let (agent_did, rest) = extract_agent_target(&argv[1..])?;
                let core = self.target_core(agent_did.as_deref(), Some(resource)).await?;
                let (allow_drop, rest) = extract_allow_drop(&rest)?;
                anyhow::ensure!(
                    allow_drop.is_empty() || target == SelfConfigTarget::Tools,
                    "allow-drop applies only to tools; see [\"help\",\"tools\"]"
                );
                let (shared_ack, rest) = extract_shared(&rest)?;
                anyhow::ensure!(
                    !shared_ack || target == SelfConfigTarget::Tools,
                    "shared applies only to a Context or Tools; see [\"help\",\"tools\"]"
                );
                let patch = parse_patch(&rest, target)?;
                let is_node_admin = self.caller_is_node_admin().await?;
                let mut request = match target {
                    SelfConfigTarget::Tools => refuse_unadmitted_tools_save(
                        tools_request(&core, patch),
                        core.held_grants().clone(),
                        self.holds_catalog_grant(),
                        is_node_admin,
                        allow_drop,
                        core.is_foreign_target(),
                        {
                            let plugins = self.plugins.clone();
                            move |plugin: &str| plugins.installed_record(plugin).map(|_| ())
                        },
                    ),
                    SelfConfigTarget::InferenceBackend => backend_request(patch),
                    _ => unreachable!("bound resource"),
                };
                request.shared_ack = shared_ack;
                self.patch(&core, verb, protect_working_agent(request, shared_ack, self.holds_catalog_grant()))
                    .await
            }
            other => bail!(
                "unknown {resource} command {other:?}; accepted: get, preview, edit; see [\"help\",\"{resource}\"]"
            ),
        }
    }

    pub(super) async fn backend(&self, argv: &[String]) -> Result<String> {
        let verb = argv
            .first()
            .map(String::as_str)
            .context("backend command is required; see [\"help\",\"backend\"]")?;
        self.ensure_resource("backend")?;
        if verb == "list" {
            let parsed = ParsedArgs::parse(&argv[1..])?;
            parsed.reject_mutation_flags()?;
            return self
                .inference_inventory(
                    SelfConfigTarget::InferenceBackend,
                    parse_limit(&parsed)?,
                    parsed.one("cursor")?,
                )
                .await;
        }
        if verb == "accounts" {
            ParsedArgs::parse(&argv[1..])?.reject_mutation_flags()?;
            return self.account_inventory().await;
        }
        if verb == "limits" {
            ParsedArgs::parse(&argv[1..])?.reject_mutation_flags()?;
            return self.backend_limits().await;
        }
        let create_args = match verb {
            "create" => Some(&argv[1..]),
            "preview" if argv.get(1).map(String::as_str) == Some("create") => Some(&argv[2..]),
            _ => None,
        };
        if let Some(create_args) = create_args {
            let parsed = ParsedArgs::parse(create_args)?;
            anyhow::ensure!(
                parsed.positionals.len() == 1,
                "backend create requires exactly one BACKEND_ID"
            );
            anyhow::ensure!(
                parsed.switches.is_empty(),
                "backend create accepts no switches"
            );
            for option in parsed.options.keys() {
                anyhow::ensure!(
                    matches!(option.as_str(), "endpoint" | "name" | "wire-api"),
                    "unknown backend create option --{option}; accepted: --endpoint, --name, --wire-api"
                );
            }
            let endpoint = parsed
                .one("endpoint")?
                .filter(|value| !value.trim().is_empty())
                .context("backend create requires --endpoint URL")?
                .to_owned();
            let wire_api =
                gents_loop::openai_wire::OpenAiWireApi::parse_optional(parsed.one("wire-api")?)?;
            let request = local_backend_create_request(
                self.node_did.clone(),
                parsed.positionals[0].clone(),
                endpoint,
                parsed.one("name")?.map(ToOwned::to_owned),
                wire_api,
            );
            return self
                .patch(
                    &self.core,
                    if verb == "preview" { "preview" } else { "edit" },
                    request,
                )
                .await;
        }
        if verb == "discover" {
            anyhow::ensure!(argv.len() == 2, "backend discover requires one BACKEND_ID");
            let backend_id = &argv[1];
            let access = self.core.access()?;
            let refused =
                |error: gents_protocol::operations::inference::InferenceOperationError| {
                    let next = error.recovery(
                        gents_protocol::operations::inference::InferenceDocument::Backend,
                        "discover",
                    );
                    patch::inference_refusal(false, &error, next)
                };
            let target = match gents_inference::operations::discovery_target(
                &access,
                &self.node_did,
                backend_id,
            )
            .await
            {
                Ok(target) => target,
                Err(error) => return refused(error),
            };
            let contacts = target.answer()
                == gents_protocol::operations::inference::DiscoveryAnswer::ContactsProvider;
            if contacts {
                self.execution.enter_mutation();
            }
            let discovery = match target.resolve(&access).await {
                Ok(discovery) => discovery,
                Err(error) => return refused(error),
            };
            let backend = &discovery.backend;
            let observation = gents_inference::backends::registry::scoped_observation_view(
                discovery.observation.as_ref(),
                &self.node_did,
                backend.provider_kind,
            )?;
            if !contacts {
                return ordered! {
                    "backend_id": backend_id,
                    "refreshed": false,
                    "observation": observation,
                    "note": "This backend is credentialed, so self-config did not contact the provider. The catalog is the last credential-free observation published by operator discovery (desktop setup, gents config backend discover-models --backend-id) or the runtime prober; null means none has been recorded yet.",
                    "resource": "InferenceBackendMetadata",
                    "endpoint": backend.endpoint,
                    "provider_kind": backend.provider_kind,
                }
                .pretty();
            }
            return ordered! {
                "backend_id": backend_id,
                "refreshed": true,
                "observation": observation,
                "note": "Provider-advertised facts were recorded for this persisted backend. Discovery did not create a profile, select a model, or change an agent.",
                "resource": "InferenceBackendMetadata",
                "endpoint": backend.endpoint,
            }
            .pretty();
        }
        self.bound_document("backend", argv).await
    }

    pub(super) async fn profile(&self, argv: &[String]) -> Result<String> {
        self.ensure_resource("profile")?;
        let verb = argv
            .first()
            .map(String::as_str)
            .context("profile command is required; see [\"help\",\"profile\"]")?;
        if verb == "list" {
            let parsed = ParsedArgs::parse(&argv[1..])?;
            parsed.reject_mutation_flags()?;
            return self
                .inference_inventory(
                    SelfConfigTarget::InferenceProfile,
                    parse_limit(&parsed)?,
                    parsed.one("cursor")?,
                )
                .await;
        }
        let create_args = match verb {
            "create" => Some(&argv[1..]),
            "preview" if argv.get(1).map(String::as_str) == Some("create") => Some(&argv[2..]),
            _ => None,
        };
        if let Some(create_args) = create_args {
            let profile_id = create_args
                .first()
                .filter(|value| !value.starts_with("--"))
                .context(
                    "profile create requires target_id plus set.backend_id and set.model_name",
                )?;
            let patch = parse_patch(&create_args[1..], SelfConfigTarget::InferenceProfile)?;
            let fields = patch
                .iter()
                .filter_map(|(field, value)| value.as_ref().map(|_| field.as_str()))
                .collect::<BTreeSet<_>>();
            anyhow::ensure!(
                fields.contains("backend_id") && fields.contains("model_name"),
                "profile create requires --set backend_id=JSON and --set model_name=JSON"
            );
            let request = profile_create_request(self.node_did.clone(), profile_id.clone(), patch);
            return self
                .patch(
                    &self.core,
                    if verb == "preview" { "preview" } else { "edit" },
                    request,
                )
                .await;
        }
        let (agent_did, target_args) = extract_agent_target(&argv[1..])?;
        if agent_did.is_none() && matches!(verb, "preview" | "edit") {
            self.require_named_profile_owner(verb).await?;
        }
        let core = self
            .target_core(agent_did.as_deref(), Some("profile"))
            .await?;
        let mut rest = target_args.as_slice();
        let target_name = rest
            .first()
            .filter(|value| !value.starts_with("--"))
            .map(String::as_str)
            .unwrap_or("profile");
        if !rest.is_empty() && !rest[0].starts_with("--") {
            rest = &rest[1..];
        }
        if verb == "get"
            && !matches!(
                target_name,
                "profile" | "sampling" | "execution" | "retry-policy" | "compaction"
            )
        {
            anyhow::ensure!(rest.is_empty(), "profile get accepts one PROFILE_ID");
            return self
                .exact_read(SelfConfigTarget::InferenceProfile, target_name)
                .await;
        }
        let (request_name, target) = profile_target(target_name)?;
        match verb {
            "get" => {
                anyhow::ensure!(rest.is_empty(), "profile get accepts at most one target");
                self.bound_read(&core, target).await
            }
            "preview" | "edit" => {
                let patch = parse_patch(rest, target)?;
                self.patch(
                    &core,
                    verb,
                    protect_working_agent(profile_target_request(Some(request_name), patch)?, false, self.holds_catalog_grant()),
                )
                .await
            }
            other => bail!(
                "unknown profile command {other:?}; accepted: get, preview, edit; see [\"help\",\"profile\"]"
            ),
        }
    }

    async fn require_named_profile_owner(&self, verb: &str) -> Result<()> {
        let owner = escape_graphql_string(&self.node_did);
        let query =
            format!("{{ Agent(filter: {{node_did: {{_eq: \"{owner}\"}}}}) {{agent_did}} }}");
        let response = gents_store::config_client::ConfigAccess::transact_local_readonly(
            &self.node,
            Some(self.core.identity()?),
            "self_config.profile_owners",
            |txn| {
                let query = query.clone();
                Box::pin(async move { txn.execute(&query).await })
            },
        )
        .await?;
        let mut ids = gents_protocol::graphql::graphql_rows_from_response(&response, "Agent")
            .into_iter()
            .filter_map(|row| {
                row.get("agent_did")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect::<Vec<_>>();
        ids.sort();
        anyhow::ensure!(
            ids.len() <= 1,
            "profile {verb} needs options.agent because this node has several agents: {}. Name the agent whose profile to change; use {:?} for your own",
            ids.join(", "),
            self.core.agent_did()
        );
        Ok(())
    }
}

fn profile_target(name: &str) -> Result<(&'static str, SelfConfigTarget)> {
    match name {
        "profile" => Ok(("profile", SelfConfigTarget::InferenceProfile)),
        "sampling" => Ok(("sampling", SelfConfigTarget::InferenceSampling)),
        "execution" => Ok(("execution", SelfConfigTarget::InferenceExecution)),
        "retry-policy" => Ok(("retry_policy", SelfConfigTarget::InferenceRetryPolicy)),
        "compaction" => Ok(("compaction", SelfConfigTarget::Compaction)),
        other => bail!(
            "unknown profile target {other:?}; accepted: profile, sampling, execution, retry-policy, compaction"
        ),
    }
}
