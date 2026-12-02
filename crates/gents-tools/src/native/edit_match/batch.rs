use std::ops::Range;

use rapidhash::RapidHashSet;

use super::{diff, resolve, EditFailure, MatchMode, OriginalText, Patch, Strategy};
use crate::native::args::FileReplacement;

#[derive(Debug, PartialEq, Eq)]
pub(in crate::native) struct AppliedBatch {
    pub result: String,
    pub strategy: Option<Strategy>,
    pub replacements: usize,
    pub first_changed_line: usize,
    pub diff: String,
}

#[derive(Debug, thiserror::Error)]
pub(in crate::native) enum Rejection {
    #[error(transparent)]
    Match(#[from] EditFailure),
    #[error("overlapping replacements")]
    Overlap(Vec<usize>),
}

#[derive(Debug, thiserror::Error)]
pub(in crate::native) enum BatchFailure {
    #[error("edits must contain at least one replacement")]
    Empty,
    #[error("one or more edits failed")]
    Edits(Vec<(usize, Rejection)>),
}

pub(in crate::native) fn decide_batch(
    original: &str,
    edits: &[FileReplacement],
    mode: MatchMode,
) -> Result<AppliedBatch, BatchFailure> {
    if edits.is_empty() {
        return Err(BatchFailure::Empty);
    }

    let original = OriginalText::new(original);
    let mut failures: Vec<_> = (0..edits.len()).map(|_| None).collect();
    let mut changes = Vec::new();
    let mut strategies = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        match resolve(&original.normalized, edit, mode) {
            Ok(resolved) => {
                strategies.push(resolved.strategy);
                changes.extend(resolved.patches.into_iter().map(|patch| (index, patch)));
            }
            Err(failure) => failures[index] = Some(Rejection::Match(failure)),
        }
    }

    changes.sort_unstable_by_key(|(_, patch)| (patch.range.start, patch.range.end));
    for (index, others) in conflicts(&changes, edits.len()).into_iter().enumerate() {
        if !others.is_empty() {
            failures[index] = Some(Rejection::Overlap(others));
        }
    }
    let failures: Vec<_> = failures
        .into_iter()
        .enumerate()
        .filter_map(|(index, failure)| failure.map(|failure| (index, failure)))
        .collect();
    if !failures.is_empty() {
        return Err(BatchFailure::Edits(failures));
    }

    let strategy = strategies
        .first()
        .copied()
        .filter(|first| strategies.iter().all(|strategy| strategy == first));
    Ok(apply(&original, changes, strategy))
}

fn conflicts(changes: &[(usize, Patch)], count: usize) -> Vec<Vec<usize>> {
    let mut conflicts = vec![RapidHashSet::default(); count];
    for (position, (index, patch)) in changes.iter().enumerate() {
        for (other_index, other) in &changes[position + 1..] {
            if other.range.start > patch.range.end {
                break;
            }
            if index != other_index && overlaps(&patch.range, &other.range) {
                conflicts[*index].insert(*other_index);
                conflicts[*other_index].insert(*index);
            }
        }
    }
    conflicts
        .into_iter()
        .map(|others| {
            let mut others: Vec<_> = others.into_iter().collect();
            others.sort_unstable();
            others
        })
        .collect()
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    (a.start < b.end && b.start < a.end) || (a.is_empty() && a == b)
}

fn apply(
    original: &OriginalText<'_>,
    changes: Vec<(usize, Patch)>,
    strategy: Option<Strategy>,
) -> AppliedBatch {
    let replacements = changes.len();
    let mut result = String::with_capacity(original.raw.len() + original.bom.len());
    result.push_str(original.bom);
    let mut cursor = 0;
    let mut preview = diff::Preview::default();
    for (_, patch) in changes {
        let unchanged = cursor..patch.range.start;
        result.push_str(original.unchanged(unchanged.clone()));
        preview.skip(&original.normalized[unchanged]);
        preview.record(&original.normalized, &patch);
        original.append_replacement(&mut result, &patch);
        cursor = patch.range.end;
    }
    result.push_str(original.unchanged(cursor..original.normalized.len()));
    AppliedBatch {
        result,
        strategy,
        replacements,
        first_changed_line: preview.first_changed_line,
        diff: preview.text,
    }
}
