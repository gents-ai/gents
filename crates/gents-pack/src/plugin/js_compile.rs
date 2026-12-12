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

/// Maximum delimiter nesting depth `(`, `[`, `{` admitted before handing
/// untrusted JS/TS source to recursive-descent parsers (`oxc` / `afterburner`).
pub const MAX_SYNTAX_NESTING_DEPTH: usize = 128;

/// Maximum consecutive unary/prefix operators (`!`, `~`, `+`, `-`, `typeof`,
/// `void`, `delete`, `await`, `new`) admitted before handing source to
/// recursive-descent parsers.
pub const MAX_CONSECUTIVE_UNARY_OPS: usize = 64;

/// Conservative per-module wrapper overhead reserved before calling
/// `Afb::linked_source`.
const LINKED_MODULE_OVERHEAD: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsLanguage {
    Js,
    Ts,
}

impl JsLanguage {
    pub fn parse(language: &str) -> Option<Self> {
        match language.trim_ascii().to_ascii_lowercase().as_str() {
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
    #[error("source file {path:?} exceeds the {limit}-level syntax nesting limit")]
    NestingTooDeep { path: String, limit: usize },
    #[error("source file {path:?} declares {count} import/export specifiers, exceeding the {limit} limit")]
    TooManyModuleSpecifiers {
        path: String,
        count: usize,
        limit: usize,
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

fn line_terminator_len(bytes: &[u8], index: usize) -> Option<usize> {
    match bytes[index] {
        b'\n' | b'\r' => Some(1),
        0xE2 if index + 2 < bytes.len()
            && bytes[index + 1] == 0x80
            && matches!(bytes[index + 2], 0xA8 | 0xA9) =>
        {
            Some(3)
        }
        _ => None,
    }
}

/// Scans a JS regex literal starting at `bytes[start] == b'/'`, returning the
/// index past the closing `/` and any trailing ASCII flags, or `None` if a
/// line terminator or EOF occurs first (meaning `/` was division, not regex).
fn scan_regex_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
    let mut in_class = false;
    while index < bytes.len() {
        if line_terminator_len(bytes, index).is_some() {
            return None;
        }
        match bytes[index] {
            b'\\' => {
                index += 1;
                if index >= bytes.len() || line_terminator_len(bytes, index).is_some() {
                    return None;
                }
                index += 1;
            }
            b'[' => {
                in_class = true;
                index += 1;
            }
            b']' => {
                in_class = false;
                index += 1;
            }
            b'/' if !in_class => {
                index += 1;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                return Some(index);
            }
            _ => index += 1,
        }
    }
    None
}

fn scan_template_chunk(
    rel_path: &str,
    bytes: &[u8],
    mut index: usize,
    depth: &mut usize,
    template_expr_depths: &mut Vec<usize>,
) -> Result<(usize, bool), JsCompileError> {
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            *depth += 1;
            if *depth > MAX_SYNTAX_NESTING_DEPTH {
                return Err(JsCompileError::NestingTooDeep {
                    path: rel_path.to_owned(),
                    limit: MAX_SYNTAX_NESTING_DEPTH,
                });
            }
            template_expr_depths.push(*depth);
            return Ok((index + 2, true));
        }
        if bytes[index] == b'`' {
            return Ok((index + 1, false));
        }
        index += 1;
    }
    Ok((index, false))
}

/// Linear pre-parse check for `(`, `[`, `{` nesting depth and consecutive
/// unary/prefix operator chains outside string literals, regex literals and
/// comments so pathological inputs fail cleanly before reaching
/// recursive-descent parsers.
fn check_nesting_depth(rel_path: &str, source: &str) -> Result<(), JsCompileError> {
    let bytes = source.as_bytes();
    let mut index = 0usize;
    let mut depth = 0usize;
    let mut unary_run = 0usize;
    let mut regex_allowed = true;
    let mut template_expr_depths: Vec<usize> = Vec::new();
    while index < bytes.len() {
        if let Some(len) = line_terminator_len(bytes, index) {
            index += len;
            continue;
        }
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' && index + 1 < bytes.len() {
            match bytes[index + 1] {
                b'/' => {
                    index += 2;
                    while index < bytes.len() && line_terminator_len(bytes, index).is_none() {
                        index += 1;
                    }
                    continue;
                }
                b'*' => {
                    index += 2;
                    while index + 1 < bytes.len()
                        && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                    {
                        index += 1;
                    }
                    index = (index + 2).min(bytes.len());
                    continue;
                }
                _ if regex_allowed => {
                    if let Some(after) = scan_regex_literal(bytes, index) {
                        index = after;
                        unary_run = 0;
                        regex_allowed = false;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if byte == b'\'' || byte == b'"' {
            let quote = byte;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                    continue;
                }
                if bytes[index] == quote {
                    index += 1;
                    break;
                }
                if line_terminator_len(bytes, index).is_some() {
                    break;
                }
                index += 1;
            }
            unary_run = 0;
            regex_allowed = false;
            continue;
        }
        if byte == b'`' {
            let (next, entered_expr) = scan_template_chunk(
                rel_path,
                bytes,
                index + 1,
                &mut depth,
                &mut template_expr_depths,
            )?;
            index = next;
            unary_run = 0;
            regex_allowed = entered_expr;
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric()
                    || bytes[index] == b'_'
                    || bytes[index] == b'$')
            {
                index += 1;
            }
            let word = &source[start..index];
            if matches!(word, "typeof" | "void" | "delete" | "await" | "new") {
                unary_run += 1;
                if unary_run > MAX_CONSECUTIVE_UNARY_OPS {
                    return Err(JsCompileError::NestingTooDeep {
                        path: rel_path.to_owned(),
                        limit: MAX_CONSECUTIVE_UNARY_OPS,
                    });
                }
                regex_allowed = true;
            } else {
                unary_run = 0;
                regex_allowed = matches!(
                    word,
                    "return"
                        | "throw"
                        | "case"
                        | "in"
                        | "of"
                        | "yield"
                        | "else"
                        | "do"
                        | "instanceof"
                );
            }
            continue;
        }
        match byte {
            b'(' | b'[' | b'{' => {
                depth += 1;
                if depth > MAX_SYNTAX_NESTING_DEPTH {
                    return Err(JsCompileError::NestingTooDeep {
                        path: rel_path.to_owned(),
                        limit: MAX_SYNTAX_NESTING_DEPTH,
                    });
                }
                unary_run = 0;
                regex_allowed = true;
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                unary_run = 0;
                regex_allowed = false;
            }
            b'}' => {
                unary_run = 0;
                if template_expr_depths.last().copied() == Some(depth) {
                    template_expr_depths.pop();
                    depth = depth.saturating_sub(1);
                    let (next, entered_expr) = scan_template_chunk(
                        rel_path,
                        bytes,
                        index + 1,
                        &mut depth,
                        &mut template_expr_depths,
                    )?;
                    index = next;
                    regex_allowed = entered_expr;
                    continue;
                }
                depth = depth.saturating_sub(1);
                regex_allowed = true;
            }
            b'!' | b'~' | b'+' | b'-' => {
                unary_run += 1;
                if unary_run > MAX_CONSECUTIVE_UNARY_OPS {
                    return Err(JsCompileError::NestingTooDeep {
                        path: rel_path.to_owned(),
                        limit: MAX_CONSECUTIVE_UNARY_OPS,
                    });
                }
                regex_allowed = true;
            }
            b',' | b';' | b':' | b'=' | b'?' | b'&' | b'|' | b'^' | b'*' | b'%' | b'<' | b'>'
            | b'/' => {
                unary_run = 0;
                regex_allowed = true;
            }
            _ => {
                unary_run = 0;
                regex_allowed = false;
            }
        }
        index += 1;
    }
    Ok(())
}

fn transpile_js_or_ts_bytes(
    rel_path: &str,
    bytes: &[u8],
    is_ts_entry: bool,
    remaining_budget: usize,
) -> Result<Vec<u8>, JsCompileError> {
    if bytes.len() > remaining_budget {
        return Err(JsCompileError::BundleTooLarge { bytes: bytes.len() });
    }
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
    check_nesting_depth(rel_path, source)?;
    let stripped = strip_bom_and_hashbang(source);
    let source = exports::without_imports_in_exports(&stripped, path, remaining_budget)?;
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
    if lowered.len() > remaining_budget {
        return Err(JsCompileError::BundleTooLarge {
            bytes: lowered.len(),
        });
    }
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
            let remaining = MAX_SCRIPT_BYTES.saturating_sub(staged_bytes);
            let rewritten = transpile_js_or_ts_bytes(
                rel_path,
                bytes,
                is_ts_lang && rel_path == entry,
                remaining,
            )?;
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
        let projected_linked =
            staged_bytes.saturating_add(seen.len().saturating_mul(LINKED_MODULE_OVERHEAD));
        if projected_linked > MAX_SCRIPT_BYTES {
            return Err(JsCompileError::BundleTooLarge {
                bytes: projected_linked,
            });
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
        let bytes = transpile_js_or_ts_bytes(entry, raw, is_ts_lang, MAX_SCRIPT_BYTES)?;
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

    #[test]
    fn rejects_deeply_nested_syntax_without_crashing() {
        let cases = [
            format!(
                "module.exports = () => {};\n",
                "(".repeat(512) + "1" + &")".repeat(512)
            ),
            format!("module.exports = () => {}true;\n", "!".repeat(512)),
            format!("module.exports = () => {}0;\n", "void ".repeat(128)),
            format!(
                "// comment\r{}1{}\nmodule.exports = () => 1;\n",
                "(".repeat(256),
                ")".repeat(256)
            ),
            format!(
                "// comment\u{2028}{}1{}\nmodule.exports = () => 1;\n",
                "(".repeat(256),
                ")".repeat(256)
            ),
            format!(
                "const r = /\"/; module.exports = () => {}1{};\n",
                "(".repeat(256),
                ")".repeat(256)
            ),
        ];
        for deep in cases {
            let sources = BTreeMap::from([("source/main.js".to_owned(), deep.into_bytes())]);
            let err = compile_embedded_js(
                "deep",
                &test_manifest("js", "source/main.js"),
                &Manifold::sealed(),
                &sources,
                JsLanguage::Js,
            )
            .unwrap_err();
            assert!(
                matches!(err, JsCompileError::NestingTooDeep { .. }),
                "expected NestingTooDeep, got {err:?}"
            );
        }

        let valid_regex = BTreeMap::from([(
            "source/main.js".to_owned(),
            b"const re = /[((((((((]/;\nmodule.exports = (x) => ({ ok: re.test(x.s || '') });\n"
                .to_vec(),
        )]);
        assert!(compile_embedded_js(
            "regex",
            &test_manifest("js", "source/main.js"),
            &Manifold::sealed(),
            &valid_regex,
            JsLanguage::Js,
        )
        .is_ok());
    }

    #[test]
    fn enforces_incremental_cap_and_specifier_cap_in_export_rewriting() {
        let source = r#"import { alpha, beta } from "./dep.js"; export { alpha, beta };"#;
        let err = exports::without_imports_in_exports(source, Path::new("source/main.js"), 80)
            .unwrap_err();
        assert!(
            matches!(err, JsCompileError::BundleTooLarge { .. }),
            "expected BundleTooLarge during incremental export rewrite, got {err:?}"
        );

        let many_imports = format!(
            "import {{ {} }} from \"./dep.js\";\nexport default () => 1;\n",
            (0..=exports::MAX_MODULE_SPECIFIERS)
                .map(|i| format!("a as b{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let err = exports::without_imports_in_exports(
            &many_imports,
            Path::new("source/main.js"),
            MAX_SCRIPT_BYTES,
        )
        .unwrap_err();
        assert!(
            matches!(err, JsCompileError::TooManyModuleSpecifiers { .. }),
            "expected TooManyModuleSpecifiers, got {err:?}"
        );
    }
}
