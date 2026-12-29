use super::support::{
    all_rust_sources, cfg_test, item_cfg_test, named_exceptions, production_site_counts, repo_root,
    Workspace,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

/// Behaviour comes from configuration documents and command-line flags, never
/// from the process environment: a variable is invisible to the store, to
/// other clients and to the model, and differs between the shell, the service
/// unit and the desktop that start the same runtime. This counts each
/// production `std::env::{var, var_os, vars, vars_os}` named as a path,
/// called or passed as a function (also through `use std::env::var`, and
/// inside macro arguments). It does not count `env!`/`option_env!`, which
/// Cargo resolves at compile time into a fixed property of the build, nor the
/// platform locators `home_dir`, `temp_dir`, `current_dir`, `current_exe` and
/// `args`, nor build scripts, which Cargo runs with its own environment, nor a
/// member no production build compiles (`Workspace::test_only`).
/// Each exception names why its reads are legitimately external.
#[rustfmt::skip]
const ENVIRONMENT_READ_EXCEPTIONS: &[(&str, usize, &str)] = &[
    ("apps/gents-desktop/src-tauri/src/bridge/browser.rs", 1, "HOME: expands a leading ~ in a user-typed path; legitimately external (platform discovery)"),
    ("apps/gents-desktop/src-tauri/src/bridge/links.rs", 1, "APPIMAGE: AppImage probe deciding how links open from a packaged Linux build; legitimately external"),
    ("apps/gents-desktop/src-tauri/src/bridge/terminal.rs", 1, "HOME, USER, SHELL, PATH and the rest of KEPT_ENV: what a login shell expects to find, handed to the person's own shell and nothing else kept; legitimately external"),
    ("apps/gents-desktop/src-tauri/src/runner/live_fixture/backend.rs", 1, "the API key variable a live-fixture backend names: the runner checks it is set before seeding a backend the runtime will read it from by name; legitimately external"),
    ("crates/gents-chatgpt-login/src/lib.rs", 1, "CODEX_CA_CERT and SSL_CERT_FILE: standard custom CA bundle convention; legitimately external"),
    ("crates/gents-cli/src/commands/chat/streaming.rs", 1, "NO_COLOR: standard convention disabling terminal colour; legitimately external"),
    ("crates/gents-cli/src/commands/eval/frame.rs", 1, "NO_COLOR: standard convention disabling terminal colour; legitimately external"),
    ("crates/gents-cli/src/commands/pack/scenario/load.rs", 1, "pack manifest ${VAR} interpolation: the pack author names operator-supplied variables; legitimately external"),
    ("crates/gents-cli/src/commands/pack/scenario/setup.rs", 1, "pack manifest ${VAR} interpolation: the pack author names operator-supplied variables; legitimately external"),
    ("crates/gents-cli/src/commands/shell/bang.rs", 1, "SHELL: the user's login shell, which a `!` command typed into the shell's message box runs under as the user; legitimately external"),
    ("crates/gents-cli/src/desired_state/load.rs", 1, "desired-state ${VAR} interpolation: the manifest names operator-supplied variables; legitimately external"),
    ("crates/gents-client-ops/src/init.rs", 1, "HOME: platform discovery for the default tool root before any configuration exists; legitimately external"),
    ("crates/gents-client-ops/src/pack/registry.rs", 1, "GENTS_REGISTRY_TOKEN: registry credential kept out of argv and shell history; legitimately external"),
    ("crates/gents-desktop-bridge/src/host_browser.rs", 4, "BROWSER, PATH, APPDIR and APPIMAGE: platform browser discovery and the AppImage probe; legitimately external"),
    ("crates/gents-desktop-bridge/src/package_tools.rs", 3, "PATH, APPDIR and APPIMAGE: reorders the package's own tools behind the host's; legitimately external"),
    ("crates/gents-desktop-bridge/src/tauri_commands/service_executable.rs", 3, "PATH, APPDIR and APPIMAGE: discovery of the gents executable and the AppImage probe; legitimately external"),
    ("crates/gents-desktop/src/main.rs", 1, "PATH: discovery of the desktop executable; legitimately external"),
    ("crates/gents-documents/src/inference_backend.rs", 1, "the variable an InferenceBackend document names as its API key source (auth kind environment); the document decides, legitimately external"),
    ("crates/gents-eval/src/runner/freeze/pack.rs", 1, "pack manifest ${VAR} interpolation: the pack author names operator-supplied variables; legitimately external"),
    ("crates/gents-host/src/serve.rs", 2, "the secret named by the metrics token flag (legitimately external) and HOME for the default working root (platform discovery)"),
    ("crates/gents-inference/src/clients/claude_messages/transport.rs", 2, "HTTPS_PROXY/https_proxy and NO_PROXY: standard proxy convention; legitimately external"),
    ("crates/gents-memory-embed/src/lib.rs", 1, "NEXTEST_WORKSPACE_ROOT and CARGO_MANIFEST_DIR (debug_assertions only): locates weights on disk in debug/test runs without linking 68 MB into every test binary; release builds embed them via include_bytes!"),
    ("crates/gents-pack/src/operations/pack.rs", 1, "pack variables whose declared source is the installer's own environment (Lean Pack.Operations.planEnvironment); legitimately external"),
    ("crates/gents-pack/src/pack/installation/host_roots.rs", 1, "pack manifest ${VAR} interpolation: the pack author names operator-supplied variables; legitimately external"),
    ("crates/gents-pack/src/plugin/host_imports.rs", 2, "passes the variables an installed plugin's consented env access names into its sandbox; the consent document decides, legitimately external"),
    ("crates/gents-service/src/host_environment.rs", 3, "APPDIR and APPIMAGE: discovers the package a host program is launched from, and reads the variables the launcher set to remove them; legitimately external"),
    ("crates/gents-service/src/native_service.rs", 7, "HOME, XDG_CONFIG_HOME, PATH, APPDIR and APPIMAGE: platform discovery of the service unit paths and the AppImage probe; legitimately external"),
    ("crates/gents-service/src/telemetry.rs", 1, "OTEL_EXPORTER_OTLP_* and OTEL_SERVICE_NAME: standard OpenTelemetry convention; legitimately external"),
    ("crates/gents-session/src/workspace/adapter.rs", 1, "inherits the process environment for a managed git child, minus the git variables it overrides; legitimately external"),
    ("crates/gents-shell/src/host.rs", 2, "TMUX and OSC7577_TOKEN: the multiplexer convention deciding passthrough wrapping, and herdr-core's resume secret, removed from the environment as it is read; legitimately external"),
    ("crates/gents-plugin-exec/src/service.rs", 1, "filters the host environment passed to a pack-owned native service according to its consented Manifold.env grant; legitimately external"),
    ("crates/gents-tools/src/ux_preview/browser.rs", 1, "PATH: platform discovery of a system browser; legitimately external"),
    ("crates/gents-tools/src/ux_preview/desktop.rs", 1, "DISPLAY or WAYLAND_DISPLAY: platform discovery of a graphical session for the Linux webview; legitimately external"),
    ("crates/gents/examples/serve_default_agent.rs", 1, "a developer example configured from the shell that runs it, never shipped; legitimately external"),
    ("crates/gents-observe/src/client_runtime/mod.rs", 1, "HOME: platform discovery of the user home before configuration exists; legitimately external"),
    ("crates/gents-voice/src/log.rs", 2, "GENTS_VOICE_LOG and HOME: a developer's diagnostic log override, and platform discovery of the home the default log path sits under; legitimately external"),
];

const ENVIRONMENT_READS: &[&str] = &["var", "var_os", "vars", "vars_os"];

#[derive(Default)]
struct EnvironmentReadVisitor {
    qualified: usize,
    bare: Vec<String>,
    imported: BTreeSet<String>,
}

fn qualified_environment_read<'a>(mut segments: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    let function = segments.next_back().unwrap_or_default();
    ENVIRONMENT_READS.contains(&function) && segments.next_back() == Some("env")
}

