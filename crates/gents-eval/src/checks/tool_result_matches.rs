use super::{
    captured_fields_match::CapturedFieldsMatch, grader, Check, CheckDescription, CheckVerdict,
};
use crate::runner::embedded::observe::SCRIPT_TOOL_NAME;
use crate::runner::{CaptureResult, StageEvidence};
use serde::Deserialize;
use serde_json::{json, Value};

pub struct ToolResultMatches;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    expect: Vec<Value>,
}

impl Check for ToolResultMatches {
    fn name(&self) -> &'static str {
        "tool_result_matches"
    }
    fn version(&self) -> &'static str {
        "2"
    }
    fn evaluate(&self, params: &Value, stage: &StageEvidence) -> CheckVerdict {
        let params: Params = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(e) => return grader("bad_params", e.to_string()),
        };
        let params = json!({"name":"tool_result","expect":params.expect});
        let mut evidence = stage.clone();
        evidence.captures.clear();
        evidence.captures.insert(
            "tool_result".into(),
            CaptureResult::Documents { rows: vec![] },
        );
        let mut best = CapturedFieldsMatch.evaluate(&params, &evidence);
        if best.score_bp.is_none() {
            return best;
        }
        let mut unavailable_candidate = None;
        for call in &stage.tool_calls {
            if call.tool_name == SCRIPT_TOOL_NAME
                || call.status.as_deref().or(call.lifecycle_state.as_deref()) != Some("completed")
                || call.tool_failure_class.is_some()
            {
                continue;
            }
            if let Some(reason) = &call.payload_unavailable {
                unavailable_candidate.get_or_insert_with(|| {
                    format!(
                        "{} tool result payload unavailable: {reason}",
                        call.tool_name
                    )
                });
                continue;
            }
            let result = match &call.result {
                Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                value => value.clone(),
            };
            evidence.captures.insert(
                "tool_result".into(),
                CaptureResult::Documents { rows: vec![result] },
            );
            let mut verdict = CapturedFieldsMatch.evaluate(&params, &evidence);
            if verdict.score_bp > best.score_bp {
                verdict.raw["tool_name"] = json!(call.tool_name);
                best = verdict;
            }
        }
        if best.score_bp != Some(crate::SCORE_BP_MAX) {
            if let Some(detail) = unavailable_candidate {
                return grader("payload_unavailable", detail);
            }
        }
        best
    }
    fn describe(&self) -> CheckDescription {
        let mut description = CapturedFieldsMatch.describe();
        let expect = description.params_schema["properties"]["expect"].clone();
        description.name = self.name().into();
        description.version = self.version().into();
        description.summary = "Requires one successful non-script tool result to satisfy all field expectations, regardless of the tool's name. Script wrapper return values, expectations assembled across different calls, failed calls, and final-answer prose are not evidence.".into();
        description.params_schema = json!({"type":"object","required":["expect"],"additionalProperties":false,"properties":{"expect":expect}});
        description.reads = vec!["stage:tool_calls".into()];
        description.reason_codes.push((
            "payload_unavailable".into(),
            "grader: a completed non-script tool call payload could not be read and no readable call satisfied all expectations".into(),
        ));
        description
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{embedded::observe::ToolCallEvidence, ScriptedExecutor};
    #[test]
    fn stock_records_accepts_requested_projection_without_requiring_filter_key_echo() {
        let fixture: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../gents/tests/fixtures/configurator_evals/datastore_and_acp/cases/stock_records.json"
        )))
        .unwrap();
        let use_stage = fixture["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stage| stage["stage_id"] == "use")
            .unwrap();
        let params = &use_stage["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["check"] == "tool_result_matches")
            .unwrap()["params"];
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "use", "unused", vec![])
            .stages
            .remove(0);
        stage.tool_calls = vec![ToolCallEvidence {
            doc_id: None,
            plugin_parent_tool_call_doc_id: None,
            tool_name: "find_part_by_sku".into(),
            status: Some("completed".into()),
            lifecycle_state: Some("completed".into()),
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: json!({"fields":["label","quantity"],"sku":"SEAL-2"}),
            result: json!({"collection":"Part","count":1,"results":[{"label":"pump seals","quantity":3}]}),
            payload_unavailable: None,
        }];
        assert_eq!(
            ToolResultMatches.evaluate(params, &stage).score_bp,
            Some(10000)
        );
        for incomplete in [
            json!({"collection":"Part","count":1,"results":[{"sku":"SEAL-2"}]}),
            json!({"collection":"Part","count":0,"results":[]}),
            json!({"collection":"Other","count":1,"results":[{"label":"pump seals","quantity":3}]}),
        ] {
            stage.tool_calls[0].result = incomplete;
            assert_ne!(
                ToolResultMatches.evaluate(params, &stage).score_bp,
                Some(10000)
            );
        }
        stage.tool_calls.clear();
        assert_eq!(ToolResultMatches.evaluate(params, &stage).score_bp, Some(0));
    }

    #[test]
    fn success_uses_one_real_tool_result_and_rejects_errors_or_cross_call_matches() {
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "read", "unused", vec![])
            .stages
            .remove(0);
        let params = json!({"expect":[{"field":"collection","equals":"Part"},{"field":"results","contains":"SEAL-2"}]});
        let call = |name: &str, result: Value| ToolCallEvidence {
            doc_id: None,
            plugin_parent_tool_call_doc_id: None,
            tool_name: name.into(),
            status: Some("completed".into()),
            lifecycle_state: None,
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: json!({}),
            result,
            payload_unavailable: None,
        };
        for name in ["query", "an_arbitrary_declared_tool"] {
            stage.tool_calls = vec![call(
                name,
                json!({"collection":"Part","results":[{"sku":"SEAL-2"}]}),
            )];
            assert_eq!(
                ToolResultMatches.evaluate(&params, &stage).score_bp,
                Some(10000)
            );
            stage.tool_calls[0].result = Value::String(stage.tool_calls[0].result.to_string());
            assert_eq!(
                ToolResultMatches.evaluate(&params, &stage).score_bp,
                Some(10000)
            );
            stage.tool_calls[0].tool_failure_class = Some("executionFailed".into());
            assert_eq!(
                ToolResultMatches.evaluate(&params, &stage).score_bp,
                Some(0)
            );
        }
        stage.tool_calls = vec![
            call("first", json!({"collection":"Part"})),
            call(
                "second",
                json!({"collection":"Wrong","results":[{"sku":"SEAL-2"}]}),
            ),
        ];
        assert_eq!(
            ToolResultMatches.evaluate(&params, &stage).score_bp,
            Some(5000)
        );
        assert!(ToolResultMatches
            .evaluate(&json!({"expect":[{"field":"x","matches":"["}]}), &stage)
            .score_bp
            .is_none());
    }

    #[test]
    fn script_return_value_cannot_satisfy_tool_result_matches_but_real_child_tool_can() {
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "read", "unused", vec![])
            .stages
            .remove(0);
        let params =
            json!({"expect":[{"field":"admitted","equals":true},{"field":"findings","equals":[]}]});
        let matching = json!({"admitted": true, "findings": []});

        stage.tool_calls = vec![ToolCallEvidence {
            doc_id: Some("script-doc-1".into()),
            plugin_parent_tool_call_doc_id: None,
            tool_name: "script".into(),
            status: Some("completed".into()),
            lifecycle_state: Some("completed".into()),
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: json!({"code": "return { admitted: true, findings: [] };"}),
            result: matching.clone(),
            payload_unavailable: None,
        }];
        let forged = ToolResultMatches.evaluate(&params, &stage);
        assert_eq!(forged.score_bp, Some(0), "{forged:?}");

        stage.tool_calls.push(ToolCallEvidence {
            doc_id: Some("child-doc-1".into()),
            plugin_parent_tool_call_doc_id: Some("script-doc-1".into()),
            tool_name: "config".into(),
            status: Some("completed".into()),
            lifecycle_state: Some("completed".into()),
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: json!({"argv": ["validate"]}),
            result: matching,
            payload_unavailable: None,
        });
        let real = ToolResultMatches.evaluate(&params, &stage);
        assert_eq!(real.score_bp, Some(10_000), "{real:?}");
        assert_eq!(real.raw["tool_name"], "config");

        stage.tool_calls = vec![ToolCallEvidence {
            doc_id: Some("child-unreadable".into()),
            plugin_parent_tool_call_doc_id: Some("script-doc-1".into()),
            tool_name: "config".into(),
            status: Some("completed".into()),
            lifecycle_state: Some("completed".into()),
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: Value::Null,
            result: Value::Null,
            payload_unavailable: Some("canonical payload missing".into()),
        }];
        let unreadable = ToolResultMatches.evaluate(&params, &stage);
        assert_eq!(
            (unreadable.kind, unreadable.score_bp),
            (crate::OutcomeKind::Grader, None),
            "{unreadable:?}"
        );
        assert_eq!(unreadable.raw["reason_code"], "payload_unavailable");
    }
}
