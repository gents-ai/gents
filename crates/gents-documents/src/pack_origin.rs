use anyhow::Result;
use serde::{Deserialize, Serialize};

const PACK_ORIGIN_PREFIX: &str = "gents:pack:";

fn is_coordinate(value: &str) -> bool {
    value.split_once('/').is_some_and(|(namespace, name)| {
        crate::pack_spec::is_valid_pack_name(namespace)
            && crate::pack_spec::is_valid_pack_name(name)
    })
}

pub fn pack_origin_tag(coordinate: &str) -> Result<String> {
    anyhow::ensure!(
        is_coordinate(coordinate),
        "pack origin requires a namespace/name coordinate"
    );
    Ok(format!("{PACK_ORIGIN_PREFIX}{coordinate}"))
}

/// Why a configuration document's pack origin cannot be read or does not
/// belong to the pack acting on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackOriginError {
    /// Lean `pack_document_unqualified_origin_refused`: a bare name cannot
    /// be told apart from the same name under another namespace.
    #[error(
        "this document carries the pack origin {origin:?}: an earlier Gents tagged pack documents \
         with the bare pack name, and this version requires a namespace/name coordinate, so it \
         cannot update, reinstall or remove the documents of a pack installed that way. To start \
         this node's packs fresh, reset its home (`gents runtime desktop reset` previews the reset \
         and backs the home up) or set up a new home, then install the pack again"
    )]
    Unqualified { origin: String },
    #[error("configuration document carries more than one pack origin")]
    Multiple,
    #[error("configuration document belongs to pack {origin:?}, not {coordinate:?}")]
    Foreign { origin: String, coordinate: String },
}

pub fn pack_origin_from_tags(tags: &[String]) -> Result<Option<&str>, PackOriginError> {
    let mut origins = tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(PACK_ORIGIN_PREFIX));
    let origin = origins.next();
    if origins.next().is_some() {
        return Err(PackOriginError::Multiple);
    }
    if let Some(origin) = origin {
        if !is_coordinate(origin) {
            return Err(PackOriginError::Unqualified {
                origin: origin.to_owned(),
            });
        }
    }
    Ok(origin)
}

pub fn ensure_origin_owned(tags: &[String], coordinate: &str) -> Result<(), PackOriginError> {
    if let Some(origin) = pack_origin_from_tags(tags)? {
        if origin != coordinate {
            return Err(PackOriginError::Foreign {
                origin: origin.to_owned(),
                coordinate: coordinate.to_owned(),
            });
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct PackInferenceProfileOption {
    pub profile_id: String,
    pub display_name: Option<String>,
    pub model_name: String,
    pub reasoning_effort: Option<crate::inference_defaults::ReasoningEffort>,
    pub backend_id: String,
    pub backend_name: Option<String>,
    pub provider_kind: Option<gents_loop::backend_provider::BackendProviderKind>,
    pub usable: bool,
    pub unavailable_reason: Option<String>,
}
