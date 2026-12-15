use super::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn files(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()))
        .collect()
}

fn compiled(entries: &[(&str, &str)], entry: &str) -> CompiledPage {
    compile_page_esm(&files(entries), entry, None)
        .unwrap_or_else(|error| panic!("the page must compile: {error}"))
}

fn refused(entries: &[(&str, &str)], entry: &str) -> PageCompileError {
    match compile_page_esm(&files(entries), entry, None) {
        Ok(compiled) => panic!("the page must be refused:\n{}", compiled.module),
        Err(error) => error,
    }
}

/// Runs a linked page that imports nothing from outside: its default export,
/// a function, is called with `input` in the embedded script engine.
fn run(entries: &[(&str, &str)], entry: &str, input: Value) -> Value {
    let module = compiled(entries, entry).module;
    assert!(!module.contains("import "), "{module}");
    assert_eq!(module.matches("export default ").count(), 1, "{module}");
    let script = module.replacen("export default ", "module.exports = ", 1);
    let outcome = crate::plugin::script_engine::eval(
        &script,
        "linked_page",
        &input,
        &crate::plugin::PluginBudget::default(),
    )
    .unwrap();
    assert_eq!(
        outcome.verdict,
        crate::plugin::PluginVerdict::Success,
        "{}\n{module}",
        outcome.diagnostics
    );
    outcome.output
}

const PLUGIN: &str = "export default { id: 'board', name: 'Board', register(ctx) {} };\n";

#[test]
fn a_typescript_page_loses_its_types_and_keeps_its_default_export() {
    let page = compiled(
        &[(
            "page.ts",
            "interface Ctx { register(area: string, value: unknown): void }\n\
             type Id = string;\n\
             const id: Id = 'board';\n\
             export default { id, name: 'Board' as string, register(ctx: Ctx): void { ctx.register('nav', null); } };\n",
        )],
        "page.ts",
    );
    assert_eq!(page.sources, ["page.ts"]);
    assert!(page.module.contains("export default {"), "{}", page.module);
    for gone in [
        "interface",
        "type Id",
        ": Id",
        ": Ctx",
        "as string",
        ": void",
    ] {
        assert!(!page.module.contains(gone), "{gone}: {}", page.module);
    }
    assert!(lint::lint(&page.module).is_empty());
}

#[test]
fn a_tsx_page_calls_the_automatic_jsx_runtime() {
    let page = compiled(
        &[(
            "page.tsx",
            "import { Group, Row, PLUGIN_PAGE_AREA } from '@gents/ux-sdk';\n\
             import { useState } from 'react';\n\
             function Page({ title }: { title: string }) {\n\
               const [count] = useState<number>(0);\n\
               return <Group title={title}><Row label=\"Count\">{count}</Row><></></Group>;\n\
             }\n\
             export default { id: 'board', name: 'Board', register(ctx: any) { ctx.register(PLUGIN_PAGE_AREA, { render: () => <Page title=\"Board\" /> }); } };\n",
        )],
        "page.tsx",
    );
    let module = &page.module;
    assert!(module.contains("from \"react/jsx-runtime\""), "{module}");
    let has_word_call = |callee: &str| {
        let needle = format!("{callee}(");
        module.match_indices(&needle).any(|(idx, _)| {
            idx == 0
                || !module.as_bytes()[idx - 1].is_ascii_alphanumeric()
                    && module.as_bytes()[idx - 1] != b'_'
        })
    };
    assert!(
        has_word_call("jsx") && has_word_call("jsxs"),
        "compiled TSX should use unprefixed jsx/jsxs calls: {module}"
    );
    assert!(
        !module.contains("_jsx(") && !module.contains("_jsxs("),
        "{module}"
    );
    assert!(
        module.contains("Fragment") && !module.contains("_Fragment"),
        "{module}"
    );
    assert!(
        !module.contains("<Group") && !module.contains("<Row"),
        "{module}"
    );
    let imports: Vec<&str> = module
        .lines()
        .filter(|line| line.starts_with("import "))
        .collect();
    assert_eq!(imports.len(), 3, "{imports:?}");
    for line in imports {
        assert!(
            lint::SDK_SPECIFIERS
                .iter()
                .any(|specifier| line.ends_with(&format!("from \"{specifier}\";"))),
            "{line}"
        );
    }
}