impl EnvironmentReadVisitor {
    fn imports(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        let from_env = prefix.last().is_some_and(|last| last == "env");
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.imports(prefix, &path.tree);
                prefix.pop();
            }
            syn::UseTree::Name(name) if from_env => {
                let name = name.ident.to_string();
                if ENVIRONMENT_READS.contains(&name.as_str()) {
                    self.imported.insert(name);
                }
            }
            syn::UseTree::Rename(rename)
                if from_env && ENVIRONMENT_READS.contains(&rename.ident.to_string().as_str()) =>
            {
                self.imported.insert(rename.rename.to_string());
            }
            syn::UseTree::Glob(_) if from_env => {
                self.imported
                    .extend(ENVIRONMENT_READS.iter().map(ToString::to_string));
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.imports(prefix, tree);
                }
            }
            _ => {}
        }
    }

    fn macro_tokens(&mut self, stream: proc_macro2::TokenStream) {
        let tokens = stream.into_iter().collect::<Vec<_>>();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                proc_macro2::TokenTree::Group(group) => self.macro_tokens(group.stream()),
                proc_macro2::TokenTree::Ident(function)
                    if ENVIRONMENT_READS.contains(&function.to_string().as_str())
                        && index >= 3
                        && matches!(&tokens[index - 1], proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':')
                        && matches!(&tokens[index - 2], proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':')
                        && matches!(&tokens[index - 3], proc_macro2::TokenTree::Ident(module) if module == "env") =>
                {
                    self.qualified += 1;
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for EnvironmentReadVisitor {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !item_cfg_test(item) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !cfg_test(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.imports(&mut Vec::new(), &item.tree);
    }

    fn visit_expr_path(&mut self, expression: &'ast syn::ExprPath) {
        let segments = expression
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        if qualified_environment_read(segments.iter().map(String::as_str)) {
            self.qualified += 1;
        } else if let [name] = segments.as_slice() {
            self.bare.push(name.clone());
        }
        visit::visit_expr_path(self, expression);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        self.macro_tokens(invocation.tokens.clone());
        visit::visit_macro(self, invocation);
    }
}

fn environment_read_sites(syntax: &syn::File) -> usize {
    let mut visitor = EnvironmentReadVisitor::default();
    visitor.visit_file(syntax);
    visitor.qualified
        + visitor
            .bare
            .iter()
            .filter(|name| visitor.imported.contains(*name))
            .count()
}

#[test]
fn runtime_environment_reads_are_named_exceptions() {
    let workspace = Workspace::load(&repo_root());
    let test_only = workspace
        .test_only()
        .iter()
        .map(|name| format!("{}/", workspace.members[name].0))
        .collect::<Vec<_>>();
    named_exceptions(
        "runtime environment read",
        ENVIRONMENT_READ_EXCEPTIONS,
        &production_site_counts(|relative, syntax| {
            if relative.ends_with("build.rs")
                || test_only
                    .iter()
                    .any(|member| relative.starts_with(member.as_str()))
            {
                0
            } else {
                environment_read_sites(syntax)
            }
        }),
        "environment read(s)",
        "take the value from a flag or a configuration document",
    );
}

#[test]
fn environment_reads_count_runtime_reads_outside_test_items() {
    for (source, sites) in [
        ("fn f() { let _ = std::env::var(\"A\"); }", 1),
        (
            "fn f() { let _ = env::var_os(\"A\"); for _ in std::env::vars() {} }",
            2,
        ),
        ("fn f() { let _ = ::std::env::vars_os(); }", 1),
        ("fn f() { let _ = names.iter().map(std::env::var); }", 1),
        ("use std::env::var; fn f() { let _ = var(\"A\"); }", 1),
        (
            "fn f() { let _ = var(\"A\"); } use std::env::{self, var_os as read};",
            0,
        ),
        (
            "fn f() { let _ = read(\"A\"); } use std::env::{self, var_os as read};",
            1,
        ),
        (
            "fn f() { tracing::info!(\"{:?}\", std::env::var(\"A\")); }",
            1,
        ),
        ("fn f() { let _ = var(\"A\"); }", 0),
        ("fn f() { let _ = (env!(\"A\"), option_env!(\"B\")); }", 0),
        (
            "fn f() { let _ = (std::env::home_dir(), std::env::temp_dir()); }",
            0,
        ),
        ("fn f() { std::env::set_var(\"A\", \"1\"); }", 0),
        ("#[cfg(test)] fn f() { let _ = std::env::var(\"A\"); }", 0),
        (
            "#[cfg(all(test, unix))] mod t { fn f() { let _ = std::env::var(\"A\"); } }",
            0,
        ),
        (
            "impl S { #[cfg(test)] fn f() { let _ = std::env::var(\"A\"); } }",
            0,
        ),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        assert_eq!(environment_read_sites(&syntax), sites, "{source}");
    }
}

/// Tests own throwaway directories (`tempfile::tempdir()`) and must not probe
/// the developer's or runner's real home/data/config directories via `dirs::*`
/// (which leaks host state into assertions or mutates live client records).
/// This counts every `dirs::<locator>` lookup inside test files (`tests/`,
/// `*tests.rs`, and `#[cfg(test)] mod ...;` files) and inside `#[cfg(test)]`
/// / test-feature items of production files (including macro arguments and
/// `use dirs::<locator>` imports). Each exception names why its test
/// legitimately inspects platform directory resolution.
#[rustfmt::skip]
const TEST_DIRS_EXCEPTIONS: &[(&str, usize, &str)] = &[
    ("crates/gents-store/src/client_journal/paths.rs", 2, "verifies DesktopPaths::account_data_dir matches the host platform's dirs::home_dir() / dirs::data_local_dir()"),
    ("crates/gents-store/src/local/home/test_guard.rs", 2, "implements refuse_real_gents_home (test-home-guard) by checking resolved paths against dirs::home_dir() / dirs::data_local_dir()"),
    ("crates/gents-tools/src/native/shared/command_credentials_tests.rs", 7, "verifies capture_native protects the platform's default desktop/CLI client state and XDG_DATA_HOME overrides"),
];

const DIRS_LOCATORS: &[&str] = &[
    "audio_dir",
    "cache_dir",
    "config_dir",
    "config_local_dir",
    "data_dir",
    "data_local_dir",
    "desktop_dir",
    "document_dir",
    "download_dir",
    "executable_dir",
    "font_dir",
    "home_dir",
    "picture_dir",
    "preference_dir",
    "public_dir",
    "runtime_dir",
    "state_dir",
    "template_dir",
    "video_dir",
];

struct TestDirsVisitor {
    in_test: bool,
    qualified: usize,
    bare: Vec<String>,
    imported: BTreeSet<String>,
}

fn qualified_dirs_locator<'a>(mut segments: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    let function = segments.next_back().unwrap_or_default();
    DIRS_LOCATORS.contains(&function) && segments.next_back() == Some("dirs")
}

impl TestDirsVisitor {
    fn new(test_file: bool) -> Self {
        Self {
            in_test: test_file,
            qualified: 0,
            bare: Vec::new(),
            imported: BTreeSet::new(),
        }
    }

    fn imports(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        let from_dirs = prefix.last().is_some_and(|last| last == "dirs");
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.imports(prefix, &path.tree);
                prefix.pop();
            }
            syn::UseTree::Name(name) if from_dirs => {
                let name = name.ident.to_string();
                if DIRS_LOCATORS.contains(&name.as_str()) {
                    self.imported.insert(name);
                }
            }
            syn::UseTree::Rename(rename)
                if from_dirs && DIRS_LOCATORS.contains(&rename.ident.to_string().as_str()) =>
            {
                self.imported.insert(rename.rename.to_string());
            }
            syn::UseTree::Glob(_) if from_dirs => {
                self.imported
                    .extend(DIRS_LOCATORS.iter().map(ToString::to_string));
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.imports(prefix, tree);
                }
            }
            _ => {}
        }
    }

    fn macro_tokens(&mut self, stream: proc_macro2::TokenStream) {
        let tokens = stream.into_iter().collect::<Vec<_>>();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                proc_macro2::TokenTree::Group(group) => self.macro_tokens(group.stream()),
                proc_macro2::TokenTree::Ident(function)
                    if DIRS_LOCATORS.contains(&function.to_string().as_str())
                        && index >= 3
                        && matches!(&tokens[index - 1], proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':')
                        && matches!(&tokens[index - 2], proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':')
                        && matches!(&tokens[index - 3], proc_macro2::TokenTree::Ident(module) if module == "dirs") =>
                {
                    self.qualified += 1;
                }
                _ => {}
            }
        }
    }
}

