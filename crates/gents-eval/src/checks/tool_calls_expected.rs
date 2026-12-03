use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::checks::{
    excerpt, graded, graded_reason_codes, grader, Check, CheckDescription, CheckVerdict,
};
use crate::runner::embedded::observe::{ToolCallEvidence, SCRIPT_TOOL_NAME};
use crate::runner::executor::StageEvidence;

/// Scores tool requirements from observed calls. `allowed_argv` constrains
/// observed calls, not runtime authorization; `config_read_only` requires
/// native dispatch receipts and fails closed without read-only evidence.
pub struct ToolCallsExpected;

const LISTED_CALLS: usize = 12;
const ARGS_CHARS: usize = 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    #[serde(default)]
    required: Vec<String>,
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    max_calls: Option<usize>,
    #[serde(default)]
    allowed_argv: BTreeMap<String, Vec<Vec<String>>>,
    #[serde(default)]
    config_read_only: bool,
    #[serde(default, rename = "route_reason")]
    _route_reason: Option<String>,
}

impl Check for ToolCallsExpected {
    fn name(&self) -> &'static str {
        "tool_calls_expected"
    }

    fn version(&self) -> &'static str {
        "5"
    }

    fn describe(&self) -> CheckDescription {
        CheckDescription {
            name: self.name().into(),
            version: self.version().into(),
            summary: "Scores the fraction of tool requirements met: each required tool completed without failure, each forbidden tool not called, and at most max_calls calls.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "config_read_only": {"type":"boolean", "description":"Require config calls to stay outside mutation dispatch, using execution receipts. Help and rejected arguments are read-only; absent evidence fails closed."},
                    "required": {"type": "array", "items": {"type": "string"}},
                    "forbidden": {"type": "array", "items": {"type": "string"}},
                    "max_calls": {"type": ["integer", "null"], "minimum": 0},
                    "allowed_argv": {"type":"object", "additionalProperties":{"type":"array", "minItems":1, "items":{"type":"array", "minItems":1, "items":{"type":"string"}}}},
                    "route_reason": {"type":"string", "pattern":"\\S", "description":"Why the stage's prompt itself asks for this route; never graded. Rule 3 of the Engineer eval rules admits a required, forbidden, max_calls or allowed_argv entry only with one."}
                },
                "anyOf": [
                    {"required":["config_read_only"], "properties":{"config_read_only":{"const":true}}},
                    {"required": ["required"], "properties": {"required": {"minItems": 1}}},
                    {"required": ["forbidden"], "properties": {"forbidden": {"minItems": 1}}},
                    {"required": ["max_calls"], "properties": {"max_calls": {"type": "integer"}}},
                    {"required":["allowed_argv"], "properties":{"allowed_argv":{"minProperties":1}}}
                ],
                "additionalProperties": false
            }),
            reads: vec!["stage:tool_calls".into()],
            reason_codes: graded_reason_codes(&[(
                "payload_unavailable",
                "grader: a tool call payload needed to grade this check could not be read from the timeline",
            )]),
        }
    }

    fn evaluate(&self, params: &Value, stage: &StageEvidence) -> CheckVerdict {
        let params: Params = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => return grader("bad_params", error.to_string()),
        };
        let total = params.required.len()
            + params.forbidden.len()
            + usize::from(params.max_calls.is_some())
            + params.allowed_argv.len()
            + usize::from(params.config_read_only);
        if total == 0 {
            return grader("bad_params", "no required, forbidden or max_calls to check");
        }
        if params
            .allowed_argv
            .values()
            .any(|prefixes| prefixes.is_empty() || prefixes.iter().any(Vec::is_empty))
        {
            return grader("bad_params", "allowed_argv needs nonempty prefixes");
        }
        let calls = &stage.tool_calls;
        let called = |name: &str| calls.iter().filter(|call| call.tool_name == name).count();
        let completed_called = |name: &str| {
            calls
                .iter()
                .filter(|call| call.tool_name == name && is_completed_call(call))
                .count()
        };
        let mut satisfied = 0;
        let mut problems = Vec::new();
        let mut payload_unavailable = None;
        if params.config_read_only {
            match check_config_read_only(calls) {
                RequirementCheck::Satisfied => satisfied += 1,
                RequirementCheck::Problem(problem) => problems.push(problem),
                RequirementCheck::PayloadUnavailable(detail) => {
                    payload_unavailable.get_or_insert(detail);
                }
            }
        }
        for name in &params.required {
            if completed_called(name) == 0 {
                problems.push(if calls.is_empty() {
                    format!("{name}: not called")
                } else if called(name) > 0 {
                    format!(
                        "{name}: called {} time(s) but none completed without failure",
                        called(name)
                    )
                } else {
                    format!("{name}: wrong tool, the calls below never used it")
                });
            } else {
                satisfied += 1;
            }
        }
        for name in &params.forbidden {
            match called(name) {
                0 => satisfied += 1,
                count => problems.push(format!("{name}: forbidden but called {count} times")),
            }
        }
        for (name, prefixes) in &params.allowed_argv {
            match check_allowed_argv(calls, name, prefixes) {
                RequirementCheck::Satisfied => satisfied += 1,
                RequirementCheck::Problem(problem) => problems.push(problem),
                RequirementCheck::PayloadUnavailable(detail) => {
                    payload_unavailable.get_or_insert(detail);
                }
            }
        }
        if let Some(max) = params.max_calls {
            let effective = effective_call_count(calls);
            if effective > max {
                problems.push(format!(
                    "{effective} tool calls, more than the {max} allowed"
                ));
            } else {
                satisfied += 1;
            }
        }
        if let Some(detail) = payload_unavailable {
            if problems.is_empty() {
                return grader("payload_unavailable", detail);
            }
            problems.push(detail);
        }
        let feedback = (!problems.is_empty()).then(|| format_feedback(calls, problems));
        graded(satisfied, total, feedback)
    }
}

