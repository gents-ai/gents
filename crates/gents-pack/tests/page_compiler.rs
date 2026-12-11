use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gents_fs_runner::beneath::{Intent, Located};
use gents_pack::pack::archive::PackArchive;
use gents_pack::pack::authoring::{
    build_pack, check_dir, load_config, scaffold, BuildReport, ScaffoldInput, Template,
};
use gents_pack::plugin::ux::compile::{compile_page_esm, PageCompileError, MAX_SOURCE_BYTES};
use gents_pack::plugin::ux::{draft_module, lint, lint_file};
use gents_pack::test_support::NoPlugins;

const PAGE_DIR: &str = "pages/review_toolkit";
const OUTPUT: &str = "pages/review_toolkit/page.js";

const PAGE_TSX: &str = r#"import { Group, PLUGIN_PAGE_AREA } from '@gents/ux-sdk';
import { Card } from './components/Card';
import { title } from './lib/format';
import type { PageContext } from './lib/types';

function Page() {
  return <Group title={title('review')}><Card label="Open" count={3} /></Group>;
}

export default {
  id: 'review_toolkit',
  name: 'Review toolkit',
  register(ctx: PageContext): void {
    ctx.register(PLUGIN_PAGE_AREA, { render: () => <Page /> });
  },
};
"#;

const CARD_TSX: &str = r#"import { Row } from '@gents/ux-sdk';
import { title } from '../lib/format';

const separator = ': ';

export function Card(props: { label: string; count: number }) {
  return <Row label={title(props.label)}>{separator}{props.count}</Row>;
}
"#;

const FORMAT_TS: &str = r#"const separator = ' ';

export function title(text: string): string {
  return text.split(separator).map((word) => word.slice(0, 1).toUpperCase() + word.slice(1)).join(separator);
}
"#;

const TYPES_TS: &str =
    "export interface PageContext { register(area: string, value: unknown): void }\n";

fn page_pack(root: &Path) -> PathBuf {
    let dir = root.join("review_toolkit");
    scaffold(
        &dir,
        "review_toolkit",
        &ScaffoldInput {
            namespace: "acme".into(),
            template: Some(Template::Assets),
            language: None,
            ux: true,
        },
    )
    .unwrap();
    dir
}

fn write(dir: &Path, relative: &str, text: &str) {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A scaffolded page pack whose page is written in TSX across four files,
/// with no built `page.js` yet.
fn tsx_page_pack(root: &Path) -> PathBuf {
    let dir = page_pack(root);
    std::fs::remove_file(dir.join(OUTPUT)).unwrap();
    for (relative, text) in [
        ("page.tsx", PAGE_TSX),
        ("components/Card.tsx", CARD_TSX),
        ("lib/format.ts", FORMAT_TS),
        ("lib/types.ts", TYPES_TS),
    ] {
        write(&dir, &format!("{PAGE_DIR}/{relative}"), text);
    }
    dir
}

fn build(dir: &Path) -> anyhow::Result<BuildReport> {
    build_pack(dir, &NoPlugins, None)
}

fn packed_page_module(report: &BuildReport) -> String {
    let archive = PackArchive::from_bytes(&std::fs::read(&report.out).unwrap()).unwrap();
    let config = load_config(&archive).unwrap();
    assert_eq!(config.documents.pages.len(), 1);
    config.documents.pages[0].module.clone()
}

fn sources() -> BTreeMap<String, String> {
    [
        ("page.tsx", PAGE_TSX),
        ("./components/Card.tsx", CARD_TSX),
        ("./lib/format.ts", FORMAT_TS),
        ("./lib/types.ts", TYPES_TS),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_owned(), text.to_owned()))
    .collect()
}

#[nuclei::test]
async fn a_hand_written_page_is_packed_as_it_was_written() {
    let root = tempfile::tempdir().unwrap();
    let dir = page_pack(root.path());
    let written = std::fs::read_to_string(dir.join(OUTPUT)).unwrap();

    let checked = check_dir(&dir).await;
    assert!(checked.problems.is_empty(), "{:#?}", checked.problems);
    assert!(checked.unbuilt.is_empty(), "{:?}", checked.unbuilt);
    let report = build(&dir).unwrap();

    assert_eq!(report.pages, ["review_toolkit"]);
    assert_eq!(std::fs::read_to_string(dir.join(OUTPUT)).unwrap(), written);
    assert_eq!(packed_page_module(&report), written);
}

