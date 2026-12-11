//! Lens builds (Lean `Pack.LensBuild`): a preset Gents ships or a module its
//! author supplies, sealed before anything reads it, admitted by the ABI
//! DefraDB's lens host runs, and tested by running its cases through the
//! engine and limits the database applies.

mod abi;
mod build;
mod cases;
mod preset;
#[cfg(test)]
mod tests;

use gents_documents::source_workspace::LensUse;

use super::decision::{CaseOutcome, CheckResult};

pub use abi::{
    abi_admitted, inspect, Abi, Export, ExternKind, Import, InspectError, Module, Needs, ValType,
    MAX_INITIAL_ELEMENTS, MAX_INITIAL_PAGES,
};
pub use build::{
    build_lens_workspace, lens_cid, lens_modules, open_sealed_lens, LensBuildRequest, SealedLens,
    MAX_LENS_MODULE_BYTES,
};
pub use cases::{run_lens, LensCase, LensRunError};
pub use preset::{preset_admits_use, preset_module, Preset, PresetError};

/// How one lens case ended: for a migration, a case that dropped, added or
/// re-keyed a document fails even when its output is what it expects.
pub fn case_outcome(
    lens_use: LensUse,
    matches_expected: bool,
    same_count: bool,
    same_doc_ids: bool,
) -> CaseOutcome {
    let keeps_documents = lens_use != LensUse::Migration || (same_count && same_doc_ids);
    if matches_expected && keeps_documents {
        CaseOutcome::Passed
    } else {
        CaseOutcome::Failed
    }
}

fn abi_name(abi: Abi) -> String {
    serde_json::to_value(abi)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The required check rows of a lens build: the ABI, and for a preset that
/// it serves the use the spec names.
pub fn lens_checks(abi: Abi, preset: Option<Preset>, lens_use: LensUse) -> Vec<CheckResult> {
    let serves = preset.is_none_or(|preset| preset_admits_use(preset, lens_use));
    vec![
        CheckResult {
            name: "abi_admitted".to_owned(),
            advisory: false,
            passed: abi == Abi::Admitted,
            detail: (abi != Abi::Admitted).then(|| {
                format!(
                    "{}: DefraDB's lens host imports only lens.next () -> i32 and calls memory, alloc (i32) -> i32, transform () -> i32, and inverse () -> i32 and set_param (i32) -> i32 when the spec needs them; a lens has no start function and defines at most one memory of at most {MAX_INITIAL_PAGES} initial 64 KiB pages and one table of at most {MAX_INITIAL_ELEMENTS} initial elements",
                    abi_name(abi)
                )
            }),
        },
        CheckResult {
            name: "preset_admits_use".to_owned(),
            advisory: false,
            passed: serves,
            detail: (!serves).then(|| {
                "a filter drops documents, and a migration maps each document to exactly one: use it for a view".to_owned()
            }),
        },
    ]
}
