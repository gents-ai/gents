use std::collections::BTreeSet;

use gents_documents::{EvalCapture, EvalCase, EvalCheckRef, EvalStage};
use gents_pack::pack::core_packs::StarterBundle;
use gents_pack::pack::AGENT_SLOT_REFERENCE_PREFIX;
use gents_protocol::tool_names::{
    AGENT_TOOL_NAMES, META_TOOL_NAMES, NATIVE_TOOL_NAMES, PROCESS_TOOL_NAMES,
    SELF_CONFIG_TOOL_NAMES,
};
use gents_store::collection::Collection;
use serde_json::Value;

use super::load::{Loaded, Suite};
use super::suite_file::{ENGINEER_CONTEXT_ID, ENGINEER_SLOT, ENGINEER_TOOLS_ID};
use super::Problems;

const MAX_PROMPT_CHARS: usize = 300;
const CALLING_WORDS: [&str; 12] = [
    "call", "calls", "calling", "use", "uses", "using", "via", "with", "through", "invoke",
    "invokes", "invoking",
];
const TOOL_WORDS: [&str; 4] = ["tool", "tools", "call", "calls"];

pub(super) fn known_tools(suites: &[Suite]) -> BTreeSet<String> {
    let mut tools: BTreeSet<String> = NATIVE_TOOL_NAMES
        .iter()
        .chain(&AGENT_TOOL_NAMES)
        .chain(&PROCESS_TOOL_NAMES)
        .chain(&META_TOOL_NAMES)
        .chain(&SELF_CONFIG_TOOL_NAMES)
        .map(|name| (*name).to_owned())
        .collect();
    for pack in StarterBundle::embedded().packs() {
        tools.extend(pack.plugins.iter().map(|name| (*name).to_owned()));
    }
    let checks = suites
        .iter()
        .filter_map(|suite| suite.loaded.as_ref())
        .flat_map(|loaded| &loaded.definition.cases)
        .flat_map(|case| &case.stages)
        .flat_map(|stage| &stage.checks)
        .filter(|check| check.check == "tool_calls_expected");
    for check in checks {
        let params = &check.params;
        tools.extend(
            array(&params["required"])
                .chain(array(&params["forbidden"]))
                .filter_map(|tool| tool.as_str().map(str::to_owned)),
        );
        tools.extend(
            params["allowed_argv"]
                .as_object()
                .into_iter()
                .flat_map(|argv| argv.keys().cloned()),
        );
    }
    tools
}

pub(super) fn check(
    suite: &Suite,
    loaded: &Loaded,
    tools: &BTreeSet<String>,
    problems: &mut Problems,
) {
    for case in &loaded.definition.cases {
        let at = suite.case_at(loaded, &case.case_id);
        for (rule, detail) in findings(case, tools) {
            problems.rule(rule, &at, detail);
        }
    }
}

fn findings(case: &EvalCase, tools: &BTreeSet<String>) -> BTreeSet<(u8, String)> {
    let mut found = BTreeSet::new();
    for stage in &case.stages {
        let mut add = |rule: u8, detail: String| {
            found.insert((rule, format!("stage {}: {detail}", stage.stage_id)));
        };
        for check in &stage.checks {
            for field in engineer_pins(check) {
                add(
                    1,
                    format!(
                        "{} pins the Engineer's {field} to an exact value",
                        check.check
                    ),
                );
            }
            for route in routes(check) {
                add(
                    3,
                    format!("{route}; a route the prompt itself asks for takes a route_reason"),
                );
            }
        }
        let continuation = stage
            .continuation
            .as_ref()
            .map(|continuation| ("continuation prompt", continuation.prompt.as_str()));
        for (what, prompt) in std::iter::once(("prompt", stage.prompt.as_str())).chain(continuation)
        {
            if prompt.chars().count() > MAX_PROMPT_CHARS {
                add(2, format!("{what} over {MAX_PROMPT_CHARS} characters"));
            }
            for tool in tools.iter().filter(|tool| names_tool(prompt, tool)) {
                add(2, format!("{what} names the tool {tool}"));
            }
        }
    }
    if let Some(stage) = unexercised(case) {
        found.insert((
            4,
            format!(
                "stage {}: builds and no later stage exercises it",
                stage.stage_id
            ),
        ));
    }
    found
}

fn engineer_pins(check: &EvalCheckRef) -> BTreeSet<&'static str> {
    let mut pinned = BTreeSet::new();
    if check.check != "crew_spec_match" {
        return pinned;
    }
    let engineer = format!("{AGENT_SLOT_REFERENCE_PREFIX}{ENGINEER_SLOT}");
    let params = &check.params;
    for spec in array(&params["agents"]["expect"])
        .filter(|spec| spec["agent_did"].as_str() == Some(engineer.as_str()))
    {
        pinned.extend(exact_fields(&spec["context"]).chain(exact_fields(&spec["tools"])));
    }
    for row in array(&params["rows"]).chain(array(&params["links"])) {
        let id = row["id"].as_str();
        let engineer = match row["key"].as_str() {
            Some("context_id") => id == Some(ENGINEER_CONTEXT_ID),
            Some("tools_id") => id == Some(ENGINEER_TOOLS_ID),
            _ => false,
        };
        if engineer {
            pinned.extend(exact_fields(&row["expect"]));
        }
    }
    pinned
}

fn exact_fields(expectations: &Value) -> impl Iterator<Item = &'static str> + '_ {
    array(expectations)
        .filter(|expectation| expectation.get("equals").is_some())
        .filter_map(|expectation| match expectation["field"].as_str() {
            Some("system_prompt") => Some("system_prompt"),
            Some("self_config.self_config_categories") => Some("self_config_categories"),
            _ => None,
        })
}

