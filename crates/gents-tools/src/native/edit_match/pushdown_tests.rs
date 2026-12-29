use crate::native::edit_match::{
    decide_batch, match_edit, render_diff, BatchOutcome, EditMatch, EditRequest, MatchMode,
    Refusal, Splice, Strategy,
};

fn ladder_req<'a>(old: &'a str, new: &'a str, replace_all: bool) -> EditRequest<'a> {
    EditRequest {
        old_text: old,
        new_text: new,
        replace_all,
        match_mode: MatchMode::Ladder,
    }
}

fn splices(edit: &EditMatch) -> &[Splice] {
    match edit {
        EditMatch::Matched { splices, .. } => splices,
        other => panic!("expected a match, got {other:?}"),
    }
}

fn applied(content: &str, req: &EditRequest<'_>) -> (Strategy, usize, String) {
    let matched = match_edit(content, req);
    let EditMatch::Matched {
        strategy,
        ref splices,
    } = matched
    else {
        panic!("expected a match, got {matched:?}");
    };
    let replacements = splices.len();
    match decide_batch(content, &[matched]) {
        BatchOutcome::Applied { result, .. } => (strategy, replacements, result),
        other => panic!("expected applied, got {other:?}"),
    }
}

#[test]
fn edit_match_exact_priority_is_never_shadowed() {
    let content = "target: 1\n  target: 1  \nend\n";
    let (strategy, _, result) = applied(content, &ladder_req("target: 1\n", "hit: 2\n", false));
    assert_eq!(strategy, Strategy::Exact);
    assert_eq!(result, "hit: 2\n  target: 1  \nend\n");
}

#[test]
fn edit_match_ladder_fires_at_the_strictest_matching_rung() {
    let cases = [
        ("let x = 1;\n", "let x = 1;", Strategy::Exact),
        ("let x = 1;\n", "let x = 1;   ", Strategy::TrailingWs),
        ("  let x = 1;\n", "        let x = 1;", Strategy::Trim),
        ("say \u{201C}hi\u{201D}\n", "say \"hi\"", Strategy::Unicode),
    ];
    for (content, pattern, expected) in cases {
        let (strategy, _, _) = applied(content, &ladder_req(pattern, "REPLACED", false));
        assert_eq!(
            strategy, expected,
            "content {content:?} pattern {pattern:?}"
        );
    }
}

#[test]
fn edit_match_ambiguity_gate_requires_unique_or_replace_all() {
    let content = "dup\nmiddle\ndup\n";
    match match_edit(content, &ladder_req("dup", "x", false)) {
        EditMatch::Ambiguous { count, .. } => assert_eq!(count, 2),
        other => panic!("E4 violated: {other:?}"),
    }
    let (_, replacements, result) = applied(content, &ladder_req("dup", "x", true));
    assert_eq!(replacements, 2);
    assert_eq!(result, "x\nmiddle\nx\n");
}

#[test]
fn edit_match_decision_is_pure_and_deterministic() {
    let content = "a\nvalue = 1\nz\n";
    let req = ladder_req("value = 1", "value = 2", false);
    assert_eq!(
        match_edit(content, &req),
        match_edit(content, &req),
        "match_edit must be deterministic"
    );
    let (_, _, result) = applied(content, &req);
    assert_eq!(result, "a\nvalue = 2\nz\n");
}

#[test]
fn edit_match_noop_is_reported_not_applied() {
    let content = "same\n";
    let matched = match_edit(content, &ladder_req("same", "same", false));
    assert!(
        matches!(
            matched,
            EditMatch::Matched {
                strategy: Strategy::Exact,
                ..
            }
        ),
        "{matched:?}"
    );
    assert_eq!(
        decide_batch(content, &[matched]),
        BatchOutcome::Refused {
            refusals: vec![Refusal::Noop { index: 0 }]
        },
        "E8 violated"
    );
}

#[test]
fn edit_match_mixed_noop_and_real_skips_noop_and_applies_real() {
    let content = "alpha\nbeta\ngamma\n";
    let real = match_edit(content, &ladder_req("alpha", "ALPHA", false));
    let noop = match_edit(content, &ladder_req("beta", "beta", false));
    assert_eq!(
        decide_batch(content, &[real, noop]),
        BatchOutcome::Applied {
            result: "ALPHA\nbeta\ngamma\n".to_owned(),
            skipped_noops: vec![1],
        }
    );
}

#[test]
fn edit_match_overlapping_windows_apply_disjoint_selection() {
    let content = "a \na \na ";
    let (_, replacements, result) = applied(content, &ladder_req("a\na", "", true));
    assert_eq!(replacements, 1);
    assert_eq!(result, "\na ");
}

#[test]
fn edit_match_removed_lines_take_one_separator_each() {
    let cases = [
        ("a\nx  \nb", "a\nb"),
        ("a\nx  ", "a"),
        ("a\nx  \nx  ", "a"),
        ("x  \nx  ", ""),
        ("x  \nx  \n", ""),
        ("a\nx \nb\nx ", "a\nb"),
    ];
    for (content, expected) in cases {
        let (strategy, _, result) = applied(content, &ladder_req("x\n", "", true));
        assert_eq!(strategy, Strategy::TrailingWs, "{content:?}");
        assert_eq!(result, expected, "{content:?}");
    }
}

#[test]
fn edit_match_near_miss_is_diagnosed_never_applied() {
    let content = "max_turns: 20\n";
    match match_edit(
        content,
        &ladder_req("max_turns: 21", "max_turns: 250", false),
    ) {
        EditMatch::NotFound { closest: Some(c) } => {
            assert_eq!(c.line, 1);
            assert!(c.similarity_pct < 100);
        }
        other => panic!("near-miss must be NotFound with diagnostics: {other:?}"),
    }
}

#[test]
fn edit_match_relaxed_rung_hits_respect_the_ambiguity_gate() {
    let content = "  let x = 1;\n  let x = 1;\n";
    match match_edit(content, &ladder_req("        let x = 1;", "hit", false)) {
        EditMatch::Ambiguous { count, .. } => assert_eq!(count, 2),
        other => panic!("relaxed rung must be gated by ambiguity: {other:?}"),
    }
}

#[test]
fn edit_match_merge_tail_splice_touches_the_next_line() {
    let content = "a\n  b  \nc\nd\n";
    let first = match_edit(content, &ladder_req("  b\n", "B", false));
    assert!(
        matches!(
            &first,
            EditMatch::Matched { strategy: Strategy::TrailingWs, splices }
                if splices == &[Splice { start: 2, end: 8, text: "B".to_owned() }]
        ),
        "{first:?}"
    );
    let second = match_edit(content, &ladder_req("c", "C", false));
    assert!(matches!(decide_batch(content, &[first, second]),
        BatchOutcome::Applied { result, .. } if result == "a\nBC\nd\n"));
}

#[test]
fn render_diff_gives_distant_changes_separate_hunks() {
    let original = (1..=40)
        .map(|n| format!("line {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let result = original
        .replace("line 03", "LINE 03")
        .replace("line 38", "LINE 38");
    let first = match_edit(&original, &ladder_req("line 03", "LINE 03", false));
    let second = match_edit(&original, &ladder_req("line 38", "LINE 38", false));
    let splices: Vec<&Splice> = splices(&first).iter().chain(splices(&second)).collect();
    let diff = render_diff(&original, &result, &splices);
    assert_eq!(diff.matches("@@ line").count(), 2, "{diff}");
    assert!(!diff.contains("line 20"), "{diff}");
}
