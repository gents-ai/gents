use super::*;

#[test]
fn original_task_section_matches_the_executed_model() {
    gents_lean_vocab::families::compaction_checkpoint_original_task_section::replay(|i| {
        original_task_section(&i.task, i.task_tokens as usize, i.budget as usize)
    });
}

#[test]
fn a_long_summary_never_cuts_the_original_task() {
    let task = "Fix the flaky compaction test, then report what is unverified.";
    let section = original_task_section(task, 12, 48).expect("the task fits");
    let summary = "progress line\n".repeat(10_000);
    let bounded = crate::compaction::bounded_summary(summary.clone());
    assert!(bounded.len() < summary.len());
    assert_eq!(
        checkpoint_text(summary.clone(), Some(&section)),
        format!("{bounded}\n\n## Original task\n\n{task}")
    );
    assert_eq!(checkpoint_text(summary, None), bounded);
}

#[test]
fn a_task_estimate_near_the_integer_limit_does_not_fit() {
    assert_eq!(
        original_task_section("task", usize::MAX / 2, usize::MAX),
        None
    );
}

#[test]
fn active_summary_ranges_match_executed_model() {
    gents_lean_vocab::families::compaction_checkpoint_active_summaries::replay(|entries| {
        active_summaries(entries).to_vec()
    });
}

#[test]
fn checkpoint_wire_fallback_matches_executed_model() {
    gents_lean_vocab::families::compaction_checkpoint_fallback_checkpoint::replay(|i| {
        parse_fallback_checkpoint(&i.raw)
            .ok()
            .map(|checkpoint| gents_lean_vocab::family::recode(&checkpoint))
    });
}

#[test]
fn checkpoint_wire_schema_owns_the_list_field_inventory() {
    let schema = schemars::schema_for!(ContinuationCheckpoint);
    let lists = schema.as_value()["properties"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, value)| value["type"] == "array" && value["items"]["type"] == "string")
        .map(|(name, _)| name.as_str().to_owned())
        .collect::<std::collections::BTreeSet<_>>();
    gents_lean_vocab::families::compaction_checkpoint_list_fields::replay(|i| {
        gents_lean_vocab::families::compaction_checkpoint_list_fields::ListFieldOutput {
            listed: lists.contains(i.name.as_str()),
            inventory: lists.iter().cloned().collect(),
        }
    });
    assert_eq!(schema.as_value()["additionalProperties"], false);
}

#[test]
fn checkpoint_wire_fallback_prompt_carries_the_canonical_schema() {
    let prompt = compaction_json_fallback_prompt();
    assert!(prompt.contains(
        &schemars::schema_for!(ContinuationCheckpoint)
            .as_value()
            .to_string()
    ));
    assert!(!compaction_prompt().contains("supplied structured-output schema"));
    assert!(
        serde_json::from_str::<ContinuationCheckpoint>(
            r#"{"goal":"continue","current_work":"scalar","next_actions":["check"]}"#
        )
        .is_err(),
        "guided decoding must still require canonical list types"
    );
}

#[test]
fn committed_prebaked_schemas_match_live_schemars() {
    let dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    )
    .join("schemas");
    let expected = live_prebaked_schemas();
    gents_protocol::prebaked_schema::assert_committed_schemas_match(&dir, &expected);
    assert_eq!(
        continuation_checkpoint_schema(),
        expected["continuation_checkpoint.schema.json"]
    );
}
