use super::{decide_batch, BatchFailure, EditFailure, MatchMode, Rejection, Strategy};
use crate::native::args::FileReplacement;

fn replacement(old: &str, new: &str, replace_all: bool) -> FileReplacement {
    FileReplacement {
        old_text: old.to_owned(),
        new_text: new.to_owned(),
        replace_all,
    }
}

#[test]
fn batch_decision_follows_lean() {
    use gents_lean_vocab::families::batch_edit_decision::{replay, BatchOutput, RejectionWire};

    replay(|input| {
        let edits: Vec<_> = input
            .edits
            .iter()
            .map(|edit| FileReplacement {
                old_text: edit.old_text.clone(),
                new_text: edit.new_text.clone(),
                replace_all: edit.replace_all,
            })
            .collect();
        let (result, failures) = match decide_batch(&input.original, &edits, MatchMode::Ladder) {
            Ok(applied) => (Some(applied.result), Vec::new()),
            Err(BatchFailure::Empty) => (None, Vec::new()),
            Err(BatchFailure::Edits(failures)) => (
                None,
                failures
                    .into_iter()
                    .map(|(index, rejection)| {
                        let (reason, others) = match rejection {
                            Rejection::Match(EditFailure::NotFound { .. }) => {
                                ("not_found", Vec::new())
                            }
                            Rejection::Match(EditFailure::Ambiguous { .. }) => {
                                ("ambiguous", Vec::new())
                            }
                            Rejection::Match(EditFailure::Noop) => ("noop", Vec::new()),
                            Rejection::Match(EditFailure::InvalidRegex { .. }) => {
                                ("invalid_regex", Vec::new())
                            }
                            Rejection::Overlap(others) => ("overlap", others),
                        };
                        RejectionWire {
                            index: index as u64,
                            reason: reason.to_owned(),
                            others: others.into_iter().map(|index| index as u64).collect(),
                        }
                    })
                    .collect(),
            ),
        };
        BatchOutput { result, failures }
    });
}

#[test]
fn edit_match_exact_priority_is_never_shadowed() {
    let content = "target: 1\n  target: 1  \nend\n";
    let batch = decide_batch(
        content,
        &[replacement("target: 1\n", "hit: 2\n", false)],
        MatchMode::Ladder,
    )
    .unwrap();
    assert_eq!(batch.strategy, Some(Strategy::Exact));
    assert_eq!(batch.result, "hit: 2\n  target: 1  \nend\n");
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
        let batch = decide_batch(
            content,
            &[replacement(pattern, "REPLACED", false)],
            MatchMode::Ladder,
        )
        .unwrap();
        assert_eq!(
            batch.strategy,
            Some(expected),
            "content {content:?} pattern {pattern:?}"
        );
    }
}

#[test]
fn edit_match_overlapping_windows_apply_disjoint_selection() {
    let batch = decide_batch(
        "a \na \na ",
        &[replacement("a\na", "", true)],
        MatchMode::Ladder,
    )
    .unwrap();
    assert_eq!(batch.result, "\na ");
    assert_eq!(batch.replacements, 1);
}

#[test]
fn edit_match_near_miss_is_diagnosed_never_applied() {
    let result = decide_batch(
        "max_turns: 20\n",
        &[replacement("max_turns: 21", "max_turns: 250", false)],
        MatchMode::Ladder,
    );
    let Err(BatchFailure::Edits(failures)) = result else {
        panic!("near miss must be rejected: {result:?}");
    };
    let [(
        0,
        Rejection::Match(EditFailure::NotFound {
            closest: Some(closest),
        }),
    )] = failures.as_slice()
    else {
        panic!("expected closest match diagnostics: {failures:?}");
    };
    assert_eq!(closest.line, 1);
    assert!(closest.similarity_pct < 100);
}

#[test]
fn edit_match_relaxed_rung_hits_respect_the_ambiguity_gate() {
    let result = decide_batch(
        "  let x = 1;\n  let x = 1;\n",
        &[replacement("        let x = 1;", "hit", false)],
        MatchMode::Ladder,
    );
    let Err(BatchFailure::Edits(failures)) = result else {
        panic!("ambiguous relaxed match must be rejected: {result:?}");
    };
    assert!(matches!(
        failures.as_slice(),
        [(0, Rejection::Match(EditFailure::Ambiguous { count: 2, .. }))]
    ));
}
