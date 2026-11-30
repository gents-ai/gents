use gents_protocol::document_query::{fields::agent_memory_alias, Query, Selection};
use serde_json::Value;

use super::created_at_millis;
use super::experience::{score_admitted, AttemptRow, OutcomeRow, ProblemRow};
use super::query::{keyed, scoped};

pub(super) struct CallerContext {
    pub(super) request_id: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) executed_model_name: Option<String>,
    pub(super) provenance: Value,
}

#[derive(Clone)]
pub(super) struct ProblemRecord {
    pub(super) problem_key: String,
    pub(super) name: String,
    pub(super) carried_from: Option<String>,
    pub(super) created_at: String,
}

impl ProblemRecord {
    pub(super) fn row(&self) -> ProblemRow {
        ProblemRow {
            problem_key: self.problem_key.clone(),
            name: self.name.clone(),
            carried_from: self.carried_from.clone(),
            created_at: created_at_millis(&self.created_at),
        }
    }
}

pub(super) fn parse_aliases(value: &Value) -> anyhow::Result<Vec<(String, String)>> {
    let rows = value
        .pointer("/data/AgentMemoryAlias")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some((
                row.get("from_problem_key")?.as_str()?.to_owned(),
                row.get("to_problem_key")?.as_str()?.to_owned(),
            ))
        })
        .collect())
}

pub(super) async fn next_alias_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_did: &str,
    agent_doc_id: &str,
    key: &str,
) -> anyhow::Result<Option<String>> {
    let value = txn
        .run(
            &Query::select(Selection::owned("to_problem_key"))
                .filter(
                    scoped(
                        agent_memory_alias::AGENT_DID,
                        agent_memory_alias::AGENT_DOC_ID,
                        agent_did,
                        agent_doc_id,
                    )
                    .and(keyed(agent_memory_alias::FROM_PROBLEM_KEY, key)),
                )
                .limit(1)
                .render(),
        )
        .await?;
    Ok(value
        .pointer("/data/AgentMemoryAlias/0/to_problem_key")
        .and_then(Value::as_str)
        .map(str::to_owned))
}

/// The alias edges reachable from `keys`: one point read per step, following
/// Lean `resolve` until a key no row merges or a key repeats. The number of
/// committed aliases never bounds this, only the chains the caller cites.
pub(super) async fn alias_chain_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_did: &str,
    agent_doc_id: &str,
    keys: &[String],
) -> anyhow::Result<Vec<(String, String)>> {
    let mut edges: Vec<(String, String)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for key in keys {
        if seen.iter().any(|visited| visited == key) {
            continue;
        }
        let mut current = key.clone();
        loop {
            if seen.iter().any(|visited| visited == &current) {
                break;
            }
            seen.push(current.clone());
            let Some(target) = next_alias_in_txn(txn, agent_did, agent_doc_id, &current).await?
            else {
                break;
            };
            if !edges.iter().any(|(from, _)| from == &current) {
                edges.push((current.clone(), target.clone()));
            }
            current = target;
        }
    }
    Ok(edges)
}

pub(super) fn parse_problems(value: &Value) -> Vec<ProblemRecord> {
    value
        .pointer("/data/AgentMemoryProblem")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(ProblemRecord {
                        problem_key: row.get("problem_key")?.as_str()?.to_owned(),
                        name: row.get("name")?.as_str()?.to_owned(),
                        carried_from: row
                            .get("carried_from")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        created_at: row
                            .get("created_at")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_attempts(value: &Value) -> Vec<AttemptRow> {
    value
        .pointer("/data/AgentMemoryAttempt")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(AttemptRow {
                        attempt_key: row.get("attempt_key")?.as_str()?.to_owned(),
                        problem_key: row
                            .get("problem_key")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        predicted: parse_string_list(row.get("predicted")),
                        accepted: row.get("accepted").and_then(Value::as_bool).unwrap_or(true),
                        executed_model_name: row
                            .pointer("/provenance/executed_model_name")
                            .and_then(Value::as_str)
                            .filter(|model| !model.is_empty())
                            .map(str::to_owned),
                        carried_from: row
                            .get("carried_from")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        created_at: row
                            .get("created_at")
                            .and_then(Value::as_str)
                            .map(created_at_millis)
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_outcomes(value: &Value) -> Vec<OutcomeRow> {
    value
        .pointer("/data/AgentMemoryOutcome")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(OutcomeRow {
                        outcome_key: row.get("outcome_key")?.as_str()?.to_owned(),
                        attempt_key: row.get("attempt_key")?.as_str()?.to_owned(),
                        fixed: parse_string_list(row.get("fixed")),
                        missed: parse_string_list(row.get("missed")),
                        score: score_admitted(
                            row.get("passed").and_then(Value::as_i64),
                            row.get("total").and_then(Value::as_i64),
                        )
                        .score,
                        executed_model_name: row
                            .pointer("/provenance/executed_model_name")
                            .and_then(Value::as_str)
                            .filter(|model| !model.is_empty())
                            .map(str::to_owned),
                        carried_from: row
                            .get("carried_from")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        created_at: row
                            .get("created_at")
                            .and_then(Value::as_str)
                            .map(created_at_millis)
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn string_list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|item| format!("\"{}\"", gents_store::graphql::escape_graphql_string(item)))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn parse_string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) const PROBLEM_COLLECTION: &str = gents_protocol::schemas::AGENT_MEMORY_PROBLEM_NAME;
pub(super) const ATTEMPT_COLLECTION: &str = gents_protocol::schemas::AGENT_MEMORY_ATTEMPT_NAME;
pub(super) const OUTCOME_COLLECTION: &str = gents_protocol::schemas::AGENT_MEMORY_OUTCOME_NAME;
pub(super) const ALIAS_COLLECTION: &str = gents_protocol::schemas::AGENT_MEMORY_ALIAS_NAME;
