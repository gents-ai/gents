use gents_protocol::goal::{GoalStopPolicy, OnBlocked};

/// Lean `GoalStopPolicy.Outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedOutcome {
    Pause,
    Confirm,
    Continue,
}

impl BlockedOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Confirm => "confirm",
            Self::Continue => "continue",
        }
    }
}

/// Lean `GoalStopPolicy.onBlockedReport`. `confirming` holds when the
/// reporting turn is the confirmation turn a `confirm_once` report was given.
pub fn on_blocked_report(policy: OnBlocked, confirming: bool) -> BlockedOutcome {
    match (policy, confirming) {
        (OnBlocked::StopFirst, _) | (OnBlocked::ConfirmOnce, true) => BlockedOutcome::Pause,
        (OnBlocked::ConfirmOnce, false) => BlockedOutcome::Confirm,
        (OnBlocked::KeepTrying, _) => BlockedOutcome::Continue,
    }
}

/// Lean `GoalStopPolicy.effectiveBudget`: the smaller of the Goal's own
/// budget and the user's ceiling when both are set; a lifted policy enforces
/// the Goal's own budget only.
pub fn effective_goal_budget(policy: &GoalStopPolicy, goal_budget: Option<i64>) -> Option<i64> {
    let ceiling = policy.token_ceiling.filter(|_| !policy.lifted);
    match (goal_budget, ceiling) {
        (None, ceiling) => ceiling,
        (budget, None) => budget,
        (Some(budget), Some(ceiling)) => Some(budget.min(ceiling)),
    }
}

/// Lean `GoalStopPolicy.limitReached`: charged tokens reached the enforced
/// budget, or (unless lifted) goal turns reached the user's turn ceiling.
pub fn goal_limit_reached(
    policy: &GoalStopPolicy,
    goal_budget: Option<i64>,
    tokens_used: i64,
    turns: i64,
) -> bool {
    super::goal_budget_reached(effective_goal_budget(policy, goal_budget), tokens_used)
        || (!policy.lifted && policy.turn_ceiling.is_some_and(|ceiling| ceiling <= turns))
}

const POLICY_FIELDS: &str =
    "_docID goal_doc_id agent_did on_blocked token_ceiling turn_ceiling lifted";

fn decode_policy(row: &serde_json::Value) -> GoalStopPolicy {
    GoalStopPolicy {
        on_blocked: row["on_blocked"]
            .as_str()
            .and_then(OnBlocked::parse)
            .unwrap_or_default(),
        token_ceiling: row["token_ceiling"].as_i64(),
        turn_ceiling: row["turn_ceiling"].as_i64(),
        lifted: row["lifted"].as_bool().unwrap_or(false),
    }
}

/// The Agent document by its unique `agent_did`, so the read is fenced by the
/// database.
pub async fn agent_doc_id_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_did: &str,
) -> anyhow::Result<String> {
    use gents_protocol::document_query::{fields::agent as fields, Filter, Query, Selection};
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::AGENT_DID, agent_did))
        .limit(2)
        .render();
    let response = txn.run(&rendered).await?;
    let rows = response["data"]["Agent"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Agent lookup omitted its result"))?;
    let [agent] = rows.as_slice() else {
        anyhow::bail!("a Goal's stop policy requires one visible Agent document");
    };
    agent["_docID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("the Agent has no physical document ID"))
}

/// The stop policy row of the Goal `goal_doc_id` filed under its working
/// Agent `agent_doc_id`, read by the composite unique key
/// `(_agentID, goal_doc_id)` so the transaction's read is fenced by the
/// database and a forged policy filed under another Agent is ignored.
/// `None` when the Goal has no policy document; its decisions then use the
/// default policy.
async fn load_policy_row_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_doc_id: &str,
    goal_doc_id: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    let response = txn
        .execute_with_variables(
            &format!(
                "query($agent: ID!, $goal: String!) {{ GoalStopPolicy(filter: {{_agentID: {{_eq: $agent}}, goal_doc_id: {{_eq: $goal}}}}, limit: 2) {{ {POLICY_FIELDS} }} }}"
            ),
            &serde_json::json!({ "agent": agent_doc_id, "goal": goal_doc_id }),
        )
        .await?;
    let rows = response["data"]["GoalStopPolicy"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("GoalStopPolicy lookup omitted its rows"))?;
    anyhow::ensure!(rows.len() < 2, "a Goal has at most one stop policy");
    Ok(rows.first().cloned())
}

