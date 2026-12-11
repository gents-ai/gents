use std::path::Path;
use std::str::FromStr;

use afterburner::cli::compile::dispatch_compile;
use afterburner::cli::compile::lang::SourceLang;
use afterburner::{EnvAccess, FsAccess};
use afterburner_cloud::afterburner_afb::pack::Builder as AfbBuilder;
use afterburner_cloud::{pkg, Afb};
use anyhow::{Context, Result};
use gents_fs_runner::beneath::{Intent, Located};
use gents_pack::plugin::script_engine::{
    self, EMBEDDED_JS_BUNDLE_MEMBER, EMBEDDED_JS_RUNTIME_TARGET,
};

mod exports;

pub(crate) fn describe_source(path: &Path) -> String {
    if !path.exists() {
        "which is missing".to_owned()
    } else if path.is_file() {
        "which is a file, not a directory".to_owned()
    } else {
        "a directory with no afb.toml".to_owned()
    }
}

fn validate_source_language(owner: &str, declared: &str) -> Result<SourceLang> {
    let lang = SourceLang::from_str(declared).with_context(|| {
        format!(
            "{owner} declares language {declared:?}, which Afterburner does not know how to \
             compile"
        )
    })?;
    let normalized = declared.trim().to_ascii_lowercase();
    anyhow::ensure!(
        gents_pack::pack::SUPPORTED_PLUGIN_LANGUAGES.contains(&normalized.as_str()),
        "{owner} declares language {declared:?}; Afterburner can compile it, but gents config pack plugin \
         run cannot run it under its declared bounds yet, so it is refused rather than built \
         unusable; supported languages: {}",
        gents_pack::pack::SUPPORTED_PLUGIN_LANGUAGES.join(", ")
    );
    Ok(lang)
}

pub(crate) fn load_and_validate(owner: &str, dir: &Path) -> Result<pkg::LocalPackage> {
    anyhow::ensure!(
        dir.join("afb.toml").is_file(),
        "{owner} declares source {dir:?}, {}; its source must be its own Afterburner package \
         (a directory with its own afb.toml)",
        describe_source(dir),
    );
    let local = pkg::LocalPackage::load(dir).with_context(|| {
        format!(
            "loading the Afterburner package for {owner} at {}",
            dir.display()
        )
    })?;
    validate_source_language(owner, &local.manifest.package.language)?;
    Ok(local)
}

pub(crate) fn compile(
    owner: &str,
    dir: &Path,
    local: pkg::LocalPackage,
    out_path: &Path,
) -> Result<()> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let lang = SourceLang::from_str(&local.manifest.package.language).with_context(|| {
        format!(
            "{owner} declares language {:?}, which Afterburner does not know how to compile",
            local.manifest.package.language
        )
    })?;
    if matches!(lang, SourceLang::Js | SourceLang::Ts)
        && local.manifest.runtime.target.as_deref() != Some("wasm32-wasip1")
        && local.manifest.dependencies.is_empty()
        && local.manifest.npm.is_empty()
        && matches!(local.manifold.fs, FsAccess::None)
        && matches!(local.manifold.env, EnvAccess::None)
        && !local.manifold.crypto
        && !local.manifold.child_process
    {
        return compile_embedded_js(owner, lang, local, out_path)
            .with_context(|| format!("compiling {owner} from {}", dir.display()));
    }
    let _progress_to_stderr = StdoutToStderr::start()?;
    dispatch_compile(dir, local, out_path, false)
        .with_context(|| format!("compiling {owner} from {}", dir.display()))
}

/// Packages a sealed JS or TS plugin into a self-contained `.afb` targeting
/// Afterburner's embedded QuickJS-in-WASM runtime (`afterburner-quickjs-wasm`).
///
/// Requires zero external toolchain (`javy` is never spawned): TypeScript types
/// are stripped and ESM syntax is lowered to CommonJS in-process via `oxc`,
/// multi-file trees are linked via `Afb::linked_source`, and QuickJS validates
/// the resulting bundle at build time so syntax errors fail before any artifact
/// is written.
fn compile_embedded_js(
    owner: &str,
    lang: SourceLang,
    local: pkg::LocalPackage,
    out_path: &Path,
) -> Result<()> {
    let (source_bytes, _) = local.build().context("packing source files into .afb")?;
    let afb = Afb::from_bytes(&source_bytes).context("reparsing source .afb")?;

    let effective_js = build_embedded_js_bundle(&afb, lang)?;
    script_engine::validate(&effective_js, owner)?;

    let mut manifest = afb.manifest.clone();
    manifest.runtime.target = Some(EMBEDDED_JS_RUNTIME_TARGET.to_owned());

    let mut builder = AfbBuilder::new(manifest, afb.manifold.clone());
    for (path, data) in &afb.source {
        builder = builder.source(path.clone(), data.clone());
    }
    builder = builder.precompiled(EMBEDDED_JS_BUNDLE_MEMBER, effective_js.into_bytes());

    let (bytes, _) = builder
        .build()
        .context("building embedded-JS .afb archive")?;
    Located::at(out_path, Intent::Create)?
        .replace_with(|file| -> Result<()> {
            std::io::Write::write_all(file, &bytes)?;
            Ok(())
        })
        .with_context(|| format!("writing {}", out_path.display()))
}