fn has_test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "test")
    })
}

impl<'ast> Visit<'ast> for TestDirsVisitor {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let was_in_test = self.in_test;
        let is_test_fn = matches!(item, syn::Item::Fn(func) if has_test_attr(&func.attrs));
        if item_cfg_test(item) || is_test_fn {
            self.in_test = true;
        }
        visit::visit_item(self, item);
        self.in_test = was_in_test;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let was_in_test = self.in_test;
        if cfg_test(&item.attrs) {
            self.in_test = true;
        }
        visit::visit_impl_item_fn(self, item);
        self.in_test = was_in_test;
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.imports(&mut Vec::new(), &item.tree);
    }

    fn visit_expr_path(&mut self, expression: &'ast syn::ExprPath) {
        if self.in_test {
            let segments = expression
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>();
            if qualified_dirs_locator(segments.iter().map(String::as_str)) {
                self.qualified += 1;
            } else if let [name] = segments.as_slice() {
                self.bare.push(name.clone());
            }
        }
        visit::visit_expr_path(self, expression);
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        if self.in_test {
            self.macro_tokens(invocation.tokens.clone());
        }
        visit::visit_macro(self, invocation);
    }
}

fn test_dirs_sites(syntax: &syn::File, test_file: bool) -> usize {
    let mut visitor = TestDirsVisitor::new(test_file);
    visitor.visit_file(syntax);
    visitor.qualified
        + visitor
            .bare
            .iter()
            .filter(|name| visitor.imported.contains(*name))
            .count()
}

