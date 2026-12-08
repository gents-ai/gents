//! UX pages on the runtime side: DefraDB `Page` documents (`page`),
//! static linting (`lint`), and draft-file preview support (`draft_module`).

use anyhow::{Context, Result};
use gents_fs_runner::beneath::Located;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use gents_documents::UxDataSurface;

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

/// A draft module: the entry file, and its same-stem `.css` stylesheet when
/// there is one, each read through the directory the entry was resolved in.
pub fn draft_module(entry: &Located) -> Result<UxModule> {
    let source = read_bounded(entry, "ux plugin entry")?;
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
    let text = read_bounded(file, "ux plugin entry")?;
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
