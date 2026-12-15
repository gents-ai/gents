//! UX pages on the runtime side: DefraDB `Page` documents (`page`),
//! static linting (`lint`), the compiler for pages written in TypeScript or
//! JSX (`compile`), and draft-file preview support (`draft_module`).

use std::io::Read as _;
use std::path::Path;

use anyhow::{Context, Result};
use gents_fs_runner::beneath::{BeneathError, Kind, Located, RootDir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use gents_documents::UxDataSurface;

pub mod compile;
pub mod lint;
pub mod page;
pub mod reference;

/// Largest module the desktop will evaluate: a page is a UI, not a bundle of
/// a whole app, and the webview reads it whole.
pub const MAX_MODULE_BYTES: usize = 16 * 1024 * 1024;

/// Which door a listing came through (DefraDB `Page` documents only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UxDoor {
    /// A `Page` document on the node (`page`).
    Document,
}

/// What a page declares it contributes: the gate the desktop's plugin context
/// enforces on every `register` call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UxContributions {
    #[serde(default)]
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directives: Vec<String>,
}

/// One UX page the desktop may load, as `desktop_ux_plugins_list` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UxListing {
    /// `page/<page_id>` for a `Page` document on a node.
    pub id: String,
    pub door: UxDoor,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributes: Option<UxContributions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
    /// The datastore surfaces and tools the page declares (`crate::ux_data`).
    #[serde(default)]
    pub data: Vec<UxDataSurface>,
    /// `sha256:<hex>` of the page document's content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// A produced module, as `desktop_ux_plugin_source` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UxModule {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    /// `sha256:<hex>` of `source`, for the desktop's reload comparison.
    pub digest: String,
}

fn read_bounded(file: &Located, what: &str) -> Result<String> {
    let path = file.path();
    let bytes = file
        .read()
        .with_context(|| format!("reading {what} {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() <= MAX_MODULE_BYTES,
        "{what} {} is {} bytes; the limit is {} MiB",
        path.display(),
        bytes.len(),
        MAX_MODULE_BYTES / 1024 / 1024
    );
    String::from_utf8(bytes).with_context(|| format!("{what} {} is not UTF-8", path.display()))
}

pub(crate) fn digest_of(source: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(source.as_bytes()))
}

/// The extensions of a page entry that is compiled (`compile`) rather than
/// loaded as it is written.
pub const COMPILED_ENTRY_EXTENSIONS: &[&str] = &["tsx", "ts", "jsx", "mts"];

/// Whether the page entry at `path` is compiled.
pub fn is_compiled_entry(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| COMPILED_ENTRY_EXTENSIONS.contains(&extension))
}

/// Directories whose files are never a page's sources.
fn is_skipped_directory(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target")
}

/// The script files of a page's source directory, each read when the entry
/// reaches it. A `.js` file with a compiled entry of the same stem beside it
/// (`X.tsx`, `X.ts`, `X.jsx`, `X.mts`) is that entry's build output, never a
/// source, so a build reads the same files whether or not an earlier one
/// left its outputs behind.
struct DirectorySources<'r> {
    root: &'r RootDir,
}

impl DirectorySources<'_> {
    fn unreadable(path: &str, source: BeneathError) -> compile::PageCompileError {
        compile::PageCompileError::Unreadable {
            path: path.to_owned(),
            source: Box::new(source),
        }
    }

    fn is_file(&self, path: &str) -> Result<bool, compile::PageCompileError> {
        self.root
            .kind(path)
            .map(|kind| kind == Some(Kind::File))
            .map_err(|source| Self::unreadable(path, source))
    }

    fn is_build_output(&self, path: &str) -> Result<bool, compile::PageCompileError> {
        let Some(stem) = path.strip_suffix(".js") else {
            return Ok(false);
        };
        for extension in COMPILED_ENTRY_EXTENSIONS {
            if self.is_file(&format!("{stem}.{extension}"))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl compile::PageSources for DirectorySources<'_> {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, compile::PageCompileError> {
        let (directories, _) = path.rsplit_once('/').unwrap_or(("", path));
        if directories.split('/').any(is_skipped_directory)
            || !self.is_file(path)?
            || self.is_build_output(path)?
        {
            return Ok(None);
        }
        let file = self
            .root
            .open_file(path)
            .map_err(|source| Self::unreadable(path, source))?;
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|source| compile::PageCompileError::Unreadable {
                path: path.to_owned(),
                source: Box::new(source),
            })?;
        if bytes.len() > limit {
            return Err(compile::PageCompileError::SourcesTooLarge {
                limit: compile::MAX_SOURCE_BYTES,
            });
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|source| compile::PageCompileError::Unreadable {
                path: path.to_owned(),
                source: Box::new(source),
            })
    }
}

/// Bundles the page whose entry is the file `entry` of the directory `root`
/// from the script files that entry reaches there, without linting it.
pub fn bundle_in(
    root: &RootDir,
    entry: &str,
) -> Result<compile::CompiledPage, compile::PageCompileError> {
    compile::bundle_page_from(&DirectorySources { root }, entry)
}

/// [`bundle_in`] the directory `entry` lies in.
pub fn bundle_entry(entry: &Located) -> Result<compile::CompiledPage, compile::PageCompileError> {
    let relative = entry.relative();
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| compile::PageCompileError::InvalidPath {
            path: entry.path().display().to_string(),
            reason: "it names no page entry",
        })?;
    bundle_in(&entry.parent_root(), name)
}

/// The module of the page entry `entry`: compiled when it is written in
/// TypeScript or JSX, else read as it is.
fn entry_module(entry: &Located) -> Result<String> {
    if is_compiled_entry(&entry.relative()) {
        Ok(bundle_entry(entry)
            .with_context(|| format!("compiling {}", entry.path().display()))?
            .module)
    } else {
        read_bounded(entry, "ux plugin entry")
    }
}

/// A draft module: the entry file, compiled when it is written in TypeScript
/// or JSX, and its same-stem `.css` stylesheet when there is one, each read
/// through the directory the entry was resolved in.
pub fn draft_module(entry: &Located) -> Result<UxModule> {
    let source = entry_module(entry)?;
    let beside = entry.relative().with_extension("css");
    let css = match entry.root().kind(&beside)? {
        Some(_) => Some(read_bounded(
            &entry.root().existing(&beside)?,
            "ux plugin css",
        )?),
        None => None,
    };
    Ok(UxModule {
        digest: digest_of(&source),
        source,
        css,
    })
}

/// Lints one module file, within the limit the desktop evaluates.
pub fn lint_file(file: &Located) -> Result<Vec<lint::Finding>> {
    let text = entry_module(file)?;
    let path = file.relative();
    let read_sibling = |candidate: std::path::PathBuf| {
        let located = file.root().existing(candidate).ok()?;
        read_bounded(&located, "ux plugin file").ok()
    };
    if path.extension().is_some_and(|extension| extension == "css") {
        let entry = read_sibling(path.with_extension("js")).unwrap_or_default();
        let mut findings = lint::lint_plugin(&entry, Some(&text));
        findings.retain(|finding| finding.stylesheet);
        Ok(findings)
    } else {
        let css = read_sibling(path.with_extension("css"));
        Ok(lint::lint_plugin(&text, css.as_deref()))
    }
}

#[cfg(test)]
mod tests;