fn module_dir(file: &Path) -> PathBuf {
    let parent = file.parent().expect("source has a parent").to_path_buf();
    match file.file_stem().and_then(|stem| stem.to_str()) {
        Some("mod" | "lib" | "main") => parent,
        Some(stem) => parent.join(stem),
        None => parent,
    }
}

fn explicit_path_attr(attributes: &[syn::Attribute]) -> Option<String> {
    attributes.iter().find_map(|attribute| {
        let syn::Meta::NameValue(pair) = &attribute.meta else {
            return None;
        };
        let syn::Expr::Lit(literal) = &pair.value else {
            return None;
        };
        let syn::Lit::Str(value) = &literal.lit else {
            return None;
        };
        pair.path.is_ident("path").then(|| value.value())
    })
}

/// Out-of-line modules that exist ONLY under `#[cfg(test)]` / test features
/// (skipping dual-visibility modules such as `#[cfg(test)] pub mod shared;`
/// paired with `#[cfg(not(test))] mod shared;`).
fn collect_test_only_modules(
    path_base: &Path,
    directory: &Path,
    items: &[syn::Item],
    output: &mut Vec<PathBuf>,
) {
    let mut production_names = BTreeSet::new();
    for item in items {
        if let syn::Item::Mod(module) = item {
            if module.content.is_none() && !cfg_test(&module.attrs) {
                production_names.insert(module.ident.to_string());
            }
        }
    }
    for item in items {
        let syn::Item::Mod(module) = item else {
            continue;
        };
        let name = module.ident.to_string();
        match &module.content {
            Some((_, nested)) if !cfg_test(&module.attrs) => {
                let inline = directory.join(&name);
                collect_test_only_modules(&inline, &inline, nested, output);
            }
            None if cfg_test(&module.attrs) && !production_names.contains(&name) => {
                match explicit_path_attr(&module.attrs) {
                    Some(path) => output.push(path_base.join(path)),
                    None => {
                        output.push(directory.join(format!("{name}.rs")));
                        output.push(directory.join(name));
                    }
                }
            }
            _ => {}
        }
    }
}

