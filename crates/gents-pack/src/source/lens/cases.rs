//! A lens case run in process under the engine and limits the database
//! applies: one restrictive `lens::WasmTransformStore` for the process, a
//! store of its own for each call, and a process-wide bound on the calls that
//! compile and run at once. A migration case runs each document alone, as
//! DefraDB migrates it; a view case runs its documents as one stream.

use std::num::NonZeroUsize;
use std::sync::LazyLock;

use futures::StreamExt as _;
use gents_documents::source_workspace::LensUse;
use lens::{LensDoc, TransformStore as _, DOC_ID_FIELD};
use serde::Deserialize;
use serde_json::Value;

use super::case_outcome;
use crate::source::build::{CaseResult, SourceCase};
use crate::source::decision::CaseOutcome;

/// The most input documents one case, or one `source run`, takes.
const MAX_CASE_INPUTS: usize = 256;

/// The most documents the lens may yield over one case, every run of it
/// counted, forward and inverse.
const MAX_CASE_OUTPUTS: usize = 1024;

/// The most serialized JSON bytes the lens may yield over one case.
const MAX_CASE_OUTPUT_BYTES: usize = 4 << 20;

/// `tests/NAME.json` of a lens: documents in, the documents expected out,
/// and whether the inverse must give the input back.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensCase {
    pub input: Vec<Value>,
    pub expect: Vec<Value>,
    #[serde(default)]
    pub roundtrip: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum LensRunError {
    #[error("the lens engine did not start: {0}")]
    Engine(String),
    #[error("the lens runner is closed")]
    Closed,
    #[error("input document {index} is not a JSON object")]
    NotAnObject { index: usize },
    #[error("{count} input documents; a lens run takes at most {MAX_CASE_INPUTS}")]
    TooManyInputs { count: usize },
    #[error("the lens yielded more than {MAX_CASE_OUTPUTS} documents")]
    TooManyOutputs,
    #[error("the lens yielded more than {MAX_CASE_OUTPUT_BYTES} bytes of documents")]
    OutputTooLarge,
    #[error(transparent)]
    Lens(#[from] lens::Error),
}

/// The engine every dry run shares, and the bound on the calls that compile
/// and run on it at once. A streaming call takes no permit of the engine's
/// own, so this bound is the only one.
struct Runner {
    store: lens::WasmTransformStore,
    permits: nuclei::sync::Semaphore,
}

static RUNNER: LazyLock<Result<Runner, String>> = LazyLock::new(|| {
    let store =
        lens::WasmTransformStore::with_sandbox(Some(lens::WasmSandboxConfig::restrictive()))
            .map_err(|error| error.to_string())?;
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    Ok(Runner {
        store,
        permits: nuclei::sync::Semaphore::new(cores),
    })
});

/// What a case may still yield.
struct Budget {
    outputs: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            outputs: MAX_CASE_OUTPUTS,
            bytes: MAX_CASE_OUTPUT_BYTES,
        }
    }

    fn take(&mut self, document: &LensDoc) -> Result<(), LensRunError> {
        self.outputs = self
            .outputs
            .checked_sub(1)
            .ok_or(LensRunError::TooManyOutputs)?;
        let size = serde_json::to_vec(document).map_or(usize::MAX, |bytes| bytes.len());
        self.bytes = self
            .bytes
            .checked_sub(size)
            .ok_or(LensRunError::OutputTooLarge)?;
        Ok(())
    }
}

fn documents(values: Vec<Value>) -> Result<Vec<LensDoc>, LensRunError> {
    if values.len() > MAX_CASE_INPUTS {
        return Err(LensRunError::TooManyInputs {
            count: values.len(),
        });
    }
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| match value {
            Value::Object(document) => Ok(document),
            _ => Err(LensRunError::NotAnObject { index }),
        })
        .collect()
}

/// Runs `modules` over `input` as one stream, forward or inverse, in a store
/// of its own, and stops reading the lens once it yields past `budget`.
async fn run(
    modules: &[lens::LensModule],
    input: Vec<LensDoc>,
    inverse: bool,
    budget: &mut Budget,
) -> Result<Vec<LensDoc>, LensRunError> {
    let runner = RUNNER
        .as_ref()
        .map_err(|error| LensRunError::Engine(error.clone()))?;
    let _permit = runner
        .permits
        .acquire()
        .await
        .map_err(|_| LensRunError::Closed)?;
    let store = runner.store.new_isolated_store();
    let id = store
        .add(lens::LensConfig {
            source_collection_version_id: String::new(),
            destination_collection_version_id: String::new(),
            lenses: modules.to_vec(),
        })
        .await?;
    let input: lens::LensDocStream = Box::pin(futures::stream::iter(input));
    let mut stream = if inverse {
        store.inverse(&id, input)?
    } else {
        store.transform(&id, input)?
    };
    let mut output = Vec::new();
    while let Some(document) = stream.next().await {
        let document = document?;
        budget.take(&document)?;
        output.push(document);
    }
    Ok(output)
}

/// Runs `modules` over `input` as one stream, forward or inverse, to the end
/// of its output, under the bounds a case runs under.
pub async fn run_lens(
    modules: &[lens::LensModule],
    input: Vec<Value>,
    inverse: bool,
) -> Result<Vec<Value>, LensRunError> {
    let output = run(modules, documents(input)?, inverse, &mut Budget::new()).await?;
    Ok(output.into_iter().map(Value::Object).collect())
}

/// What a case's runs observed, for `case_outcome`.
struct Ran {
    output: Vec<Value>,
    matches_expected: bool,
    same_count: bool,
    same_doc_ids: bool,
    detail: Option<String>,
}

/// A run that did not finish, and what the case yielded before it.
struct Unfinished {
    detail: String,
    output: Vec<Value>,
}

