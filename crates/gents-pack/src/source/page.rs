//! Page builds (Lean `Pack.PageBuild`): the entry module and its stylesheet,
//! sealed as one bundle before anything reads them, and admitted only when
//! the page owner would store them. A page is verified by its checks; this
//! runtime evaluates no page case.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use gents_documents::source_workspace::{role_of, PageSpec, Role, SourceKind, SourceSpec};
use gents_documents::MAX_PAGE_SOURCE_BYTES;
use gents_store::local::scratch::{ScratchLease, ScratchRoot};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::build::{
    acquire, bytes_digest, off_runtime, open_sealed_bytes, release, seal, sealed_name,
    select_cases, snapshot_cases, snapshot_spec, CaseResult, SourceBuild, SourceBuildError,
};
use super::decision::{
    build_verdict, case_summary, cases_required, checks_ok, CaseOutcome, CheckResult, Verdict,
};
use super::snapshot::SourceSnapshot;
use crate::plugin::ux::lint::{describe, lint_plugin};

const EXTENSION: &str = "page";
const NON_SDK_IMPORT: &str = "non-sdk import";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bundle {
    Admitted,
    EmptyModule,
    ModuleTooLarge,
    CssTooLarge,
    ForeignImport,
    LintFailed,
}

/// Whether the bundled module may be a `Page`: not blank, module and
/// stylesheet each within the page owner's limit, importing only the SDK
/// specifiers the frame resolves, and clean under the page lint.
pub fn page_bundle_admitted(
    module_blank: bool,
    module_bytes: u64,
    css_bytes: u64,
    imports_allowed: bool,
    lint_clean: bool,
) -> Bundle {
    let limit = MAX_PAGE_SOURCE_BYTES as u64;
    if module_blank {
        Bundle::EmptyModule
    } else if module_bytes > limit {
        Bundle::ModuleTooLarge
    } else if css_bytes > limit {
        Bundle::CssTooLarge
    } else if !imports_allowed {
        Bundle::ForeignImport
    } else if !lint_clean {
        Bundle::LintFailed
    } else {
        Bundle::Admitted
    }
}

/// The bundle a page build seals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    module: String,
    css: Option<String>,
}

/// A sealed bundle read back and verified: its bytes hash to
/// `archive_digest`, and `artifact_digest` is the digest of the module and
/// stylesheet the install writes.
#[derive(Debug, Clone)]
pub struct SealedPage {
    pub module: String,
    pub css: Option<String>,
    pub archive_digest: String,
    pub artifact_digest: String,
    pub path: PathBuf,
}

pub fn page_artifact_digest(module: &str, css: Option<&str>) -> String {
    bytes_digest(json!([module, css]).to_string().as_bytes())
}

/// The sealed bundle `archive_digest` names under the lease's key. Nothing
/// sealed there, bytes that hash to anything else and bytes that are no
/// bundle are all `None`.
pub fn open_sealed_page(
    lease: &ScratchLease,
    archive_digest: &str,
) -> Result<Option<SealedPage>, SourceBuildError> {
    let Some((bytes, path)) = open_sealed_bytes(
        lease,
        &sealed_name(archive_digest, EXTENSION),
        (MAX_PAGE_SOURCE_BYTES as u64) * 8,
        archive_digest,
    )?
    else {
        return Ok(None);
    };
    let Ok(sealed) = serde_json::from_slice::<Sealed>(&bytes) else {
        return Ok(None);
    };
    Ok(Some(SealedPage {
        artifact_digest: page_artifact_digest(&sealed.module, sealed.css.as_deref()),
        module: sealed.module,
        css: sealed.css,
        archive_digest: archive_digest.to_owned(),
        path,
    }))
}

pub struct PageBuildRequest<'a> {
    pub scratch: &'a ScratchRoot,
    pub snapshot: &'a SourceSnapshot,
    pub holder: &'a str,
    pub single_case: Option<&'a str>,
}

