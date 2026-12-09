use super::support::{all_rust_sources, repo_root};
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

#[derive(Default)]
struct RigPathVisitor {
    sites: usize,
}

fn rig_use_roots(tree: &syn::UseTree) -> usize {
    match tree {
        syn::UseTree::Path(syn::UsePath { ident, .. })
        | syn::UseTree::Rename(syn::UseRename { ident, .. })
        | syn::UseTree::Name(syn::UseName { ident }) => usize::from(ident == "rig"),
        syn::UseTree::Group(group) => group.items.iter().map(rig_use_roots).sum(),
        _ => 0,
    }
}

fn starts_with_rig(path: &syn::Path) -> bool {
    path.segments.len() > 1
        && path
            .segments
            .first()
            .is_some_and(|first| first.ident == "rig")
}

fn macro_names_rig(mut cursor: syn::buffer::Cursor) -> bool {
    while !cursor.eof() {
        if let Some((inside, _, _, next)) = cursor.any_group() {
            if macro_names_rig(inside) {
                return true;
            }
            cursor = next;
        } else if let Some((ident, next)) = cursor.ident() {
            let path = next.punct().is_some_and(|(colon, after)| {
                colon.as_char() == ':' && after.punct().is_some_and(|(p, _)| p.as_char() == ':')
            });
            if ident == "rig" && path {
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

impl<'ast> Visit<'ast> for RigPathVisitor {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.sites += rig_use_roots(&item.tree);
        visit::visit_item_use(self, item);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if item.ident == "rig" {
            self.sites += 1;
        }
        visit::visit_item_extern_crate(self, item);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if starts_with_rig(path) {
            self.sites += 1;
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        let tokens = syn::buffer::TokenBuffer::new2(invocation.tokens.clone());
        if macro_names_rig(tokens.begin()) {
            self.sites += 1;
        }
        visit::visit_macro(self, invocation);
    }
}

fn rig_path_sites(syntax: &syn::File) -> usize {
    let mut visitor = RigPathVisitor::default();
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
        .into_owned()
}

const RIG_PACKAGE_NAMES: [&str; 3] = ["rig-core", "rig_core", "jackzampolin/rig"];

/// Provider types, wires and clients are this workspace's own: no manifest
/// under `crates/` or `apps/`, nor the workspace manifest, its lockfile or the
/// hakari configuration, names the `rig-core` package or its fork.
#[test]
fn no_crate_depends_on_rig() {
    let root = repo_root();
    let mut files = vec![
        root.join("Cargo.toml"),
        root.join("Cargo.lock"),
        root.join(".config/hakari.toml"),
    ];
    for directory in ["crates", "apps"] {
        manifests(&root.join(directory), &mut files);
    }
    let naming: Vec<String> = files
        .iter()
        .filter(|path| {
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            RIG_PACKAGE_NAMES.iter().any(|name| text.contains(name))
        })
        .map(|path| relative(&root, path))
        .collect();
    assert!(
        naming.is_empty(),
        "{RIG_PACKAGE_NAMES:?} is named by {naming:?}"
    );
}

/// No Rust file under `crates/` or `apps/`, tests included, names a `rig::`
/// path.
#[test]
fn no_source_names_rig() {
    let root = repo_root();
    let mut sources = Vec::new();
    for directory in ["crates", "apps"] {
        all_rust_sources(&root.join(directory), &mut sources);
    }
    assert!(sources.len() > 1000, "the scan reached the workspace");
    let naming: Vec<String> = sources
        .iter()
        .filter(|path| {
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            let syntax = syn::parse_file(&text)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            rig_path_sites(&syntax) > 0
        })
        .map(|path| relative(&root, path))
        .collect();
    assert!(naming.is_empty(), "`rig::` is named by {naming:?}");
}

#[test]
fn rig_scan_counts_paths_uses_and_macros_in_tests_too() {
    for (source, sites) in [
        ("use rig::completion::Usage;", 1),
        ("use rig::{client, completion};", 1),
        ("use rig as provider;", 1),
        ("extern crate rig as provider;", 1),
        ("use {rig as provider};", 1),
        ("pub use rig;", 1),
        ("pub use {rig};", 1),
        ("fn f(u: rig::completion::Usage) {}", 1),
        (
            "fn f() { let s = try_stream! { rig::streaming::x(); }; }",
            1,
        ),
        ("fn f(rig: R) { rig.call(); }", 0),
        ("#[cfg(test)] mod tests { use rig::completion::Usage; }", 1),
        (
            "#[cfg(test)] impl rig::completion::CompletionModel for M {}",
            1,
        ),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        assert_eq!(rig_path_sites(&syntax), sites, "{source}");
    }
}
