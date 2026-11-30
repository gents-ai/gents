use super::agent_management::AgentApplyError;
use super::*;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan, Tools};
use gents_store::config_client::ConfigAccess;

/// Stage the clone's `memory_reader` on its source Agent as the creating
/// identity. The clone is admitted only because its source's memory is shared
/// with it, so a refusal fails the clone and writes nothing.
pub(super) async fn stage_memory_share(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    clone: &str,
    source: &str,
) -> Result<(), AgentApplyError> {
    let Some((source_doc, _)) =
        ops::read_owned_doc(txn, SelfConfigTarget::Agent, owner, source).await?
    else {
        return Err(anyhow::anyhow!(
            "cannot clone {source}: no Agent document for it is readable here, so its memory cannot be shared with {clone}; run config agent list to find the source"
        )
        .into());
    };
    let target = identity::Did::new(clone)
        .map_err(|error| anyhow::anyhow!("clone agent DID {clone} is not a DID: {error}"))?;
    txn.add_actor_relationship("Agent", &source_doc, "memory_reader", &target)
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "cannot clone {source} into {clone}: its memory is shared with the clone by granting memory_reader on the source Agent document, which failed: {error}; clone from an identity that may grant it, or run memory share to_agent={clone} from {source}"
            )
        })?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::resolved::ProviderProfilePolicy;
    use gents_session::test_support::AgentHome;
    use gents_store::graphql::escape_graphql_string;
    use gents_store::identity::{KeyIdentity, NodeIdentity};
    use serde_json::Value;

    #[tokio::test]
    async fn a_revoked_memory_administrator_fails_the_clone() {
        let db = AgentHome::start("clone-memory-refused").await;
        let source = db
            .create_agent("Shared source", &ProviderProfilePolicy)
            .await;
        let value = db
            .user_access
            .execute(&format!(
                "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}) {{ _docID }}}}",
                escape_graphql_string(&source.agent_did),
            ))
            .await
            .expect("the User reads the source agent");
        let source_doc = value
            .pointer("/data/Agent/0/_docID")
            .and_then(Value::as_str)
            .expect("the source Agent document")
            .to_owned();
        let outsider = KeyIdentity::generate().expect("an ephemeral identity");
        let outsider_did = identity::Did::new(outsider.did()).expect("an outsider DID");
        gents_store::test_support::grant_operator_user(
            &db.node,
            db.node_identity.as_ref(),
            &outsider,
        )
        .await;
        db.user_access
            .add_actor_relationship("Agent", &source_doc, "reader", &outsider_did)
            .await
            .expect("the User grants the outsider reader");
        db.user_access
            .add_actor_relationship("Agent", &source_doc, "administrator", &outsider_did)
            .await
            .expect("the User grants the outsider administrator");
        db.user_access
            .delete_actor_relationship("Agent", &source_doc, "administrator", &outsider_did)
            .await
            .expect("the User revokes the outsider administrator");
        let clone = db.provision_agent().await;
        let access = db.home.store.client_access(&outsider);
        let source_agent = source.agent_did.clone();
        let clone_agent = clone.agent_did.clone();
        let node_did = db.node_did().to_owned();
        let result = access
            .transact_write("test.clone_memory_share", move |txn| {
                let source_agent = source_agent.clone();
                let clone_agent = clone_agent.clone();
                let node_did = node_did.clone();
                Box::pin(async move {
                    stage_memory_share(txn, &node_did, &clone_agent, &source_agent).await
                })
            })
            .await;
        let error = result.expect_err("the grant is refused");
        let error = anyhow::Error::from(error);
        assert!(
            error
                .to_string()
                .contains("granting memory_reader on the source Agent document"),
            "the refusal names the memory grant: {error}"
        );
        let edges = db
            .user_access
            .list_document_relationships("Agent", &source_doc)
            .await
            .expect("the User reads the source relationships");
        assert!(
            edges.iter().all(|edge| edge.relation != "memory_reader"),
            "a refused grant creates no memory_reader edge: {edges:?}"
        );
    }
}
