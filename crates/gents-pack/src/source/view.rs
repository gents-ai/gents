//! View builds: the query, the SDL and the lens binding of the spec, sealed
//! before anything reads them, then defined and tested in a store of their
//! own: an in-memory node with no listener that holds copies of the source
//! collections, the cases' documents and the view, and nothing of the home.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use gents_documents::source_workspace::{LensBinding, SourceKind, SourceSpec};
use gents_store::config_client::{ConfigAccess, ConfigClientError};
use gents_store::local::scratch::{ScratchLease, ScratchRoot};
use gents_store::local::unserved::UnservedStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::build::{
    acquire, bytes_digest, off_runtime, open_sealed_bytes, release, seal, sealed_name,
    select_cases, snapshot_cases, snapshot_spec, CaseResult, SourceBuild, SourceBuildError,
    SourceCase,
};
use super::decision::{
    build_verdict, case_summary, cases_required, checks_ok, CaseOutcome, CheckResult, Verdict,
};
use super::snapshot::SourceSnapshot;

const EXTENSION: &str = "view";
const MAX_SEALED_VIEW_BYTES: u64 = 1 << 20;

/// What a view build seals and a view install creates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewDefinition {
    pub query: String,
    pub sdl: String,
    pub lens: Option<LensBinding>,
}

/// A sealed definition read back and verified: its bytes hash to
/// `archive_digest`, and `artifact_digest` is the digest of the definition
/// the install creates.
#[derive(Debug, Clone)]
pub struct SealedView {
    pub definition: ViewDefinition,
    pub archive_digest: String,
    pub artifact_digest: String,
    pub path: PathBuf,
}

pub fn view_artifact_digest(definition: &ViewDefinition) -> String {
    bytes_digest(
        json!([definition.query, definition.sdl, definition.lens])
            .to_string()
            .as_bytes(),
    )
}

pub fn open_sealed_view(
    lease: &ScratchLease,
    archive_digest: &str,
) -> Result<Option<SealedView>, SourceBuildError> {
    let Some((bytes, path)) = open_sealed_bytes(
        lease,
        &sealed_name(archive_digest, EXTENSION),
        MAX_SEALED_VIEW_BYTES,
        archive_digest,
    )?
    else {
        return Ok(None);
    };
    let Ok(definition) = serde_json::from_slice::<ViewDefinition>(&bytes) else {
        return Ok(None);
    };
    Ok(Some(SealedView {
        artifact_digest: view_artifact_digest(&definition),
        definition,
        archive_digest: archive_digest.to_owned(),
        path,
    }))
}

/// Why DefraDB refuses a view's query as its source.
#[derive(Debug, thiserror::Error)]
pub enum ViewQueryError {
    #[error("DefraDB cannot parse the view's query: {0}")]
    Parse(query::QueryError),
    #[error("the view's query selects no collection; a view reads exactly one")]
    Empty,
    #[error("the view's query selects {0} collections; a view reads exactly one")]
    MultipleSources(usize),
}

/// The collection a view's query reads, parsed as DefraDB parses a view's
/// source: wrapped as `query { … }` and holding exactly one select.
pub fn view_source_collection(source_query: &str) -> Result<String, ViewQueryError> {
    let wrapped = format!("query {{ {} }}", source_query.trim());
    let selects = query::parse_query_with_limits(&wrapped, None, query::QueryLimits::default())
        .map_err(ViewQueryError::Parse)?;
    match <[_; 1]>::try_from(selects) {
        Ok([select]) => Ok(select.collection_name),
        Err(selects) if selects.is_empty() => Err(ViewQueryError::Empty),
        Err(selects) => Err(ViewQueryError::MultipleSources(selects.len())),
    }
}

/// The lens a view's spec binds, as its admission found it: the check row
/// that admitted or refused it, and its modules when admitted.
#[derive(Debug, Clone)]
pub struct BoundLens {
    pub check: CheckResult,
    pub modules: Option<Vec<lens::LensModule>>,
}

pub struct ViewBuildRequest<'a> {
    pub scratch: &'a ScratchRoot,
    pub snapshot: &'a SourceSnapshot,
    pub holder: &'a str,
    pub single_case: Option<&'a str>,
    /// The node's SDL of the collection the query reads, or why it cannot
    /// be copied; empty when DefraDB refuses the query, which the build
    /// reports.
    pub sources: &'a BTreeMap<String, Result<String, String>>,
    pub lens: Option<BoundLens>,
    /// Live node admission check (`check_schema_view`, Lean `SchemaView`),
    /// run before staging against an unserved store so `@policy` refusals
    /// fail fast at build time.
    pub view_admitted: CheckResult,
}

/// `tests/NAME.json` of a view: documents per source collection, and the
/// rows the view answers over them, in any order.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewCase {
    documents: BTreeMap<String, Vec<Value>>,
    expect: Vec<Value>,
}

