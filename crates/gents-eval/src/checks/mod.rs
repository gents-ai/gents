pub mod captured_fields_match;
pub mod captured_files_match;
pub mod captured_rows_count;
pub mod crew_spec_match;
pub mod final_message_matches;
pub mod handoff_delivery;
mod params_schema;
pub mod schema_matches;
pub mod stage_fields;
pub mod tool_calls_expected;
pub mod tool_result_matches;

use std::collections::BTreeMap;

use gents_documents::EvalStage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::checks::captured_fields_match::CapturedFieldsMatch;
use crate::checks::captured_files_match::CapturedFilesMatch;
use crate::checks::captured_rows_count::CapturedRowsCount;
use crate::checks::crew_spec_match::CrewSpecMatch;
use crate::checks::final_message_matches::FinalMessageMatches;
use crate::checks::handoff_delivery::HandoffDelivery;
use crate::checks::tool_calls_expected::ToolCallsExpected;
use crate::runner::executor::StageEvidence;
use crate::OutcomeKind;

/// Frozen into every run's origin; bump when the builtin set changes in a way that could move a score.
pub const CHECK_REGISTRY_VERSION: &str = "10";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckVerdict {
    pub kind: OutcomeKind,
    pub score_bp: Option<u32>,
    pub raw: Value,
    pub feedback: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckDescription {
    pub name: String,
    pub version: String,
    pub summary: String,
    /// JSON Schema (draft 2020-12) for the check ref's `params`.
    pub params_schema: Value,
    pub reads: Vec<String>,
    pub reason_codes: Vec<(String, String)>,
}

pub trait Check: Send + Sync {
    fn name(&self) -> &'static str;

    fn version(&self) -> &'static str;

    /// Pure: malformed params are a grader outcome, never a panic.
    fn evaluate(&self, params: &Value, stage: &StageEvidence) -> CheckVerdict;

    fn describe(&self) -> CheckDescription;

    /// Checks `params` against the contract published by `describe().params_schema`.
    fn validate_params(&self, params: &Value) -> Vec<String> {
        params_schema::validate(&self.describe().params_schema, params)
    }

    /// What schema-valid params still get wrong, read against the stage that declares them; reported when a case is validated.
    fn conformance(&self, _params: &Value, _stage: &EvalStage) -> Vec<String> {
        Vec::new()
    }
}

pub struct CheckRegistry {
    checks: BTreeMap<&'static str, Box<dyn Check>>,
}

impl CheckRegistry {
    pub fn builtin() -> Self {
        let mut registry = Self {
            checks: BTreeMap::new(),
        };
        registry.register(Box::new(CapturedFieldsMatch));
        registry.register(Box::new(CapturedFilesMatch));
        registry.register(Box::new(CapturedRowsCount));
        registry.register(Box::new(CrewSpecMatch));
        registry.register(Box::new(FinalMessageMatches));
        registry.register(Box::new(HandoffDelivery));
        registry.register(Box::new(ToolCallsExpected));
        registry.register(Box::new(tool_result_matches::ToolResultMatches));
        registry.register(Box::new(schema_matches::SchemaMatches));
        registry
    }

    pub fn get(&self, name: &str) -> Option<&dyn Check> {
        self.checks.get(name).map(AsRef::as_ref)
    }

    pub fn evaluate_bound(
        &self,
        name: &str,
        params: &Value,
        stage: &StageEvidence,
    ) -> Option<CheckVerdict> {
        let check = self.get(name)?;
        let mut params = params.clone();
        if let Err(error) = crate::runner::subject_binding::bind_subject_references(
            &mut params,
            stage.subject_agent.as_ref(),
        ) {
            return Some(grader("unbound_subject", error.to_string()));
        }
        Some(check.evaluate(&params, stage))
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.checks.keys().copied().collect()
    }

    pub fn catalog(&self) -> Vec<CheckDescription> {
        self.checks.values().map(|check| check.describe()).collect()
    }

    #[cfg(test)]
    pub(crate) fn with(mut self, check: Box<dyn Check>) -> Self {
        self.register(check);
        self
    }

    fn register(&mut self, check: Box<dyn Check>) {
        self.checks.insert(check.name(), check);
    }
}

impl Default for CheckRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

pub fn verdict_detail(raw: &Value) -> Option<String> {
    let number = |key: &str| raw.get(key).and_then(Value::as_u64);
    if let (Some(observed), Some(expected)) = (number("observed"), raw.get("expected")) {
        let min = expected.get("min").and_then(Value::as_u64).unwrap_or(0);
        let max = expected.get("max").and_then(Value::as_u64);
        let subject = raw
            .get("capture")
            .and_then(Value::as_str)
            .map_or_else(String::new, |capture| format!("{capture} "));
        return Some(format!(
            "{subject}observed {observed} expected {}",
            range_label(min, max)
        ));
    }
    if let (Some(satisfied), Some(total)) = (number("satisfied"), number("total")) {
        return Some(format!("{satisfied} of {total} requirements met"));
    }
    raw.get("detail")
        .and_then(Value::as_str)
        .map(|detail| excerpt(detail, EXCERPT_CHARS))
}

pub fn range_label(min: u64, max: Option<u64>) -> String {
    match max {
        None => format!("≥{min}"),
        Some(max) if max == min => max.to_string(),
        Some(max) if min == 0 => format!("≤{max}"),
        Some(max) => format!("{min}..{max}"),
    }
}

const EXCERPT_CHARS: usize = 120;

/// Each verdict's feedback is rendered into the proposer's prompt once, so it is capped.
const FEEDBACK_BYTES: usize = 2048;

fn excerpt(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

fn graded(satisfied: usize, total: usize, feedback: Option<String>) -> CheckVerdict {
    let met = satisfied == total;
    CheckVerdict {
        kind: if met {
            OutcomeKind::Passed
        } else {
            OutcomeKind::ModelAcceptance
        },
        score_bp: Some((satisfied * 10_000 / total) as u32),
        raw: json!({
            "reason_code": if met { "met" } else { "unmet" },
            "satisfied": satisfied,
            "total": total,
        }),
        feedback: feedback.map(bounded),
    }
}

fn bounded(mut text: String) -> String {
    if text.len() > FEEDBACK_BYTES {
        text.truncate(text.floor_char_boundary(FEEDBACK_BYTES - "…".len()));
        text.push('…');
    }
    text
}

pub(crate) fn failure_feedback(stage: &StageEvidence) -> String {
    let mut text = format!(
        "stage ended {}",
        stage
            .terminal_state
            .map_or("unknown", |state| state.as_str())
    );
    if let Some(kind) = stage.failure_kind {
        text.push_str(&format!("; failure_kind {}", kind.as_str()));
    }
    if let Some(reason) = stage.provider_reason {
        text.push_str(&format!("; provider_reason {}", reason.as_str()));
    }
    if let Some(detail) = &stage.failure_detail {
        text.push_str(&format!("; {}", excerpt(detail, FEEDBACK_BYTES / 2)));
    }
    let last_error =
        stage.tool_calls.iter().rev().find(|call| {
            call.status.as_deref() == Some("failed") || call.tool_failure_class.is_some()
        });
    if let Some(call) = last_error {
        let message = match &call.result {
            Value::String(result) => result.clone(),
            Value::Null => call.tool_failure_class.clone().unwrap_or_default(),
            result => result.to_string(),
        };
        text.push_str(&format!(
            "; last tool error: {}: {}",
            call.tool_name,
            excerpt(&message, EXCERPT_CHARS)
        ));
    }
    bounded(text)
}

fn grader(reason_code: &str, detail: impl Into<String>) -> CheckVerdict {
    CheckVerdict {
        kind: OutcomeKind::Grader,
        score_bp: None,
        raw: json!({ "reason_code": reason_code, "detail": detail.into() }),
        feedback: None,
    }
}

fn graded_reason_codes(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    [
        ("met", "every requirement held; score 10000"),
        (
            "unmet",
            "some requirement failed; score is satisfied / total in basis points",
        ),
        (
            "bad_params",
            "grader: params did not parse or require nothing",
        ),
    ]
    .iter()
    .chain(extra)
    .map(|(code, line)| (code.to_string(), line.to_string()))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_registry_holds_the_seed_check_under_its_own_name() {
        let registry = CheckRegistry::builtin();
        assert_eq!(
            registry.names(),
            vec![
                "captured_fields_match",
                "captured_files_match",
                "captured_rows_count",
                "crew_spec_match",
                "final_message_matches",
                "handoff_delivery",
                "schema_matches",
                "tool_calls_expected",
                "tool_result_matches"
            ]
        );
        let check = registry.get("captured_rows_count").expect("the seed check");
        assert_eq!(
            (check.name(), check.version()),
            ("captured_rows_count", "2")
        );
        assert!(registry.get("no_such_check").is_none());
    }

    #[test]
    fn failure_feedback_names_the_failure_and_quotes_the_last_tool_error_bounded() {
        use crate::runner::embedded::observe::ToolCallEvidence;
        use crate::runner::scripted::ScriptedExecutor;
        use crate::ProviderReason;

        let call = |name: &str, status: &str, result: String| ToolCallEvidence {
            doc_id: None,
            plugin_parent_tool_call_doc_id: None,
            tool_name: name.into(),
            status: Some(status.into()),
            lifecycle_state: None,
            tool_failure_class: None,
            started_at: None,
            completed_at: None,
            args: Value::Null,
            result: Value::String(result),
            payload_unavailable: None,
        };
        let mut stage = ScriptedExecutor::failed_evidence(
            "did:x",
            "s1",
            OutcomeKind::Provider,
            Some(ProviderReason::Rejected),
        )
        .stages
        .remove(0);
        stage.tool_calls = vec![
            call("read", "failed", "first error".into()),
            call(
                "write",
                "failed",
                format!("permission denied {}", "x".repeat(5_000)),
            ),
            call("list", "completed", "ok".into()),
        ];
        let text = failure_feedback(&stage);
        assert!(
            text.starts_with("stage ended failed; failure_kind provider; provider_reason rejected"),
            "{text}"
        );
        assert!(
            text.contains("last tool error: write: permission denied"),
            "{text}"
        );
        assert!(!text.contains("first error"), "{text}");
        assert!(text.len() < 400, "{}", text.len());
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn every_builtin_check_describes_itself_with_a_schema_and_reason_codes() {
        let catalog = CheckRegistry::builtin().catalog();
        assert_eq!(
            catalog.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            CheckRegistry::builtin().names()
        );
        for check in &catalog {
            assert_eq!(check.params_schema["type"], "object", "{}", check.name);
            assert!(!check.summary.is_empty(), "{}", check.name);
            assert!(!check.reason_codes.is_empty(), "{}", check.name);
        }
    }

    #[test]
    fn every_stage_field_carries_the_schema_its_case_type_derives() {
        for field in stage_fields::stage_fields() {
            assert!(
                field
                    .schema
                    .as_object()
                    .is_some_and(|schema| !schema.is_empty()),
                "{}: {}",
                field.name,
                field.schema
            );
            assert!(!field.outcomes.is_empty(), "{}", field.name);
        }
    }

    #[test]
    fn captured_rows_count_schema_accepts_its_params_and_rejects_unknown_fields() {
        let schema = CheckRegistry::builtin()
            .get("captured_rows_count")
            .unwrap()
            .describe()
            .params_schema;
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(validator.is_valid(&serde_json::json!({"name": "items", "min": 1})));
        assert!(!validator.is_valid(&serde_json::json!({"name": "items"})));
        assert!(!validator.is_valid(&serde_json::json!({"name": "items", "min": 1, "extra": 1})));
        assert!(validator.is_valid(&serde_json::json!({"name": "items", "min": 1, "max": 3})));
        assert!(validator.is_valid(&serde_json::json!({"name": "items", "min": 1, "max": null})));
        assert!(!validator.is_valid(&serde_json::json!({"name": "items", "min": 1, "max": -1})));
    }

    #[test]
    fn validate_params_agrees_with_params_schema_for_every_builtin_check() {
        let registry = CheckRegistry::builtin();
        let valid_sha = "a".repeat(64);
        let cases: &[(&str, Vec<Value>)] = &[
            (
                "captured_rows_count",
                vec![
                    json!({"name": "items", "min": 0}),
                    json!({"name": "items", "min": 1, "max": 3}),
                    json!({"name": "items", "min": 1, "max": null}),
                    json!({"name": "items"}),
                    json!({"min": 1}),
                    json!({"name": "items", "min": -1}),
                    json!({"name": "items", "min": 1, "max": -1}),
                    json!({"name": "items", "min": 1, "extra": true}),
                    json!([]),
                ],
            ),
            (
                "captured_fields_match",
                vec![
                    json!({"name": "items", "expect": [{"field": "sku", "equals": "A1"}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": null}], "min_rows": 0, "max_rows": null}),
                    json!({"name": "items", "expect": [{"field": "sku", "fallback_field": "id", "contains": "A"}], "max_rows": 5}),
                    json!({"name": "items", "expect": [{"field": "sku", "matches": "^a"}]}),
                    json!({"name": "items", "expect": []}),
                    json!({"name": "items", "expect": [{"field": "sku"}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": 1, "contains": "1"}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": 1, "fallback_field": null}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "contains": null}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "matches": null}]}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": 1}], "min_rows": null}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": 1}], "max_rows": -1}),
                    json!({"name": "items", "expect": [{"field": "sku", "equals": 1}], "extra": 1}),
                ],
            ),
            (
                "captured_files_match",
                vec![
                    json!({"name": "files", "expect": [{"path": "a.txt", "exists": true}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "sha256": valid_sha}]}),
                    json!({"name": "files", "expect": [{"path": "a.json", "pointer": "", "equals": null}]}),
                    json!({"name": "files", "expect": [{"path": "a.json", "pointer": "/a~0b~1c", "contains": "x"}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "matches": "^x"}]}),
                    json!({"name": "files", "expect": []}),
                    json!({"name": "files", "expect": [{"path": "", "exists": true}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt"}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "exists": true, "equals": "x"}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "sha256": "abc"}]}),
                    json!({"name": "files", "expect": [{"path": "a.json", "pointer": "no-slash", "equals": 1}]}),
                    json!({"name": "files", "expect": [{"path": "a.json", "pointer": "/~2", "equals": 1}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "pointer": null, "exists": true}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "exists": null}]}),
                    json!({"name": "files", "expect": [{"path": "a.txt", "exists": true, "extra": 1}]}),
                    json!({"expect": [{"path": "a.txt", "exists": true}]}),
                ],
            ),
            (
                "crew_spec_match",
                vec![
                    json!({}),
                    json!({"present": [{"capture": "agents", "min": 1, "max": 2, "category": "a"}]}),
                    json!({"rows": [{"capture": "agents", "key": "id", "id": "a", "expect": [{"field": "name", "equals": null}]}]}),
                    json!({"links": [{"capture": "a", "key": "k", "id": "1", "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"links": [{"capture": "a", "source_match": {"field": "name", "contains": "x"}, "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"agents": {"agents": "a", "contexts": "c", "tools": "t", "expect": [{"agent_did": "did:x", "datastore": {"surfaces": "s", "create": ["A"], "query": ["B"]}}]}}),
                    json!({"templates": [{"capture": "t", "key": "k", "id": "i", "fields": ["f"], "allowed": ["a"]}]}),
                    json!({"continuation": {"max": 1}}),
                    json!({"receipt": {"capture": "r", "fields": ["f"], "ids": ["i"]}}),
                    json!({"continuation": {"max": 0}}),
                    json!({"continuation": null}),
                    json!({"agents": null}),
                    json!({"receipt": null}),
                    json!({"present": [{"capture": "a", "min": null}]}),
                    json!({"present": [{"capture": "a", "min": -1}]}),
                    json!({"rows": [{"capture": "a", "key": "k", "id": "1", "category": null}]}),
                    json!({"rows": [{"capture": "a", "key": "k", "id": "1", "expect": [{"field": "f", "contains": null}]}]}),
                    json!({"links": [{"capture": "a", "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"links": [{"capture": "a", "key": "k", "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"links": [{"capture": "a", "key": "k", "id": "1", "source_match": {"field": "x"}, "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"links": [{"capture": "a", "source_match": null, "field": "f", "target_capture": "b", "target_key": "t"}]}),
                    json!({"agents": {"agents": "a", "contexts": "c", "tools": "t", "expect": [{"agent_did": "did:x", "datastore": null}]}}),
                    json!({"agents": {"agents": "a", "contexts": "c", "tools": "t", "expect": [{"agent_did": "did:x", "datastore": {"surfaces": "s", "create": [], "query": [], "lookup_by": null}}]}}),
                    json!({"extra": 1}),
                ],
            ),
            (
                "final_message_matches",
                vec![
                    json!({"any": ["a"]}),
                    json!({"all": ["a", {"matches": "b+"}]}),
                    json!({"any": [], "all": ["a"]}),
                    json!({}),
                    json!({"any": []}),
                    json!({"any": [], "all": []}),
                    json!({"all": [{"regex": "b"}]}),
                    json!({"all": [{"matches": "b", "extra": 1}]}),
                    json!({"all": ["a"], "extra": 1}),
                    json!({"all": null}),
                ],
            ),
            (
                "handoff_delivery",
                vec![
                    json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t"}),
                    json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t", "sources": ["s"], "goals": "g", "runtime": "rt"}),
                    json!({"requests": "r", "fires": "f", "outcomes": "o"}),
                    json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t", "goals": null}),
                    json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t", "runtime": null}),
                    json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t", "extra": 1}),
                ],
            ),
            (
                "schema_matches",
                vec![
                    json!({"name": "schema", "sdl": "type A { x: String }"}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "exact_nullability": true, "policy": {"A": {"resource": "a", "id": "p1"}}, "view": {"V": {"materialized": false, "source_collection": "A", "has_lens": true, "forbid_policy": true}}, "migration": {"A": {"has_transform": false}}}),
                    json!({"name": "", "sdl": "type A { x: String }"}),
                    json!({"name": "schema", "sdl": ""}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "policy": {"A": {"resource": ""}}}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "policy": {"A": {"id": null}}}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "view": {"V": {"source_collection": ""}}}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "view": {"V": {"materialized": null}}}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "migration": {"A": {"has_transform": null}}}),
                    json!({"name": "schema", "sdl": "type A { x: String }", "extra": 1}),
                ],
            ),
            (
                "tool_calls_expected",
                vec![
                    json!({"config_read_only": true}),
                    json!({"required": ["a"], "forbidden": [], "max_calls": 3, "route_reason": "asked"}),
                    json!({"max_calls": 0}),
                    json!({"required": [], "forbidden": ["rm"]}),
                    json!({"allowed_argv": {"config": [["get"], ["list"]]}}),
                    json!({}),
                    json!({"config_read_only": false}),
                    json!({"required": []}),
                    json!({"max_calls": null}),
                    json!({"max_calls": -1}),
                    json!({"required": ["a"], "route_reason": "   "}),
                    json!({"required": ["a"], "route_reason": "\u{feff}"}),
                    json!({"required": ["a"], "route_reason": "\u{3000}"}),
                    json!({"required": ["a"], "route_reason": "\u{2028}"}),
                    json!({"required": ["a"], "route_reason": "\u{0085}"}),
                    json!({"required": ["a"], "route_reason": "\u{202f}"}),
                    json!({"required": ["a"], "route_reason": null}),
                    json!([["a"]]),
                    json!({"allowed_argv": {}}),
                    json!({"allowed_argv": {"config": []}}),
                    json!({"allowed_argv": {"config": [[]]}}),
                    json!({"required": ["a"], "extra": 1}),
                ],
            ),
            (
                "tool_result_matches",
                vec![
                    json!({"expect": [{"field": "ok", "equals": true}]}),
                    json!({"expect": [{"field": "ok", "equals": null}]}),
                    json!({"expect": [{"field": "ok", "fallback_field": "f", "contains": "a"}]}),
                    json!({"expect": [["ok", null, true]]}),
                    json!({"expect": []}),
                    json!({"expect": [{"field": "ok"}]}),
                    json!({"expect": [{"field": "ok", "equals": 1, "matches": "1"}]}),
                    json!({"expect": [{"field": "ok", "contains": null}]}),
                    json!({"expect": [{"field": "ok", "equals": 1}], "extra": 1}),
                    json!({}),
                ],
            ),
        ];

        let mut covered: Vec<&str> = cases.iter().map(|(name, _)| *name).collect();
        covered.sort_unstable();
        assert_eq!(covered, registry.names());

        for (name, inputs) in cases {
            let check = registry.get(name).expect(name);
            let validator = jsonschema::validator_for(&check.describe().params_schema).unwrap();
            for input in inputs {
                let schema_valid = validator.is_valid(input);
                let problems = check.validate_params(input);
                assert_eq!(
                    problems.is_empty(),
                    schema_valid,
                    "check {name} disagreed on {input}: schema_valid={schema_valid}, problems={problems:?}"
                );
            }
        }

        for (name, edge_inputs) in [
            (
                "captured_rows_count",
                vec![
                    json!(["items", 1]),
                    json!({"name": "items", "min": 1.0}),
                    json!({"name": "items", "min": 1.5}),
                ],
            ),
            ("handoff_delivery", vec![json!(["r", "f", "o", "t"])]),
            ("final_message_matches", vec![json!({"all": [["b+"]]})]),
            (
                "schema_matches",
                vec![json!({"name": "s", "sdl": "x", "policy": {"A": []}})],
            ),
            (
                "captured_fields_match",
                vec![json!({"name": "i", "expect": [["sku", null, 1, "x"]]})],
            ),
            (
                "captured_files_match",
                vec![json!({"name": "f", "expect": [["a.txt", null, true]]})],
            ),
            ("crew_spec_match", vec![json!({"present": [["cap"]]})]),
        ] {
            let check = registry.get(name).expect(name);
            let validator = jsonschema::validator_for(&check.describe().params_schema).unwrap();
            for input in &edge_inputs {
                assert_eq!(
                    check.validate_params(input).is_empty(),
                    validator.is_valid(input),
                    "edge case disagreement on {name} for {input}"
                );
            }
        }

        for (bad_schema, sample) in [
            (json!({"type": "object", "maximum": 5}), json!({})),
            (json!({"not": {"maximum": 5}}), json!(1)),
            (
                json!({"oneOf": [{"type": "string"}, {"type": "string", "maximum": 5}]}),
                json!("ok"),
            ),
            (
                json!({"type": "object", "properties": {"a": {"maximum": 5}}}),
                json!({}),
            ),
        ] {
            let errors = params_schema::validate(&bad_schema, &sample);
            assert!(
                !errors.is_empty(),
                "unsupported schema {bad_schema} must fail closed on {sample}"
            );
        }
    }

    #[test]
    fn validate_params_matches_jsonschema_under_proptest_mutations() {
        use proptest::prelude::*;

        let registry = CheckRegistry::builtin();
        let valid_sha = "0123456789abcdef".repeat(4);
        let seeds: Vec<(&str, Value)> = vec![
            (
                "captured_rows_count",
                json!({"name": "items", "min": 1, "max": 3}),
            ),
            (
                "captured_fields_match",
                json!({"name": "items", "expect": [{"field": "sku", "equals": "A1"}], "min_rows": 1, "max_rows": 2}),
            ),
            (
                "captured_files_match",
                json!({"name": "files", "expect": [{"path": "a.txt", "sha256": valid_sha}, {"path": "b.json", "pointer": "/a~0b", "contains": "x"}]}),
            ),
            (
                "crew_spec_match",
                json!({
                    "present": [{"capture": "a", "min": 1}],
                    "rows": [{"capture": "a", "key": "k", "id": "1", "expect": [{"field": "x", "equals": 1}]}],
                    "links": [{"capture": "a", "key": "k", "id": "1", "field": "f", "target_capture": "b", "target_key": "t"}],
                    "continuation": {"max": 2},
                    "receipt": {"capture": "r", "fields": ["f"], "ids": ["i"]}
                }),
            ),
            (
                "final_message_matches",
                json!({"any": ["hello"], "all": [{"matches": "a+"}]}),
            ),
            (
                "handoff_delivery",
                json!({"requests": "r", "fires": "f", "outcomes": "o", "triggers": "t", "sources": ["s"], "goals": "g"}),
            ),
            (
                "schema_matches",
                json!({"name": "s", "sdl": "type A { x: String }", "policy": {"A": {"resource": "a"}}, "view": {"V": {"materialized": false}}, "migration": {"A": {"has_transform": true}}}),
            ),
            (
                "tool_calls_expected",
                json!({"required": ["a"], "max_calls": 2, "allowed_argv": {"config": [["list"]]}, "route_reason": "why"}),
            ),
            (
                "tool_result_matches",
                json!({"expect": [{"field": "ok", "equals": true}]}),
            ),
        ];

        fn mutate(value: &Value, op: u8, path_choice: usize) -> Value {
            match (value, op % 10) {
                (Value::Object(map), 0) => Value::Array(map.values().cloned().collect()),
                (Value::Object(map), 1) => {
                    let mut next = map.clone();
                    if let Some(key) = next.keys().nth(path_choice % next.len().max(1)).cloned() {
                        next.remove(&key);
                    }
                    Value::Object(next)
                }
                (Value::Object(map), 2) => {
                    let mut next = map.clone();
                    next.insert("unexpected_extra".to_owned(), json!(1));
                    Value::Object(next)
                }
                (Value::Object(map), 3) => {
                    let mut next = map.clone();
                    if let Some(key) = next.keys().nth(path_choice % next.len().max(1)).cloned() {
                        next.insert(key, Value::Null);
                    }
                    Value::Object(next)
                }
                (Value::Object(map), 4) => {
                    let mut next = map.clone();
                    if let Some(key) = next.keys().nth(path_choice % next.len().max(1)).cloned() {
                        let mutated = mutate(&next[&key], op.wrapping_add(3), path_choice / 2);
                        next.insert(key, mutated);
                    }
                    Value::Object(next)
                }
                (Value::Array(items), 5) => {
                    if items.is_empty() {
                        json!([])
                    } else {
                        let mut next = items.clone();
                        let idx = path_choice % next.len();
                        next[idx] = mutate(&next[idx], op.wrapping_add(1), path_choice / 2);
                        Value::Array(next)
                    }
                }
                (Value::Array(_), 6) => json!([]),
                (Value::Number(num), 7) => num
                    .as_f64()
                    .map(|f| json!(f + 0.5))
                    .unwrap_or_else(|| json!(-1)),
                (Value::Number(_), 8) => json!(-1),
                (Value::String(_), 9) => match path_choice % 4 {
                    0 => json!(""),
                    1 => json!("   "),
                    2 => json!("\u{feff}"),
                    _ => json!("\u{3000}"),
                },
                (_, 7) => json!(1.0),
                (_, 8) => Value::Null,
                _ => value.clone(),
            }
        }

        let mut runner =
            proptest::test_runner::TestRunner::new(proptest::test_runner::Config::with_cases(64));
        for (name, seed) in &seeds {
            let check = registry.get(name).expect(name);
            let validator = jsonschema::validator_for(&check.describe().params_schema).unwrap();
            let strategy = (any::<u8>(), any::<usize>(), any::<u8>(), any::<usize>());
            runner
                .run(&strategy, |(op1, path1, op2, path2)| {
                    let first = mutate(seed, op1, path1);
                    let candidate = mutate(&first, op2, path2);
                    let expected = validator.is_valid(&candidate);
                    let actual = check.validate_params(&candidate).is_empty();
                    prop_assert_eq!(
                        actual,
                        expected,
                        "proptest mismatch for {} on {}",
                        name,
                        candidate
                    );
                    Ok(())
                })
                .unwrap();
        }
    }
}
