use super::support::{named_exceptions, with_inventory};
use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

/// Cargo's compile-time `env!("CARGO_MANIFEST_DIR")`,
/// `env!("CARGO_MANIFEST_PATH")`, `env!("CARGO")`, `env!("CARGO_BIN_EXE_<name>")`
/// and `env!("CARGO_TARGET_TMPDIR")` bake the build machine's paths into the
/// binary. An archived test binary runs on another machine, in another
/// checkout (`cargo nextest run --archive-file --workspace-remap`), where
/// those paths do not exist. There Cargo and nextest set `CARGO_MANIFEST_DIR`
/// in the environment of every test, and `CARGO_BIN_EXE_<name>` in that of
/// integration tests and benchmarks only, never unit tests. Code a test runs
/// reads `gents_store::test_support::manifest_dir()` (below the store,
/// `std::env::var_os("CARGO_MANIFEST_DIR")`), a per-crate binary helper over
/// `std::env::var_os("CARGO_BIN_EXE_<name>")`, and
/// `gents_store::test_support::target_tmp_dir()`. A path inside `include!`,
/// `include_str!`, `include_bytes!` or `stringify!` is read by the compiler
/// and does not count, nor does a package's build script, which Cargo runs
/// with its own environment. Each exception names why no archived test
/// reaches its path.
#[rustfmt::skip]
const BUILD_PATH_EXCEPTIONS: &[(&str, usize, &str)] = &[
    ("crates/gents-cli/src/bin/schema_gen.rs", 1, "the schema generator is run with cargo run from the checkout it rewrites; no test runs it"),
    ("crates/gents-desktop-bridge/src/bin/typegen.rs", 1, "the bindings generator is run with cargo run from the checkout it rewrites; no test runs it"),
    ("crates/gents-lean-vocab/examples/decoders_from_snapshot/main.rs", 1, "a regeneration tool run with cargo run from the checkout it rewrites; no test runs it"),
    ("crates/gents-lean-vocab/examples/regenerate_household_policy.rs", 1, "a regeneration tool run with cargo run from the checkout it rewrites; no test runs it"),
];

const COMPILER_READS: [&str; 4] = ["include", "include_str", "include_bytes", "stringify"];

const BUILD_PATH_VARIABLES: [&str; 4] = [
    "CARGO",
    "CARGO_MANIFEST_DIR",
    "CARGO_MANIFEST_PATH",
    "CARGO_TARGET_TMPDIR",
];

fn names_build_path(arguments: TokenStream) -> bool {
    let Some(TokenTree::Literal(variable)) = arguments.into_iter().next() else {
        return false;
    };
    let syn::Lit::Str(variable) = syn::Lit::new(variable) else {
        return false;
    };
    let variable = variable.value();
    BUILD_PATH_VARIABLES.contains(&variable.as_str()) || variable.starts_with("CARGO_BIN_EXE_")
}

fn build_path_sites(tokens: TokenStream) -> usize {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    let mut sites = 0;
    for (index, token) in tokens.iter().enumerate() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        let invoked = match (index.checked_sub(2), index.checked_sub(1)) {
            (Some(name), Some(bang)) => match (&tokens[name], &tokens[bang]) {
                (TokenTree::Ident(name), TokenTree::Punct(bang)) if bang.as_char() == '!' => {
                    Some(name.to_string())
                }
                _ => None,
            },
            _ => None,
        };
        match invoked.as_deref() {
            Some(name) if COMPILER_READS.contains(&name) => {}
            Some("env" | "option_env") if names_build_path(group.stream()) => sites += 1,
            _ => sites += build_path_sites(group.stream()),
        }
    }
    sites
}

fn source_sites(source: &str) -> usize {
    build_path_sites(source.parse().expect("Rust tokens"))
}

fn is_package_build_script(path: &Path) -> bool {
    path.file_name() == Some(OsStr::new("build.rs"))
        && path
            .parent()
            .is_some_and(|package| package.join("Cargo.toml").is_file())
}

#[test]
fn build_checkout_paths_are_read_at_run_time() {
    let actual: BTreeMap<String, usize> = with_inventory(|inventory| {
        let sources = inventory.workspace();
        assert!(sources.len() > 1000, "the scan reached the workspace");
        sources
            .iter()
            .filter(|file| !is_package_build_script(&file.path))
            .map(|file| {
                let relative = file
                    .path
                    .strip_prefix(inventory.root())
                    .expect("source under the repository")
                    .to_string_lossy()
                    .replace('\\', "/");
                (relative, source_sites(file.text()))
            })
            .filter(|(_, sites)| *sites > 0)
            .collect()
    });
    named_exceptions(
        "build checkout path",
        BUILD_PATH_EXCEPTIONS,
        &actual,
        "compile-time build path(s)",
        "read gents_store::test_support::manifest_dir() (below the store, std::env::var_os(\"CARGO_MANIFEST_DIR\")), std::env::var_os(\"CARGO_BIN_EXE_<name>\") or std::env::var_os(\"CARGO\") at run time, or use gents_store::test_support::target_tmp_dir()",
    );
}

#[test]
fn build_path_scan_counts_baked_paths_and_skips_compiler_includes() {
    for (source, sites) in [
        ("fn f() { Path::new(env!(\"CARGO_MANIFEST_DIR\")); }", 1),
        ("fn f() { Command::new(env!(\"CARGO_BIN_EXE_gents-shell\")); }", 1),
        ("fn f() { tempdir_in(env!(\"CARGO_TARGET_TMPDIR\")); }", 1),
        ("fn f() { option_env!(\"CARGO_BIN_EXE_gents\"); }", 1),
        ("fn f() { Command::new(env!(\"CARGO\")); }", 1),
        ("fn f() { Path::new(env!(\"CARGO_MANIFEST_PATH\")); }", 1),
        ("fn f() { option_env!(\"CARGO_MANIFEST_PATH\"); }", 1),
        ("const P: &str = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src\");", 1),
        ("fn f() { format!(\"{}/a\", env!(\"CARGO_MANIFEST_DIR\")); }", 1),
        ("#[cfg(test)] mod tests { fn f() { assert!(Path::new(env!(\"CARGO_MANIFEST_DIR\")).exists()); } }", 1),
        ("fn f() { var_os(\"CARGO_MANIFEST_DIR\").unwrap_or_else(|| env!(\"CARGO_MANIFEST_DIR\").into()); }", 1),
        ("const S: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/a.json\"));", 0),
        ("include!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));", 0),
        ("const B: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/a.bin\"));", 0),
        ("const S: &str = stringify!(env!(\"CARGO_MANIFEST_DIR\"));", 0),
        ("fn f() { std::env::var_os(\"CARGO\"); }", 0),
        ("fn f() { env!(\"CARGO_PKG_NAME\"); }", 0),
        ("fn f() { std::env::var_os(\"CARGO_MANIFEST_DIR\"); }", 0),
        ("fn f() { std::env::var_os(\"CARGO_BIN_EXE_gents\"); }", 0),
        ("fn f() { env!(\"CARGO_PKG_VERSION\"); }", 0),
    ] {
        assert_eq!(source_sites(source), sites, "{source}");
    }
}