#[nuclei::test]
async fn a_tsx_page_is_checked_built_and_packed_as_one_plain_module() {
    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());

    let unbuilt = check_dir(&dir).await;
    assert_eq!(unbuilt.unbuilt, [OUTPUT], "{:#?}", unbuilt.problems);
    assert_eq!(
        unbuilt.problems,
        [format!(
            "the page module {OUTPUT} is not the build of {PAGE_DIR}/page.tsx; run pack build"
        )]
    );

    let report = build(&dir).unwrap();
    let built = std::fs::read_to_string(dir.join(OUTPUT)).unwrap();
    let expected = compile_page_esm(&sources(), "page.tsx", None).unwrap();
    assert_eq!(built, expected.module);
    assert_eq!(
        expected.sources,
        ["lib/format.ts", "components/Card.tsx", "page.tsx"],
        "the type-only file is never linked"
    );
    assert_eq!(packed_page_module(&report), built);
    assert!(lint::lint_plugin(&built, None).is_empty());
    assert!(
        built.contains("jsx(") && !built.contains("_jsx(") && !built.contains("<Group"),
        "{built}"
    );
    let separators: std::collections::BTreeSet<&str> = built
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("const separator"))
        .filter_map(|rest| rest.split_once(" = ").map(|(suffix, _)| suffix))
        .collect();
    assert_eq!(
        separators.len(),
        2,
        "each file keeps its own separator: {built}"
    );

    let checked = check_dir(&dir).await;
    assert!(checked.problems.is_empty(), "{:#?}", checked.problems);
    assert!(checked.unbuilt.is_empty(), "{:?}", checked.unbuilt);
    assert!(checked.digest.is_some());
    assert!(
        !checked
            .undeclared
            .iter()
            .any(|path| path.starts_with(PAGE_DIR)),
        "{:?}",
        checked.undeclared
    );

    write(
        &dir,
        &format!("{PAGE_DIR}/lib/format.ts"),
        &FORMAT_TS.replace("' '", "'-'"),
    );
    let stale = check_dir(&dir).await;
    assert_eq!(stale.unbuilt, [OUTPUT], "{:#?}", stale.problems);
    assert!(
        stale
            .problems
            .iter()
            .any(|problem| problem.contains("is not the build of")),
        "{:#?}",
        stale.problems
    );
    build(&dir).unwrap();
    let rebuilt = check_dir(&dir).await;
    assert!(rebuilt.problems.is_empty(), "{:#?}", rebuilt.problems);
}

#[nuclei::test]
async fn a_tsx_page_the_lint_refuses_is_never_built() {
    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());
    write(
        &dir,
        &format!("{PAGE_DIR}/lib/format.ts"),
        "export const title = (text: string): string => String(eval(text));\n",
    );

    let checked = check_dir(&dir).await;
    assert!(
        checked
            .problems
            .iter()
            .any(|problem| problem.contains("dynamic code")),
        "{:#?}",
        checked.problems
    );
    let refused = build(&dir).unwrap_err();
    assert!(
        format!("{refused:#}").contains("dynamic code"),
        "{refused:#}"
    );
    assert!(!dir.join(OUTPUT).exists(), "a refused page is not written");
}

#[nuclei::test]
async fn a_page_source_that_does_not_link_is_refused_with_its_reason() {
    for (card, reason) in [
        (
            "import chunk from 'lodash';\nexport const Card = chunk;\n",
            "\"lodash\" is refused",
        ),
        (
            "import fs from 'node:fs';\nexport const Card = fs;\n",
            "\"node:fs\" is refused",
        ),
        (
            "import '../page';\nexport const Card = null;\n",
            "in a cycle: page.tsx -> components/Card.tsx -> page.tsx",
        ),
        (
            "import '../../../manifest.json';\nexport const Card = null;\n",
            "leaves the page's source directory",
        ),
        (
            "export const Card = () => import('react');\n",
            "dynamic import()",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let dir = tsx_page_pack(root.path());
        write(&dir, &format!("{PAGE_DIR}/components/Card.tsx"), card);

        let checked = check_dir(&dir).await;
        assert!(
            checked
                .problems
                .iter()
                .any(|problem| problem.contains(reason)),
            "{reason}: {:#?}",
            checked.problems
        );
        let refused = build(&dir).unwrap_err();
        assert!(
            format!("{refused:#}").contains(reason),
            "{reason}: {refused:#}"
        );
    }
}

#[test]
fn a_tsx_draft_is_linted_and_previewed_as_its_compiled_module() {
    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());
    let entry = Located::at(&dir.join(PAGE_DIR).join("page.tsx"), Intent::Existing).unwrap();

    assert!(lint_file(&entry).unwrap().is_empty());
    let draft = draft_module(&entry).unwrap();
    assert_eq!(
        draft.source,
        compile_page_esm(&sources(), "page.tsx", None)
            .unwrap()
            .module
    );

    write(
        &dir,
        &format!("{PAGE_DIR}/lib/format.ts"),
        "export const title = (text: string) => eval(text);\n",
    );
    let findings = lint_file(&entry).unwrap();
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == "dynamic code"),
        "{findings:?}"
    );
}

#[test]
fn the_compiler_api_takes_sources_by_relative_path() {
    let compiled = compile_page_esm(&sources(), "./page.tsx", None).unwrap();
    assert!(
        compiled.module.contains("export default {"),
        "{}",
        compiled.module
    );

    let mut escaping = sources();
    escaping.insert(
        "./lib/format.ts".to_owned(),
        "export { title } from '../../shared/format';\n".to_owned(),
    );
    assert!(matches!(
        compile_page_esm(&escaping, "page.tsx", None),
        Err(PageCompileError::PathTraversal { .. })
    ));
}