#[test]
fn a_multi_file_page_links_into_one_module_with_one_import_per_specifier() {
    let page = compiled(
        &[
            (
                "index.tsx",
                "import { Button } from './components/Button';\n\
                 import { format } from './lib/format';\n\
                 import { useState } from 'react';\n\
                 const label: string = format(1);\n\
                 function Page() { const [n] = useState(0); return <Button label={label + n} />; }\n\
                 export default { id: 'board', name: 'Board', register(ctx: any) { ctx.register('page', Page); } };\n",
            ),
            (
                "./components/Button.tsx",
                "import { useState as useLocalState } from 'react';\n\
                 import { format as show } from '../lib/format';\n\
                 const label = 'button';\n\
                 export function Button(props: { label: string }) {\n\
                   const [pressed] = useLocalState(false);\n\
                   return <button title={label}>{show(props.label.length)}{String(pressed)}</button>;\n\
                 }\n",
            ),
            (
                "./lib/format.ts",
                "const label = 'format';\n\
                 export const format = (n: number): string => `${label}${n}`;\n",
            ),
        ],
        "index.tsx",
    );
    let module = &page.module;
    assert_eq!(
        page.sources,
        ["lib/format.ts", "components/Button.tsx", "index.tsx"],
        "dependencies are evaluated before their importers"
    );
    assert!(
        !module.contains("from \"./") && !module.contains("from \"../"),
        "{module}"
    );
    assert_eq!(module.matches("from \"react\";").count(), 1, "{module}");
    assert_eq!(
        module.matches("from \"react/jsx-runtime\";").count(),
        1,
        "{module}"
    );
    assert!(
        module.contains("import { useState as useLocalState } from \"react\";"),
        "{module}"
    );
    assert!(module.contains("useLocalState(0)"), "{module}");
    let labels: BTreeSet<&str> = module
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("const label"))
        .filter_map(|rest| rest.split_once(" = ").map(|(suffix, _)| suffix))
        .collect();
    assert_eq!(labels.len(), 3, "each file keeps its own `label`: {module}");
    assert_eq!(module.matches("export ").count(), 1, "{module}");
}

#[test]
fn files_that_choose_the_same_names_keep_their_own_bindings() {
    let output = run(
        &[
            (
                "page.ts",
                "import { fromA } from './a';\n\
                 import { fromB } from './b';\n\
                 const helper = (): string => 'entry';\n\
                 export default function main() { return { a: fromA(), b: fromB(), entry: helper() }; }\n",
            ),
            ("a.ts", "const helper = () => 'a';\nexport const fromA = () => helper();\n"),
            (
                "b.ts",
                "const { helper } = { helper: () => 'b' };\nfunction inner() { const helper$1 = 1; return helper() + helper$1; }\nexport const fromB = () => inner();\n",
            ),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"a": "a", "b": "b1", "entry": "entry"}));
}

#[test]
fn an_import_reads_the_exporters_binding_live() {
    let output = run(
        &[
            (
                "page.ts",
                "import { count as total, increment } from './counter';\n\
                 import { base } from './other';\n\
                 export default function main() { increment(); increment(); return { total, base: base() }; }\n",
            ),
            (
                "counter.ts",
                "export let count = 0;\nexport function increment(): void { count += 1; }\n",
            ),
            ("other.ts", "const count = 100;\nexport const base = () => count;\n"),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"total": 2, "base": 100}));
}

#[test]
fn a_local_name_around_a_read_never_captures_an_import() {
    let output = run(
        &[
            (
                "page.ts",
                "import { format as show } from './lib';\n\
                 function render(format: string) { return show(format); }\n\
                 export default function main() { return { out: render('x') }; }\n",
            ),
            (
                "lib.ts",
                "export const format = (value: string) => 'L' + value;\n",
            ),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"out": "Lx"}));
}

#[test]
fn a_top_level_name_never_hides_a_global_another_file_reads() {
    let output = run(
        &[
            (
                "page.ts",
                "import { fake } from './dep';\n\
                 export default function main() { return { fake: fake(), real: Math.max(1, 2) }; }\n",
            ),
            (
                "dep.ts",
                "const Math = { max: (..._values: number[]) => -1 };\nexport const fake = () => Math.max(1, 2);\n",
            ),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"fake": -1, "real": 2}));
}

#[test]
fn re_exports_defaults_and_namespaces_resolve_to_their_declarations() {
    let output = run(
        &[
            (
                "page.ts",
                "import * as lib from './lib';\n\
                 import triple, { add as plus } from './lib/index.js';\n\
                 import Counter from './lib/counter';\n\
                 export default function main(input: { n: number }) {\n\
                   return {\n\
                     sum: lib.add(1, 2), plus: plus(2, 2), product: lib.mul(2, 3), double: lib.double(input.n),\n\
                     triple: triple(3), nested: lib.math.add(5, 5), counted: new Counter().next(),\n\
                     names: Object.keys(lib).sort(), frozen: Object.isFrozen(lib),\n\
                   };\n\
                 }\n",
            ),
            (
                "lib/index.ts",
                "export * from './math';\n\
                 export { default as mul } from './math';\n\
                 export { default as double } from './anonymous';\n\
                 export * as math from './math';\n\
                 const triple = (n: number) => n * 3;\n\
                 export { triple as default };\n",
            ),
            (
                "lib/math.ts",
                "export const add = (a: number, b: number) => a + b;\nexport default function mul(a: number, b: number) { return a * b; }\n",
            ),
            ("lib/anonymous.ts", "export default (n: number) => n * 2;\n"),
            (
                "lib/counter.ts",
                "export default class { private at = 0; next() { this.at += 1; return this.at; } }\n",
            ),
        ],
        "page.ts",
        json!({"n": 4}),
    );
    assert_eq!(
        output,
        json!({
            "sum": 3, "plus": 4, "product": 6, "double": 8, "triple": 9, "nested": 10,
            "counted": 1, "names": ["add", "default", "double", "math", "mul"], "frozen": true,
        })
    );
}