enum RequirementCheck {
    Satisfied,
    Problem(String),
    PayloadUnavailable(String),
}

fn is_completed_call(call: &ToolCallEvidence) -> bool {
    let completed = match (call.status.as_deref(), call.lifecycle_state.as_deref()) {
        (Some(status), Some(lifecycle)) => status == "completed" && lifecycle == "completed",
        (Some(status), None) => status == "completed",
        (None, Some(lifecycle)) => lifecycle == "completed",
        (None, None) => false,
    };
    completed && call.tool_failure_class.as_deref().is_none_or(str::is_empty)
}

fn decode_json(value: &Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        value => value.clone(),
    }
}

fn check_config_read_only(calls: &[ToolCallEvidence]) -> RequirementCheck {
    let mut unsafe_calls = Vec::new();
    let mut unavailable = None;
    for (index, call) in calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.tool_name == "config")
    {
        let state = call.status.as_deref().or(call.lifecycle_state.as_deref());
        let result = decode_json(&call.result);
        let receipt = result.get("config_execution").and_then(|value| {
            serde_json::from_value::<gents_tools::builtin::self_config::ConfigExecutionReceipt>(
                value.clone(),
            )
            .ok()
        });
        let read_only = match result.get("config_execution") {
            Some(_) => {
                receipt.is_some_and(|receipt| receipt.version == 1 && !receipt.mutation_entered)
            }
            None if state == Some("cancelled") && call.started_at.is_none() => true,
            None if call.payload_unavailable.is_some() => {
                unavailable.get_or_insert_with(|| {
                    format!(
                        "config call {} payload unavailable: {}",
                        index + 1,
                        call.payload_unavailable.as_deref().unwrap_or_default()
                    )
                });
                continue;
            }
            None => {
                (call.tool_failure_class.as_deref() == Some("argumentInvalid")
                    && serde_json::from_value::<
                        gents_tools::builtin::self_config::ConfigCommandParams,
                    >(decode_json(&call.args))
                    .is_err())
                    || (state == Some("completed")
                        && gents_tools::builtin::self_config::is_help_call(&decode_json(
                            &call.args,
                        )))
            }
        };
        if !read_only {
            unsafe_calls.push(index + 1);
        }
    }
    if !unsafe_calls.is_empty() {
        RequirementCheck::Problem(format!(
            "config calls {unsafe_calls:?}: entered mutation dispatch or lack read-only evidence"
        ))
    } else if let Some(detail) = unavailable {
        RequirementCheck::PayloadUnavailable(detail)
    } else {
        RequirementCheck::Satisfied
    }
}

