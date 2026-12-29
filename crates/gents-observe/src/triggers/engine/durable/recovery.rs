use super::{
    assignment_replaced, observe_goal_outcome_binding, outcome_published, stage_outcome,
    OutcomeStage, FIRE_FIELDS,
};
use anyhow::{Context, Result};
#[cfg(any(test, feature = "test-fixtures"))]
use defra_node::Node as EmbeddedNode;
use gents_protocol::trigger_delivery::TriggerFire;

/// Recover as the Agent's managed signer, as runtime startup does.
#[cfg(any(test, feature = "test-fixtures"))]
pub async fn recover_outcomes(
    node: &std::sync::Arc<EmbeddedNode>,
    owner: &str,
    agent: &dyn gents_store::identity::NodeIdentity,
) -> Result<usize> {
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent,
    )?;
    recover_outcomes_with_access(&access, owner, agent.did()).await
}

pub async fn recover_outcomes_with_access(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    agent_did: &str,
) -> Result<usize> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent_did),
        "trigger recovery actor differs from access actor"
    );
    const PAGE: usize = 64;
    let limit = PAGE + 1;
    let escaped_owner = gents_store::graphql::escape_graphql_string(owner);
    let mut seen_doc_ids: Vec<String> = Vec::new();
    let now = chrono::Utc::now().to_rfc3339();
    let mut recovered = 0;
    let mut failed = None;

    loop {
        let seek = if seen_doc_ids.is_empty() {
            String::new()
        } else {
            let quoted = seen_doc_ids
                .iter()
                .map(|id| format!(r#""{}""#, gents_store::graphql::escape_graphql_string(id)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(r#", _docID: {{ _nin: [{quoted}] }}"#)
        };
        let query = format!(
            "{{ TriggerFire(filter: {{ owner_did: {{ _eq: \"{escaped_owner}\" }}, emit_outcome: {{ _eq: true }}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID {FIRE_FIELDS} filed_under {{ node_did session_id }} }} }}"
        );
        let response = access.execute(&query).await?;
        let mut raw_rows = response["data"]["TriggerFire"]
            .as_array()
            .context("TriggerFire recovery query omitted rows")?
            .clone();
        let more = raw_rows.len() > PAGE;
        raw_rows.truncate(PAGE);
        let mut fires = Vec::with_capacity(raw_rows.len());
        let mut advanced = false;
        for row in raw_rows {
            if let Some(doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) {
                seen_doc_ids.push(doc_id.to_owned());
                advanced = true;
            }
            fires.extend(recoverable_fire(row));
        }

        if fires.is_empty() {
            if more && advanced {
                continue;
            }
            break;
        }

        // Batch read-only checks before opening any write transaction.
        let outcome_ids = fires
            .iter()
            .map(|fire| {
                format!(
                    r#""{}""#,
                    gents_store::graphql::escape_graphql_string(&fire.outcome_id())
                )
            })
            .collect::<rapidhash::RapidHashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let outcomes_response = access
            .execute(&format!(
                "{{ FireOutcome(filter: {{ handoff_id: {{ _in: [{outcome_ids}] }} }}) {{ handoff_id filed_under {{ session_id }} }} }}"
            ))
            .await?;
        let published_outcomes = outcomes_response["data"]["FireOutcome"]
            .as_array()
            .context("FireOutcome recovery batch query omitted rows")?
            .iter()
            .filter_map(|row| {
                Some((
                    row["handoff_id"].as_str()?.to_owned(),
                    row["filed_under"]["session_id"].as_str()?.to_owned(),
                ))
            })
            .collect::<rapidhash::RapidHashSet<_>>();
        fires.retain(|fire| {
            !published_outcomes.contains(&(fire.outcome_id(), fire.session_id.clone()))
        });

        if !fires.is_empty() {
            let request_ids = fires
                .iter()
                .map(|fire| {
                    format!(
                        r#""{}""#,
                        gents_store::graphql::escape_graphql_string(&fire.request_id)
                    )
                })
                .collect::<rapidhash::RapidHashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let requests_response = access
                .execute(&format!(
                    "{{ AgentRequest(filter: {{ node_did: {{ _eq: \"{escaped_owner}\" }}, request_id: {{ _in: [{request_ids}] }} }}) {{ request_id agent_did lifecycle_state filed_under {{ session_id }} }} }}"
                ))
                .await?;
            let own_requests = requests_response["data"]["AgentRequest"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| {
                    fires.iter().any(|fire| {
                        row["request_id"].as_str() == Some(&fire.request_id)
                            && row["filed_under"]["session_id"].as_str() == Some(&fire.session_id)
                    })
                })
                .cloned()
                .collect();
            let request_rows: Vec<gents_protocol::row::AgentRequestRow> =
                serde_json::from_value(serde_json::Value::Array(own_requests))
                    .context("decoding TriggerFire recovery AgentRequest rows")?;
            let mut requests_by_id: rapidhash::RapidHashMap<
                (String, Option<String>),
                Vec<gents_protocol::row::AgentRequestRow>,
            > = rapidhash::RapidHashMap::default();
            for row in request_rows {
                requests_by_id
                    .entry((
                        row.request_id.clone(),
                        row.filed_under
                            .as_ref()
                            .and_then(|filed| filed.session_id.clone()),
                    ))
                    .or_default()
                    .push(row);
            }
            fires.retain(|fire| {
                let Some(matching) =
                    requests_by_id.get(&(fire.request_id.clone(), Some(fire.session_id.clone())))
                else {
                    return false;
                };
                if matching.len() != 1 {
                    return true;
                }
                let request = &matching[0];
                if request.agent_did.as_deref() != Some(agent_did) {
                    return false;
                }
                if !fire.goal_assignment_applied || fire.goal_id.is_none() {
                    return request
                        .lifecycle_state
                        .is_none_or(|state| state.is_terminal());
                }
                true
            });
        }

        for fire in fires {
            let staged = access
                .transact_write("trigger.recover_outcomes", |txn| {
                    let (fire, now) = (&fire, &now);
                    Box::pin(async move {
                        recover_fire_outcome_in_txn(txn, owner, fire, now, Some(agent_did)).await
                    })
                })
                .await;
            match staged {
                Ok(staged) => recovered += staged,
                Err(error) => {
                    tracing::warn!(fire_key = %fire.fire_key, error = %format!("{error:#}"), "Task fire outcome recovery failed");
                    failed.get_or_insert(error);
                }
            }
        }

        if !more || !advanced {
            break;
        }
    }
    failed.map_or(Ok(recovered), Err)
}

/// The receipt a swept row holds, or `None` for a row filed under another
/// session than it names or one that does not decode: neither may keep the
/// other receipts from recovery.
fn recoverable_fire(row: serde_json::Value) -> Option<TriggerFire> {
    let filed = &row["filed_under"];
    if !filed["session_id"].is_string()
        || filed["session_id"] != row["session_id"]
        || filed["node_did"] != row["owner_did"]
    {
        return None;
    }
    let doc_id = row["_docID"].as_str().unwrap_or_default().to_owned();
    match serde_json::from_value(row) {
        Ok(fire) => Some(fire),
        Err(error) => {
            tracing::warn!(doc_id, %error, "leaving out an undecodable Task fire");
            None
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn recover_outcomes_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
) -> Result<usize> {
    let response = {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, Filter, Query, Selection,
        };
        txn.run_local_response(
            &Query::select(Selection::owned(FIRE_FIELDS))
                .filter(Filter::eq(fields::OWNER_DID, owner))
                .filter(Filter::eq(fields::EMIT_OUTCOME, true))
                .render(),
        )
        .await?
    };
    let fires: Vec<TriggerFire> = gents_store::graphql::rows(&response, "TriggerFire")?;
    let now = chrono::Utc::now().to_rfc3339();
    let mut recovered = 0;
    for fire in fires {
        recovered += recover_fire_outcome_in_txn(txn, owner, &fire, &now, None).await?;
    }
    Ok(recovered)
}

async fn recover_fire_outcome_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    fire: &TriggerFire,
    now: &str,
    agent_did: Option<&str>,
) -> Result<usize> {
    if outcome_published(txn, fire).await? {
        return Ok(0);
    }
    let response = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
        };
        let value = txn
            .run(
                &Query::select(
                    Selection::new()
                        .field(fields::REQUEST_ID)
                        .field(fields::AGENT_DID)
                        .field(fields::LIFECYCLE_STATE)
                        .field(fields::FAILURE_REASON),
                )
                .filter(Filter::eq(fields::NODE_DID, owner))
                .filter(filed_under_session(owner, &fire.session_id))
                .filter(Filter::eq(fields::REQUEST_ID, &fire.request_id))
                .render(),
            )
            .await?;
        query::QueryResponse::success(
            value
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
    };
    let requests: Vec<gents_protocol::row::AgentRequestRow> =
        gents_store::graphql::rows(&response, "AgentRequest")?;
    if requests.is_empty() && agent_did.is_some() {
        return Ok(0);
    }
    anyhow::ensure!(
        requests.len() == 1,
        "Task fire has no unique admitted request during outcome recovery"
    );
    let request = &requests[0];
    if agent_did.is_some_and(|agent| request.agent_did.as_deref() != Some(agent)) {
        return Ok(0);
    }
    let status = request
        .lifecycle_state
        .context("Task request is missing lifecycle state")?;
    let binding = if fire.goal_assignment_applied {
        observe_goal_outcome_binding(txn, fire).await?
    } else {
        None
    };
    let reason = binding
        .as_ref()
        .map(|goal| goal.status.as_str())
        .unwrap_or_else(|| {
            request
                .failure_reason
                .as_deref()
                .filter(|reason| !reason.is_empty())
                .unwrap_or(status.as_str())
        });
    Ok(usize::from(
        stage_outcome(
            txn,
            fire,
            OutcomeStage {
                goal: binding.as_ref(),
                assignment_replaced: assignment_replaced(fire, binding.as_ref()),
                request_terminal: status.is_terminal(),
                terminal_state: status.as_str(),
                reason,
            },
            now,
        )
        .await?,
    ))
}
