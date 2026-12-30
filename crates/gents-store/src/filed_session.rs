//! Answers [`FILED_SESSION_REF`] selections: the rows name their sessions'
//! documents, and only those documents are read, by the same reader.

use std::future::Future;

use gents_protocol::session::{FILED_SESSION_REF, FILED_UNDER_ID};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Map, Value};

/// The read [`attach`] asks its caller to run, with the variables it passes.
pub(crate) const SESSIONS: &str =
    "query($ids: [ID!]) { AgentSession(docID: $ids) { _docID node_did session_id } }";

/// The response key of [`FILED_SESSION_REF`].
const REFERENCE: &str = "filed_under_ref";

/// The session document a row names. A selection that also has
/// `_filed_underID` itself asks for one field twice, which DefraDB answers
/// under only one of the two names.
fn reference_of(row: &Map<String, Value>) -> Option<&str> {
    row.get(REFERENCE)?
        .as_str()
        .or_else(|| row.get(FILED_UNDER_ID)?.as_str())
}

/// Replaces each row's `filed_under_ref` in the data `document` answered with
/// the `filed_under` of that session, null when the reader cannot read it.
/// `read` runs [`SESSIONS`] as the reader of `document` and returns its data.
pub(crate) async fn attach<F, E>(
    document: &str,
    data: &mut Value,
    read: impl FnOnce(Value) -> F,
) -> Result<(), E>
where
    F: Future<Output = Result<Option<Value>, E>>,
{
    if !document.contains(FILED_SESSION_REF) {
        return Ok(());
    }
    let mut ids = RapidHashSet::default();
    collect(data, &mut ids);
    let mut sessions = RapidHashMap::default();
    if !ids.is_empty() {
        let answer = read(json!({ "ids": ids })).await?;
        if let Some(Value::Array(rows)) =
            answer.and_then(|mut data| data.get_mut("AgentSession").map(Value::take))
        {
            sessions.extend(rows.into_iter().filter_map(|row| {
                let id = row.get("_docID")?.as_str()?.to_owned();
                Some((id, row))
            }));
        }
    }
    fill(data, &sessions);
    Ok(())
}

fn collect<'a>(value: &'a Value, ids: &mut RapidHashSet<&'a str>) {
    match value {
        Value::Array(values) => values.iter().for_each(|value| collect(value, ids)),
        Value::Object(row) => {
            ids.extend(reference_of(row));
            row.values().for_each(|value| collect(value, ids));
        }
        _ => {}
    }
}

fn fill(value: &mut Value, sessions: &RapidHashMap<String, Value>) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(|value| fill(value, sessions)),
        Value::Object(row) => {
            row.values_mut().for_each(|value| fill(value, sessions));
            let reference = reference_of(row).map(str::to_owned);
            if row.remove(REFERENCE).is_none() {
                return;
            }
            let session = reference
                .as_deref()
                .and_then(|id| sessions.get(id))
                .cloned()
                .unwrap_or_default();
            row.insert("filed_under".to_owned(), session);
            if let (Some(plain @ Value::Null), Some(reference)) =
                (row.get_mut(FILED_UNDER_ID), reference)
            {
                *plain = Value::String(reference);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn each_row_gets_the_session_it_names_from_one_read() {
        let document =
            format!("{{ view_0: AgentRequest {{ {FILED_SESSION_REF} }} AgentMessage {{ x }} }}");
        let session = json!({ "_docID": "s1", "node_did": "n", "session_id": "one" });
        let mut data = json!({
            "view_0": [
                { "filed_under_ref": "s1" },
                { "filed_under_ref": "unreadable" },
                { "filed_under_ref": null },
                { "filed_under_ref": "s1" },
            ],
        });
        let mut reads = Vec::new();
        attach::<_, ()>(&document, &mut data, |variables| {
            reads.push(variables);
            std::future::ready(Ok(Some(json!({ "AgentSession": [session.clone()] }))))
        })
        .await
        .unwrap();

        assert_eq!(
            data,
            json!({
                "view_0": [
                    { "filed_under": session },
                    { "filed_under": null },
                    { "filed_under": null },
                    { "filed_under": session },
                ],
            })
        );
        assert_eq!(reads.len(), 1);
        let mut ids: Vec<&str> = reads[0]["ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["s1", "unreadable"]);
    }

    #[nuclei::test]
    async fn a_reference_also_selected_by_name_answers_both() {
        let document = format!("{{ AgentRequest {{ {FILED_UNDER_ID} {FILED_SESSION_REF} }} }}");
        let session = json!({ "_docID": "s1", "node_did": "n", "session_id": "one" });
        let mut data = json!({
            "AgentRequest": [
                { "_filed_underID": "s1", "filed_under_ref": null },
                { "_filed_underID": null, "filed_under_ref": "s1" },
            ],
        });
        attach::<_, ()>(&document, &mut data, |_| {
            std::future::ready(Ok(Some(json!({ "AgentSession": [session.clone()] }))))
        })
        .await
        .unwrap();
        let row = json!({ "_filed_underID": "s1", "filed_under": session });
        assert_eq!(data, json!({ "AgentRequest": [row.clone(), row] }));
    }

    #[nuclei::test]
    async fn rows_that_name_no_session_cost_no_read() {
        let document = format!("{{ AgentRequest {{ {FILED_SESSION_REF} }} }}");
        let mut data = json!({ "AgentRequest": [] });
        attach::<_, ()>(&document, &mut data, |_| std::future::ready(Err(())))
            .await
            .unwrap();
        assert_eq!(data, json!({ "AgentRequest": [] }));
    }
}