#[test]
fn type_only_imports_and_enums_compile_away() {
    let entries = [
        (
            "page.ts",
            "import type { Shape } from './types';\n\
             import { Kind, type Label } from './kinds';\n\
             const label: Label = 'k';\n\
             export default function main(): Shape & { label: string } { return { kind: Kind.Round, label }; }\n",
        ),
        ("types.ts", "export interface Shape { kind: number }\n"),
        ("kinds.ts", "export enum Kind { Square, Round }\nexport type Label = string;\n"),
    ];
    assert_eq!(
        compiled(&entries, "page.ts").sources,
        ["kinds.ts", "page.ts"]
    );
    assert_eq!(
        run(&entries, "page.ts", json!({})),
        json!({"kind": 1, "label": "k"})
    );
}

#[test]
fn a_default_export_named_in_a_specifier_is_exported_once_at_the_end() {
    let page = compiled(
        &[
            ("page.ts", "export { plugin as default, version } from './plugin';\n"),
            (
                "plugin.ts",
                "export const version = 1;\nexport const plugin = { id: 'board', name: 'Board', register() {} };\n",
            ),
        ],
        "page.ts",
    );
    assert!(
        page.module
            .trim_end()
            .ends_with("export { plugin as default, version };"),
        "{}",
        page.module
    );
}

#[test]
fn relative_imports_resolve_extensions_indexes_and_emitted_names() {
    let page = compiled(
        &[
            (
                "page.jsx",
                "import a from './a';\nimport b from './b.js';\nimport c from './c';\nimport d from './d.mjs';\nexport default { id: 'p', name: 'P', register() { return [a, b, c, d]; } };\n",
            ),
            ("a.tsx", "export default 'a';\n"),
            ("b.ts", "export default 'b';\n"),
            ("c/index.js", "export default 'c';\n"),
            ("d.mjs", "export default 'd';\n"),
        ],
        "./page.jsx",
    );
    assert_eq!(
        page.sources,
        ["a.tsx", "b.ts", "c/index.js", "d.mjs", "page.jsx"]
    );
}

#[test]
fn an_import_cycle_is_named_file_by_file() {
    let error = refused(
        &[
            ("page.ts", &format!("import './a';\n{PLUGIN}")),
            (
                "a.ts",
                "import { b } from './b';\nexport const a = () => b;\n",
            ),
            (
                "b.ts",
                "import { a } from './a';\nexport const b = () => a;\n",
            ),
        ],
        "page.ts",
    );
    assert!(
        matches!(&error, PageCompileError::ImportCycle { cycle } if cycle == "a.ts -> b.ts -> a.ts"),
        "{error}"
    );
    let own = refused(
        &[("page.ts", &format!("import './page';\n{PLUGIN}"))],
        "page.ts",
    );
    assert!(matches!(own, PageCompileError::ImportCycle { .. }), "{own}");
}

#[test]
fn an_import_never_leaves_the_source_directory() {
    for specifier in ["../secret", "./lib/../../secret", "../../etc/passwd"] {
        let error = refused(
            &[
                (
                    "page.ts",
                    &format!("import x from '{specifier}';\n{PLUGIN}"),
                ),
                ("lib/a.ts", "export default 1;\n"),
            ],
            "page.ts",
        );
        assert!(
            matches!(&error, PageCompileError::PathTraversal { importer, .. } if importer == "page.ts"),
            "{specifier}: {error}"
        );
    }
    let nested = refused(
        &[
            ("page.ts", &format!("import './lib/a';\n{PLUGIN}")),
            ("lib/a.ts", "import '../../outside';\n"),
        ],
        "page.ts",
    );
    assert!(
        matches!(nested, PageCompileError::PathTraversal { .. }),
        "{nested}"
    );
    for key in ["../page.ts", "/page.ts", "a/../../page.ts"] {
        let error = refused(&[(key, PLUGIN)], key);
        assert!(
            matches!(error, PageCompileError::InvalidPath { .. }),
            "{key}: {error}"
        );
    }
}