/// Non-internal scalar/list field names of a DefraDB collection version JSON,
/// excluding `_`-prefixed internal fields and relation/object fields.
pub fn view_query_fields(version: &Value) -> Vec<String> {
    version
        .get("Fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|field| !field.get("Kind").is_some_and(Value::is_object))
        .filter_map(|field| field.get("Name").and_then(Value::as_str))
        .filter(|name| !name.starts_with('_'))
        .map(str::to_owned)
        .collect()
}

/// The view type the SDL defines and its fields.
fn view_shape(sdl: &str) -> Result<(String, Vec<String>), String> {
    let versions = query::parse_sdl(sdl).map_err(|error| error.to_string())?;
    let [version] = versions.as_slice() else {
        return Err(format!(
            "the SDL defines {} types; a view workspace defines one",
            versions.len()
        ));
    };
    let version = serde_json::to_value(version).map_err(|error| error.to_string())?;
    let name = version["Name"]
        .as_str()
        .ok_or("the view type has no name")?
        .to_owned();
    let fields = view_query_fields(&version);
    Ok((name, fields))
}

fn identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// A store of the view's own: the source collections, `documents`, then the
/// view over them.
async fn stage(
    sources: &BTreeMap<String, String>,
    documents: &BTreeMap<String, Vec<Value>>,
    definition: &ViewDefinition,
    modules: Option<&[lens::LensModule]>,
) -> Result<UnservedStore, String> {
    let store = UnservedStore::open()
        .await
        .map_err(|error| error.to_string())?;
    let access = store.access();
    let staged = async {
        for (name, sdl) in sources {
            access
                .add_collection(sdl)
                .await
                .map_err(|error| format!("copying source collection {name}: {error}"))?;
        }
        insert(&access, sources, documents).await?;
        let (query, sdl) = (definition.query.clone(), definition.sdl.clone());
        let modules = modules.map(<[lens::LensModule]>::to_vec);
        access
            .transact_schema(move |schema| {
                Box::pin(async move {
                    schema
                        .add_lens_backed_view(&query, &sdl, modules.as_deref())
                        .await
                })
            })
            .await
            .map_err(|error| format!("defining the view: {error}"))?;
        Ok::<_, String>(())
    }
    .await;
    match staged {
        Ok(()) => Ok(store),
        Err(error) => {
            close(store).await;
            Err(error)
        }
    }
}

async fn close(store: UnservedStore) {
    if let Err(error) = store.close().await {
        tracing::warn!(%error, "a view build's own store did not shut down");
    }
}

async fn insert(
    access: &ConfigAccess,
    sources: &BTreeMap<String, String>,
    documents: &BTreeMap<String, Vec<Value>>,
) -> Result<(), String> {
    for (collection, rows) in documents {
        if !identifier(collection) || !sources.contains_key(collection) {
            return Err(format!(
                "documents names {collection:?}, which the view's query does not read; it reads {}",
                sources.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        let mutation = format!(
            "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
        );
        for row in rows {
            access
                .transact_write("source.view.documents", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move {
                        txn.execute_with_variables(mutation, &json!({ "input": row }))
                            .await
                    })
                })
                .await
                .map_err(|error: ConfigClientError| {
                    format!("inserting into {collection}: {error}")
                })?;
        }
    }
    Ok(())
}

fn sorted(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by_key(Value::to_string);
    rows
}

async fn run_case(
    sources: &BTreeMap<String, String>,
    definition: &ViewDefinition,
    modules: Option<&[lens::LensModule]>,
    (view, fields): &(String, Vec<String>),
    case: &SourceCase,
) -> CaseResult {
    let result = |outcome, detail: Option<String>, output: Option<Value>| CaseResult {
        name: case.name.clone(),
        outcome,
        detail,
        output,
    };
    let parsed: ViewCase = match serde_json::from_str(&case.text) {
        Ok(parsed) => parsed,
        Err(error) => {
            return result(
                CaseOutcome::Errored,
                Some(format!(
                    "tests/{}.json is not {{\"documents\": {{COLLECTION: [DOCS]}}, \"expect\": [ROWS]}}: {error}",
                    case.name
                )),
                None,
            )
        }
    };
    let store = match stage(sources, &parsed.documents, definition, modules).await {
        Ok(store) => store,
        Err(error) => return result(CaseOutcome::Errored, Some(error), None),
    };
    let read = store
        .access()
        .execute(&format!("{{ {view} {{ {} }} }}", fields.join(" ")))
        .await;
    close(store).await;
    let rows = match read {
        Ok(response) => response["data"][view.as_str()]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        Err(error) => {
            return result(
                CaseOutcome::Errored,
                Some(format!("reading {view}: {error}")),
                None,
            )
        }
    };
    let matches = sorted(rows.clone()) == sorted(parsed.expect);
    result(
        if matches {
            CaseOutcome::Passed
        } else {
            CaseOutcome::Failed
        },
        (!matches).then(|| {
            format!(
                "the view's rows are {}, not expect",
                Value::Array(rows.clone())
            )
        }),
        Some(Value::Array(rows)),
    )
}

fn row(name: &str, outcome: Result<(), String>) -> CheckResult {
    CheckResult {
        name: name.to_owned(),
        advisory: false,
        passed: outcome.is_ok(),
        detail: outcome.err(),
    }
}

/// Builds the view workspace `request.snapshot` read.
pub async fn build_view_workspace(
    request: ViewBuildRequest<'_>,
) -> Result<SourceBuild, SourceBuildError> {
    let snapshot = request.snapshot;
    let SourceSpec::View(spec) = snapshot_spec(snapshot, SourceKind::View)? else {
        unreachable!("snapshot_spec returns the kind it was asked for");
    };
    let cases = snapshot_cases(snapshot)?;
    let selected = select_cases(&cases, request.single_case)?;
    let lease = acquire(
        request.scratch.clone(),
        snapshot.workspace_doc_id.clone(),
        request.holder.to_owned(),
    )
    .await?;
    let definition = ViewDefinition {
        query: spec.query.clone(),
        sdl: spec.sdl.clone(),
        lens: spec.lens.clone(),
    };
    let bytes = serde_json::to_vec(&definition).map_err(|source| SourceBuildError::Spec {
        kind: SourceKind::View,
        source,
    })?;
    let archive_digest = bytes_digest(&bytes);
    let sealed = {
        let (lease, digest) = (Arc::clone(&lease), archive_digest.clone());
        off_runtime(move || {
            seal(&lease, &sealed_name(&digest, EXTENSION), &bytes)?;
            open_sealed_view(&lease, &digest)?.ok_or(SourceBuildError::SealChanged)
        })
        .await?
    };
    let definition = &sealed.definition;
    let shape = view_shape(&definition.sdl);
    let mut checks = vec![
        row("sdl_parses", shape.as_ref().map(drop).map_err(Clone::clone)),
        row(
            "query_parses",
            view_source_collection(&definition.query)
                .map(drop)
                .map_err(|error| error.to_string()),
        ),
    ];
    let modules = match &request.lens {
        Some(bound) => {
            checks.push(bound.check.clone());
            bound.modules.as_deref()
        }
        None => None,
    };
    checks.push(request.view_admitted);
    let mut sources = BTreeMap::new();
    let copied: Result<(), String> = request.sources.iter().try_for_each(|(name, sdl)| {
        let sdl = sdl
            .as_ref()
            .map_err(|error| format!("source collection {name}: {error}"))?;
        sources.insert(name.clone(), sdl.clone());
        Ok(())
    });
    checks.push(row("sources_copied", copied));
    if checks_ok(&checks) {
        let defined = match stage(&sources, &BTreeMap::new(), definition, modules).await {
            Ok(store) => {
                close(store).await;
                Ok(())
            }
            Err(error) => Err(error),
        };
        checks.push(row("definition_admitted", defined));
    }
    let mut build = SourceBuild {
        source_digest: snapshot.source_digest.clone(),
        verdict: Verdict::CompileFailed,
        version: None,
        generation: lease.generation(),
        archive_digest: Some(sealed.archive_digest.clone()),
        artifact_digest: Some(sealed.artifact_digest.clone()),
        artifact_bytes: Some(definition.query.len() as u64 + definition.sdl.len() as u64),
        sealed_path: Some(sealed.path.clone()),
        checks,
        cases: Vec::new(),
        diagnostics: None,
    };
    if let (true, Ok(shape)) = (checks_ok(&build.checks), &shape) {
        for case in selected {
            build
                .cases
                .push(run_case(&sources, definition, modules, shape, case).await);
        }
    }
    let outcomes: Vec<CaseOutcome> = build.cases.iter().map(|case| case.outcome).collect();
    build.verdict = build_verdict(
        true,
        checks_ok(&build.checks),
        cases_required(SourceKind::View),
        case_summary(&outcomes, request.single_case.is_some()),
    );
    release(lease).await?;
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_collection_is_the_one_defradb_selects() {
        assert_eq!(view_source_collection("Users { name }").unwrap(), "Users");
        assert_eq!(
            view_source_collection("people: Users { name }").unwrap(),
            "Users",
            "an alias names the result, not the collection read"
        );
        assert_eq!(
            view_source_collection(
                "# Books is not read\nUsers(filter: {name: {_eq: \"Books\"}}) {\n  # Authors { name }\n  name\n}\n"
            )
            .unwrap(),
            "Users",
            "comments, top-level and in the selection, and strings name nothing"
        );
    }

    #[test]
    fn a_query_defradb_refuses_is_refused() {
        assert!(matches!(
            view_source_collection("Users { name } Books { title }"),
            Err(ViewQueryError::MultipleSources(2))
        ));
        assert!(
            matches!(
                view_source_collection("Users { name }\n# Authors"),
                Err(ViewQueryError::Parse(_))
            ),
            "a trailing comment swallows the brace DefraDB wraps the query in"
        );
        assert!(matches!(
            view_source_collection("Users { name"),
            Err(ViewQueryError::Parse(_))
        ));
        assert!(matches!(
            view_source_collection("# nothing"),
            Err(ViewQueryError::Parse(_) | ViewQueryError::Empty)
        ));
    }
}