fn text_of(snapshot: &SourceSnapshot, path: &str) -> Result<String, String> {
    snapshot
        .tree
        .files
        .iter()
        .find(|file| file.document.path == path)
        .ok_or_else(|| format!("the workspace has no file {path:?}"))?
        .document
        .text
        .clone()
        .ok_or_else(|| format!("{path} is not text"))
}

/// The entry module and stylesheet, or why they are no bundle: a compile
/// failure. TypeScript, JSX, and `.js`/`.mjs` entries with relative imports
/// compile in process via `oxc`; a standalone `.js`/`.mjs` entry must parse
/// and default-export its plugin object, then stays as written.
fn bundle_of(spec: &PageSpec, snapshot: &SourceSnapshot) -> Result<Sealed, String> {
    let css = spec
        .css
        .as_deref()
        .map(|path| text_of(snapshot, path))
        .transpose()?;
    let entry_source = text_of(snapshot, &spec.entry)?;
    let needs_bundle = if crate::plugin::ux::is_compiled_entry(std::path::Path::new(&spec.entry)) {
        true
    } else {
        let entry = crate::plugin::ux::compile::inspect_js_entry(&spec.entry, &entry_source)
            .map_err(|error| error.to_string())?;
        if !entry.has_relative_imports && !entry.has_default_export {
            return Err(
                crate::plugin::ux::compile::PageCompileError::MissingDefaultExport {
                    entry: spec.entry.clone(),
                }
                .to_string(),
            );
        }
        entry.has_relative_imports
    };
    let module = if needs_bundle {
        let mut scripts = BTreeMap::new();
        for file in &snapshot.tree.files {
            let path = file.document.path.as_str();
            if role_of(path) != Role::Source || Some(path) == spec.css.as_deref() {
                continue;
            }
            if path == spec.entry || crate::plugin::ux::compile::is_page_source(path) {
                scripts.insert(path.to_owned(), text_of(snapshot, path)?);
            }
        }
        crate::plugin::ux::compile::bundle_page_esm(&scripts, &spec.entry)
            .map_err(|error| error.to_string())?
            .module
    } else {
        entry_source
    };
    Ok(Sealed { module, css })
}

fn bundle_check(sealed: &SealedPage) -> CheckResult {
    let findings = lint_plugin(&sealed.module, sealed.css.as_deref());
    let imports_allowed = !findings
        .iter()
        .any(|finding| finding.rule == NON_SDK_IMPORT);
    let lint_clean = findings
        .iter()
        .all(|finding| finding.rule == NON_SDK_IMPORT);
    let bundle = page_bundle_admitted(
        sealed.module.trim().is_empty(),
        sealed.module.len() as u64,
        sealed.css.as_deref().map_or(0, str::len) as u64,
        imports_allowed,
        lint_clean,
    );
    let name = serde_json::to_value(bundle)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    CheckResult {
        name: "bundle_admitted".to_owned(),
        advisory: false,
        passed: bundle == Bundle::Admitted,
        detail: (bundle != Bundle::Admitted).then(|| match bundle {
            Bundle::ModuleTooLarge | Bundle::CssTooLarge => format!(
                "{name}: a page stores at most {} KiB of module and of stylesheet",
                MAX_PAGE_SOURCE_BYTES / 1024
            ),
            Bundle::ForeignImport => format!(
                "{name}: a page imports only @gents/ux-sdk, react and react/jsx-runtime\n{}",
                describe(&findings)
            ),
            _ => format!("{name}\n{}", describe(&findings)),
        }),
    }
}

