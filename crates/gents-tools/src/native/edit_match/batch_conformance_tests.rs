use gents_lean_vocab::families::edit_batch_decide::{BatchOutput, EditCase, RefusalCase};

use crate::native::edit_match::{decide_batch, BatchOutcome, EditMatch, Refusal, Splice, Strategy};

fn edit_match(edit: &EditCase) -> EditMatch {
    if !edit.matched {
        return EditMatch::NotFound { closest: None };
    }
    EditMatch::Matched {
        strategy: Strategy::Exact,
        splices: edit
            .splices
            .iter()
            .map(|splice| Splice {
                start: splice.start as usize,
                end: splice.stop as usize,
                text: splice.text.clone(),
            })
            .collect(),
    }
}

fn refusal_case(refusal: Refusal) -> RefusalCase<String> {
    let (kind, first, second) = match refusal {
        Refusal::Failed { index } => ("failed", Some(index), None),
        Refusal::Noop { index } => ("noop", Some(index), None),
        Refusal::Overlap { first, second } => ("overlap", Some(first), Some(second)),
        Refusal::Unchanged => ("unchanged", None, None),
    };
    RefusalCase {
        kind: kind.to_owned(),
        first: first.map(|index| index as u64),
        second: second.map(|index| index as u64),
    }
}

#[test]
fn edit_batch_decisions_match_the_lean_model() {
    gents_lean_vocab::families::edit_batch_decide::replay::<String>(|input| {
        let edits: Vec<EditMatch> = input.edits.iter().map(edit_match).collect();
        match decide_batch(&input.doc, &edits) {
            BatchOutcome::Applied {
                result,
                skipped_noops,
            } => BatchOutput {
                applied: Some(result),
                skipped_noops: skipped_noops.into_iter().map(|i| i as u64).collect(),
                refusals: Vec::new(),
            },
            BatchOutcome::Refused { refusals } => BatchOutput {
                applied: None,
                skipped_noops: Vec::new(),
                refusals: refusals.into_iter().map(refusal_case).collect(),
            },
        }
    });
}