#[nuclei::test]
async fn a_page_output_is_published_as_its_own_file_and_never_through_a_link() {
    let page_tsx = format!("{PAGE_DIR}/page.tsx");

    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());
    std::os::unix::fs::symlink("page.tsx", dir.join(OUTPUT)).unwrap();
    let refused = build(&dir).unwrap_err();
    assert!(
        format!("{refused:#}").contains("must be a regular file of its own"),
        "{refused:#}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(&page_tsx)).unwrap(),
        PAGE_TSX
    );

    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());
    std::fs::hard_link(dir.join(&page_tsx), dir.join(OUTPUT)).unwrap();
    let refused = build(&dir).unwrap_err();
    assert!(
        format!("{refused:#}").contains("is a hard link to another file"),
        "{refused:#}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(&page_tsx)).unwrap(),
        PAGE_TSX
    );

    std::fs::remove_file(dir.join(OUTPUT)).unwrap();
    build(&dir).unwrap();
    let left_behind: Vec<String> = std::fs::read_dir(dir.join(PAGE_DIR))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".staging-"))
        .collect();
    assert!(left_behind.is_empty(), "{left_behind:?}");
    assert!(std::fs::symlink_metadata(dir.join(OUTPUT))
        .unwrap()
        .is_file());
}

#[nuclei::test]
async fn a_source_entry_that_cannot_be_read_is_a_refusal_not_a_hand_written_page() {
    let root = tempfile::tempdir().unwrap();
    let dir = tsx_page_pack(root.path());
    build(&dir).unwrap();
    let entry = dir.join(PAGE_DIR).join("page.tsx");
    let outside = root.path().join("outside.tsx");
    std::fs::rename(&entry, &outside).unwrap();

    for target in [outside.as_path(), Path::new("components/Card.tsx")] {
        std::os::unix::fs::symlink(target, &entry).unwrap();
        let checked = check_dir(&dir).await;
        assert!(
            checked
                .problems
                .iter()
                .any(|problem| problem.contains("cannot be built from")
                    && problem.contains("page.tsx")),
            "{:#?}",
            checked.problems
        );
        let refused = build(&dir).unwrap_err();
        assert!(
            format!("{refused:#}").contains("cannot be built from"),
            "{refused:#}"
        );
        std::fs::remove_file(&entry).unwrap();
    }

    let hand_written = check_dir(&dir).await;
    assert!(
        hand_written.problems.is_empty(),
        "with no entry beside it the module is hand-written: {:#?}",
        hand_written.problems
    );
}

#[test]
fn a_build_reads_sources_never_another_builds_output() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    write(
        dir,
        "page.tsx",
        "import { label } from './other.js';\nexport default { id: 'p', name: 'P', register() { return label; } };\n",
    );
    write(dir, "other.ts", "export const label: string = 'source';\n");
    let entry = Located::at(&dir.join("page.tsx"), Intent::Existing).unwrap();
    let clean = draft_module(&entry).unwrap().source;
    assert!(
        clean.contains("'source'") || clean.contains("\"source\""),
        "{clean}"
    );

    write(dir, "other.js", "export const label = 'stale build';\n");
    write(dir, "page.js", "export default { id: 'stale' };\n");
    assert_eq!(draft_module(&entry).unwrap().source, clean);

    write(dir, "plain.js", "export const label = 'hand-written';\n");
    write(
        dir,
        "page.tsx",
        "import { label } from './plain.js';\nexport default { id: 'p', name: 'P', register() { return label; } };\n",
    );
    assert!(draft_module(&entry)
        .unwrap()
        .source
        .contains("hand-written"));
}

#[test]
fn only_the_files_an_entry_reaches_count_against_its_source_budget() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let over = format!("//{}\n", "a".repeat(MAX_SOURCE_BYTES));
    write(dir, "unreached.ts", &over);
    write(dir, "node_modules/dep/index.ts", "export const dep = 1;\n");
    write(
        dir,
        "page.ts",
        "export default { id: 'p', name: 'P', register() {} };\n",
    );
    let entry = Located::at(&dir.join("page.ts"), Intent::Existing).unwrap();
    draft_module(&entry).expect("a file the entry does not import is not read");

    write(
        dir,
        "page.ts",
        "import './node_modules/dep/index';\nexport default { id: 'p', name: 'P', register() {} };\n",
    );
    let skipped = draft_module(&entry).unwrap_err();
    assert!(
        format!("{skipped:#}").contains("names no source file"),
        "{skipped:#}"
    );

    write(
        dir,
        "page.ts",
        "import './unreached';\nexport default { id: 'p', name: 'P', register() {} };\n",
    );
    let refused = draft_module(&entry).unwrap_err();
    assert!(
        refused.chain().any(|cause| matches!(
            cause.downcast_ref::<PageCompileError>(),
            Some(PageCompileError::SourcesTooLarge { limit }) if *limit == MAX_SOURCE_BYTES
        )),
        "{refused:#}"
    );
}
