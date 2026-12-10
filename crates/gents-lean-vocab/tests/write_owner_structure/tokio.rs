use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};

use super::support::{all_rust_sources, repo_root, toml_file};

const BANNED_TOKIO_CRATES: [&str; 4] = ["tokio", "tokio-util", "tokio-rustls", "tokio-tungstenite"];

const BANNED_TOKIO_IDENTS: [&str; 4] = ["tokio", "tokio_util", "tokio_rustls", "tokio_tungstenite"];

const ALLOWED_TOKIO_MANIFEST_PREFIXES: [&str; 2] = [
    "apps/gents-desktop/src-tauri/",
    "crates/gents-desktop-bridge/",
];

const ALLOWED_TOKIO_SOURCE_PREFIXES: [&str; 2] = [
    "apps/gents-desktop/src-tauri/",
    "crates/gents-desktop-bridge/",
];

#[derive(Default)]
struct TokioPathVisitor {
    sites: usize,
}

fn is_tokio_ident(ident: &syn::Ident) -> bool {
    BANNED_TOKIO_IDENTS.iter().any(|banned| ident == banned)
}

fn tokio_use_roots(tree: &syn::UseTree) -> usize {
    match tree {
        syn::UseTree::Path(syn::UsePath { ident, .. })
        | syn::UseTree::Rename(syn::UseRename { ident, .. })
        | syn::UseTree::Name(syn::UseName { ident }) => usize::from(is_tokio_ident(ident)),
        syn::UseTree::Group(group) => group.items.iter().map(tokio_use_roots).sum(),
        _ => 0,
    }
}

fn starts_with_tokio(path: &syn::Path) -> bool {
    path.segments.len() > 1
        && path
            .segments
            .first()
            .is_some_and(|first| is_tokio_ident(&first.ident))
}

fn tokens_name_tokio(mut cursor: syn::buffer::Cursor) -> bool {
    while !cursor.eof() {
        if let Some((inside, _, _, next)) = cursor.any_group() {
            if tokens_name_tokio(inside) {
                return true;
            }
            cursor = next;
        } else if let Some((ident, next)) = cursor.ident() {
            let path = next.punct().is_some_and(|(colon, after)| {
                colon.as_char() == ':' && after.punct().is_some_and(|(p, _)| p.as_char() == ':')
            });
            if is_tokio_ident(&ident) && path {
                return true;
            }
            cursor = next;
        } else if let Some((_, next)) = cursor.token_tree() {
            cursor = next;
        } else {
            break;
        }
    }
    false
}

impl<'ast> Visit<'ast> for TokioPathVisitor {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.sites += tokio_use_roots(&item.tree);
        visit::visit_item_use(self, item);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if is_tokio_ident(&item.ident) {
            self.sites += 1;
        }
        visit::visit_item_extern_crate(self, item);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if starts_with_tokio(path) {
            self.sites += 1;
        }
        visit::visit_path(self, path);
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if starts_with_tokio(attr.path()) {
            self.sites += 1;
        }
        if let syn::Meta::List(list) = &attr.meta {
            let tokens = syn::buffer::TokenBuffer::new2(list.tokens.clone());
            if tokens_name_tokio(tokens.begin()) {
                self.sites += 1;
            }
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        let tokens = syn::buffer::TokenBuffer::new2(invocation.tokens.clone());
        if tokens_name_tokio(tokens.begin()) {
            self.sites += 1;
        }
        visit::visit_macro(self, invocation);
    }
}

fn tokio_path_sites(syntax: &syn::File) -> usize {
    let mut visitor = TokioPathVisitor::default();
    visitor.visit_file(syntax);
    visitor.sites
}

fn manifests(directory: &Path, output: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_none_or(|name| name != "target" && name != "node_modules")
            {
                manifests(&path, output);
            }
        } else if path.file_name().is_some_and(|name| name == "Cargo.toml") {
            output.push(path);
        }
    }
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn dependency_tables(manifest: &toml::Table) -> Vec<(&str, &toml::Table)> {
    let mut tables = Vec::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(table) = manifest.get(section).and_then(toml::Value::as_table) {
            tables.push((section, table));
        }
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(table) = target.get(section).and_then(toml::Value::as_table) {
                    tables.push((section, table));
                }
            }
        }
    }
    tables
}

