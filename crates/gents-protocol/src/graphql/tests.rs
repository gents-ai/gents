use super::*;

#[test]
fn validate_graphql_filter_fragment_accepts_real_filters() {
    for filter in [
        "{}",
        r#"{ kind: { _eq: "signup" } }"#,
        r#"{ status: { _in: ["a", "b"] } }"#,
        r#"{ _and: [ { a: { _eq: 1 } }, { b: { _gt: -2.5 } } ] }"#,
        r#"{ name: { _like: "%needs \"quotes\"%" } }"#,
        r#"{ source_handoff_id: { _like: "redline-%" } }"#,
        r#"{ _and: [{ terminal_state: { _eq: "completed" } }, { source_handoff_id: { _like: "redline-%" } }] }"#,
        r#"{ _docID: { _nin: ["bae-1", "bae-2"] } }"#,
        r#"{ carrier: { name: { _eq: "Ada" } } }"#,
        r#"{ payload: { _eq: { _custom: 1 } } }"#,
        r#"{ tags: { _any: { _like: "A%" } } }"#,
        "{ enabled: { _eq: true } }",
    ] {
        assert!(
            validate_graphql_filter_fragment(filter).is_ok(),
            "{filter:?} is a legitimate filter and must pass"
        );
    }
}

#[test]
fn validate_graphql_filter_fragment_rejects_unknown_operators() {
    for filter in [
        r#"{ source_handoff_id: { _starts_with: "redline-" } }"#,
        r#"{ _and: [{ terminal_state: { _eq: "completed" } }, { source_handoff_id: { _starts_with: "redline-" } }] }"#,
        r#"{ _starts_with: "redline-" }"#,
        r#"{ tags: { _any: { _starts_with: "A" } } }"#,
        r#"{ carrier: { name: { _regex: "^A" } } }"#,
    ] {
        let error = validate_graphql_filter_fragment(filter).expect_err(&format!(
            "{filter:?} uses an unknown operator and must fail"
        ));
        assert!(
            error.to_string().contains("_like"),
            "error should guide callers to _like: {error}"
        );
    }
}

#[test]
fn graphql_filter_top_level_fields_collects_fields_through_logical_combinators() {
    let fields = graphql_filter_top_level_fields(
        r#"{ _and: [{ terminal_state: { _eq: "completed" } }, { _not: { source_handoff_id: { _like: "redline-%" } } }], carrier: { name: { _eq: "Ada" } } }"#,
    )
    .expect("valid filter");
    assert_eq!(
        fields,
        vec!["terminal_state", "source_handoff_id", "carrier"]
    );
}

#[test]
fn validate_graphql_filter_fragment_rejects_break_outs() {
    for filter in [
        r#"{} ] }, limit: 1) { _docID } Agent(filter: { _and: [ {} ] }, limit: 1) { system_prompt } PocEvent(filter: { _and: [ {}"#,
        "{ a: 1 } }",
        "{ a: 1 ]",
        "{ a: 1 }) { x } (",
        "{ a: 1 } { b: 2 }",
        "{ a: 1 } # trailing",
        "kind",
        "",
        "   ",
        r#"{ a: { _eq: "open } }"#,
        r#"{"instructions": {"_eq": "b"}}"#,
        r#"{"status": {"_eq": "open"}}"#,
        r#"{status: "open"}"#,
        r#"{status: {eq: "open"}}"#,
        r#"{_and: [{status: "open"}]}"#,
    ] {
        assert!(
            validate_graphql_filter_fragment(filter).is_err(),
            "{filter:?} must be rejected"
        );
    }

    let quoted_err = validate_graphql_filter_fragment(r#"{"status": {"_eq": "open"}}"#)
        .expect_err("JSON-quoted keys must fail")
        .to_string();
    assert!(
        quoted_err.contains("unquoted GraphQL names")
            && quoted_err.contains(r#"{status: {_eq: "open"}}"#),
        "{quoted_err}"
    );

    let bare_scalar_err = validate_graphql_filter_fragment(r#"{status: "open"}"#)
        .expect_err("bare scalar field condition must fail")
        .to_string();
    assert!(
        bare_scalar_err.contains("operator object")
            && bare_scalar_err.contains(r#"{status: {_eq: "open"}}"#),
        "{bare_scalar_err}"
    );
}

#[test]
fn graphql_input_literal_rejects_object_keys_that_are_not_graphql_names() {
    let hostile = serde_json::json!({
        "endpoint": {
            r#"x: 1 }, api_key: "leaked" }) { _docID } #"#: 1
        }
    });
    let err = graphql_input_literal(&hostile)
        .expect_err("a non-Name object key must be rejected, not spliced");
    assert!(
        err.to_string().contains("identifier"),
        "error should name the identifier rule: {err}"
    );

    let ok = serde_json::json!({ "outer": { "inner_1": "v" } });
    assert!(graphql_input_literal(&ok)
        .expect("valid Name keys render")
        .contains("inner_1: \"v\""));
}

#[test]
fn graphql_input_literal_emits_null_for_empty_array_not_bracket_literal() {
    assert_eq!(
        graphql_input_literal(&serde_json::json!([])).expect("render literal"),
        "null",
    );
    let value = serde_json::json!({
        "context_id": "c",
        "skill_ids": [],
        "target_ids": [],
    });
    let rendered = graphql_input_literal(&value).expect("render literal");
    assert!(
        rendered.contains("target_ids: null"),
        "rendered: {rendered}"
    );
    assert!(rendered.contains("skill_ids: null"), "rendered: {rendered}");
    assert!(!rendered.contains("target_ids: []"), "rendered: {rendered}");
    assert!(!rendered.contains("skill_ids: []"), "rendered: {rendered}");
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum NameOutcome {
    Accepted,
    Empty,
    BadStart,
    BadCharacter,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum CollectionOutcome {
    Accepted,
    Empty,
    BadStart,
    BadCharacter,
    ReservedPrefix,
}

fn name_outcome(name: &str) -> NameOutcome {
    match validate_graphql_name(name) {
        Ok(()) => NameOutcome::Accepted,
        Err(GraphqlError::EmptyIdentifier) => NameOutcome::Empty,
        Err(GraphqlError::IdentifierStart { .. }) => NameOutcome::BadStart,
        Err(GraphqlError::IdentifierCharacter { .. }) => NameOutcome::BadCharacter,
        Err(error) => panic!("validate_graphql_name({name:?}) returned {error}"),
    }
}

fn collection_outcome(name: &str) -> CollectionOutcome {
    match validate_collection_identifier(name) {
        Ok(()) => CollectionOutcome::Accepted,
        Err(GraphqlError::EmptyIdentifier) => CollectionOutcome::Empty,
        Err(GraphqlError::IdentifierStart { .. }) => CollectionOutcome::BadStart,
        Err(GraphqlError::IdentifierCharacter { .. }) => CollectionOutcome::BadCharacter,
        Err(GraphqlError::ReservedCollectionPrefix { .. }) => CollectionOutcome::ReservedPrefix,
        Err(error) => panic!("validate_collection_identifier({name:?}) returned {error}"),
    }
}

#[test]
fn graphql_name_rendering_matches_the_lean_model() {
    gents_lean_vocab::families::graphql_name_names::replay::<NameOutcome>(|input| {
        name_outcome(&input.value)
    });
    gents_lean_vocab::families::graphql_name_collections::replay::<CollectionOutcome>(|input| {
        collection_outcome(&input.value)
    });
    gents_lean_vocab::families::graphql_name_escapes::replay(|input| {
        escape_graphql_string(&input.value)
    });
}
