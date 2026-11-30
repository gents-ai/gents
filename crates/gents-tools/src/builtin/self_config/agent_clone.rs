use super::agent_management::AgentApplyError;
use super::*;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan, Tools};
use gents_store::config_client::ConfigAccess;

/// Stage the clone's `memory_reader` on its source Agent as the creating
/// identity. A refusal is reported for the receipt, never turned into a
/// failed clone.
pub(super) async fn stage_memory_share(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    clone: &str,
    source: &str,
) -> Result<Option<String>, AgentApplyError> {
    let Some((source_doc, _)) =
        ops::read_owned_doc(txn, SelfConfigTarget::Agent, owner, source).await?
    else {
        return Ok(Some(format!(
            "memory was not shared with {clone}: no Agent document for {source} is readable here; run memory share to_agent={clone} from {source} to share it"
        )));
    };
    let target = identity::Did::new(clone)
        .map_err(|error| anyhow::anyhow!("clone agent DID {clone} is not a DID: {error}"))?;
    match txn
        .add_actor_relationship("Agent", &source_doc, "memory_reader", &target)
        .await
    {
        Ok(()) => Ok(None),
        Err(error) if error.is_permission_denied() => Ok(Some(format!(
            "memory was not shared with {clone}: this identity may not grant memory_reader on {source}; run memory share to_agent={clone} from {source} to share it"
        ))),
        Err(error) => Err(error.into()),
    }
}

/// Lean `SelfConfig.CloneReceipt.report`.
pub(super) fn clone_report(
    is_clone: bool,
    source_has_self_config: bool,
    prompt_mentions_config: bool,
) -> CloneReport {
    let dropped = is_clone && source_has_self_config;
    CloneReport {
        self_config_not_copied: dropped,
        prompt_warning: dropped && prompt_mentions_config,
    }
}

pub(super) struct CloneReport {
    pub(super) self_config_not_copied: bool,
    pub(super) prompt_warning: bool,
}

/// Lean `SelfConfig.CloneReceipt.overrideReported`.
pub(super) fn override_reported(requested: bool, changed: bool) -> bool {
    requested && changed
}

/// Lean `SelfConfig.CloneReceipt.mentionsConfig`.
pub(super) fn prompt_mentions_config(prompt: &str) -> bool {
    prompt
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| word.eq_ignore_ascii_case("config") || word.eq_ignore_ascii_case("self_config"))
}

pub(super) fn clone_override_values(tools: &Tools) -> [(&'static str, Value); 3] {
    let host = tools.host.as_ref();
    [
        ("host.root", json!(host.and_then(|host| host.root.as_ref()))),
        (
            "host.bash.network_mode",
            json!(host
                .and_then(|host| host.bash.as_ref())
                .and_then(|bash| bash.network_mode)),
        ),
        (
            "integrations.lsp.enabled",
            json!(tools
                .integrations
                .as_ref()
                .is_some_and(|integrations| integrations.lsp.is_some())),
        ),
    ]
}

/// Lean `SelfConfig.yoloGroup`: the User grants `agent_did`, an Agent the
/// User created as its own unrestricted agent, the self-configuration of
/// `source_did` (its Tools' `self_config` group) and native write on its own
/// selected configuration (`grant_selected_self_configuration`, as `gents
/// init` grants the Engineer), in one transaction as the User. It grants no
/// node permission set and no relation on any other Agent. Granting again
/// changes nothing.
pub async fn grant_own_self_configuration(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    source_did: &str,
) -> Result<()> {
    access
        .transact_write("self_config.grant_own", |txn| {
            Box::pin(async move {
                let source = gents_documents::load_agent_tools_in_txn(txn, node_did, source_did)
                    .await?
                    .with_context(|| format!("{source_did} selects no Tools"))?;
                let mut tools = gents_documents::load_agent_tools_in_txn(txn, node_did, agent_did)
                    .await?
                    .with_context(|| format!("{agent_did} selects no Tools"))?;
                if serde_json::to_value(&tools.self_config)?
                    != serde_json::to_value(&source.self_config)?
                {
                    tools.self_config = source.self_config;
                    tools.validate()?;
                    let value = serde_json::to_value(&tools)?;
                    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: value.clone(),
                        update: value,
                    }])?;
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                }
                gents_documents::grant_selected_self_configuration(txn, node_did, agent_did).await
            })
        })
        .await
}

#[cfg(test)]
mod clone_receipt_conformance {
    use gents_lean_vocab::families;

    #[test]
    fn clone_report_matches_lean() {
        families::self_config_clone_receipt_report::replay(|i| {
            let report = super::clone_report(
                i.is_clone,
                i.source_has_self_config,
                i.prompt_mentions_config,
            );
            families::self_config_clone_receipt_report::Report {
                self_config_not_copied: report.self_config_not_copied,
                prompt_warning: report.prompt_warning,
            }
        });
    }

    #[test]
    fn override_report_matches_lean() {
        families::self_config_clone_receipt_override_reported::replay(|i| {
            super::override_reported(i.requested, i.changed)
        });
    }

    #[test]
    fn prompt_mentions_match_lean() {
        families::clone_receipt_prompt_mention::replay(|i| {
            super::prompt_mentions_config(&i.prompt)
        });
    }
}