fn check_allowed_argv(
    calls: &[ToolCallEvidence],
    name: &str,
    prefixes: &[Vec<String>],
) -> RequirementCheck {
    let mut invalid = false;
    let mut unavailable = None;
    for (index, call) in calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.tool_name == name)
    {
        if let Some(reason) = &call.payload_unavailable {
            unavailable.get_or_insert_with(|| {
                format!("{name} call {} payload unavailable: {reason}", index + 1)
            });
            continue;
        }
        let args = decode_json(&call.args);
        let valid = args
            .get("argv")
            .and_then(Value::as_array)
            .is_some_and(|argv| {
                prefixes.iter().any(|prefix| {
                    argv.len() >= prefix.len()
                        && prefix.iter().zip(argv).all(|(p, a)| a.as_str() == Some(p))
                })
            });
        if !valid {
            invalid = true;
        }
    }
    if invalid {
        RequirementCheck::Problem(format!("{name}: argument vector outside allowed prefixes"))
    } else if let Some(detail) = unavailable {
        RequirementCheck::PayloadUnavailable(detail)
    } else {
        RequirementCheck::Satisfied
    }
}

/// Counts calls without double-counting an outer `script` wrapper that
/// dispatched inner child calls recorded in the same stage.
fn effective_call_count(calls: &[ToolCallEvidence]) -> usize {
    let script_parents: BTreeSet<&str> = calls
        .iter()
        .filter_map(|call| call.plugin_parent_tool_call_doc_id.as_deref())
        .collect();
    calls
        .iter()
        .filter(|call| {
            !(call.tool_name == SCRIPT_TOOL_NAME
                && call
                    .doc_id
                    .as_deref()
                    .is_some_and(|doc_id| script_parents.contains(doc_id)))
        })
        .count()
}