impl Unfinished {
    fn at(output: &[Value]) -> impl FnOnce(String) -> Self + '_ {
        move |detail| Self {
            detail,
            output: output.to_vec(),
        }
    }
}

fn note(detail: &mut Option<String>, text: impl FnOnce() -> String) {
    if detail.is_none() {
        *detail = Some(text());
    }
}

fn objects(documents: Vec<LensDoc>) -> Vec<Value> {
    documents.into_iter().map(Value::Object).collect()
}

/// A view's case: the documents as one stream, compared whole.
async fn run_view(
    modules: &[lens::LensModule],
    case: LensCase,
    budget: &mut Budget,
) -> Result<Ran, Unfinished> {
    let input = documents(case.input).map_err(|error| Unfinished::at(&[])(error.to_string()))?;
    let yielded = run(modules, input.clone(), false, budget)
        .await
        .map_err(|error| Unfinished::at(&[])(error.to_string()))?;
    let output = objects(yielded.clone());
    let mut detail = None;
    if output != case.expect {
        note(&mut detail, || "the output is not expect".to_owned());
    }
    if case.roundtrip {
        let back = run(modules, yielded, true, budget)
            .await
            .map_err(|error| Unfinished::at(&output)(format!("the inverse failed: {error}")))?;
        if back != input {
            note(&mut detail, || {
                "the inverse of the output is not the input".to_owned()
            });
        }
    }
    Ok(Ran {
        output,
        matches_expected: detail.is_none(),
        same_count: true,
        same_doc_ids: true,
        detail,
    })
}

/// A migration's case: each document run alone, as DefraDB migrates it. An
/// input with no `_docID` is given `{case}-{index}`, which the output must
/// carry back and which is dropped before the output is compared with its
/// `expect`.
async fn run_migration(
    modules: &[lens::LensModule],
    name: &str,
    case: LensCase,
    budget: &mut Budget,
) -> Result<Ran, Unfinished> {
    let input = documents(case.input).map_err(|error| Unfinished::at(&[])(error.to_string()))?;
    if case.expect.len() != input.len() {
        return Ok(Ran {
            output: Vec::new(),
            matches_expected: false,
            same_count: false,
            same_doc_ids: false,
            detail: Some(format!(
                "a migration maps each document to exactly one: expect has {} documents for {} inputs",
                case.expect.len(),
                input.len()
            )),
        });
    }
    let mut ran = Ran {
        output: Vec::with_capacity(input.len()),
        matches_expected: true,
        same_count: true,
        same_doc_ids: true,
        detail: None,
    };
    for (index, (mut document, expected)) in input.into_iter().zip(&case.expect).enumerate() {
        let supplied = !document.contains_key(DOC_ID_FIELD);
        if supplied {
            document.insert(
                DOC_ID_FIELD.to_owned(),
                Value::String(format!("{name}-{index}")),
            );
        }
        let id = document[DOC_ID_FIELD].clone();
        let yielded = run(modules, vec![document.clone()], false, budget)
            .await
            .map_err(|error| Unfinished::at(&ran.output)(format!("input {index}: {error}")))?;
        let Ok([mut output]) = <[LensDoc; 1]>::try_from(yielded) else {
            ran.same_count = false;
            note(&mut ran.detail, || {
                format!("input {index} did not yield exactly one document; a migration maps each document to exactly one")
            });
            continue;
        };
        let kept = !id.is_null() && output.get(DOC_ID_FIELD) == Some(&id);
        if !kept {
            ran.same_doc_ids = false;
            note(&mut ran.detail, || {
                format!("input {index}: the output does not keep _docID {id}")
            });
        }
        if case.roundtrip {
            let back = run(modules, vec![output.clone()], true, budget)
                .await
                .map_err(|error| {
                    Unfinished::at(&ran.output)(format!(
                        "input {index}: the inverse failed: {error}"
                    ))
                })?;
            if back != [document] {
                ran.matches_expected = false;
                note(&mut ran.detail, || {
                    format!("input {index}: the inverse of the output is not the input")
                });
            }
        }
        if supplied && kept {
            output.remove(DOC_ID_FIELD);
        }
        let output = Value::Object(output);
        if &output != expected {
            ran.matches_expected = false;
            note(&mut ran.detail, || {
                format!("input {index}: the output is not expect[{index}]")
            });
        }
        ran.output.push(output);
    }
    Ok(ran)
}

pub(super) async fn run_case(
    modules: &[lens::LensModule],
    lens_use: LensUse,
    case: &SourceCase,
) -> CaseResult {
    let result = |outcome, detail: Option<String>, output: Option<Value>| CaseResult {
        name: case.name.clone(),
        outcome,
        detail,
        output,
    };
    let parsed: LensCase = match serde_json::from_str(&case.text) {
        Ok(parsed) => parsed,
        Err(error) => {
            return result(
                CaseOutcome::Errored,
                Some(format!(
                    "tests/{}.json is not {{\"input\": [DOCS], \"expect\": [DOCS], \"roundtrip\": BOOL}}: {error}",
                    case.name
                )),
                None,
            )
        }
    };
    let mut budget = Budget::new();
    let ran = match lens_use {
        LensUse::View => run_view(modules, parsed, &mut budget).await,
        LensUse::Migration => run_migration(modules, &case.name, parsed, &mut budget).await,
    };
    match ran {
        Ok(ran) => result(
            case_outcome(
                lens_use,
                ran.matches_expected,
                ran.same_count,
                ran.same_doc_ids,
            ),
            ran.detail,
            Some(Value::Array(ran.output)),
        ),
        Err(unfinished) => result(
            CaseOutcome::Errored,
            Some(unfinished.detail),
            (!unfinished.output.is_empty()).then_some(Value::Array(unfinished.output)),
        ),
    }
}
