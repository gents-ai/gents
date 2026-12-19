//! A workspace's kind and the manifest its `spec` holds for that kind. The
//! digest covers `spec` as the JSON value stored and never as these types, so
//! a default spelled out is another source.

use gents_protocol::job::PluginDataDeclaration;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::UxDataSurface;

/// The namespace a plugin built from a node's own source is installed under.
/// It is the plugin's owning pack namespace in the plugin store, so a
/// registry pack cannot claim the same coordinate by accident.
pub const PLUGIN_SOURCE_NAMESPACE: &str = "node";

/// One case a build runs against the compiled artifact: the plugin is called
/// with `input` and must succeed, returning `expect` when that is given.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginCase {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Plugin,
    Lens,
    Page,
    View,
}

impl SourceKind {
    pub const ALL: [Self; 4] = [Self::Plugin, Self::Lens, Self::Page, Self::View];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Lens => "lens",
            Self::Page => "page",
            Self::View => "view",
        }
    }
}

impl std::fmt::Display for SourceKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSpec {
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<PluginDataDeclaration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensMode {
    Preset,
    /// A WebAssembly module the author supplies at `entry`, as text or binary.
    Module,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensUse {
    Migration,
    View,
}

impl LensUse {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Migration => "migration",
            Self::View => "view",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensSpec {
    pub mode: LensMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    #[serde(default)]
    pub inverse: bool,
    #[serde(rename = "use")]
    pub lens_use: LensUse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSpec {
    pub entry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<UxDataSurface>,
}

/// The lens a view was tested with: the lens workspace and the CID its build
/// receipt names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensBinding {
    pub source: String,
    pub cid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewSpec {
    pub query: String,
    pub sdl: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens: Option<LensBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSpec {
    Plugin(PluginSpec),
    Lens(LensSpec),
    Page(PageSpec),
    View(ViewSpec),
}

impl SourceSpec {
    /// Decodes the stored `spec` of a workspace of `kind`. A field the kind
    /// does not have is refused.
    pub fn decode(kind: SourceKind, spec: &Value) -> Result<Self, serde_json::Error> {
        Ok(match kind {
            SourceKind::Plugin => Self::Plugin(PluginSpec::deserialize(spec)?),
            SourceKind::Lens => Self::Lens(LensSpec::deserialize(spec)?),
            SourceKind::Page => Self::Page(PageSpec::deserialize(spec)?),
            SourceKind::View => Self::View(ViewSpec::deserialize(spec)?),
        })
    }

    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Plugin(_) => SourceKind::Plugin,
            Self::Lens(_) => SourceKind::Lens,
            Self::Page(_) => SourceKind::Page,
            Self::View(_) => SourceKind::View,
        }
    }
}
