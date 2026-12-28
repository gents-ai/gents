use super::*;
use agent_management::AgentApplyError;
use gents_protocol::operations::agent::AgentOperationError;
use gents_protocol::operations::NextCall;

/// The model tool's spelling of a declared next call.
pub(in crate::builtin::self_config) fn next_call(next: NextCall) -> Value {
    match next {
        NextCall::VerbHelp { resource, verb } => json!({"argv":[resource, verb, "--help"]}),
        NextCall::ResourceHelp { resource } => json!({"argv":["help", resource]}),
        NextCall::Inspect { resource } => json!({"argv":[resource, "get"]}),
        NextCall::List { resource } => json!({"argv":[resource, "list"]}),
        NextCall::Preview { resource, verb } => json!({"argv":[resource, "preview", verb]}),
        NextCall::Verb { resource, verb } => json!({"argv":[resource, verb]}),
    }
}

/// The catalog refusal, kept apart from other guidance so the tool can name
/// the calls that grant the catalog to this agent and the call that confirms
/// what it holds.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct CatalogRefusal(String);

impl CatalogRefusal {
    pub(super) fn in_error(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Self>().is_some()
    }
}

/// The model tool's wording for an agent operation refusal.
pub(crate) fn agent_error_message(
    error: &AgentOperationError,
    params: &ConfigureAgentParams,
) -> String {
    match error {
        AgentOperationError::ProfileNotPublished => {
            if gents_protocol::operations::agent::AgentCreateOperation::for_verb(
                agent_management::requested_operation(params),
            )
            .is_some()
            {
                "select a published inference profile in options.profile; list published profiles with [\"profile\",\"list\"]".to_owned()
            } else {
                "select a published inference profile in set.inference_profile_id; list published profiles with [\"profile\",\"list\"]".to_owned()
            }
        }
        other => gents_protocol::error_chain::ErrorChain(other).to_string(),
    }
}

/// A refused agent operation answers with what happened and the recovery its
/// error declares for the requested operation. Another owner's failure passes
/// on unchanged to that owner's classifiers in `failure_guidance`.
pub(super) fn agent_failure(
    error: AgentApplyError,
    params: &ConfigureAgentParams,
) -> anyhow::Error {
    match error {
        AgentApplyError::Operation(error @ AgentOperationError::CatalogNotHeld) => {
            CatalogRefusal(gents_protocol::error_chain::ErrorChain(&error).to_string()).into()
        }
        AgentApplyError::Operation(error) => CommandGuidance {
            message: agent_error_message(&error, params),
            next_call: next_call(agent_management::recovery_for(params, &error)),
        }
        .into(),
        AgentApplyError::Other(error) => error,
    }
}

fn missing_reference_next_step(
    missing: &gents_documents::MissingReference,
    deleting: bool,
    pack_install: bool,
) -> String {
    let target = missing.target.graphql_type();
    let id = &missing.target_id;
    if deleting {
        return format!("Deletion would leave a broken reference to {target} {id:?}. Update the referring document to remove or redirect the reference, then retry deletion.");
    }
    if missing.target == gents_store::collection::Collection::Skill {
        return format!("Skill {id:?} does not exist yet; create it with skill create or import it with skill import, then attach its ID with context update set.skill_ids.");
    }
    let pack_hint = if pack_install {
        " or to let you install the pack yourself with pack install"
    } else {
        ""
    };
    format!("{target} {id:?} is not among the documents you can read. Either it does not exist yet (create it with its own resource command first, or reference an existing ID), or another identity created it and you have no read access: a pack the node's User installed with the CLI leaves documents only the User reads, so list what you can read and ask the User to grant access{pack_hint}.")
}

impl ConfigCommandTool {
    /// Lean `SelfConfig.catalog_is_not_self_granted`: no call of the refused
    /// agent grants the catalog, so the refusal names the calls of those who
    /// can, and as the next call the one that confirms what this agent holds.
    fn catalog_refusal(&self, message: String) -> (String, Value) {
        let [permission, relation] = gents_protocol::operations::agent::CATALOG_REFUSAL_WORDS;
        let agent = self.core.agent_did();
        let message = format!(
            "{message}. An Agent that administers the Node grants it with policy grant --subject {agent} --permission {relation}; a person who owns or administers the Node runs gents config agent grant-node-admin --graphql GRAPHQL_URL --node-did {} {agent}",
            self.node_did
        );
        let next = if self.categories.contains("policy") {
            json!({"argv": ["policy", "check", "--permission", permission]})
        } else {
            json!({"argv": ["agent", "get"]})
        };
        (message, json!({"next_call": next}))
    }

