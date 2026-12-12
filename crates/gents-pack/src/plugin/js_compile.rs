//! Pure in-memory JS/TS `.afb` compiler targeting Afterburner's embedded
//! QuickJS-in-WASM engine (`afterburner-quickjs-wasm`). Zero disk writes,
//! zero subprocesses, and explicit input/staged/output caps before calling
//! `script_engine::validate`.

use std::collections::BTreeMap;
use std::path::Path;

use afterburner_afb::manifest::Manifest;
use afterburner_afb::pack::Builder as AfbBuilder;
use afterburner_afb::Afb;
use afterburner_core::Manifold;

use super::script_engine::{
    self, ScriptError, EMBEDDED_JS_BUNDLE_MEMBER, EMBEDDED_JS_RUNTIME_TARGET, MAX_SCRIPT_BYTES,
};

mod exports;

/// Maximum number of staged entries (source modules plus forwarding aliases)
/// admitted into one embedded JS/TS bundle.
pub const MAX_STAGED_ENTRIES: usize = 256;

/// Maximum compiled `.afb` archive size produced in process.
pub const MAX_OUTPUT_AFB_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsLanguage {
    Js,
    Ts,
}

impl JsLanguage {
    pub fn parse(language: &str) -> Option<Self> {
        match language.trim().to_ascii_lowercase().as_str() {
            "js" | "javascript" => Some(Self::Js),
            "ts" | "typescript" => Some(Self::Ts),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JsCompileError {
    #[error("total raw source size ({bytes} bytes) exceeds the {MAX_SCRIPT_BYTES} byte limit")]
    RawSourceTooLarge { bytes: usize },
    #[error("compiled bundle size ({bytes} bytes) exceeds the {MAX_SCRIPT_BYTES} byte limit")]
    BundleTooLarge { bytes: usize },
    #[error("staged entry count ({count}) exceeds the {MAX_STAGED_ENTRIES} entry limit")]
    TooManyEntries { count: usize },
    #[error("output .afb size ({bytes} bytes) exceeds the {MAX_OUTPUT_AFB_BYTES} byte limit")]
    OutputTooLarge { bytes: usize },
    #[error("missing entry source {entry:?}")]
    MissingEntry { entry: String },
    #[error("source file {path:?} is not valid UTF-8")]
    InvalidUtf8 {
        path: String,
        #[source]
        source: std::str::Utf8Error,
    },
    #[error("transpiling TypeScript {path:?}: {message}")]
    TranspileTs { path: String, message: String },
    #[error("lowering JavaScript {path:?}: {message}")]
    LowerJs { path: String, message: String },
    #[error("source files {existing:?} and {path:?} collide at virtual path {virtual_path:?}")]
    VirtualPathCollision {
        existing: String,
        path: String,
        virtual_path: String,
    },
    #[error("{stage}: {message}")]
    Afb {
        stage: &'static str,
        message: String,
    },
    #[error(transparent)]
    Validate(#[from] ScriptError),
}

/// Packages a sealed JS or TS source tree in memory into a self-contained
/// `.afb` targeting Afterburner's embedded QuickJS-in-WASM runtime.
pub fn compile_embedded_js(
    owner: &str,
    manifest: &Manifest,
    manifold: &Manifold,
    sources: &BTreeMap<String, Vec<u8>>,
    language: JsLanguage,
) -> Result<Vec<u8>, JsCompileError> {
    if sources.len() > MAX_STAGED_ENTRIES {
        return Err(JsCompileError::TooManyEntries {
            count: sources.len(),
        });
    }
    let total_raw = sources
        .values()
        .try_fold(0usize, |acc, data| acc.checked_add(data.len()))
        .ok_or(JsCompileError::RawSourceTooLarge { bytes: usize::MAX })?;
    if total_raw > MAX_SCRIPT_BYTES {
        return Err(JsCompileError::RawSourceTooLarge { bytes: total_raw });
    }

    let mut source_builder = AfbBuilder::new(manifest.clone(), manifold.clone());
    for (path, data) in sources {
        source_builder = source_builder.source(path.clone(), data.clone());
    }
    let (source_bytes, _) = source_builder
        .build()
        .map_err(|error| JsCompileError::Afb {
            stage: "packing source files into .afb",
            message: error.to_string(),
        })?;
    let afb = Afb::from_bytes(&source_bytes).map_err(|error| JsCompileError::Afb {
        stage: "reparsing source .afb",
        message: error.to_string(),
    })?;

    let effective_js = build_embedded_js_bundle(&afb, language)?;
    if effective_js.len() > MAX_SCRIPT_BYTES {
        return Err(JsCompileError::BundleTooLarge {
            bytes: effective_js.len(),
        });
    }
    script_engine::validate(&effective_js, owner)?;

    let mut out_manifest = afb.manifest.clone();
    out_manifest.runtime.target = Some(EMBEDDED_JS_RUNTIME_TARGET.to_owned());

    let mut builder = AfbBuilder::new(out_manifest, afb.manifold.clone());
    for (path, data) in &afb.source {
        builder = builder.source(path.clone(), data.clone());
    }
    builder = builder.precompiled(EMBEDDED_JS_BUNDLE_MEMBER, effective_js.into_bytes());

    let (bytes, _) = builder.build().map_err(|error| JsCompileError::Afb {
        stage: "building embedded-JS .afb archive",
        message: error.to_string(),
    })?;
    if bytes.len() > MAX_OUTPUT_AFB_BYTES {
        return Err(JsCompileError::OutputTooLarge { bytes: bytes.len() });
    }
    Ok(bytes)
}

fn transpile_js_or_ts_bytes(
    rel_path: &str,
    bytes: &[u8],
    is_ts_entry: bool,
) -> Result<Vec<u8>, JsCompileError> {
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
    let source = std::str::from_utf8(bytes).map_err(|source| JsCompileError::InvalidUtf8 {
        path: rel_path.to_owned(),
        source,
    })?;
    let source = exports::without_imports_in_exports(&strip_bom_and_hashbang(source), path);
    let lowered = if is_ts {
        afterburner::ts::transpile_no_source_map(&source, path).map_err(|error| {
            JsCompileError::TranspileTs {
                path: rel_path.to_owned(),
                message: error.to_string(),
            }
        })?
    } else {
        afterburner::ts::lower_esm_js(&source, path).map_err(|error| JsCompileError::LowerJs {
            path: rel_path.to_owned(),
            message: error.to_string(),
        })?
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

fn build_embedded_js_bundle(afb: &Afb, language: JsLanguage) -> Result<String, JsCompileError> {
    let entry = afb.manifest.package.entry.as_str();
    let is_ts_lang = matches!(language, JsLanguage::Ts);

    let inner = if afb.needs_linking() {
        let mut manifest = afb.manifest.clone();
        manifest.package.entry = js_virtual_path(entry);
        let mut builder = AfbBuilder::new(manifest, afb.manifold.clone());
        let mut seen = BTreeMap::<String, String>::new();
        let mut staged_bytes: usize = 0;
        for (rel_path, bytes) in &afb.source {
            let rewritten =
                transpile_js_or_ts_bytes(rel_path, bytes, is_ts_lang && rel_path == entry)?;
            let modules = std::iter::once((js_virtual_path(rel_path), rewritten))
                .chain(forwarding_modules(rel_path));
            for (virtual_path, module) in modules {
                if seen.len() >= MAX_STAGED_ENTRIES {
                    return Err(JsCompileError::TooManyEntries {
                        count: seen.len() + 1,
                    });
                }
                staged_bytes = staged_bytes
                    .checked_add(module.len())
                    .ok_or(JsCompileError::BundleTooLarge { bytes: usize::MAX })?;
                if staged_bytes > MAX_SCRIPT_BYTES {
                    return Err(JsCompileError::BundleTooLarge {
                        bytes: staged_bytes,
                    });
                }
                if let Some(existing) = seen.insert(virtual_path.clone(), rel_path.clone()) {
                    return Err(JsCompileError::VirtualPathCollision {
                        existing,
                        path: rel_path.clone(),
                        virtual_path,
                    });
                }
                builder = builder.source(virtual_path, module);
            }
        }
        let (rewritten_bytes, _) = builder.build().map_err(|error| JsCompileError::Afb {
            stage: "staging linked JS package",
            message: error.to_string(),
        })?;
        let rewritten_afb =
            Afb::from_bytes(&rewritten_bytes).map_err(|error| JsCompileError::Afb {
                stage: "reparsing staged JS package",
                message: error.to_string(),
            })?;
        rewritten_afb
            .linked_source(&[], &[])
            .map_err(|error| JsCompileError::Afb {
                stage: "linking multi-file JS package",
                message: error.to_string(),
            })?
    } else {
        let raw = afb
            .source
            .get(entry)
            .ok_or_else(|| JsCompileError::MissingEntry {
                entry: entry.to_owned(),
            })?;
        let bytes = transpile_js_or_ts_bytes(entry, raw, is_ts_lang)?;
        String::from_utf8(bytes).map_err(|error| JsCompileError::InvalidUtf8 {
            path: entry.to_owned(),
            source: error.utf8_error(),
        })?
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

#[cfg(test)]
mod tests {
    use super::*;
    use afterburner_afb::manifest::{Format, Package, Runtime};

    fn test_manifest(language: &str, entry: &str) -> Manifest {
        Manifest {
            format: Format {
                version: afterburner_afb::reader_format_version(),
                min_reader: None,
            },
            package: Package {
                name: "demo".to_owned(),
                namespace: "node".to_owned(),
                version: "0.1.0".to_owned(),
                language: language.to_owned(),
                entry: entry.to_owned(),
                description: None,
                homepage: None,
                license: None,
                keywords: vec![],
            },
            runtime: Runtime {
                min: afterburner_core::VERSION.to_owned(),
                target: None,
            },
            dependencies: Default::default(),
            npm: Default::default(),
            pip: Default::default(),
            gem: Default::default(),
            signature: None,
            metadata: Default::default(),
            extra: Default::default(),
        }
    }

    #[test]
    fn enforces_raw_source_and_staged_entry_caps() {
        let manifest = test_manifest("js", "source/main.js");
        let mut huge = BTreeMap::new();
        huge.insert(
            "source/main.js".to_owned(),
            vec![b' '; MAX_SCRIPT_BYTES + 1],
        );
        assert!(matches!(
            compile_embedded_js(
                "demo",
                &manifest,
                &Manifold::sealed(),
                &huge,
                JsLanguage::Js
            ),
            Err(JsCompileError::RawSourceTooLarge { .. })
        ));

        let mut many = BTreeMap::new();
        many.insert(
            "source/main.js".to_owned(),
            b"module.exports = () => ({});".to_vec(),
        );
        for index in 0..MAX_STAGED_ENTRIES {
            many.insert(
                format!("source/m{index}.js"),
                b"module.exports = 1;".to_vec(),
            );
        }
        assert!(matches!(
            compile_embedded_js(
                "demo",
                &manifest,
                &Manifold::sealed(),
                &many,
                JsLanguage::Js
            ),
            Err(JsCompileError::TooManyEntries { .. })
        ));
    }

    #[test]
    fn compiles_multifile_ts_in_memory_without_disk() {
        let manifest = test_manifest("ts", "source/main.ts");
        let mut sources = BTreeMap::new();
        sources.insert(
            "source/helper.mts".to_owned(),
            b"export function scale(n: number): number { return n * 3; }\n".to_vec(),
        );
        sources.insert(
            "source/main.ts".to_owned(),
            b"import { scale } from './helper.mjs';\nexport default (input: { n: number }) => ({ out: scale(input.n) });\n".to_vec(),
        );
        let bytes = compile_embedded_js(
            "demo",
            &manifest,
            &Manifold::sealed(),
            &sources,
            JsLanguage::Ts,
        )
        .unwrap();
        let plugin: crate::pack::PackPlugin = serde_json::from_value(serde_json::json!({
            "name": "demo",
            "description": "ts demo",
            "artifact": "plugins/demo.afb",
            "language": "ts",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let outcome = crate::plugin::PluginRunner::compile(&bytes, &plugin)
            .unwrap()
            .call(
                &serde_json::json!({"n": 7}),
                &crate::plugin::PluginBudget::default(),
            )
            .unwrap();
        assert_eq!(outcome.verdict, crate::plugin::PluginVerdict::Success);
        assert_eq!(outcome.output, serde_json::json!({"out": 21}));
    }
}