#[test]
fn only_the_loaders_specifiers_come_from_outside() {
    for (statement, specifier) in [
        ("import fs from 'node:fs';", "node:fs"),
        ("import _ from 'lodash';", "lodash"),
        ("import x from '/abs/file.js';", "/abs/file.js"),
        (
            "import x from 'https://example.com/x.js';",
            "https://example.com/x.js",
        ),
        ("export { x } from 'react-dom';", "react-dom"),
        (
            "export * from '@gents/ux-sdk/internal';",
            "@gents/ux-sdk/internal",
        ),
    ] {
        let error = refused(&[("page.ts", &format!("{statement}\n{PLUGIN}"))], "page.ts");
        assert!(
            matches!(&error, PageCompileError::DisallowedImport { specifier: refused, .. } if refused == specifier),
            "{statement}: {error}"
        );
        assert!(error.to_string().contains("react/jsx-runtime"), "{error}");
    }
    let star = refused(
        &[("page.ts", &format!("export * from 'react';\n{PLUGIN}"))],
        "page.ts",
    );
    assert!(
        matches!(star, PageCompileError::ExternalStarExport { .. }),
        "{star}"
    );
}

#[test]
fn an_import_only_types_use_is_erased_yet_still_held_to_the_rules() {
    let erased = compiled(
        &[(
            "page.ts",
            "import type { CSSProperties } from 'csstype';\n\
                 import { Shape } from './absent-at-runtime';\n\
                 const shape: Shape | CSSProperties | null = null;\n\
                 export default { id: 'p', name: 'P', register() { return shape; } };\n",
        )],
        "page.ts",
    );
    assert_eq!(erased.sources, ["page.ts"]);
    assert!(!erased.module.contains("import "), "{}", erased.module);
    for (statement, refusal) in [
        ("import { Unused } from 'lodash';", "\"lodash\" is refused"),
        (
            "import { Unused } from '../outside';",
            "leaves the page's source directory",
        ),
    ] {
        let error = refused(&[("page.ts", &format!("{statement}\n{PLUGIN}"))], "page.ts");
        assert!(error.to_string().contains(refusal), "{statement}: {error}");
    }
}

#[test]
fn a_dynamic_import_is_refused_wherever_it_is() {
    for source in [
        "const sdk = await import('@gents/ux-sdk');",
        "function later() { return import('./a'); }",
    ] {
        let error = refused(
            &[
                ("page.ts", &format!("{source}\n{PLUGIN}")),
                ("a.ts", "export default 1;\n"),
            ],
            "page.ts",
        );
        assert!(
            matches!(&error, PageCompileError::DynamicImport { path } if path == "page.ts"),
            "{source}: {error}"
        );
    }
    let nested = refused(
        &[
            ("page.ts", &format!("import './a';\n{PLUGIN}")),
            ("a.ts", "export const load = () => import('react');\n"),
        ],
        "page.ts",
    );
    assert!(
        matches!(&nested, PageCompileError::DynamicImport { path } if path == "a.ts"),
        "{nested}"
    );
}

#[test]
fn what_an_import_names_has_to_exist() {
    let unresolved = refused(
        &[(
            "page.ts",
            &format!("import x from './missing';\nconsole.log(x);\n{PLUGIN}"),
        )],
        "page.ts",
    );
    assert!(
        matches!(&unresolved, PageCompileError::UnresolvedImport { tried, .. } if tried.contains("missing.tsx") && tried.contains("missing/index.ts")),
        "{unresolved}"
    );
    let no_export = refused(
        &[
            (
                "page.ts",
                &format!("import {{ absent }} from './a';\nconsole.log(absent);\n{PLUGIN}"),
            ),
            ("a.ts", "export const present = 1;\n"),
        ],
        "page.ts",
    );
    assert!(
        matches!(&no_export, PageCompileError::MissingExport { name, .. } if name == "absent"),
        "{no_export}"
    );
    let stylesheet = refused(
        &[
            ("page.ts", &format!("import './page.css';\n{PLUGIN}")),
            ("page.css", ".a {}\n"),
        ],
        "page.ts",
    );
    assert!(
        matches!(&stylesheet, PageCompileError::UnsupportedSource { path } if path == "page.css"),
        "{stylesheet}"
    );
    let no_entry = refused(&[("page.ts", PLUGIN)], "other.ts");
    assert!(
        matches!(no_entry, PageCompileError::MissingEntry { .. }),
        "{no_entry}"
    );
    let no_default = refused(&[("page.ts", "export const plugin = {};\n")], "page.ts");
    assert!(
        matches!(no_default, PageCompileError::MissingDefaultExport { .. }),
        "{no_default}"
    );
    let twice = refused(&[("page.ts", PLUGIN), ("./page.ts", PLUGIN)], "page.ts");
    assert!(
        matches!(twice, PageCompileError::DuplicatePath { .. }),
        "{twice}"
    );
}