fn test_dirs_site_counts() -> BTreeMap<String, usize> {
    let root = repo_root();
    let workspace = Workspace::load(&root);
    let mut sources = Vec::new();
    for (member_path, _) in workspace.members.values() {
        all_rust_sources(&root.join(member_path), &mut sources);
    }
    sources.sort();
    sources.dedup();
    let parsed = sources
        .into_iter()
        .map(|path| {
            let source = std::fs::read_to_string(&path).expect("read Rust source");
            let syntax = syn::parse_file(&source)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            (path, syntax)
        })
        .collect::<Vec<_>>();
    let mut test_modules = Vec::new();
    for (path, syntax) in &parsed {
        let parent = path.parent().expect("source has a parent");
        collect_test_only_modules(parent, &module_dir(path), &syntax.items, &mut test_modules);
    }
    parsed
        .into_iter()
        .filter_map(|(path, syntax)| {
            let relative_path = path.strip_prefix(&root).expect("source is in repository");
            let is_test_file = relative_path
                .components()
                .any(|component| component.as_os_str() == "tests")
                || relative_path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with("tests.rs"))
                || test_modules.iter().any(|module| path.starts_with(module));
            let sites = test_dirs_sites(&syntax, is_test_file);
            if sites == 0 {
                return None;
            }
            let relative = relative_path.to_string_lossy().replace('\\', "/");
            Some((relative, sites))
        })
        .collect()
}