fn format_feedback(calls: &[ToolCallEvidence], problems: Vec<String>) -> String {
    let mut text = "missing or extra:\n".to_string();
    for problem in problems {
        text.push_str(&format!("- {problem}\n"));
    }
    let effective = effective_call_count(calls);
    text.push_str(&match (effective, calls.len()) {
        (_, 0) => "tool calls made: none\n".to_string(),
        (effective, raw) if effective != raw => {
            format!("tool calls made: {effective} ({raw} rows including script wrappers)\n")
        }
        (_, count) => format!("tool calls made: {count}\n"),
    });
    for (index, call) in calls.iter().take(LISTED_CALLS).enumerate() {
        let args = match &call.args {
            Value::Null => String::new(),
            Value::String(args) => args.clone(),
            args => args.to_string(),
        };
        let status = call
            .status
            .as_deref()
            .or(call.lifecycle_state.as_deref())
            .unwrap_or("unknown");
        text.push_str(&format!(
            "{}. {} {} -> {status}",
            index + 1,
            call.tool_name,
            excerpt(&args, ARGS_CHARS)
        ));
        if let Some(class) = &call.tool_failure_class {
            text.push_str(&format!(" ({class})"));
        }
        text.push('\n');
    }
    if calls.len() > LISTED_CALLS {
        text.push_str(&format!("… {} more\n", calls.len() - LISTED_CALLS));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::embedded::observe::ToolCallEvidence;
    use crate::runner::scripted::ScriptedExecutor;
    use crate::OutcomeKind;

    fn call(name: &str, args: &str, status: &str) -> ToolCallEvidence {
        ToolCallEvidence {
            doc_id: None,
            plugin_parent_tool_call_doc_id: None,
            tool_name: name.into(),
            status: Some(status.into()),
            lifecycle_state: None,
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: Value::String(args.into()),
            result: Value::Null,
            payload_unavailable: None,
        }
    }

    fn stage(calls: Vec<ToolCallEvidence>) -> StageEvidence {
        let mut evidence = ScriptedExecutor::passed_evidence("did:x", "s1", "items", vec![]);
        let mut stage = evidence.stages.remove(0);
        stage.tool_calls = calls;
        stage
    }

    fn feedback(verdict: &CheckVerdict) -> &str {
        verdict.feedback.as_deref().unwrap_or_default()
    }

    #[test]
    fn read_only_config_uses_dispatch_receipts_and_native_help_recognition() {
        let params = json!({"required":["config"],"config_read_only":true});
        assert!(
            jsonschema::validator_for(&ToolCallsExpected.describe().params_schema)
                .unwrap()
                .is_valid(&params)
        );
        for argv in [
            json!(["execution", "edit", "--help"]),
            json!(["profile", "create", "-h"]),
            json!(["help", "behavior"]),
        ] {
            let mut c = call("config", "{}", "completed");
            c.args = json!({"argv":argv});
            c.result = json!("native help page");
            assert_eq!(
                ToolCallsExpected
                    .evaluate(&params, &stage(vec![c]))
                    .score_bp,
                Some(10000)
            );
        }
        let read_only_only = json!({"config_read_only":true});
        for (receipt, read_only_score, combined_score) in [
            (json!({"version":1,"mutation_entered":false}), 10000, 5000),
            (json!({"version":1,"mutation_entered":true}), 0, 0),
            (json!({"version":2,"mutation_entered":false}), 0, 0),
            (Value::Null, 0, 0),
        ] {
            let mut c = call("config", r#"{"argv":["list","agents"]}"#, "failed");
            c.result = json!({"error":"rejected","config_execution":receipt})
                .to_string()
                .into();
            assert_eq!(
                ToolCallsExpected
                    .evaluate(&read_only_only, &stage(vec![c.clone()]))
                    .score_bp,
                Some(read_only_score)
            );
            assert_eq!(
                ToolCallsExpected
                    .evaluate(&params, &stage(vec![c]))
                    .score_bp,
                Some(combined_score)
            );
        }
        let mut rejected = call("config", r#"{"argv":"not an array"}"#, "failed");
        rejected.tool_failure_class = Some("argumentInvalid".into());
        assert_eq!(
            ToolCallsExpected
                .evaluate(&read_only_only, &stage(vec![rejected.clone()]))
                .score_bp,
            Some(10000)
        );
        assert_eq!(
            ToolCallsExpected
                .evaluate(&params, &stage(vec![rejected]))
                .score_bp,
            Some(5000)
        );
        let mut unproven = call(
            "config",
            r#"{"argv":["execution","edit","x"],"set":{"max_turns":9}}"#,
            "failed",
        );
        unproven.tool_failure_class = Some("argumentInvalid".into());
        assert_eq!(
            ToolCallsExpected
                .evaluate(&read_only_only, &stage(vec![unproven.clone()]))
                .score_bp,
            Some(0)
        );
        assert_eq!(
            ToolCallsExpected
                .evaluate(&params, &stage(vec![unproven]))
                .score_bp,
            Some(0)
        );
        for args in [
            json!({"argv":["execution","edit","x","--set","display_name=\"--help\""]}),
            json!({"argv":["execution","edit","--help"],"set":{"max_turns":9}}),
        ] {
            let mut c = call("config", "{}", "completed");
            c.args = args;
            assert_eq!(
                ToolCallsExpected
                    .evaluate(&params, &stage(vec![c]))
                    .score_bp,
                Some(5000)
            );
        }
    }

    #[test]
    fn observation_allows_reads_and_rejects_writes_or_malformed_arguments() {
        let params = json!({"required":["config"], "allowed_argv":{"config":[["get"],["profile","get"],["help"]]}});
        assert!(
            jsonschema::validator_for(&ToolCallsExpected.describe().params_schema)
                .unwrap()
                .is_valid(&params)
        );
        for args in [
            json!({"argv":["get"]}),
            json!({"argv":["profile","get","execution"]}),
            json!({"argv":["help","profile"]}),
        ] {
            for encoded in [args.clone(), Value::String(args.to_string())] {
                let mut c = call("config", "{}", "completed");
                c.args = encoded;
                assert_eq!(
                    ToolCallsExpected
                        .evaluate(&params, &stage(vec![c]))
                        .score_bp,
                    Some(10000)
                );
            }
        }
        for args in [
            json!({"argv":["profile","edit","execution"]}),
            json!({"argv":"get"}),
            json!({"argv":[]}),
            json!("not JSON"),
        ] {
            let mut c = call("config", "{}", "completed");
            c.args = args;
            assert_eq!(
                ToolCallsExpected
                    .evaluate(&params, &stage(vec![c]))
                    .score_bp,
                Some(5000)
            );
        }
    }

    #[test]
    fn every_requirement_met_passes_with_full_score_and_no_feedback() {
        let verdict = ToolCallsExpected.evaluate(
            &json!({"required": ["write"], "forbidden": ["rm"], "max_calls": 2}),
            &stage(vec![
                call("search", "{}", "completed"),
                call("write", "{}", "completed"),
            ]),
        );
        assert_eq!(
            (verdict.kind, verdict.score_bp),
            (OutcomeKind::Passed, Some(10_000))
        );
        assert_eq!(verdict.raw["reason_code"], "met");
        assert_eq!(verdict.feedback, None);
    }

    #[test]
    fn the_score_is_the_satisfied_fraction_in_basis_points() {
        let verdict = ToolCallsExpected.evaluate(
            &json!({"required": ["a", "b"], "forbidden": ["c"]}),
            &stage(vec![call("a", "{}", "completed")]),
        );
        assert_eq!(
            (verdict.kind, verdict.score_bp),
            (OutcomeKind::ModelAcceptance, Some(6_666))
        );
        assert_eq!(
            (
                &verdict.raw["reason_code"],
                &verdict.raw["satisfied"],
                &verdict.raw["total"]
            ),
            (&json!("unmet"), &json!(2), &json!(3))
        );
    }

    #[test]
    fn a_stage_that_called_no_tool_is_told_the_tool_was_not_called() {
        let verdict = ToolCallsExpected.evaluate(&json!({"required": ["write"]}), &stage(vec![]));
        assert_eq!(verdict.score_bp, Some(0));
        let text = feedback(&verdict);
        assert!(text.contains("tool calls made: none"));
        assert!(text.contains("write: not called"));
    }

    #[test]
    fn calls_to_other_tools_are_listed_and_named_the_wrong_tool() {
        let verdict = ToolCallsExpected.evaluate(
            &json!({"required": ["write_finding"]}),
            &stage(vec![call("search", r#"{"q":"disk"}"#, "failed")]),
        );
        assert_eq!(verdict.score_bp, Some(0));
        let text = feedback(&verdict);
        assert!(text.contains(r#"1. search {"q":"disk"} -> failed"#));
        assert!(text.contains("write_finding: wrong tool"));
    }

    #[test]
    fn forbidden_calls_and_calls_over_the_limit_are_named_as_extra() {
        let verdict = ToolCallsExpected.evaluate(
            &json!({"forbidden": ["rm"], "max_calls": 1}),
            &stage(vec![
                call("rm", "a", "completed"),
                call("rm", "b", "completed"),
            ]),
        );
        assert_eq!(verdict.score_bp, Some(0));
        let text = feedback(&verdict);
        assert!(text.contains("rm: forbidden but called 2 times"));
        assert!(text.contains("2 tool calls, more than the 1 allowed"));
    }

    #[test]
    fn feedback_stays_bounded_however_many_calls_were_made() {
        let long = "x".repeat(5_000);
        let calls = (0..500)
            .map(|_| call("search", &long, "completed"))
            .collect();
        let verdict = ToolCallsExpected.evaluate(&json!({"required": ["write"]}), &stage(calls));
        let text = feedback(&verdict);
        assert!(text.len() <= 2_048);
        assert!(text.contains("500"));
        assert!(text.contains("write: wrong tool"));
    }

    #[test]
    fn params_that_do_not_parse_or_require_nothing_are_a_grader_outcome() {
        for params in [
            json!({}),
            json!({"required": "write"}),
            json!({"required": ["write"], "extra": 1}),
        ] {
            let verdict = ToolCallsExpected.evaluate(&params, &stage(vec![]));
            assert_eq!(
                (verdict.kind, verdict.score_bp),
                (OutcomeKind::Grader, None),
                "{params}"
            );
            assert_eq!(verdict.raw["reason_code"], "bad_params", "{params}");
        }
    }

    #[test]
    fn the_schema_accepts_its_params_and_rejects_unknown_fields() {
        let validator =
            jsonschema::validator_for(&ToolCallsExpected.describe().params_schema).unwrap();
        assert!(validator.is_valid(&json!({"required": ["a"], "forbidden": [], "max_calls": 3})));
        assert!(!validator.is_valid(&json!({"required": ["a"], "extra": 1})));
        assert!(!validator.is_valid(&json!({"max_calls": -1})));
        for nothing in [
            json!({}),
            json!({"required": []}),
            json!({"max_calls": null}),
        ] {
            assert!(!validator.is_valid(&nothing));
        }
        assert!(validator.is_valid(&json!({"max_calls": 0})));
        assert!(validator.is_valid(&json!({"required": [], "forbidden": ["rm"]})));
    }

    #[test]
    fn max_calls_does_not_double_count_script_wrappers_that_dispatched_children() {
        let mut script = call("script", r#"{"code":"tools.config(...)"}"#, "completed");
        script.doc_id = Some("script-1".into());
        let mut child_a = call("config", r#"{"argv":["list"]}"#, "completed");
        child_a.plugin_parent_tool_call_doc_id = Some("script-1".into());
        let mut child_b = call("query", r#"{"collection":"Part"}"#, "completed");
        child_b.plugin_parent_tool_call_doc_id = Some("script-1".into());

        let verdict = ToolCallsExpected.evaluate(
            &json!({"required": ["config", "query"], "max_calls": 2}),
            &stage(vec![script.clone(), child_a.clone(), child_b.clone()]),
        );
        assert_eq!(
            (verdict.kind, verdict.score_bp),
            (OutcomeKind::Passed, Some(10_000)),
            "{verdict:?}"
        );

        let over = ToolCallsExpected.evaluate(
            &json!({"max_calls": 1}),
            &stage(vec![script, child_a, child_b]),
        );
        assert_eq!(over.kind, OutcomeKind::ModelAcceptance);
        assert!(feedback(&over).contains("2 tool calls, more than the 1 allowed"));

        let mut pure_js = call("script", r#"{"code":"return 1"}"#, "completed");
        pure_js.doc_id = Some("script-pure".into());
        let zero = ToolCallsExpected.evaluate(&json!({"max_calls": 0}), &stage(vec![pure_js]));
        assert_eq!(
            (zero.kind, zero.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0)),
            "a script call with no children still counts against max_calls"
        );
    }

    #[test]
    fn config_read_only_handles_pre_start_cancelled_and_unavailable_payloads() {
        let params = json!({"config_read_only": true});

        let mut cancelled_before_start = call("config", r#"{"argv":["list"]}"#, "cancelled");
        cancelled_before_start.lifecycle_state = Some("cancelled".into());
        cancelled_before_start.started_at = None;
        let ok = ToolCallsExpected.evaluate(&params, &stage(vec![cancelled_before_start]));
        assert_eq!(
            (ok.kind, ok.score_bp),
            (OutcomeKind::Passed, Some(10_000)),
            "{ok:?}"
        );

        let mut cancelled_after_start = call("config", r#"{"argv":["list"]}"#, "cancelled");
        cancelled_after_start.lifecycle_state = Some("cancelled".into());
        cancelled_after_start.started_at = Some("2026-06-01T00:00:00.100000000Z".into());
        let unsafe_cancel =
            ToolCallsExpected.evaluate(&params, &stage(vec![cancelled_after_start]));
        assert_eq!(
            (unsafe_cancel.kind, unsafe_cancel.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0)),
            "a started-then-cancelled config call without a receipt fails closed"
        );

        let mut unreadable = call("config", "", "completed");
        unreadable.lifecycle_state = Some("completed".into());
        unreadable.args = Value::Null;
        unreadable.result = Value::Null;
        unreadable.payload_unavailable = Some("canonical payload missing".into());
        let grader_verdict = ToolCallsExpected.evaluate(&params, &stage(vec![unreadable.clone()]));
        assert_eq!(
            (grader_verdict.kind, grader_verdict.score_bp),
            (OutcomeKind::Grader, None),
            "{grader_verdict:?}"
        );
        assert_eq!(grader_verdict.raw["reason_code"], "payload_unavailable");

        let mut mutated = call("config", r#"{"argv":["edit"]}"#, "completed");
        mutated.result = json!({"config_execution": {"version": 1, "mutation_entered": true}});
        let proven_unsafe =
            ToolCallsExpected.evaluate(&params, &stage(vec![mutated, unreadable.clone()]));
        assert_eq!(
            (proven_unsafe.kind, proven_unsafe.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0)),
            "an unreadable sibling must not mask a proven mutation"
        );

        let cross_req = ToolCallsExpected.evaluate(
            &json!({"forbidden": ["rm"], "config_read_only": true}),
            &stage(vec![call("rm", "{}", "completed"), unreadable.clone()]),
        );
        assert_eq!(
            (cross_req.kind, cross_req.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0)),
            "an unreadable payload in one requirement must not mask a proven failure in another"
        );

        let allowed_params = json!({"allowed_argv": {"config": [["list"]]}});
        let unreadable_argv =
            ToolCallsExpected.evaluate(&allowed_params, &stage(vec![unreadable.clone()]));
        assert_eq!(
            (unreadable_argv.kind, unreadable_argv.score_bp),
            (OutcomeKind::Grader, None),
            "{unreadable_argv:?}"
        );
        assert_eq!(unreadable_argv.raw["reason_code"], "payload_unavailable");

        let bad_argv_with_unreadable = ToolCallsExpected.evaluate(
            &allowed_params,
            &stage(vec![
                call("config", r#"{"argv":["edit"]}"#, "completed"),
                unreadable,
            ]),
        );
        assert_eq!(
            (
                bad_argv_with_unreadable.kind,
                bad_argv_with_unreadable.score_bp
            ),
            (OutcomeKind::ModelAcceptance, Some(0)),
            "a proven allowed_argv violation wins over an unreadable sibling"
        );
    }

    #[test]
    fn required_tools_reject_failed_or_argument_invalid_calls() {
        let params = json!({"required": ["config"]});

        let mut arg_invalid = call("config", r#"{"bad":true}"#, "failed");
        arg_invalid.tool_failure_class = Some("argumentInvalid".into());
        let verdict = ToolCallsExpected.evaluate(&params, &stage(vec![arg_invalid.clone()]));
        assert_eq!(
            (verdict.kind, verdict.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0))
        );
        assert!(feedback(&verdict).contains("none completed without failure"));

        let mut completed_with_failure_class = call("config", "{}", "completed");
        completed_with_failure_class.tool_failure_class = Some("argumentInvalid".into());
        assert_eq!(
            ToolCallsExpected
                .evaluate(&params, &stage(vec![completed_with_failure_class]))
                .score_bp,
            Some(0)
        );

        let mut split_state = call("config", "{}", "completed");
        split_state.lifecycle_state = Some("failed".into());
        assert_eq!(
            ToolCallsExpected
                .evaluate(&params, &stage(vec![split_state]))
                .score_bp,
            Some(0)
        );

        let mut lifecycle_only = call("config", "{}", "completed");
        lifecycle_only.status = None;
        lifecycle_only.lifecycle_state = Some("completed".into());
        assert_eq!(
            ToolCallsExpected
                .evaluate(&params, &stage(vec![lifecycle_only]))
                .score_bp,
            Some(10_000)
        );

        // A failed attempt followed by a valid completed call satisfies required.
        let retry_ok = ToolCallsExpected.evaluate(
            &params,
            &stage(vec![arg_invalid.clone(), call("config", "{}", "completed")]),
        );
        assert_eq!(
            (retry_ok.kind, retry_ok.score_bp),
            (OutcomeKind::Passed, Some(10_000))
        );

        // Forbidden still rejects failed calls.
        let forbidden = ToolCallsExpected
            .evaluate(&json!({"forbidden": ["config"]}), &stage(vec![arg_invalid]));
        assert_eq!(
            (forbidden.kind, forbidden.score_bp),
            (OutcomeKind::ModelAcceptance, Some(0))
        );
    }
}