#[test]
fn a_syntax_error_names_its_file_and_position() {
    let error = refused(
        &[
            ("page.ts", &format!("import './broken';\n{PLUGIN}")),
            ("broken.ts", "export const a = 1;\nexport const b = ;\n"),
        ],
        "page.ts",
    );
    let PageCompileError::Syntax { path, message } = &error else {
        panic!("{error}");
    };
    assert_eq!(path, "broken.ts");
    assert!(message.starts_with("2:"), "{message}");
}

#[test]
fn the_linked_module_is_held_to_the_page_size_limit() {
    let filler = "x".repeat(MAX_PAGE_SOURCE_BYTES / 2);
    let half = format!("export const text = '{filler}';\n");
    let error = refused(
        &[
            (
                "page.ts",
                "import { text as a } from './a';\nimport { text as b } from './b';\nexport default { id: 'p', name: 'P', register() { return a + b; } };\n",
            ),
            ("a.ts", &half),
            ("b.ts", &half),
        ],
        "page.ts",
    );
    assert!(
        matches!(error, PageCompileError::TooLarge { bytes, limit } if bytes > limit && limit == MAX_PAGE_SOURCE_BYTES),
        "{error}"
    );
    let within = compiled(
        &[
            ("page.ts", "import { text } from './a';\nexport default { id: 'p', name: 'P', register() { return text; } };\n"),
            ("a.ts", &half),
        ],
        "page.ts",
    );
    assert!(within.module.len() <= MAX_PAGE_SOURCE_BYTES);
}

#[test]
fn the_linked_module_passes_the_lint_a_hand_written_page_passes() {
    let evaluated = refused(
        &[
            ("page.ts", &format!("import './stage';\n{PLUGIN}")),
            (
                "stage.ts",
                "export const run = (code: string): unknown => eval(code);\n",
            ),
        ],
        "page.ts",
    );
    let PageCompileError::Lint { findings } = &evaluated else {
        panic!("{evaluated}");
    };
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == "dynamic code"),
        "{findings:?}"
    );
    assert!(
        evaluated.to_string().contains("dynamic code"),
        "{evaluated}"
    );

    let themed = files(&[(
        "page.tsx",
        "export default { id: 'p', name: 'P', register() { return <b style={{ color: 'var(--board-accent)' }} />; } };\n",
    )]);
    let undefined = compile_page_esm(&themed, "page.tsx", None).unwrap_err();
    assert!(
        matches!(&undefined, PageCompileError::Lint { findings } if findings[0].rule == "undefined css token"),
        "{undefined}"
    );
    compile_page_esm(
        &themed,
        "page.tsx",
        Some(".board { --board-accent: var(--primary) }"),
    )
    .expect("the stylesheet defines the token for the module");
    bundle_page_esm(&themed, "page.tsx").expect("bundling alone does not lint");
}

#[test]
fn no_file_name_reaches_the_module_and_a_line_separator_in_one_is_refused() {
    for separator in ['\u{2028}', '\u{2029}', '\r', '\n'] {
        let name = format!("lib/a{separator}import('https://example.test/x');.ts");
        let error = refused(
            &[
                ("page.ts", PLUGIN),
                (name.as_str(), "export const a = 1;\n"),
            ],
            "page.ts",
        );
        assert!(
            matches!(error, PageCompileError::InvalidPath { .. }),
            "{error}"
        );
    }
    let page = compiled(
        &[
            (
                "page.ts",
                "import { a } from './lib/x;alert(1)';\nexport default { id: 'p', name: 'P', register() { return a; } };\n",
            ),
            ("lib/x;alert(1).ts", "export const a = 1;\n"),
        ],
        "page.ts",
    );
    assert_eq!(page.sources, ["lib/x;alert(1).ts", "page.ts"]);
    assert!(
        !page.module.contains("alert") && !page.module.contains("//"),
        "{}",
        page.module
    );
}

#[test]
fn the_lint_ends_a_line_comment_where_the_engine_does() {
    for terminator in ["\u{2028}", "\u{2029}", "\r", "\n"] {
        let source = format!("// note{terminator}eval('1');\n{PLUGIN}");
        let findings = lint::lint(&source);
        assert!(
            findings
                .iter()
                .any(|finding| finding.rule == "dynamic code"),
            "{terminator:?}: {findings:?}"
        );
    }
    assert!(lint::lint(&format!("// eval('1')\n{PLUGIN}")).is_empty());
}