fn transpile_js_or_ts_bytes(rel_path: &str, bytes: &[u8], is_ts_entry: bool) -> Result<Vec<u8>> {
    let path = Path::new(rel_path);
    let is_ts = is_ts_entry
        || path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("ts")
                || ext.eq_ignore_ascii_case("mts")
                || ext.eq_ignore_ascii_case("cts")
        });
    let is_js = path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("cjs")
    });
    if !is_ts && !is_js {
        return Ok(bytes.to_vec());
    }
    let source = std::str::from_utf8(bytes)
        .with_context(|| format!("source file {rel_path:?} is not valid UTF-8"))?;
    let source = exports::without_imports_in_exports(&strip_bom_and_hashbang(source), path);
    let lowered = if is_ts {
        afterburner::ts::transpile_no_source_map(&source, path)
            .map_err(|error| anyhow::anyhow!("transpiling TypeScript {rel_path:?}: {error}"))?
    } else {
        afterburner::ts::lower_esm_js(&source, path)
            .map_err(|error| anyhow::anyhow!("lowering JavaScript {rel_path:?}: {error}"))?
    };
    Ok(lowered.into_bytes())
}

/// The extensions whose files the bundle holds under a `.js` name, each with
/// the extension TypeScript also lets an import spell it by.
///
/// External premise: the pinned Afterburner `require` resolves a specifier by
/// trying the exact path and then the path with `.js` appended, and hands a
/// file whose path ends in `.ts`, `.mts`, `.cts` or `.mjs` to a host
/// transpiler the embedded engine is built without
/// (`afterburner-node-compat/polyfills/require.js`, `resolveCandidate` and
/// `maybeTranspile`). A lowered module therefore lives at `<stem>.js`, and a
/// specifier that spells its extension reaches it through a forwarding module
/// at `<specifier>.js`.
const RENAMED_EXTENSIONS: &[(&str, Option<&str>)] = &[
    ("ts", None),
    ("mts", Some("mjs")),
    ("cts", Some("cjs")),
    ("mjs", None),
    ("cjs", None),
];

fn renamed_extension(path: &Path) -> Option<&'static (&'static str, Option<&'static str>)> {
    let extension = path.extension()?;
    RENAMED_EXTENSIONS
        .iter()
        .find(|(renamed, _)| extension.eq_ignore_ascii_case(renamed))
}

fn js_virtual_path(rel_path: &str) -> String {
    let path = Path::new(rel_path);
    if renamed_extension(path).is_some() {
        path.with_extension("js").to_string_lossy().into_owned()
    } else {
        rel_path.to_owned()
    }
}

/// The forwarding modules of the source file `rel_path`: the path each
/// explicit spelling of it resolves to, and the module that answers with the
/// file's own.
fn forwarding_modules(rel_path: &str) -> Vec<(String, Vec<u8>)> {
    let path = Path::new(rel_path);
    let Some((_, emitted)) = renamed_extension(path) else {
        return Vec::new();
    };
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return Vec::new();
    };
    let target = serde_json::Value::from(format!("./{stem}.js")).to_string();
    let forward = format!("module.exports = require({target});\n").into_bytes();
    std::iter::once(rel_path.to_owned())
        .chain(emitted.map(|emitted| path.with_extension(emitted).to_string_lossy().into_owned()))
        .map(|spelled| (format!("{spelled}.js"), forward.clone()))
        .collect()
}

fn strip_bom_and_hashbang(source: &str) -> String {
    let stripped = source.strip_prefix('\u{feff}').unwrap_or(source);
    if let Some(rest) = stripped.strip_prefix("#!") {
        format!("//{rest}")
    } else {
        stripped.to_owned()
    }
}

