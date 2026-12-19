//! The document door: a page held on the node as a `Page` document
//! (`crate::PageDocument`), listed and produced from the node's documents
//! rather than from a home record or a folder. One page is one listing,
//! `page/<page_id>`: a dev listing has no slash and a pack listing has two, so
//! the three doors never share an id.
//!
//! The reader's own access decides what it sees: document ACP on the node,
//! with no fallback to the node's identity.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::pack_origin::pack_origin_from_tags;
use crate::{is_snake_case_name, list_pages, PageDocument, UxDataSurface, PAGE_AREAS};
use gents_store::config_client::ConfigAccess;

/// What a document listing's id starts with.
pub const DOCUMENT_ID_PREFIX: &str = "page/";

/// Which door a listing came through (DefraDB `Page` documents only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UxDoor {
    /// A `Page` document on the node (`page`).
    Document,
}

/// What a page declares it contributes: the gate the desktop's plugin context
/// enforces on every `register` call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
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
    /// The datastore surfaces and tools the page declares (`ux_data`).
    #[serde(default)]
    pub data: Vec<UxDataSurface>,
    /// The host capabilities the page declares (e.g. `["eval"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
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

pub fn digest_of(source: &str) -> String {
    gents_protocol::digest::sha256_digest(source.as_bytes())
}

/// The `page_id` a listing id names, when it is a document listing.
pub fn page_id(listing_id: &str) -> Option<&str> {
    listing_id
        .strip_prefix(DOCUMENT_ID_PREFIX)
        .filter(|id| is_snake_case_name(id))
}

/// What every page document may register (`PAGE_AREAS`): the gate the
/// desktop's plugin context enforces on each `register` call.
pub fn contributes() -> UxContributions {
    UxContributions {
        areas: PAGE_AREAS.iter().map(|area| (*area).to_owned()).collect(),
        directives: Vec::new(),
    }
}

/// The listing id of the page document `page_id`.
pub fn listing_id(page_id: &str) -> String {
    format!("{DOCUMENT_ID_PREFIX}{page_id}")
}

/// What the desktop compares to learn a page changed: the module, the
/// stylesheet, the data grants, and the capabilities.
fn content_digest(page: &PageDocument) -> Result<String> {
    let grants = serde_json::to_vec(page.data())?;
    let capabilities = serde_json::to_vec(&page.capabilities)?;
    let mut hasher = Sha256::new();
    for part in [
        page.module.as_bytes(),
        page.css.as_deref().unwrap_or_default().as_bytes(),
        grants.as_slice(),
        capabilities.as_slice(),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    Ok(format!(
        "sha256:{}",
        gents_protocol::digest::lower_hex(hasher.finalize())
    ))
}

/// The listing of one page document. `default_enabled` carries the
/// document's `enabled`: the document, not a per-window choice, decides.
/// `pack` is the pack that installed it, from its origin tag.
pub fn listing(page: &PageDocument) -> Result<UxListing> {
    Ok(UxListing {
        id: listing_id(&page.page_id),
        door: UxDoor::Document,
        file: format!("Page/{}", page.page_id),
        pack: pack_origin_from_tags(&page.tags)
            .ok()
            .flatten()
            .map(str::to_owned),
        description: page
            .description
            .clone()
            .or_else(|| page.display_name.clone()),
        contributes: Some(contributes()),
        default_enabled: Some(page.enabled),
        data: page.data().to_vec(),
        capabilities: page.capabilities.clone(),
        digest: Some(content_digest(page)?),
    })
}

/// The module the desktop evaluates for one page document.
pub fn module(page: &PageDocument) -> UxModule {
    UxModule {
        digest: digest_of(&page.module),
        source: page.module.clone(),
        css: page.css.clone().filter(|css| !css.trim().is_empty()),
    }
}

/// The module a client loads for one page document: a disabled page has
/// none (Lean `PluginJob.pageLoadable`).
pub fn load(page: &PageDocument) -> Result<UxModule> {
    anyhow::ensure!(
        page.enabled,
        "page {:?} is disabled; enable the page document to load it",
        page.page_id
    );
    Ok(module(page))
}

/// Every page document of `node_did` the reader may read, as listings.
pub async fn list(access: &ConfigAccess, node_did: &str) -> Result<Vec<UxListing>> {
    list_pages(access, node_did)
        .await?
        .iter()
        .map(listing)
        .collect()
}

/// The page document a document listing id names on `node_did`, if present.
pub async fn find_optional(
    access: &ConfigAccess,
    node_did: &str,
    listing_id: &str,
) -> Result<Option<PageDocument>> {
    let id = page_id(listing_id)
        .with_context(|| format!("{listing_id:?} is not a page document listing"))?;
    Ok(list_pages(access, node_did)
        .await?
        .into_iter()
        .find(|page| page.page_id == id))
}

/// The page document a document listing id names on `node_did`.
pub async fn find(access: &ConfigAccess, node_did: &str, listing_id: &str) -> Result<PageDocument> {
    let id = page_id(listing_id)
        .with_context(|| format!("{listing_id:?} is not a page document listing"))?;
    find_optional(access, node_did, listing_id)
        .await?
        .with_context(|| format!("no page {id:?} on node {node_did}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(module: &str) -> PageDocument {
        serde_json::from_value(serde_json::json!({
            "page_id": "board", "node_did": "did:key:n", "module": module,
            "data": [{"surface": "board", "tools": ["list_cards"]}],
        }))
        .unwrap()
    }

    #[test]
    fn a_document_listing_is_keyed_apart_from_the_other_doors() {
        let listing = listing(&page("export default {}")).unwrap();
        assert_eq!(listing.id, "page/board");
        assert_eq!(listing.door, UxDoor::Document);
        assert_eq!(page_id(&listing.id), Some("board"));
        assert_eq!(listing.data[0].tools, ["list_cards"]);
        assert_eq!(listing.pack, None);
        let mut shipped = page("export default {}");
        shipped.tags = vec![crate::pack_origin::pack_origin_tag("acme/kit").unwrap()];
        assert_eq!(
            super::listing(&shipped).unwrap().pack.as_deref(),
            Some("acme/kit")
        );
        for other in ["board", "acme/kit/board", "page/Not Snake", "page/"] {
            assert_eq!(page_id(other), None, "{other}");
        }
    }

    #[test]
    fn an_edit_changes_the_listing_digest() {
        let before = listing(&page("export default {}")).unwrap().digest;
        let after = listing(&page("export default { id: 'board' }"))
            .unwrap()
            .digest;
        assert_ne!(before, after);
        let mut restyled = page("export default {}");
        restyled.css = Some(".a{}".into());
        assert_ne!(before, listing(&restyled).unwrap().digest);
    }
}