/// Builds the page workspace `request.snapshot` read.
pub async fn build_page_workspace(
    request: PageBuildRequest<'_>,
) -> Result<SourceBuild, SourceBuildError> {
    let snapshot = request.snapshot;
    let SourceSpec::Page(spec) = snapshot_spec(snapshot, SourceKind::Page)? else {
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
    let mut build = SourceBuild {
        source_digest: snapshot.source_digest.clone(),
        verdict: Verdict::CompileFailed,
        version: None,
        generation: lease.generation(),
        archive_digest: None,
        artifact_digest: None,
        artifact_bytes: None,
        sealed_path: None,
        checks: Vec::new(),
        cases: Vec::new(),
        diagnostics: None,
    };
    let required = cases_required(SourceKind::Page);
    let bundled = {
        let (spec, snapshot) = (spec.clone(), snapshot.clone());
        off_runtime(move || Ok(bundle_of(&spec, &snapshot))).await?
    };
    let bundle = match bundled {
        Ok(bundle) => bundle,
        Err(diagnostics) => {
            build.diagnostics = Some(diagnostics);
            build.verdict = build_verdict(false, true, required, case_summary(&[], false));
            release(lease).await?;
            return Ok(build);
        }
    };
    let bytes = serde_json::to_vec(&bundle).map_err(|source| SourceBuildError::Spec {
        kind: SourceKind::Page,
        source,
    })?;
    let archive_digest = bytes_digest(&bytes);
    let (sealed, check) = {
        let (lease, digest) = (Arc::clone(&lease), archive_digest.clone());
        off_runtime(move || {
            seal(&lease, &sealed_name(&digest, EXTENSION), &bytes)?;
            let sealed = open_sealed_page(&lease, &digest)?.ok_or(SourceBuildError::SealChanged)?;
            let check = bundle_check(&sealed);
            Ok((sealed, check))
        })
        .await?
    };
    build.checks = vec![check];
    if checks_ok(&build.checks) {
        build.cases = selected
            .into_iter()
            .map(|case| CaseResult {
                name: case.name.clone(),
                outcome: CaseOutcome::Errored,
                detail: Some(
                    "this runtime evaluates no page case: a page is verified by its checks. Delete the file under tests/".to_owned(),
                ),
                output: None,
            })
            .collect();
    }
    let outcomes: Vec<CaseOutcome> = build.cases.iter().map(|case| case.outcome).collect();
    build.verdict = build_verdict(
        true,
        checks_ok(&build.checks),
        required,
        case_summary(&outcomes, request.single_case.is_some()),
    );
    build.artifact_bytes =
        Some((sealed.module.len() + sealed.css.as_deref().map_or(0, str::len)) as u64);
    build.archive_digest = Some(sealed.archive_digest);
    build.artifact_digest = Some(sealed.artifact_digest);
    build.sealed_path = Some(sealed.path);
    release(lease).await?;
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_admission_replays_the_model() {
        gents_lean_vocab::families::page_bundle_admission::replay::<Bundle>(|input| {
            page_bundle_admitted(
                input.module_blank,
                input.module_bytes,
                input.css_bytes,
                input.imports_allowed,
                input.lint_clean,
            )
        });
    }

    /// `imports_allowed` is read from the parsed module, so compact syntax
    /// cannot carry a foreign import past it.
    #[test]
    fn a_compact_foreign_import_is_not_admitted() {
        let sealed = |module: &str| SealedPage {
            module: module.to_owned(),
            css: None,
            archive_digest: String::new(),
            artifact_digest: String::new(),
            path: PathBuf::new(),
        };
        for module in [
            "import{x}from\"evil\"\nexport default {}",
            "export*from\"evil\"",
            "import\"evil\"\nexport default {}",
            "export{a}from'evil'",
        ] {
            let check = bundle_check(&sealed(module));
            assert!(
                check
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with("foreign_import")),
                "{module}: {check:?}"
            );
        }
        let check = bundle_check(&sealed("import x from\"react\"\nexport default {}"));
        assert!(check.passed, "{check:?}");
    }

    #[nuclei::test]
    async fn a_multifile_tsx_page_workspace_compiles_in_process() {
        use gents_documents::source_workspace::{
            SourceFileDocument, SourceTree, SourceWorkspaceDocument, StoredFile,
        };

        let home = tempfile::tempdir().unwrap();
        let scratch = ScratchRoot::open(home.path()).unwrap();
        let now = "2026-12-11T00:00:00.000Z".to_owned();
        let files = [
            (
                "src/page.tsx",
                "import { Badge } from './components/Badge';\n\
                 export default { id: 'tsx-demo', name: 'TSX Demo', register(ctx: any) { ctx.registerMany([{ id: 'main', area: 'plugin.pages', render: () => <Badge label=\"ok\" /> }]); } };\n",
            ),
            (
                "src/components/Badge.tsx",
                "interface Props { label: string }\nexport function Badge({ label }: Props) { return <span>{label}</span>; }\n",
            ),
            ("src/page.css", ".badge { color: var(--text); }\n"),
        ];
        let snapshot = SourceSnapshot {
            workspace_doc_id: "bae-page-tsx".to_owned(),
            tree: SourceTree {
                header: SourceWorkspaceDocument {
                    workspace_id: "tsx-demo".to_owned(),
                    node_did: "did:key:z6MkNode".to_owned(),
                    kind: SourceKind::Page,
                    display_name: Some("TSX Demo".to_owned()),
                    description: None,
                    spec: json!({"entry":"src/page.tsx","css":"src/page.css"}),
                    tags: Vec::new(),
                    membership_rev: 0,
                    file_count: files.len() as u64,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                files: files
                    .iter()
                    .enumerate()
                    .map(|(index, (path, text))| StoredFile {
                        doc_id: format!("bae-file-{index}"),
                        document: SourceFileDocument {
                            workspace_doc_id: "bae-page-tsx".to_owned(),
                            path: (*path).to_owned(),
                            created_at: now.clone(),
                            text: Some((*text).to_owned()),
                            blob: None,
                        },
                    })
                    .collect(),
            },
            source_digest: "sha256:page-tsx".to_owned(),
        };
        let build = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &snapshot,
            holder: "test",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(build.verdict, Verdict::Verified, "{build:?}");
        assert!(build.checks.iter().all(|c| c.passed), "{:?}", build.checks);
        let lease = scratch
            .acquire(
                gents_store::local::scratch::ScratchClass::Source,
                "bae-page-tsx",
                "test",
            )
            .unwrap();
        let sealed = open_sealed_page(&lease, build.archive_digest.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert!(
            sealed.module.contains("react/jsx-runtime"),
            "{}",
            sealed.module
        );
        assert!(
            !sealed.module.contains("interface Props"),
            "{}",
            sealed.module
        );
        assert_eq!(
            sealed.css.as_deref(),
            Some(".badge { color: var(--text); }\n")
        );
        lease.release().unwrap();
    }

    #[nuclei::test]
    async fn a_standalone_js_page_with_unused_sibling_stays_as_written() {
        use gents_documents::source_workspace::{
            SourceFileDocument, SourceTree, SourceWorkspaceDocument, StoredFile,
        };

        let home = tempfile::tempdir().unwrap();
        let scratch = ScratchRoot::open(home.path()).unwrap();
        let now = "2026-12-11T00:00:00.000Z".to_owned();
        // Single quotes and a comment mentioning `./helper` must stay untouched
        // (not rewritten through `bundle_page_esm`) despite the unused sibling.
        let standalone = "// not an import: import './helper';\n\
            import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk';\n\
            export default { id: 'plain', name: 'Plain', register(ctx) { ctx.register(PLUGIN_PAGE_AREA, {}); } };\n";
        let make_snapshot = |files: &[(&str, &str)]| SourceSnapshot {
            workspace_doc_id: "bae-page-standalone".to_owned(),
            tree: SourceTree {
                header: SourceWorkspaceDocument {
                    workspace_id: "plain".to_owned(),
                    node_did: "did:key:z6MkNode".to_owned(),
                    kind: SourceKind::Page,
                    display_name: None,
                    description: None,
                    spec: json!({"entry":"src/page.js"}),
                    tags: Vec::new(),
                    membership_rev: 0,
                    file_count: files.len() as u64,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                files: files
                    .iter()
                    .enumerate()
                    .map(|(index, (path, text))| StoredFile {
                        doc_id: format!("bae-file-{index}"),
                        document: SourceFileDocument {
                            workspace_doc_id: "bae-page-standalone".to_owned(),
                            path: (*path).to_owned(),
                            created_at: now.clone(),
                            text: Some((*text).to_owned()),
                            blob: None,
                        },
                    })
                    .collect(),
            },
            source_digest: "sha256:page-standalone".to_owned(),
        };

        let standalone_snapshot = make_snapshot(&[
            ("src/page.js", standalone),
            ("src/unused.ts", "this is not valid typescript (((("),
        ]);
        let build = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &standalone_snapshot,
            holder: "test",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(build.verdict, Verdict::Verified, "{build:?}");
        let lease = scratch
            .acquire(
                gents_store::local::scratch::ScratchClass::Source,
                "bae-page-standalone",
                "test",
            )
            .unwrap();
        let sealed = open_sealed_page(&lease, build.archive_digest.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(sealed.module, standalone);
        lease.release().unwrap();

        let relative_snapshot = make_snapshot(&[
            (
                "src/page.js",
                "import { label } from './helper';\n\
                 export default { id: 'plain', name: label(), register() {} };\n",
            ),
            ("src/helper.js", "export const label = () => 'Plain';\n"),
        ]);
        let bundled = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &relative_snapshot,
            holder: "test2",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(bundled.verdict, Verdict::Verified, "{bundled:?}");
        let lease = scratch
            .acquire(
                gents_store::local::scratch::ScratchClass::Source,
                "bae-page-standalone",
                "test2",
            )
            .unwrap();
        let sealed = open_sealed_page(&lease, bundled.archive_digest.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert!(sealed.module.contains("const label"), "{}", sealed.module);
        assert!(!sealed.module.contains("./helper"), "{}", sealed.module);
        lease.release().unwrap();

        let no_default = make_snapshot(&[
            (
                "src/page.js",
                "import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk';\nconst area = PLUGIN_PAGE_AREA;\n",
            ),
            ("src/unused.ts", "export const x: number = 1;\n"),
        ]);
        let missing_default = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &no_default,
            holder: "test3",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(
            missing_default.verdict,
            Verdict::CompileFailed,
            "{missing_default:?}"
        );
        assert!(
            missing_default
                .diagnostics
                .as_deref()
                .is_some_and(|diag| diag.contains("has no default export")),
            "{missing_default:?}"
        );

        let reexported_default = make_snapshot(&[(
            "src/page.js",
            "const plugin = { id: 'plain', name: 'Plain', register() {} };\nexport { plugin as default };\n",
        )]);
        let reexported = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &reexported_default,
            holder: "test4",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(reexported.verdict, Verdict::Verified, "{reexported:?}");

        let jsx_in_js = make_snapshot(&[(
            "src/page.js",
            "export default { id: 'plain', name: 'Plain', register() { return <span />; } };\n",
        )]);
        let jsx_rejected = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &jsx_in_js,
            holder: "test5",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(
            jsx_rejected.verdict,
            Verdict::CompileFailed,
            "{jsx_rejected:?}"
        );

        let missing_binding = make_snapshot(&[("src/page.js", "export { missing as default };\n")]);
        let missing_rejected = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &missing_binding,
            holder: "test6",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(
            missing_rejected.verdict,
            Verdict::CompileFailed,
            "{missing_rejected:?}"
        );
        assert!(
            missing_rejected
                .diagnostics
                .as_deref()
                .is_some_and(|diag| diag.contains("Export 'missing' is not defined")),
            "{missing_rejected:?}"
        );

        let dynamic_relative = make_snapshot(&[
            (
                "src/page.js",
                "export default { id: 'plain', name: 'Plain', register() { return import('./helper'); } };\n",
            ),
            ("src/helper.js", "export const x = 1;\n"),
        ]);
        let dynamic_rejected = build_page_workspace(PageBuildRequest {
            scratch: &scratch,
            snapshot: &dynamic_relative,
            holder: "test7",
            single_case: None,
        })
        .await
        .unwrap();
        assert_eq!(
            dynamic_rejected.verdict,
            Verdict::CompileFailed,
            "{dynamic_rejected:?}"
        );
        assert!(
            dynamic_rejected
                .diagnostics
                .as_deref()
                .is_some_and(|diag| diag.contains("dynamic import()")),
            "{dynamic_rejected:?}"
        );
    }
}