fn build_embedded_js_bundle(afb: &Afb, lang: SourceLang) -> Result<String> {
    let entry = afb.manifest.package.entry.as_str();
    let is_ts_lang = matches!(lang, SourceLang::Ts);

    let inner = if afb.needs_linking() {
        let mut manifest = afb.manifest.clone();
        manifest.package.entry = js_virtual_path(entry);
        let mut builder = AfbBuilder::new(manifest, afb.manifold.clone());
        let mut seen = std::collections::BTreeMap::<String, String>::new();
        for (rel_path, bytes) in &afb.source {
            let rewritten =
                transpile_js_or_ts_bytes(rel_path, bytes, is_ts_lang && rel_path == entry)?;
            let modules = std::iter::once((js_virtual_path(rel_path), rewritten))
                .chain(forwarding_modules(rel_path));
            for (virtual_path, module) in modules {
                if let Some(existing) = seen.insert(virtual_path.clone(), rel_path.clone()) {
                    anyhow::bail!(
                        "source files {existing:?} and {rel_path:?} collide at virtual path {virtual_path:?}"
                    );
                }
                builder = builder.source(virtual_path, module);
            }
        }
        let (rewritten_bytes, _) = builder.build().context("staging linked JS package")?;
        let rewritten_afb =
            Afb::from_bytes(&rewritten_bytes).context("reparsing staged JS package")?;
        rewritten_afb
            .linked_source(&[], &[])
            .context("linking multi-file JS package")?
    } else {
        let raw = afb
            .source
            .get(entry)
            .with_context(|| format!("missing entry source {entry:?}"))?;
        let bytes = transpile_js_or_ts_bytes(entry, raw, is_ts_lang)?;
        String::from_utf8(bytes).with_context(|| format!("entry {entry:?} is not valid UTF-8"))?
    };
    let inner = strip_bom_and_hashbang(&inner);

    Ok(format!(
        "const __gents_mod = {{ exports: {{}} }};\n\
         (function(module, exports, require) {{\n\
         {inner}\n\
         }})(__gents_mod, __gents_mod.exports, require);\n\
         const __gents_exp = __gents_mod.exports;\n\
         const __gents_fn = (typeof __gents_exp === \"function\")\n\
           ? __gents_exp\n\
           : (__gents_exp && typeof __gents_exp.default === \"function\")\n\
             ? __gents_exp.default\n\
             : (__gents_exp && typeof __gents_exp.main === \"function\")\n\
               ? __gents_exp.main\n\
               : null;\n\
         if (typeof __gents_fn !== \"function\") {{\n\
           throw new TypeError(\"plugin entry must export a function (module.exports, export default, or export function main)\");\n\
         }}\n\
         module.exports = __gents_fn;\n"
    ))
}

/// Redirects compiler progress so command stdout remains available for JSON output.
struct StdoutToStderr {
    #[cfg(unix)]
    saved: libc::c_int,
    #[cfg(windows)]
    saved: windows_sys::Win32::Foundation::HANDLE,
}

impl StdoutToStderr {
    fn start() -> Result<Self> {
        use std::io::Write;
        std::io::stdout()
            .flush()
            .context("flushing standard output")?;
        #[cfg(unix)]
        {
            // SAFETY: dup/dup2 on the process's own standard descriptors; each
            // result is checked before it is used.
            let saved = unsafe { libc::dup(libc::STDOUT_FILENO) };
            anyhow::ensure!(saved >= 0, "could not save standard output");
            if unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
                unsafe { libc::close(saved) };
                anyhow::bail!("could not send compiler output to standard error");
            }
            Ok(Self { saved })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
            };
            // SAFETY: reads and swaps the process's standard handles; restored on drop.
            unsafe {
                let saved = GetStdHandle(STD_OUTPUT_HANDLE);
                anyhow::ensure!(
                    SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE)) != 0,
                    "could not send compiler output to standard error"
                );
                Ok(Self { saved })
            }
        }
    }
}

impl Drop for StdoutToStderr {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        // SAFETY: restores the descriptor saved in `start`, then releases the copy.
        unsafe {
            if libc::dup2(self.saved, libc::STDOUT_FILENO) < 0 {
                tracing::error!("could not restore standard output after compiling");
            }
            libc::close(self.saved);
        }
        #[cfg(windows)]
        // SAFETY: restores the handle saved in `start`.
        unsafe {
            if windows_sys::Win32::System::Console::SetStdHandle(
                windows_sys::Win32::System::Console::STD_OUTPUT_HANDLE,
                self.saved,
            ) == 0
            {
                tracing::error!("could not restore standard output after compiling");
            }
        }
    }
}