#[test]
fn test_dirs_lookups_are_named_exceptions() {
    named_exceptions(
        "test dirs lookup",
        TEST_DIRS_EXCEPTIONS,
        &test_dirs_site_counts(),
        "test dirs::* lookup(s)",
        "pass a tempfile::tempdir() path instead of probing the host's directories",
    );
}

#[test]
fn test_dirs_lookups_count_host_directory_probes_in_test_code() {
    for (source, test_file, sites) in [
        ("fn f() { let _ = dirs::home_dir(); }", false, 0),
        (
            "#[cfg(test)] fn f() { let _ = dirs::home_dir(); }",
            false,
            1,
        ),
        (
            "#[cfg(test)] mod t { fn f() { let _ = (dirs::home_dir(), dirs::data_local_dir()); } }",
            false,
            2,
        ),
        (
            "#[cfg(any(test, feature = \"test-home-guard\"))] fn f() { let _ = dirs::home_dir(); }",
            false,
            1,
        ),
        (
            "#[cfg(test)] fn f() { assert_eq!(dirs::data_local_dir(), None); }",
            false,
            1,
        ),
        (
            "use dirs::home_dir; #[cfg(test)] fn f() { let _ = home_dir(); }",
            false,
            1,
        ),
        (
            "#[cfg(test)] fn f() { let _ = dirs::dispatch(1); let _ = allowed_dirs::home_dir(); }",
            false,
            0,
        ),
        ("fn helper() { let _ = dirs::home_dir(); }", true, 1),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        assert_eq!(test_dirs_sites(&syntax, test_file), sites, "{source}");
    }
}