/// The Goal's stop policy under its working Agent `agent_doc_id`, or the
/// default when it has none.
pub async fn load_goal_stop_policy_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_doc_id: &str,
    goal_doc_id: &str,
) -> anyhow::Result<GoalStopPolicy> {
    Ok(load_policy_row_in_txn(txn, agent_doc_id, goal_doc_id)
        .await?
        .as_ref()
        .map(decode_policy)
        .unwrap_or_default())
}

/// The Goal a stop policy belongs to, and the working Agent's Agent document
/// that is the policy's parent.
pub struct PolicyTarget<'a> {
    pub goal_doc_id: &'a str,
    pub session_doc_id: &'a str,
    pub agent_did: &'a str,
    pub agent_doc_id: &'a str,
    pub node_did: &'a str,
}

/// Write `policy` as the Goal's stop policy within `txn`, creating the
/// document under the working Agent's Agent document when the Goal has none.
/// Authorization is ACP's: only the parent's `session_admin` creates or
/// updates it (`goal_policies`).
pub async fn write_goal_stop_policy_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    target: &PolicyTarget<'_>,
    policy: &GoalStopPolicy,
    updated_at: &str,
) -> anyhow::Result<()> {
    let goal_doc_id = target.goal_doc_id;
    let fields = serde_json::json!({
        "on_blocked": policy.on_blocked.as_str(),
        "token_ceiling": policy.token_ceiling,
        "turn_ceiling": policy.turn_ceiling,
        "lifted": policy.lifted,
        "updated_at": updated_at,
    });
    let schema = gents_protocol::schemas::GOAL_STOP_POLICY;
    match load_policy_row_in_txn(txn, target.agent_doc_id, goal_doc_id).await? {
        Some(row) => {
            let doc_id = row["_docID"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("GoalStopPolicy row has no document ID"))?;
            txn.execute_client_signed_update(
                "mutation($id: [ID!], $input: GoalStopPolicyMutationInputArg!) { update_GoalStopPolicy(docID: $id, input: $input) { _docID } }",
                &serde_json::json!({ "id": [doc_id], "input": fields }),
                schema,
            )
            .await?;
        }
        None => {
            let mut input = fields;
            input["goal_doc_id"] = goal_doc_id.into();
            input["_agentID"] = target.agent_doc_id.into();
            input["session_doc_id"] = target.session_doc_id.into();
            input["agent_did"] = target.agent_did.into();
            input["node_did"] = target.node_did.into();
            let created = txn
                .execute_client_signed_create(
                    "mutation($input: GoalStopPolicyMutationInputArg!) { create_GoalStopPolicy(input: $input) { _docID } }",
                    &serde_json::json!({ "input": input }),
                    schema,
                )
                .await?;
            let doc = gents_store::graphql::created_doc_id(&created, "GoalStopPolicy")?;
            txn.add_actor_relationship(
                "GoalStopPolicy",
                &doc,
                "reader",
                &identity::Did::new(target.agent_did)?,
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::operator_resume::support::{Fixture, SESSION};
    use gents_protocol::operations::goal::GoalStopPolicyInput;
    use gents_store::identity::{GrantSet, NodeIdentity as _};

    #[nuclei::test]
    async fn forged_policy_under_another_agent_neither_injects_nor_blocks_real_policy() {
        let fixture =
            Fixture::new_with_parent_state(&serde_json::json!({ "status": "active" }), true).await;
        let victim_agent_did = fixture.parent.agent_did.clone();
        let victim_agent_doc = fixture.agent_doc_id.clone();
        let victim_goal_doc = fixture.goal.doc_id.clone();
        let node_did = fixture.identity.did().to_owned();

        // Attacker holds an Agent of their own on the same home and grants the
        // victim Agent `reader` on a forged GoalStopPolicy naming the victim's
        // `goal_doc_id`.
        let attacker = nuclei::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("goal-stop-policy-attacker")
        })
        .await;
        let attacker_did: identity::Did = attacker.did().parse().unwrap();
        let admin = gents_store::config_client::ConfigAccess::local_as(
            fixture.node.clone(),
            node_did.parse().unwrap(),
        );
        GrantSet::AgentBaseline
            .grant(&admin, &attacker_did)
            .await
            .unwrap();
        let attacker_access = match &fixture.user_access() {
            gents_store::config_client::ConfigAccess::Graphql(endpoint) => {
                gents_store::config_client::ConfigAccess::Graphql(
                    gents_store::config_client::GraphqlEndpoint::as_principal(
                        endpoint.url(),
                        attacker.did(),
                    )
                    .with_client_signing_capability(attacker.client_signing_capability().unwrap())
                    .unwrap()
                    .with_client_signed_agent_creates(),
                )
            }
            _ => panic!("fixture requires held client access"),
        };
        let attacker_agent_did =
            format!("did:key:z6MkAttackerAgent{}", uuid::Uuid::new_v4().simple());
        let attacker_agent_doc = attacker_access
            .transact_write("test.attacker_agent", |txn| {
                let node_did = &node_did;
                let attacker_agent_did = &attacker_agent_did;
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                            &serde_json::json!({
                                "input": {
                                    "node_did": node_did,
                                    "agent_did": attacker_agent_did,
                                    "display_name": "AttackerAgent",
                                    "enabled": true,
                                }
                            }),
                            gents_protocol::schemas::AGENT,
                        )
                        .await?;
                    gents_store::graphql::created_doc_id(&created, "Agent")
                })
            })
            .await
            .unwrap();

        let forged_doc = attacker_access
            .transact_write("test.forged_goal_stop_policy", |txn| {
                let victim_goal_doc = &victim_goal_doc;
                let attacker_agent_doc = &attacker_agent_doc;
                let victim_agent_did = &victim_agent_did;
                let node_did = &node_did;
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: GoalStopPolicyMutationInputArg!) { create_GoalStopPolicy(input: $input) { _docID } }",
                            &serde_json::json!({
                                "input": {
                                    "goal_doc_id": victim_goal_doc,
                                    "_agentID": attacker_agent_doc,
                                    "session_doc_id": "forged-session",
                                    "agent_did": victim_agent_did,
                                    "node_did": node_did,
                                    "on_blocked": "keep_trying",
                                    "token_ceiling": 1,
                                    "turn_ceiling": 1,
                                    "lifted": true,
                                    "updated_at": "2026-01-01T00:00:00Z",
                                }
                            }),
                            gents_protocol::schemas::GOAL_STOP_POLICY,
                        )
                        .await?;
                    let doc = gents_store::graphql::created_doc_id(&created, "GoalStopPolicy")?;
                    txn.add_actor_relationship(
                        "GoalStopPolicy",
                        &doc,
                        "reader",
                        &identity::Did::new(victim_agent_did)?,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();

        // Confirm the victim Agent can see the forged row in raw GraphQL, yet
        // `load_goal_stop_policy_in_txn` ignores it and returns the default.
        let agent_access = fixture.agent_access();
        let raw = agent_access
            .execute(&format!(
                r#"{{ GoalStopPolicy(filter: {{ goal_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&victim_goal_doc)
            ))
            .await
            .unwrap();
        assert_eq!(raw["data"]["GoalStopPolicy"][0]["_docID"], forged_doc);

        let loaded = agent_access
            .transact_readonly("test.victim_load_stop_policy", |txn| {
                let victim_agent_doc = &victim_agent_doc;
                let victim_goal_doc = &victim_goal_doc;
                Box::pin(async move {
                    load_goal_stop_policy_in_txn(txn, victim_agent_doc, victim_goal_doc).await
                })
            })
            .await
            .unwrap();
        assert_eq!(loaded, GoalStopPolicy::default());

        // The real `session_admin` can still write the Goal's real stop policy
        // without hitting a unique-index collision against the forged row.
        let written = crate::operations::goal::set_stop_policy(
            &fixture.user_access(),
            &node_did,
            SESSION,
            &GoalStopPolicyInput {
                on_blocked: Some(OnBlocked::ConfirmOnce),
                token_ceiling: Some(Some(50_000)),
                turn_ceiling: Some(Some(12)),
                lifted: Some(false),
            },
        )
        .await
        .unwrap();
        assert_eq!(written.on_blocked, OnBlocked::ConfirmOnce);
        assert_eq!(written.token_ceiling, Some(50_000));
        assert_eq!(written.turn_ceiling, Some(12));

        let loaded_after = agent_access
            .transact_readonly("test.victim_load_real_stop_policy", |txn| {
                let victim_agent_doc = &victim_agent_doc;
                let victim_goal_doc = &victim_goal_doc;
                Box::pin(async move {
                    load_goal_stop_policy_in_txn(txn, victim_agent_doc, victim_goal_doc).await
                })
            })
            .await
            .unwrap();
        assert_eq!(loaded_after, written);
        fixture.node.shutdown().await.expect("node shutdown");
    }
}