/// Non-desktop crates run on `nuclei` + `edge::Edge`. Direct `tokio*`
/// dependencies are confined to the Tauri desktop leaves (with `tokio`
/// optional behind `tauri-host` in `gents-desktop-bridge`), while `vera`
/// reaches `edge/compat` through `edge`'s feature flag.
#[test]
fn tokio_manifests_stay_confined_to_desktop_leaves_and_vera() {
    let root = repo_root();
    let mut files = Vec::new();
    for directory in ["crates", "apps"] {
        manifests(&root.join(directory), &mut files);
    }
    let mut violations = Vec::new();
    for path in files {
        let rel = relative(&root, &path);
        if rel == "crates/gents-workspace-hack/Cargo.toml" {
            continue;
        }
        let manifest = toml_file(&path);
        let allowed_desktop_leaf = ALLOWED_TOKIO_MANIFEST_PREFIXES
            .iter()
            .any(|prefix| rel.starts_with(prefix));

        for (section, table) in dependency_tables(&manifest) {
            for (name, spec) in table {
                let package = spec
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(name.as_str());
                if !BANNED_TOKIO_CRATES.contains(&package) {
                    continue;
                }
                if !allowed_desktop_leaf {
                    violations.push(format!(
                        "{rel}: [{section}] depends on `{package}` outside desktop leaves"
                    ));
                    continue;
                }
                if package != "tokio" {
                    violations.push(format!(
                        "{rel}: [{section}] depends on `{package}`; only `tokio` is permitted in desktop leaves"
                    ));
                    continue;
                }
                if rel == "crates/gents-desktop-bridge/Cargo.toml" {
                    let optional = spec
                        .get("optional")
                        .and_then(toml::Value::as_bool)
                        .unwrap_or(false);
                    if section != "dependencies" || !optional {
                        violations.push(format!(
                            "{rel}: `tokio` in [{section}] must be optional behind `tauri-host`"
                        ));
                    }
                }
            }
        }

        if rel == "crates/gents-desktop-bridge/Cargo.toml" {
            let features = manifest
                .get("features")
                .and_then(toml::Value::as_table)
                .expect("gents-desktop-bridge features");
            for (feature, enables) in features {
                let enables_tokio = enables
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(toml::Value::as_str)
                    .any(|entry| {
                        entry == "dep:tokio" || entry == "tokio" || entry.starts_with("tokio/")
                    });
                if enables_tokio && feature != "tauri-host" {
                    violations.push(format!(
                        "{rel}: feature `{feature}` enables `tokio`; only `tauri-host` may enable it"
                    ));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "tokio dependencies must stay confined to desktop leaves:\n{}",
        violations.join("\n")
    );
}

/// No Rust file outside the Tauri desktop leaves names `tokio::`, `tokio_util::`,
/// `tokio_rustls::`, `tokio_tungstenite::`, `#[tokio::test]`, or `#[tokio::main]`.
#[test]
fn tokio_sources_stay_confined_to_desktop_leaves_and_vera() {
    let root = repo_root();
    let mut sources = Vec::new();
    for directory in ["crates", "apps"] {
        all_rust_sources(&root.join(directory), &mut sources);
    }
    assert!(sources.len() > 1000, "the scan reached the workspace");
    let violations: Vec<String> = sources
        .iter()
        .filter_map(|path| {
            let rel = relative(&root, path);
            if ALLOWED_TOKIO_SOURCE_PREFIXES
                .iter()
                .any(|prefix| rel.starts_with(prefix))
            {
                return None;
            }
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            let syntax = syn::parse_file(&text)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            let sites = tokio_path_sites(&syntax);
            (sites > 0).then(|| format!("{rel}: {sites} tokio reference(s)"))
        })
        .collect();
    assert!(
        violations.is_empty(),
        "tokio sources must stay confined to desktop leaves:\n{}",
        violations.join("\n")
    );
}

#[test]
fn tokio_scan_catches_uses_paths_macros_and_attributes() {
    for (source, expected_nonzero) in [
        ("use tokio::sync::Mutex;", true),
        ("use tokio_util::codec::Framed;", true),
        ("extern crate tokio as rt;", true),
        ("fn f() { let _ = tokio::spawn(async {}); }", true),
        ("fn f() { tokio::select! { _ = async {} => {} } }", true),
        ("#[tokio::test] async fn t() {}", true),
        ("#[tokio::main] async fn main() {}", true),
        ("fn f() { let _ = my_macro!(tokio::time::sleep(d)); }", true),
        ("fn f(tokio: u32) { let _ = tokio; }", false),
        ("const NOTE: &str = \"tokio::spawn\";", false),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        let sites = tokio_path_sites(&syntax);
        assert_eq!(sites > 0, expected_nonzero, "source={source} sites={sites}");
    }
}

#[derive(Default)]
struct NucleiBlockOnVisitor {
    sites: usize,
}

fn use_tree_names_nuclei_block_on(tree: &syn::UseTree, in_nuclei: bool) -> usize {
    match tree {
        syn::UseTree::Path(syn::UsePath { ident, tree, .. }) => {
            if in_nuclei && ident == "block_on" {
                1
            } else {
                use_tree_names_nuclei_block_on(tree, ident == "nuclei")
            }
        }
        syn::UseTree::Name(syn::UseName { ident })
        | syn::UseTree::Rename(syn::UseRename { ident, .. }) => {
            usize::from(in_nuclei && ident == "block_on")
        }
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .map(|item| use_tree_names_nuclei_block_on(item, in_nuclei))
            .sum(),
        syn::UseTree::Glob(_) => 0,
    }
}

fn path_is_nuclei_block_on(path: &syn::Path) -> bool {
    path.segments.len() == 2
        && path.segments[0].ident == "nuclei"
        && path.segments[1].ident == "block_on"
}

fn tokens_name_nuclei_block_on(mut cursor: syn::buffer::Cursor) -> bool {
    while !cursor.eof() {
        if let Some((inside, _, _, next)) = cursor.any_group() {
            if tokens_name_nuclei_block_on(inside) {
                return true;
            }
            cursor = next;
        } else if let Some((ident, next)) = cursor.ident() {
            if ident == "nuclei" {
                if let Some((c1, after_c1)) = next.punct() {
                    if c1.as_char() == ':' {
                        if let Some((c2, after_c2)) = after_c1.punct() {
                            if c2.as_char() == ':' {
                                if let Some((member, _)) = after_c2.ident() {
                                    if member == "block_on" {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cursor = next;
        } else if let Some((_, next)) = cursor.token_tree() {
            cursor = next;
        } else {
            break;
        }
    }
    false
}

impl<'ast> Visit<'ast> for NucleiBlockOnVisitor {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.sites += use_tree_names_nuclei_block_on(&item.tree, false);
        visit::visit_item_use(self, item);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path_is_nuclei_block_on(path) {
            self.sites += 1;
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        let tokens = syn::buffer::TokenBuffer::new2(invocation.tokens.clone());
        if tokens_name_nuclei_block_on(tokens.begin()) {
            self.sites += 1;
        }
        visit::visit_macro(self, invocation);
    }
}

fn nuclei_block_on_sites(syntax: &syn::File) -> usize {
    let mut visitor = NucleiBlockOnVisitor::default();
    visitor.visit_file(syntax);
    visitor.sites
}

/// Explicit `nuclei::block_on` calls are banned in source code (work awaits on
/// the process `EdgeRuntime`), while `#[nuclei::test]` macro expansions remain
/// allowed without tripping Clippy's `disallowed-methods`.
#[test]
fn nuclei_block_on_stays_banned_in_sources() {
    let root = repo_root();
    let mut sources = Vec::new();
    for directory in ["crates", "apps"] {
        all_rust_sources(&root.join(directory), &mut sources);
    }
    let violations: Vec<String> = sources
        .iter()
        .filter_map(|path| {
            let rel = relative(&root, path);
            if rel == "crates/gents-lean-vocab/tests/write_owner_structure/tokio.rs" {
                return None;
            }
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            let syntax = syn::parse_file(&text)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            let sites = nuclei_block_on_sites(&syntax);
            (sites > 0).then(|| format!("{rel}: {sites} explicit nuclei::block_on site(s)"))
        })
        .collect();
    assert!(
        violations.is_empty(),
        "explicit nuclei::block_on calls are banned:\n{}",
        violations.join("\n")
    );
}

#[test]
fn nuclei_block_on_scan_catches_direct_uses_and_allows_test_attr() {
    for (source, expected_nonzero) in [
        ("use nuclei::block_on;", true),
        ("use nuclei::{block_on, spawn};", true),
        ("fn f() { nuclei::block_on(async {}); }", true),
        ("fn f() { ::nuclei::block_on(async {}); }", true),
        ("fn f() { my_macro!(nuclei::block_on(async {})); }", true),
        ("#[nuclei::test] async fn t() {}", false),
        ("const NOTE: &str = \"nuclei::block_on\";", false),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        let sites = nuclei_block_on_sites(&syntax);
        assert_eq!(sites > 0, expected_nonzero, "source={source} sites={sites}");
    }
}

/// Binary entry points that construct a dedicated single-thread `nuclei`
/// runtime (`nuclei::runtime::Builder`) off the process `EdgeRuntime`.
/// Kept in AST enforcement rather than `clippy.toml` because
/// `#[nuclei::test(...)]` macro expansions invoke `nuclei::runtime::Runtime::block_on`.
const NUCLEI_RUNTIME_BUILDER_OWNERS: &[&str] = &[
    "apps/gents-desktop/src-tauri/src/main.rs",
    "crates/gents-client-host/src/main.rs",
    "crates/gents-desktop/src/main.rs",
];

#[derive(Default)]
struct NucleiBuilderVisitor {
    sites: usize,
}

fn path_names_nuclei_builder(path: &syn::Path) -> bool {
    let segs: Vec<&syn::Ident> = path.segments.iter().map(|s| &s.ident).collect();
    match segs.as_slice() {
        [a, b, ..] if *a == "nuclei" && (*b == "Builder" || *b == "Runtime") => true,
        [a, b, c, ..]
            if *a == "nuclei" && *b == "runtime" && (*c == "Builder" || *c == "Runtime") =>
        {
            true
        }
        _ => false,
    }
}

impl<'ast> Visit<'ast> for NucleiBuilderVisitor {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path_names_nuclei_builder(path) {
            self.sites += 1;
        }
        visit::visit_path(self, path);
    }
}

#[test]
fn nuclei_runtime_builder_stays_confined_to_entry_points() {
    let root = repo_root();
    let mut sources = Vec::new();
    for directory in ["crates", "apps"] {
        all_rust_sources(&root.join(directory), &mut sources);
    }
    let violations: Vec<String> = sources
        .iter()
        .filter_map(|path| {
            let rel = relative(&root, path);
            if NUCLEI_RUNTIME_BUILDER_OWNERS.contains(&rel.as_str())
                || is_test_source(&rel)
                || rel.contains("/test_support")
            {
                return None;
            }
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            let syntax = syn::parse_file(&text)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            // Strip `#[cfg(test)]` items from production files.
            let non_test = syn::File {
                shebang: syntax.shebang,
                attrs: syntax.attrs,
                items: syntax
                    .items
                    .into_iter()
                    .filter(|item| !item_is_cfg_test(item))
                    .collect(),
            };
            let mut visitor = NucleiBuilderVisitor::default();
            visitor.visit_file(&non_test);
            (visitor.sites > 0).then(|| {
                format!(
                    "{rel}: {} nuclei::runtime::Builder/Runtime site(s)",
                    visitor.sites
                )
            })
        })
        .collect();
    assert!(
        violations.is_empty(),
        "production code must use EdgeRuntime, not nuclei::runtime::Builder/Runtime:\n{}",
        violations.join("\n")
    );
}

fn is_test_source(rel: &str) -> bool {
    rel.contains("/tests/")
        || rel.ends_with("_tests.rs")
        || rel.ends_with("/tests.rs")
        || rel.contains("/examples/")
}

fn item_is_cfg_test(item: &syn::Item) -> bool {
    let attrs = match item {
        syn::Item::Mod(m) => &m.attrs,
        syn::Item::Fn(f) => &f.attrs,
        _ => return false,
    };
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .meta
                .require_list()
                .ok()
                .is_some_and(|list| list.tokens.to_string().contains("test"))
    })
}