fn names_tool(prompt: &str, tool: &str) -> bool {
    let identifier = |c: char| c.is_alphanumeric() || c == '_';
    prompt.match_indices(tool).any(|(start, _)| {
        let before = &prompt[..start];
        let after = &prompt[start + tool.len()..];
        let mut next = after.chars();
        let in_path = match next.next() {
            Some('/' | '-') => true,
            Some('.') => next.next().is_some_and(char::is_alphanumeric),
            _ => false,
        } || before.ends_with(['/', '-']);
        if in_path
            || before.chars().next_back().is_some_and(identifier)
            || after.chars().next().is_some_and(identifier)
        {
            return false;
        }
        before.ends_with('`')
            || first_word(after).is_some_and(|word| TOOL_WORDS.contains(&word.as_str()))
            || last_word(before).is_some_and(|word| CALLING_WORDS.contains(&word.as_str()))
            || tool.contains('_')
    })
}

fn first_word(text: &str) -> Option<String> {
    let rest = text.strip_prefix(char::is_whitespace)?.trim_start();
    let word: String = rest.chars().take_while(|c| c.is_alphabetic()).collect();
    (!word.is_empty()).then(|| word.to_lowercase())
}

fn last_word(text: &str) -> Option<String> {
    let rest = text.strip_suffix(char::is_whitespace)?.trim_end();
    let start = rest
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map(|(index, _)| index)?;
    Some(rest[start..].to_lowercase())
}

fn routes(check: &EvalCheckRef) -> Vec<String> {
    let params = &check.params;
    let reasoned = params["route_reason"]
        .as_str()
        .is_some_and(|reason| !reason.trim().is_empty());
    if check.check != "tool_calls_expected" || reasoned {
        return Vec::new();
    }
    let mut routes: Vec<String> = array(&params["required"])
        .filter_map(Value::as_str)
        .map(|tool| format!("requires {tool}"))
        .chain(
            array(&params["forbidden"])
                .filter_map(Value::as_str)
                .map(|tool| format!("forbids {tool}")),
        )
        .chain(
            params["allowed_argv"]
                .as_object()
                .into_iter()
                .flat_map(|argv| argv.keys())
                .map(|tool| format!("limits {tool} arguments with allowed_argv")),
        )
        .collect();
    if !params["max_calls"].is_null() {
        routes.push("caps its tool calls with max_calls".into());
    }
    routes
}

fn unexercised(case: &EvalCase) -> Option<&EvalStage> {
    let built = case.stages.iter().position(|stage| {
        stage
            .checks
            .iter()
            .any(|check| grades_configuration(stage, check))
    })?;
    let stage = &case.stages[built];
    let exercised = stage
        .checks
        .iter()
        .any(|check| grades_a_run_in_place(stage, check))
        || case.stages[built + 1..]
            .iter()
            .any(|stage| stage.checks.iter().any(|check| grades_a_run(stage, check)));
    (!exercised).then_some(stage)
}

fn grades_a_run_in_place(stage: &EvalStage, check: &EvalCheckRef) -> bool {
    !matches!(
        check.check.as_str(),
        "final_message_matches" | "captured_files_match"
    ) && !grades_absence(check)
        && grades_a_run(stage, check)
}

fn grades_configuration(stage: &EvalStage, check: &EvalCheckRef) -> bool {
    match check.check.as_str() {
        "schema_matches" => true,
        "crew_spec_match" => {
            !grades_absence(check) && read_captures(stage, check).any(is_configuration)
        }
        _ => false,
    }
}

fn grades_absence(check: &EvalCheckRef) -> bool {
    let params = &check.params;
    match check.check.as_str() {
        "crew_spec_match" => {
            params
                .as_object()
                .is_some_and(|object| object.keys().all(|key| key == "present"))
                && array(&params["present"]).all(|entry| entry["max"] == 0)
        }
        "captured_rows_count" => params["max"] == 0,
        _ => false,
    }
}

fn grades_a_run(stage: &EvalStage, check: &EvalCheckRef) -> bool {
    match check.check.as_str() {
        "final_message_matches"
        | "tool_result_matches"
        | "handoff_delivery"
        | "captured_files_match" => true,
        "captured_rows_count" | "captured_fields_match" | "crew_spec_match" => {
            read_captures(stage, check).any(|capture| {
                matches!(
                    capture,
                    EvalCapture::Documents { .. } | EvalCapture::Runs { .. }
                ) && !is_configuration(capture)
            })
        }
        _ => false,
    }
}

fn read_captures<'a>(
    stage: &'a EvalStage,
    check: &EvalCheckRef,
) -> impl Iterator<Item = &'a EvalCapture> {
    let named: BTreeSet<String> = strings(&check.params).map(str::to_owned).collect();
    stage
        .capture
        .iter()
        .filter(move |capture| named.contains(capture.name()))
}

fn is_configuration(capture: &EvalCapture) -> bool {
    match capture {
        EvalCapture::Schema { .. } => true,
        EvalCapture::Documents { collection, .. } => Collection::ALL
            .iter()
            .any(|known| known.graphql_type() == collection),
        EvalCapture::File { .. } | EvalCapture::Runs { .. } => false,
    }
}

pub(super) fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn strings(value: &Value) -> Box<dyn Iterator<Item = &str> + '_> {
    match value {
        Value::String(text) => Box::new(std::iter::once(text.as_str())),
        Value::Array(items) => Box::new(items.iter().flat_map(strings)),
        Value::Object(object) => Box::new(object.values().flat_map(strings)),
        _ => Box::new(std::iter::empty()),
    }
}