#[cfg(test)]
/// Serializes external compiler calls because their toolchains share scratch files.
pub(crate) fn compile_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use afterburner_cloud::Afb;

    fn write(path: &Path, contents: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn write_package(root: &Path, language: &str, entry_rel: &str, entry_contents: &[u8]) {
        write(
            &root.join("afb.toml"),
            format!(
                "[format]\nversion = \"1.0\"\n\n\
                 [package]\nname = \"sample\"\nnamespace = \"gents\"\nversion = \"0.1.0\"\n\
                 language = \"{language}\"\nentry = \"{entry_rel}\"\n\n\
                 [runtime]\nmin = \"0.1.0\"\n"
            )
            .as_bytes(),
        );
        write(
            &root.join("manifold.json"),
            br#"{"fs":"None","net":"None","env":"None","crypto":false,"child_process":false}"#,
        );
        write(&root.join(entry_rel), entry_contents);
    }

    fn assert_compiles_to_wasm32_wasip1(root: &Path, language: &str) -> Vec<u8> {
        let owner = format!("test plugin ({language})");
        let out = root.parent().unwrap().join(format!("{language}.afb"));
        let local = load_and_validate(&owner, root).unwrap_or_else(|error| {
            panic!("loading the {language} package must succeed: {error:#}")
        });
        let _guard = compile_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compile(&owner, root, local, &out)
            .unwrap_or_else(|error| panic!("compiling {language} must succeed: {error:#}"));

        let bytes = std::fs::read(&out).unwrap();
        let afb = Afb::from_bytes(&bytes)
            .unwrap_or_else(|error| panic!("{language}'s output must be a readable .afb: {error}"));
        assert_eq!(afb.manifest.package.language, language);
        assert_eq!(
            afb.manifest.runtime.target.as_deref(),
            Some("wasm32-wasip1"),
            "{language} must compile to a wasm32-wasip1 WASI command module"
        );
        assert!(
            afb.precompiled
                .contains_key("precompiled/wasm32-wasip1/main.wasm"),
            "{language}'s .afb must carry the precompiled WASI command module"
        );
        bytes
    }

    fn write_rust_package(root: &Path) {
        write_package(
            root,
            "rust",
            "source/main.rs",
            b"fn main() { println!(\"{{}}\"); }",
        );
        write(
            &root.join("Cargo.toml"),
            b"[workspace]\n\n\
              [package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
              [[bin]]\nname = \"sample\"\npath = \"source/main.rs\"\n",
        );
    }

    #[test]
    fn rust_compiles_to_a_genuine_wasm32_wasip1_afb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_rust_package(&root);
        assert_compiles_to_wasm32_wasip1(&root, "rust");
    }

    #[test]
    fn rust_compiles_with_configured_target_directories() {
        const PACKAGE_ENV: &str = "GENTS_TEST_RUST_PLUGIN_PACKAGE";
        let inherited_target = std::env::var_os("CARGO_TARGET_DIR");
        if let Some(root) = std::env::var_os(PACKAGE_ENV) {
            let root = Path::new(&root);
            let bytes = assert_compiles_to_wasm32_wasip1(root, "rust");
            assert!(root
                .join("target/wasm32-wasip1/release/sample.wasm")
                .is_file());
            assert_eq!(std::env::var_os("CARGO_TARGET_DIR"), inherited_target);

            let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
                "name": "sample",
                "description": "a test plugin",
                "artifact": "plugins/rust.afb",
                "language": "rust",
                "input_schema": {"type": "object"},
            }))
            .unwrap();
            let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
                .unwrap()
                .call(
                    &serde_json::json!({}),
                    &gents_pack::plugin::PluginBudget::default(),
                )
                .unwrap();
            assert_eq!(result.verdict, gents_pack::plugin::PluginVerdict::Success);
            assert_eq!(result.output, serde_json::json!({}));
            return;
        }

        let test_name = std::thread::current().name().unwrap().to_owned();
        for (environment, config) in [(true, false), (false, true), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("pkg");
            write_rust_package(&root);
            if config {
                write(
                    &root.join(".cargo/config.toml"),
                    b"[build]\ntarget-dir = \"configured-target\"\n",
                );
            }
            let redirected = dir.path().join("environment-target");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([test_name.as_str(), "--exact", "--nocapture"])
                .current_dir(dir.path())
                .env(PACKAGE_ENV, "pkg");
            if environment {
                child.env("CARGO_TARGET_DIR", &redirected);
            } else {
                child.env_remove("CARGO_TARGET_DIR");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "Rust compilation failed with environment={environment}, config={config}:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(dir.path().join("rust.afb").is_file());
            assert!(!redirected.exists());
            assert!(!root.join("configured-target").exists());
        }
        assert_eq!(std::env::var_os("CARGO_TARGET_DIR"), inherited_target);
    }

    #[test]
    fn go_compiles_to_a_genuine_wasm32_wasip1_afb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "go",
            "source/main.go",
            b"package main\n\nfunc main() { println(\"ok\") }\n",
        );
        assert_compiles_to_wasm32_wasip1(&root, "go");
    }

    #[test]
    fn c_compiles_to_a_genuine_wasm32_wasip1_afb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "c",
            "source/main.c",
            b"int main(void) { return 0; }\n",
        );
        assert_compiles_to_wasm32_wasip1(&root, "c");
    }

    #[test]
    fn cpp_compiles_to_a_genuine_wasm32_wasip1_afb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "cpp",
            "source/main.cpp",
            b"int main() { return 0; }\n",
        );
        assert_compiles_to_wasm32_wasip1(&root, "cpp");
    }

    fn assert_compiles_to_embedded_js(root: &Path, language: &str) -> Vec<u8> {
        let owner = format!("test plugin ({language})");
        let out = root.parent().unwrap().join(format!("{language}.afb"));
        let local = load_and_validate(&owner, root).unwrap_or_else(|error| {
            panic!("loading the {language} package must succeed: {error:#}")
        });
        compile(&owner, root, local, &out)
            .unwrap_or_else(|error| panic!("compiling {language} must succeed: {error:#}"));

        let bytes = std::fs::read(&out).unwrap();
        let afb = Afb::from_bytes(&bytes)
            .unwrap_or_else(|error| panic!("{language}'s output must be a readable .afb: {error}"));
        assert_eq!(afb.manifest.package.language, language);
        assert_eq!(
            afb.manifest.runtime.target.as_deref(),
            Some(EMBEDDED_JS_RUNTIME_TARGET),
            "{language} must compile to an embedded QuickJS-in-WASM .afb without javy"
        );
        assert!(
            afb.precompiled.contains_key(EMBEDDED_JS_BUNDLE_MEMBER),
            "{language}'s .afb must carry the embedded QuickJS bundle"
        );
        bytes
    }

    /// The build wraps a JS or TS source for Afterburner's embedded QuickJS
    /// engine, which calls `module.exports(input)`; a scaffolded echo plugin
    /// must build and run without any external `javy` binary.
    fn assert_scaffolded_echo_runs(language: &str, entry: &str) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            language,
            entry,
            gents_pack::pack::authoring::scaffold::echo_source(entry).as_bytes(),
        );
        let bytes = assert_compiles_to_embedded_js(&root, language);
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "sample",
            "description": "a test plugin",
            "artifact": format!("plugins/{language}.afb"),
            "language": language,
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let input = serde_json::json!({"hello": "world"});
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(&input, &gents_pack::plugin::PluginBudget::default())
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (gents_pack::plugin::PluginVerdict::Success, input),
            "{language}: {}",
            result.diagnostics
        );
    }

    #[test]
    fn js_echo_scaffold_runs_under_the_harness() {
        assert_scaffolded_echo_runs("js", "source/main.js");
    }

    #[test]
    fn ts_echo_scaffold_runs_under_the_harness() {
        assert_scaffolded_echo_runs("ts", "source/main.ts");
    }

    /// A pack generated from a dynamic run builds, passes its recorded step-0
    /// fixture and checks clean, offline: the stages `gents automation job promote` runs
    /// before it installs.
    #[nuclei::test]
    async fn a_generated_promotion_pack_builds_tests_and_checks() {
        use gents_protocol::job::{
            JobCeiling, JobOrigin, JobPinSummary, JobScope, JobState, JobView,
        };
        use sha2::{Digest, Sha256};
        let script = r#"module.exports = (i) => i.pin ? {effects:{}} : {effects:{spawn:[{slot:"a",attempt:0,target:"wf-read-only",prompt:"p",title:"a"}]}};"#;
        let run = gents_toolcalls::background::job::promote::DynamicRun {
            view: JobView {
                address: "session-1:call_1".into(),
                row_doc_id: "row-1".into(),
                session_id: "session-1".into(),
                tool_call_id: "call_1".into(),
                scope: JobScope {
                    session_id: "session-1".into(),
                    request_id: "request-1".into(),
                    node_did: "did:key:z6Mknode".into(),
                    requester_did: None,
                },
                handle: "rome".into(),
                state: JobState::Completed,
                outcome: None,
                pin: JobPinSummary {
                    script_id: format!("{:x}", Sha256::digest(script.as_bytes())),
                    origin: JobOrigin::Dynamic,
                    engine_digest: "engine".into(),
                    plugin_ref: "gents/dynamic_workflows".into(),
                    agent_budget: 8,
                    cwd: "/work".into(),
                    chain_root_doc_id: "row-1".into(),
                    resume_of: None,
                },
                progress: None,
                children: vec![],
                created_at: 0,
                adopted_at: 0,
                completed_at: Some(1),
            },
            script: script.into(),
            args: Some(serde_json::json!({"sides": ["a", "b"]})),
            targets: vec!["wf-read-only".into()],
            owners: vec!["gents/dynamic_workflows".into()],
            ceiling: JobCeiling {
                targets: vec!["wf-read-only".into()],
                max_live: 4,
                max_spawns: 12,
                max_messages_per_slot: 3,
                result_bytes: 65536,
                max_wall_secs: 1800,
            },
            caller_agent_did: "caller".into(),
        };
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("packs/promoted/rome");
        // The step-0 fixture runs the script under wasmtime, which blocks.
        let generated = dir.clone();
        nuclei::task::spawn_blocking(move || {
            gents_toolcalls::background::job::promote::generate_pack(&generated, "rome", &run)
        })
        .await
        .unwrap();
        {
            let _guard = compile_lock()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            crate::commands::pack::build::build_pack(&dir, None).unwrap_or_else(|error| {
                panic!("building the promotion pack must succeed: {error:#}")
            });
        }
        let cases = gents_toolcalls::plugin::authoring_test::run_plugin_cases(&dir)
            .await
            .unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(
            (cases[0].passed, cases[0].failures.as_slice()),
            (1, &[][..]),
            "{:?}",
            cases[0].failures
        );
        let checked = gents_pack::pack::authoring::check_dir(&dir).await;
        assert_eq!(checked.problems, Vec::<String>::new());
    }

    /// `gents config pack new --template workflow --language js` scaffolds a pack whose
    /// step function builds through the harness and answers its own fixture.
    #[nuclei::test]
    async fn js_workflow_scaffold_builds_and_passes_its_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("demo_flow");
        let input = gents_pack::pack::authoring::scaffold::ScaffoldInput {
            namespace: "acme".into(),
            template: Some(gents_pack::pack::authoring::template::Template::Workflow),
            language: Some("js".into()),
            ux: false,
        };
        gents_pack::pack::authoring::scaffold::scaffold(&pack, "demo_flow", &input).unwrap();
        {
            let _guard = compile_lock()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            crate::commands::pack::build::build_pack(&pack, None)
                .unwrap_or_else(|error| panic!("building the js workflow must succeed: {error:#}"));
        }
        let cases = gents_toolcalls::plugin::authoring_test::run_plugin_cases(&pack)
            .await
            .unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(
            (cases[0].passed, cases[0].failures.as_slice()),
            (1, &[][..]),
            "{:?}",
            cases[0].failures
        );
    }

    #[test]
    fn js_compiles_to_embedded_quickjs_afb_without_javy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"export default (input) => ({ echoed: input });\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "js");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "sample",
            "description": "a test plugin",
            "artifact": "plugins/js.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"n": 7}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"echoed": {"n": 7}})
            )
        );
    }

    #[test]
    fn ts_compiles_to_embedded_quickjs_afb_without_javy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "ts",
            "source/main.ts",
            b"export default (input: { n: number }): { doubled: number } => ({ doubled: input.n * 2 });\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "ts");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "sample",
            "description": "a test plugin",
            "artifact": "plugins/ts.afb",
            "language": "ts",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"n": 21}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"doubled": 42})
            )
        );
    }

    #[test]
    fn multifile_js_plugin_links_and_runs_without_javy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"const { add } = require('./helper');\nmodule.exports = (input) => ({ sum: add(input.a, input.b) });\n",
        );
        write(
            &root.join("source/helper.js"),
            b"module.exports = { add: (a, b) => a + b };\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "js");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "sample",
            "description": "multi-file js plugin",
            "artifact": "plugins/js.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"a": 19, "b": 23}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"sum": 42})
            )
        );
    }

    fn run_sample(bytes: &[u8], language: &str, input: serde_json::Value) -> serde_json::Value {
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "sample",
            "description": "a test plugin",
            "artifact": format!("plugins/{language}.afb"),
            "language": language,
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(bytes, &plugin)
            .unwrap()
            .call(&input, &gents_pack::plugin::PluginBudget::default())
            .unwrap();
        assert_eq!(
            result.verdict,
            gents_pack::plugin::PluginVerdict::Success,
            "{language}: {}",
            result.diagnostics
        );
        result.output
    }

    #[test]
    fn an_import_that_spells_a_mjs_or_cjs_extension_resolves_in_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"import { add } from './helper.mjs';\nimport { twice } from './lib/twice.cjs';\nexport default (input) => ({ sum: twice(add(input.a, input.b)) });\n",
        );
        write(
            &root.join("source/helper.mjs"),
            b"export const add = (a, b) => a + b;\n",
        );
        write(
            &root.join("source/lib/twice.cjs"),
            b"module.exports = { twice: (n) => n * 2 };\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "js");
        assert_eq!(
            run_sample(&bytes, "js", serde_json::json!({"a": 10, "b": 11})),
            serde_json::json!({"sum": 42})
        );
    }

    #[test]
    fn an_import_that_spells_a_typescript_extension_resolves_in_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "ts",
            "source/main.ts",
            b"import { mul } from './helper.ts';\nimport { one } from './one.mjs';\nimport { same } from './helper';\nexport default (input: { a: number; b: number }) => ({ p: mul(input.a, input.b) * one, shared: same === mul });\n",
        );
        write(
            &root.join("source/helper.ts"),
            b"export function mul(a: number, b: number): number { return a * b; }\nexport const same = mul;\n",
        );
        write(
            &root.join("source/one.mts"),
            b"export const one: number = 1;\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "ts");
        assert_eq!(
            run_sample(&bytes, "ts", serde_json::json!({"a": 6, "b": 7})),
            serde_json::json!({"p": 42, "shared": true})
        );
    }

    #[test]
    fn an_export_that_uses_a_named_import_reaches_what_was_imported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"import { plus, Scale as Wide } from './api';\nexport default function main(input) {\n  return { sum: plus(input.a, input.b), wide: new Wide(2).of(input.a) };\n}\n",
        );
        write(
            &root.join("source/api.js"),
            b"import { add, factor } from './helper';\nconst unit = 1;\nexport { add as plus, unit };\nexport default class Scale {\n  constructor(n) { this.n = n * factor * unit; }\n  of(value) { return add(value, 0) * this.n; }\n}\nexport { Scale };\n",
        );
        write(
            &root.join("source/helper.js"),
            b"export const add = (a, b) => a + b;\nexport const factor = 3;\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "js");
        assert_eq!(
            run_sample(&bytes, "js", serde_json::json!({"a": 19, "b": 23})),
            serde_json::json!({"sum": 42, "wide": 114})
        );
    }

    #[test]
    fn a_source_file_at_a_forwarding_path_is_refused_as_a_collision() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"export default (input) => input;\n",
        );
        write(&root.join("source/helper.mjs"), b"export const a = 1;\n");
        write(&root.join("source/helper.mjs.js"), b"module.exports = 2;\n");
        let out = dir.path().join("collide.afb");
        let local = load_and_validate("collide", &root).unwrap();
        let error = compile("collide", &root, local, &out)
            .expect_err("helper.mjs and helper.mjs.js must not silently collide");
        assert!(format!("{error:#}").contains("collide"), "{error:#}");
        assert!(!out.exists(), "a refused build must not emit an .afb");
    }

    #[test]
    fn invalid_js_fails_at_compile_time_without_javy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"module.exports = (input) => {;\n",
        );
        let out = root.parent().unwrap().join("broken.afb");
        let local = load_and_validate("broken js", &root).unwrap();
        let error = compile("broken js", &root, local, &out)
            .expect_err("syntax error must fail at build time");
        assert!(!out.exists(), "a failed build must not emit an .afb");
        let msg = format!("{error:#}");
        assert!(
            msg.contains("lowering JavaScript") || msg.contains("JavaScript compilation failed"),
            "{msg}"
        );
    }

    #[test]
    fn async_and_hashbang_and_named_main_js_plugins_run_without_javy() {
        let dir = tempfile::tempdir().unwrap();

        let async_root = dir.path().join("async_pkg");
        write_package(
            &async_root,
            "js",
            "source/main.js",
            b"#!/usr/bin/env node\nexport default async (input) => ({ ok: input.v + 1 });\n",
        );
        let bytes = assert_compiles_to_embedded_js(&async_root, "js");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "async_sample",
            "description": "async js plugin",
            "artifact": "plugins/js.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"v": 41}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"ok": 42})
            ),
            "{}",
            result.diagnostics
        );

        let main_root = dir.path().join("named_main_pkg");
        write_package(
            &main_root,
            "ts",
            "source/main.ts",
            b"export function main(input: { x: number }): { y: number } { return { y: input.x * 3 }; }\n",
        );
        let bytes = assert_compiles_to_embedded_js(&main_root, "ts");
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"x": 14}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"y": 42})
            ),
            "{}",
            result.diagnostics
        );
    }

    #[test]
    fn multifile_ts_with_binary_asset_links_and_collisions_fail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ts_multi");
        write_package(
            &root,
            "ts",
            "source/main.ts",
            b"import { mul } from './helper';\nexport function main(input: { a: number; b: number }) { return { p: mul(input.a, input.b) }; }\n",
        );
        write(
            &root.join("source/helper.ts"),
            b"export function mul(a: number, b: number): number { return a * b; }\n",
        );
        write(&root.join("source/blob.bin"), &[0xff, 0x00, 0xfe, 0x01]);
        let bytes = assert_compiles_to_embedded_js(&root, "ts");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "ts_multi",
            "description": "multi-file ts plugin",
            "artifact": "plugins/ts.afb",
            "language": "ts",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"a": 6, "b": 7}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(
            (result.verdict, result.output),
            (
                gents_pack::plugin::PluginVerdict::Success,
                serde_json::json!({"p": 42})
            ),
            "{}",
            result.diagnostics
        );

        let collide = dir.path().join("ts_collide");
        write_package(
            &collide,
            "ts",
            "source/main.ts",
            b"export default (x: unknown) => x;\n",
        );
        write(&collide.join("source/helper.ts"), b"export const a = 1;\n");
        write(&collide.join("source/helper.js"), b"module.exports = 2;\n");
        let out = dir.path().join("collide.afb");
        let local = load_and_validate("collide", &collide).unwrap();
        let err = compile("collide", &collide, local, &out)
            .expect_err("helper.ts and helper.js must not silently collide");
        assert!(format!("{err:#}").contains("collide"), "{err:#}");
    }

    #[test]
    fn non_function_export_fails_at_runtime_instead_of_returning_empty_object() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("non_fn");
        write_package(
            &root,
            "js",
            "source/main.js",
            b"exports.only_value = 123;\n",
        );
        let bytes = assert_compiles_to_embedded_js(&root, "js");
        let plugin: gents_pack::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "non_fn",
            "description": "non-function export",
            "artifact": "plugins/js.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let result = gents_pack::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({}),
                &gents_pack::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(result.verdict, gents_pack::plugin::PluginVerdict::Failed);
        assert!(
            result.diagnostics.contains("must export a function"),
            "{}",
            result.diagnostics
        );
    }

    #[test]
    fn ruby_compiles_to_a_genuine_wasm32_wasip1_afb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(&root, "ruby", "source/main.rb", b"puts 'ok'\n");
        assert_compiles_to_wasm32_wasip1(&root, "ruby");
    }

    #[test]
    fn python_compiles_to_a_pyodide_bundle_a_plugin_runner_admits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(&root, "python", "source/main.py", b"print('ok')\n");

        let owner = "test plugin (python)";
        let out = root.parent().unwrap().join("python.afb");
        let local = load_and_validate(owner, &root)
            .unwrap_or_else(|error| panic!("loading the python package must succeed: {error:#}"));
        let _guard = compile_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compile(owner, &root, local, &out)
            .unwrap_or_else(|error| panic!("compiling python must succeed: {error:#}"));

        let bytes = std::fs::read(&out).unwrap();
        let afb = Afb::from_bytes(&bytes).expect("python's output must be a readable .afb");
        assert_eq!(afb.manifest.package.language, "python");
        assert_eq!(
            afb.manifest.runtime.target.as_deref(),
            Some("emscripten-pyodide"),
            "python compiles to a self-contained pyodide bundle, not a WASI command"
        );

        let plugin = gents_pack::pack::PackPlugin {
            name: "py_plugin".to_owned(),
            description: "a python plugin".to_owned(),
            artifact: "plugins/py_plugin.afb".to_owned(),
            source: None,
            language: "python".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            manifold: None,
            instructions: None,
            bind_dir: None,
            limits: None,
            model_slot: None,
            service: None,
            ..Default::default()
        };
        gents_pack::plugin::PluginRunner::compile(&bytes, &plugin).unwrap_or_else(|error| {
            panic!("a compiled python bundle runs under every bound a call applies: {error:#}")
        });
    }

    #[test]
    fn an_unknown_language_is_refused_against_the_real_supported_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        write_package(
            &root,
            "haskell",
            "source/main.hs",
            b"main = putStrLn \"ok\"\n",
        );
        let error = load_and_validate("test plugin (haskell)", &root)
            .map(drop)
            .expect_err("haskell must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("haskell"), "{message}");
        assert!(
            message.contains("does not know how to compile"),
            "{message}"
        );
    }
}