    pub(super) fn failure_guidance(
        &self,
        error: &anyhow::Error,
        argv: &[String],
        deleting: bool,
    ) -> (String, Value) {
        let missing = gents_documents::MissingReference::in_error(error);
        let pack_install = self.core.held_grants().pack_install;
        let rendered_error = gents_protocol::error_chain::ErrorChain(error.as_ref()).to_string();
        let message = missing.map_or_else(
            || rendered_error.clone(),
            |missing| {
                format!(
                    "{} Cause: {rendered_error}",
                    missing_reference_next_step(missing, deleting, pack_install)
                )
            },
        );
        if let Some((slot, _profile_id, compatible_profiles)) =
            gents_pack::pack::SlotBindingError::incompatible_plugin_slot(error.as_ref())
        {
            let next_call = if self.categories.contains("inference") {
                json!({"argv": ["inference-profile", "list"]})
            } else {
                json!({"argv": ["pack", "list"]})
            };
            return (
                message,
                json!({
                    "next_call": next_call,
                    "slot": slot,
                    "compatible_profiles": compatible_profiles,
                    "supported_backends": [
                        "OpenRouter",
                        "OpenAiCompatible",
                        "Vllm",
                        "ChatGptCodex",
                        "ClaudeCliSubscription",
                        "AnthropicApiKey",
                        "AnthropicCompatible"
                    ],
                }),
            );
        }
        if let Some(hint) = CommandGuidance::in_error(error) {
            return (message, json!({"next_call":hint.next_call}));
        }
        if CatalogRefusal::in_error(error) {
            return self.catalog_refusal(message);
        }
        if let Some(schema) = gents_documents::OutcomeSourceSchemaError::in_error(error) {
            if self.schema_tool {
                let next = if schema.missing_handoff {
                    json!({"argv":["schema","collection","preview","update",schema.collection],"options":{"patch":[{"op":"add","path":format!("/{}/Fields/-",schema.collection),"value":{"Name":"handoff_id","Kind":"String"}}]}})
                } else {
                    json!({"argv":["schema","collection","get",schema.collection]})
                };
                return (message, json!({"tool":"db","next_call":next}));
            }
            return (message, json!({"next_call":{"argv":["help","automation"]}}));
        }
        let resources = self.enabled_resources();
        if let Some(missing) = super::ops::MissingConfigDocument::in_error(error) {
            if let Some((resource, _)) = HELP_INDEX.iter().find(|(r, _)| {
                crud::resource_target(r) == Some(missing.target) && resources.contains(r)
            }) {
                return (message, json!({"next_call":{"argv":[resource,"list"]}}));
            }
        }
        if super::ops::MissingAgent::in_error(error) && self.holds_catalog_grant() {
            return (message, json!({"next_call":{"argv":["agent","list"]}}));
        }
        if let Some(missing) = missing {
            let collection = if deleting {
                missing.collection
            } else {
                missing.target
            };
            if let Some(resource) = resources.iter().find(|resource| {
                crud::resource_target(resource)
                    .is_some_and(|target| target.collection() == collection)
            }) {
                let next = if deleting {
                    json!({"argv":[resource,"get"],"target_id":missing.id})
                } else {
                    json!({"argv":[resource,"list"]})
                };
                return (message, json!({"next_call":next}));
            }
        }
        if argv.first().is_some_and(|word| word == "schema") {
            if self.schema_tool {
                return (
                    message,
                    json!({"tool":"db","next_call":{"argv":["help","schema"]}}),
                );
            }
            return (message, json!({"next_call":{"argv":["help"]}}));
        }
        if matches!(argv.first().map(String::as_str), Some("pack"))
            && matches!(argv.get(1).map(String::as_str), Some("install" | "update"))
        {
            if let Some(package) = argv.get(2) {
                if self.preview && pack_install {
                    return (
                        message,
                        json!({"next_call":{"argv":["pack","preview",argv[1],package]}}),
                    );
                }
            }
        }
        if argv.first().is_some_and(|word| word == "ux")
            && argv.get(1).is_some_and(|word| word == "preview")
        {
            let has_tools = self.categories.contains("tools");
            let has_files = self.process_ceiling.file_mode != gents_documents::FileToolMode::Off;
            let next = match argv.get(2).map(String::as_str) {
                Some(target) => match gents_documents::ux_page::page_id(target) {
                    Some(id) if has_tools => json!({"argv": ["page", "lint"], "target_id": id}),
                    None if is_page_source_file(target) && has_files => {
                        json!({"argv": ["ux", "lint", target]})
                    }
                    None if gents_documents::is_snake_case_name(target) && has_tools => {
                        json!({"argv": ["page", "lint"], "target_id": target})
                    }
                    _ => json!({"argv": ["ux", "list"]}),
                },
                None => json!({"argv": ["help", "page"]}),
            };
            return (message, json!({"next_call": next}));
        }
        let resource = argv.first().map(String::as_str).unwrap_or("help");
        let next = if resources
            .iter()
            .any(|name| name.split(' ').next() == Some(resource))
        {
            let has_preview = argv.iter().any(|word| word == "preview");
            if has_preview && !self.preview {
                json!({"argv":["help",resource]})
            } else {
                let verb = argv.iter().skip(1).find(|word| word.as_str() != "preview");
                match verb.map(String::as_str) {
                    Some(verb @ ("create" | "update" | "edit"))
                        if crud::resource_target(resource).is_some()
                            && !(resource == "agent"
                                && verb == "create"
                                && !self.holds_catalog_grant())
                            && !(resource == "page" && !self.categories.contains("tools")) =>
                    {
                        json!({"argv":[resource,verb,"--help"]})
                    }
                    _ => json!({"argv":["help",resource]}),
                }
            }
        } else {
            json!({"argv":["help"]})
        };
        (message, json!({"next_call":next}))
    }
}

fn is_page_source_file(target: &str) -> bool {
    std::path::Path::new(target)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "js" | "mjs" | "jsx" | "ts" | "tsx" | "mts"
            )
        })
}