#[test]
fn an_imported_binding_is_never_written() {
    for write in [
        "count = 5;",
        "count += 1;",
        "count++;",
        "({ count } = { count: 5 });",
        "[count] = [5];",
        "for (count of [5]) {}",
        "for (count in { a: 1 }) {}",
        "function later() { count = 5; }",
    ] {
        let error = refused(
            &[
                (
                    "page.ts",
                    &format!("import {{ count }} from './counter';\n{write}\n{PLUGIN}"),
                ),
                ("counter.ts", "export let count = 0;\n"),
            ],
            "page.ts",
        );
        assert!(
            matches!(&error, PageCompileError::ImportAssignment { path, name } if path == "page.ts" && name == "count"),
            "{write}: {error}"
        );
    }
    let namespace = refused(
        &[
            (
                "page.ts",
                &format!("import * as counter from './counter';\ncounter = null;\n{PLUGIN}"),
            ),
            ("counter.ts", "export let count = 0;\n"),
        ],
        "page.ts",
    );
    assert!(
        matches!(namespace, PageCompileError::ImportAssignment { .. }),
        "{namespace}"
    );
    let shadowed = run(
        &[
            (
                "page.ts",
                "import { count } from './counter';\n\
                 export default function main() { let count = 1; count += 1; return { count }; }\n",
            ),
            ("counter.ts", "export let count = 0;\n"),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(shadowed, json!({"count": 2}));
}

const STAR_A: (&str, &str) = (
    "a.ts",
    "export const shared = 'a';\nexport const onlyA = 'a';\n",
);
const STAR_B: (&str, &str) = (
    "b.ts",
    "export const shared = 'b';\nexport const onlyB = 'b';\n",
);

#[test]
fn a_name_two_star_exports_supply_differently_is_no_export() {
    let barrel = ("barrel.ts", "export * from './a';\nexport * from './b';\n");
    let named = refused(
        &[
            (
                "page.ts",
                &format!("import {{ shared }} from './barrel';\nconsole.log(shared);\n{PLUGIN}"),
            ),
            barrel,
            STAR_A,
            STAR_B,
        ],
        "page.ts",
    );
    assert!(
        matches!(&named, PageCompileError::AmbiguousExport { importer, specifier, name }
            if importer == "page.ts" && specifier == "./barrel" && name == "shared"),
        "{named}"
    );
    let re_exported = refused(
        &[
            ("page.ts", &format!("import './again';\n{PLUGIN}")),
            ("again.ts", "export { shared } from './barrel';\n"),
            barrel,
            STAR_A,
            STAR_B,
        ],
        "page.ts",
    );
    assert!(
        matches!(&re_exported, PageCompileError::AmbiguousExport { importer, .. } if importer == "again.ts"),
        "{re_exported}"
    );
    let namespace = run(
        &[
            (
                "page.ts",
                "import * as all from './barrel';\n\
                 import { onlyA, onlyB } from './barrel';\n\
                 export default function main() { return { names: Object.keys(all).sort(), onlyA, onlyB }; }\n",
            ),
            barrel,
            STAR_A,
            STAR_B,
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(
        namespace,
        json!({"names": ["onlyA", "onlyB"], "onlyA": "a", "onlyB": "b"})
    );
}

#[test]
fn one_binding_reached_through_two_star_exports_is_one_export() {
    let output = run(
        &[
            (
                "page.ts",
                "import { shared } from './barrel';\n\
                 import * as all from './barrel';\n\
                 export default function main() { return { shared, names: Object.keys(all) }; }\n",
            ),
            (
                "barrel.ts",
                "export * from './left';\nexport * from './right';\n",
            ),
            ("left.ts", "export * from './a';\n"),
            ("right.ts", "export * from './a';\n"),
            STAR_A,
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"shared": "a", "names": ["onlyA", "shared"]}));
}

#[test]
fn a_files_own_export_wins_over_its_star_exports() {
    let output = run(
        &[
            (
                "page.ts",
                "import { shared } from './barrel';\nexport default function main() { return { shared }; }\n",
            ),
            (
                "barrel.ts",
                "export * from './a';\nexport * from './b';\nexport const shared = 'own';\n",
            ),
            STAR_A,
            STAR_B,
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"shared": "own"}));
}

#[test]
fn a_re_export_nothing_imports_still_has_to_resolve() {
    let error = refused(
        &[
            ("page.ts", &format!("import './barrel';\n{PLUGIN}")),
            ("barrel.ts", "export { absent as renamed } from './a';\n"),
            STAR_A,
        ],
        "page.ts",
    );
    assert!(
        matches!(&error, PageCompileError::MissingExport { importer, specifier, name }
            if importer == "barrel.ts" && specifier == "./a" && name == "absent"),
        "{error}"
    );
    let from_entry = refused(
        &[
            (
                "page.ts",
                &format!("export {{ absent }} from './a';\n{PLUGIN}"),
            ),
            STAR_A,
        ],
        "page.ts",
    );
    assert!(
        matches!(from_entry, PageCompileError::MissingExport { .. }),
        "{from_entry}"
    );
}

#[test]
fn a_shared_star_export_graph_resolves_each_file_once() {
    let levels = 40;
    let mut entries: Vec<(String, String)> = Vec::new();
    for level in 0..levels {
        for side in ["l", "r"] {
            entries.push((
                format!("{side}{level}.ts"),
                format!(
                    "export * from './l{next}';\nexport * from './r{next}';\n",
                    next = level + 1
                ),
            ));
        }
    }
    entries.push((format!("l{levels}.ts"), "export const left = 'l';\n".into()));
    entries.push((
        format!("r{levels}.ts"),
        "export const right = 'r';\n".into(),
    ));
    entries.push((
        "page.ts".into(),
        "import * as all from './l0';\nimport { left, right } from './r0';\n\
         export default function main() { return { names: Object.keys(all), left, right }; }\n"
            .into(),
    ));
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    assert_eq!(
        run(&entries, "page.ts", json!({})),
        json!({"names": ["left", "right"], "left": "l", "right": "r"})
    );
}

#[test]
fn await_outside_a_function_is_refused() {
    for body in [
        "export const ready = await Promise.resolve(1);\n",
        "for await (const item of []) { console.log(item); }\nexport const ready = 1;\n",
        "export const ready = { value: [await 1] };\n",
    ] {
        let error = refused(
            &[
                (
                    "page.ts",
                    &format!("import {{ ready }} from './dep';\nconsole.log(ready);\n{PLUGIN}"),
                ),
                ("dep.ts", body),
            ],
            "page.ts",
        );
        assert!(
            matches!(&error, PageCompileError::TopLevelAwait { path } if path == "dep.ts"),
            "{body}: {error}"
        );
    }
    let entry = refused(
        &[("page.ts", &format!("await Promise.resolve();\n{PLUGIN}"))],
        "page.ts",
    );
    assert!(
        matches!(entry, PageCompileError::TopLevelAwait { .. }),
        "{entry}"
    );
    compiled(
        &[(
            "page.ts",
            "const load = async () => { for await (const item of []) { await item; } };\n\
             export default { id: 'p', name: 'P', async register() { await load(); } };\n",
        )],
        "page.ts",
    );
}

#[test]
fn an_export_name_never_becomes_a_binding_name() {
    let default_from_react = compiled(
        &[("page.ts", "export { useState as default } from 'react';\n")],
        "page.ts",
    );
    assert!(
        default_from_react
            .module
            .contains("export { useState as default };"),
        "{}",
        default_from_react.module
    );
    for entry in [
        "export { useState as default, useState as \"a quoted name\", useState as class } from 'react';\n",
        "export * as default from 'react';\n",
        "export * as \"a quoted name\" from 'react';\nexport { default } from 'react';\n",
        "export { default } from './dep';\nexport * as \"a quoted name\" from './dep';\nexport { value as let, value as arguments } from './dep';\n",
    ] {
        compiled(
            &[
                ("page.ts", entry),
                ("dep.ts", "export const value = 1;\nexport default { id: 'p' };\n"),
            ],
            "page.ts",
        );
    }
    let output = run(
        &[
            (
                "page.ts",
                "import viaDefault from './barrel';\nimport { class as viaKeyword } from './barrel';\n\
                 export default function main() { return { viaDefault, viaKeyword }; }\n",
            ),
            (
                "barrel.ts",
                "export { value as default, value as class } from './dep';\n",
            ),
            ("dep.ts", "export const value = 7;\n"),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"viaDefault": 7, "viaKeyword": 7}));
}

#[test]
fn a_local_named_object_never_captures_the_namespace_helper() {
    let output = run(
        &[
            (
                "page.ts",
                "import * as lib from './lib';\nimport { own } from './shadow';\n\
                 export default function main() { return { value: lib.value, own }; }\n",
            ),
            ("lib.ts", "export const value = 1;\n"),
            (
                "shadow.ts",
                "const Object = { freeze() { throw new Error('captured'); } };\nexport const own = typeof Object.freeze;\n",
            ),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(output, json!({"value": 1, "own": "function"}));
}

#[test]
fn a_renamed_proto_shorthand_stays_an_own_property() {
    let output = run(
        &[
            (
                "page.ts",
                "import { first } from './first';\nimport { literal, pattern } from './second';\n\
                 export default function main() { return { first, literal: literal(), pattern: pattern() }; }\n",
            ),
            ("first.ts", "const __proto__ = 'first';\nexport const first = __proto__;\n"),
            (
                "second.ts",
                "const { __proto__ } = { ['__proto__']: { marker: true } };\n\
                 export const literal = () => { const made = { __proto__ }; return [Object.keys(made), Object.getPrototypeOf(made) === Object.prototype]; };\n\
                 export const pattern = () => __proto__.marker;\n",
            ),
        ],
        "page.ts",
        json!({}),
    );
    assert_eq!(
        output,
        json!({"first": "first", "literal": [["__proto__"], true], "pattern": true})
    );
}

#[test]
fn what_transpiling_would_hide_is_refused_as_it_was_written() {
    let required = refused(
        &[(
            "page.ts",
            &format!("import fs = require('fs');\nconsole.log(fs);\n{PLUGIN}"),
        )],
        "page.ts",
    );
    assert!(
        matches!(&required, PageCompileError::RequireImport { path } if path == "page.ts"),
        "{required}"
    );
    let script = refused(
        &[
            ("page.tsx", &format!("import './inject';\n{PLUGIN}")),
            (
                "inject.tsx",
                "export const Inject = () => <div><script src=\"https://example.test/x.js\" /></div>;\n",
            ),
        ],
        "page.tsx",
    );
    assert!(
        matches!(&script, PageCompileError::ScriptElement { path } if path == "inject.tsx"),
        "{script}"
    );
}

#[test]
fn an_import_chain_is_followed_only_so_deep() {
    let chain = |length: usize| -> Vec<(String, String)> {
        let mut entries = vec![("page.ts".to_owned(), format!("import './m0';\n{PLUGIN}"))];
        for at in 0..length {
            let body = if at + 1 == length {
                "export const end = 1;\n".to_owned()
            } else {
                format!("import './m{}';\n", at + 1)
            };
            entries.push((format!("m{at}.ts"), body));
        }
        entries
    };
    let borrow = |entries: &[(String, String)]| -> BTreeMap<String, String> {
        entries.iter().cloned().collect()
    };
    bundle_page_esm(&borrow(&chain(MAX_IMPORT_DEPTH - 1)), "page.ts")
        .expect("a chain within the bound links");
    let error = bundle_page_esm(&borrow(&chain(MAX_IMPORT_DEPTH + 1)), "page.ts").unwrap_err();
    assert!(
        matches!(error, PageCompileError::ImportDepth { limit, .. } if limit == MAX_IMPORT_DEPTH),
        "{error}"
    );
}

#[test]
fn a_file_the_entry_never_reaches_is_never_read() {
    let page = compiled(
        &[
            ("page.ts", PLUGIN),
            ("unreached.ts", "this is not ( a module\n"),
            ("unreached.css", ".a {}\n"),
        ],
        "page.ts",
    );
    assert_eq!(page.sources, ["page.ts"]);
}

#[test]
fn star_export_fanout_hits_the_export_entry_cap() {
    let mut leaf = String::new();
    for i in 0..1_000 {
        leaf.push_str(&format!("export const x{i} = {i};\n"));
    }
    let mut files = BTreeMap::new();
    files.insert("leaf.ts".to_owned(), leaf);
    let mut entry = String::new();
    for barrel in 0..80 {
        files.insert(
            format!("b{barrel}.ts"),
            "export * from './leaf';\n".to_owned(),
        );
        entry.push_str(&format!("export * from './b{barrel}';\n"));
    }
    entry.push_str(PLUGIN);
    files.insert("page.ts".to_owned(), entry);
    let error = bundle_page_esm(&files, "page.ts").unwrap_err();
    assert!(
        matches!(error, PageCompileError::ExportLimit { limit } if limit == MAX_EXPORT_ENTRIES),
        "{error}"
    );
}

#[test]
fn oversized_link_expansion_fails_fast_at_the_output_cap() {
    // 95k shorthand refs `{a}` (~760 KiB after transpile/codegen, under 1 MiB)
    // expand to `{ a: a$1 }` (~1.2 MiB) during linking when `a` collides with `./dep`.
    let count = 95_000;
    let mut items = String::with_capacity(count * 4);
    for i in 0..count {
        if i > 0 {
            items.push(',');
        }
        items.push_str("{a}");
    }
    let dep = "export const a = 1;\n";
    let entry = format!(
        "import {{ a as depA }} from './dep';\nconst a = depA;\nconst list = [{items}];\n{PLUGIN}"
    );
    assert!(
        entry.len() < MAX_PAGE_SOURCE_BYTES,
        "input {} must be under 1 MiB to test link-time expansion",
        entry.len()
    );
    let mut files = BTreeMap::new();
    files.insert("dep.ts".to_owned(), dep.to_owned());
    files.insert("page.ts".to_owned(), entry);
    let error = bundle_page_esm(&files, "page.ts").unwrap_err();
    assert!(
        matches!(
            error,
            PageCompileError::TooLarge { bytes, limit }
                if limit == MAX_PAGE_SOURCE_BYTES && bytes > limit && bytes <= limit + 32
        ),
        "expected fast-fail near 1 MiB cap, got {error}"
    );
}
