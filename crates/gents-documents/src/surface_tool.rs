//! Surface entries are a create/upsert tool ([`WriteToolDecl`]), an
//! ACP-governed bounded update tool ([`UpdateToolDecl`]), an ACP-governed
//! bounded delete tool ([`DeleteToolDecl`]), or a single-collection query tool
//! ([`QueryToolDecl`]). Stored under an `entries` object envelope so DefraDB
//! keeps the JSON scalar type.

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

use super::datastore_tool_surface::DatastoreToolSurfaceDocument;
use super::delete_tool::{validate_delete_tool_declarations, DeleteToolDecl};
use super::serde_helpers;
use super::tools::Tools;
use super::update_tool::{validate_update_tool_declarations, UpdateToolDecl};
use super::write_tool::{
    is_scalar_literal, reject_protected_collection_name, reject_tool_name_surface_collisions,
    validate_write_tool_declarations, WriteToolDecl, WriteToolField, WriteToolFieldFill,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergedSurfaceTools {
    pub write_tools: Vec<WriteToolDecl>,
    pub update_tools: Vec<UpdateToolDecl>,
    pub delete_tools: Vec<DeleteToolDecl>,
    pub query_tools: Vec<QueryToolDecl>,
    pub surface_of_tool: std::collections::BTreeMap<String, String>,
}

pub fn validate_datastore_surface(surface: &DatastoreToolSurfaceDocument) -> Result<()> {
    anyhow::ensure!(
        surface.enabled,
        "surface {:?} is disabled",
        surface.surface_id
    );
    let mut names = RapidHashSet::new();
    for entry in surface.entries.as_deref().unwrap_or(&[]) {
        entry.validate().map_err(|error| {
            anyhow!(
                "DatastoreToolSurface {} has a malformed entry: {error}",
                surface.surface_id
            )
        })?;
        anyhow::ensure!(
            names.insert(entry.tool_name()),
            "surface {:?} declares tool {:?} twice",
            surface.surface_id,
            entry.tool_name()
        );
    }
    Ok(())
}

#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "datastore tool `{tool_name}` from surface `{surface_id}` is no longer selected on this agent's Tools"
)]
pub struct DeselectedDatastoreTool {
    pub tool_name: String,
    pub surface_id: String,
}

impl DeselectedDatastoreTool {
    pub fn in_error<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }

    pub fn recovery_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": false,
            "error": self.to_string(),
            "recovery": {
                "next_call": {
                    "tool": gents_protocol::tool_names::CONFIG_TOOL_NAME,
                    "args": { "argv": ["tools", "get"] }
                },
                "hint": format!(
                    "Surface `{}` or tool `{}` was deselected or changed. Inspect Tools.datastore.datastore_tool_surface_ids with config tools get, or exit script / continue to the next turn so the refreshed tool surface takes effect.",
                    self.surface_id, self.tool_name
                )
            }
        })
    }
}

pub fn confirm_visible_datastore_tool(
    surface: Option<&DatastoreToolSurfaceDocument>,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    confirm_visible_datastore_tool_for(
        surface,
        surface.map(|doc| doc.surface_id.as_str()).unwrap_or(""),
        expected,
    )
}

fn confirm_visible_datastore_tool_for(
    surface: Option<&DatastoreToolSurfaceDocument>,
    surface_id: &str,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    let Some(surface) = surface else {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface_id.to_owned(),
        }
        .into());
    };
    if !surface.enabled {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface.surface_id.clone(),
        }
        .into());
    }
    validate_datastore_surface(surface)?;
    if !surface
        .entries
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .any(|entry| entry == expected)
    {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface.surface_id.clone(),
        }
        .into());
    }
    Ok(())
}

pub(crate) async fn revalidate_visible_datastore_tool_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    surface_id: &str,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    anyhow::ensure!(
        txn.actor_did().is_some(),
        "datastore tool actor is required"
    );
    let surface = crate::read_desired_state_typed_in_txn::<DatastoreToolSurfaceDocument>(
        txn,
        gents_store::collection::Collection::DatastoreToolSurface,
        owner,
        surface_id,
    )
    .await?;
    confirm_visible_datastore_tool_for(surface.as_ref(), surface_id, expected)
}

pub(crate) async fn revalidate_visible_page_datastore_tool_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    page_id: &str,
    surface_id: &str,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    anyhow::ensure!(
        txn.actor_did().is_some(),
        "datastore tool actor is required"
    );
    let page = crate::read_desired_state_typed_in_txn::<crate::PageDocument>(
        txn,
        gents_store::collection::Collection::Page,
        owner,
        page_id,
    )
    .await?
    .ok_or_else(|| anyhow!("no page {page_id:?} on node {owner}"))?;
    let declared = crate::declares_data_tool(page.data(), surface_id, expected.tool_name());
    anyhow::ensure!(
        page.enabled || !declared,
        "page {:?} is disabled; a disabled page has no data access",
        crate::ux_page::listing_id(page_id)
    );
    anyhow::ensure!(
        crate::page_data_call_allowed(declared, page.enabled),
        "page {:?} may not call tool {:?} of surface {surface_id:?}: not declared in its data grants",
        crate::ux_page::listing_id(page_id),
        expected.tool_name()
    );
    anyhow::ensure!(
        !expected.has_runtime_fill(),
        "tool {:?} has runtime-filled fields and is not callable from a page",
        expected.tool_name()
    );
    revalidate_visible_datastore_tool_in_txn(txn, owner, surface_id, expected).await
}

#[async_trait::async_trait]
pub trait InstalledDataAuthority: Send + Sync {
    fn surface(&self) -> &str;
    async fn resolve(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    ) -> Result<Option<SurfaceToolDecl>>;
}

#[derive(Clone)]
pub enum DatastoreSurfaceScope {
    InstalledPack(std::sync::Arc<dyn InstalledDataAuthority>),
    SelectedAgent(String),
    VisibleCaller(String),
    VisiblePage { owner: String, page_id: String },
}

impl DatastoreSurfaceScope {
    pub async fn revalidate(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        surface_id: &str,
        expected: &SurfaceToolDecl,
    ) -> Result<()> {
        match self {
            Self::InstalledPack(authority) => {
                anyhow::ensure!(
                    authority.surface() == surface_id
                        && authority.resolve(txn).await?.as_ref() == Some(expected),
                    "pack data declaration changed"
                );
                Ok(())
            }
            Self::SelectedAgent(owner) => {
                revalidate_datastore_tool_in_txn(txn, owner, surface_id, expected).await
            }
            Self::VisibleCaller(owner) => {
                revalidate_visible_datastore_tool_in_txn(txn, owner, surface_id, expected).await
            }
            Self::VisiblePage { owner, page_id } => {
                revalidate_visible_page_datastore_tool_in_txn(
                    txn, owner, page_id, surface_id, expected,
                )
                .await
            }
        }
    }
}

pub fn merge_datastore_tool_surfaces<'a>(
    selection: &Tools,
    surfaces: impl IntoIterator<Item = &'a DatastoreToolSurfaceDocument>,
) -> Result<MergedSurfaceTools> {
    let mut surface_by_id = RapidHashMap::new();
    for surface in surfaces {
        let surface_id = surface.surface_id.as_str();
        if surface_id.trim().is_empty() {
            continue;
        }
        if surface_by_id
            .insert((surface.node_did.as_str(), surface_id), surface)
            .is_some()
        {
            bail!("duplicate DatastoreToolSurface {surface_id}");
        }
    }

    let mut write_tools = Vec::new();
    let mut update_tools = Vec::new();
    let mut delete_tools = Vec::new();
    let mut query_tools = Vec::new();
    let mut surface_of_tool = std::collections::BTreeMap::new();
    let mut seen = RapidHashSet::new();
    let surface_ids = selection
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
        .unwrap_or(&[]);
    let mut linked_ids = RapidHashSet::new();
    for surface_id in surface_ids {
        let surface_id = surface_id.as_str();
        if surface_id.trim().is_empty() {
            bail!(
                "Tools {} has an empty datastore_tool_surface_ids entry",
                selection.tools_id
            );
        }
        if !linked_ids.insert(surface_id) {
            bail!(
                "Tools {} lists DatastoreToolSurface {} more than once",
                selection.tools_id,
                surface_id
            );
        }
        let surface = surface_by_id
            .get(&(selection.node_did.as_str(), surface_id))
            .copied()
            .ok_or_else(|| {
                anyhow!(
                    "Tools {} references missing same-agent DatastoreToolSurface {}",
                    selection.tools_id,
                    surface_id
                )
            })?;
        validate_datastore_surface(surface)?;
        for entry in surface.entries.as_deref().unwrap_or(&[]) {
            if !seen.insert(entry.tool_name().to_string()) {
                bail!(
                    "duplicate tool_name {:?} after expanding DatastoreToolSurface {} for Tools {}",
                    entry.tool_name(),
                    surface_id,
                    selection.tools_id
                );
            }
            surface_of_tool.insert(entry.tool_name().to_string(), surface_id.to_owned());
            match entry {
                SurfaceToolDecl::Create(decl) => write_tools.push(decl.clone()),
                SurfaceToolDecl::Update(decl) => update_tools.push(decl.clone()),
                SurfaceToolDecl::Delete(decl) => delete_tools.push(decl.clone()),
                SurfaceToolDecl::Query(decl) => query_tools.push(decl.clone()),
            }
        }
    }

    Ok(MergedSurfaceTools {
        write_tools,
        update_tools,
        delete_tools,
        query_tools,
        surface_of_tool,
    })
}

pub async fn revalidate_datastore_tool_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    surface_id: &str,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    let actor = txn
        .actor_did()
        .ok_or_else(|| anyhow!("datastore tool actor is required"))?;
    let (_, tools) = super::load_agent_context_and_tools_in_txn(txn, owner, actor).await?;
    let Some(tools) = tools else {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface_id.to_owned(),
        }
        .into());
    };
    let ids = tools
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
        .unwrap_or(&[]);
    let borrowed = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let rows = crate::read_desired_state_typed_records_in_txn::<DatastoreToolSurfaceDocument>(
        txn,
        gents_store::collection::Collection::DatastoreToolSurface,
        owner,
        &borrowed,
    )
    .await?;
    let surfaces = rows
        .into_values()
        .map(|(_, surface)| surface)
        .collect::<Vec<_>>();
    confirm_cached_datastore_tool(&tools, &surfaces, surface_id, expected)
}

#[derive(Clone)]
pub struct DatastoreToolSource {
    pub owner: String,
    pub surface_id: String,
    pub declaration: SurfaceToolDecl,
}

impl DatastoreToolSource {
    pub async fn revalidate(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    ) -> Result<()> {
        revalidate_datastore_tool_in_txn(txn, &self.owner, &self.surface_id, &self.declaration)
            .await
    }
}

pub(super) fn confirm_cached_datastore_tool(
    tools: &Tools,
    surfaces: &[DatastoreToolSurfaceDocument],
    surface_id: &str,
    expected: &SurfaceToolDecl,
) -> Result<()> {
    let still_linked = tools
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
        .is_some_and(|ids| ids.iter().any(|id| id == surface_id));
    let target_surface = surfaces
        .iter()
        .find(|surface| surface.node_did == tools.node_did && surface.surface_id == surface_id);
    if !still_linked || target_surface.is_none_or(|surface| !surface.enabled) {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface_id.to_owned(),
        }
        .into());
    }
    let merged = merge_datastore_tool_surfaces(tools, surfaces)?;
    let matching_source = merged
        .surface_of_tool
        .get(expected.tool_name())
        .is_some_and(|id| id == surface_id);
    let matching_declaration = match expected {
        SurfaceToolDecl::Create(decl) => merged.write_tools.contains(decl),
        SurfaceToolDecl::Update(decl) => merged.update_tools.contains(decl),
        SurfaceToolDecl::Delete(decl) => merged.delete_tools.contains(decl),
        SurfaceToolDecl::Query(decl) => merged.query_tools.contains(decl),
    };
    if !(matching_source && matching_declaration) {
        return Err(DeselectedDatastoreTool {
            tool_name: expected.tool_name().to_owned(),
            surface_id: surface_id.to_owned(),
        }
        .into());
    }
    Ok(())
}

/// The reserved projection and filter field read from a document's verified
/// version signatures, never from a stored field.
pub const SIGNER_FIELD: &str = "_signer";

/// One bound read tool: one collection, a fixed projection, optional filter
/// fills. The model never names the collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct QueryToolDecl {
    pub tool_name: String,
    pub collection: String,
    #[cfg_attr(feature = "typescript", ts(as = "Option<String>", optional))]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub description: String,
    /// Projection allowlist; omit `fields` at call time to return all of these.
    /// `_signer` is the document's provenance (`created`, `latest`, `writers`,
    /// `unsigned`) read from its verified version signatures.
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional))]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub fields: Vec<String>,
    /// Exact-match filters; `_signer` keeps documents that DID signed every
    /// version of.
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<WriteToolField>>", optional)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub filter_fields: Vec<WriteToolField>,
}

impl<'de> Deserialize<'de> for QueryToolDecl {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            kind: Option<String>,
            tool_name: String,
            collection: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            fields: Vec<String>,
            #[serde(default)]
            filter_fields: Vec<WriteToolField>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if let Some(kind) = raw.kind.as_deref() {
            let kind = kind.trim();
            if !kind.is_empty() && kind != "query" {
                return Err(serde::de::Error::custom(format!(
                    "query tool kind must be \"query\", got {kind:?}"
                )));
            }
        }
        Ok(Self {
            tool_name: raw.tool_name,
            collection: raw.collection,
            description: raw.description,
            fields: raw.fields,
            filter_fields: raw.filter_fields,
        })
    }
}

impl QueryToolDecl {
    pub fn is_well_formed(&self) -> bool {
        !self.tool_name.trim().is_empty()
            && !self.collection.trim().is_empty()
            && !self.fields.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(tag = "kind", rename_all = "snake_case"))]
pub enum SurfaceToolDecl {
    #[cfg_attr(feature = "typescript", ts(untagged))]
    Create(WriteToolDecl),
    Update(UpdateToolDecl),
    Delete(DeleteToolDecl),
    Query(QueryToolDecl),
}

impl SurfaceToolDecl {
    pub fn tool_name(&self) -> &str {
        match self {
            Self::Create(decl) => decl.tool_name.as_str(),
            Self::Update(decl) => decl.tool_name.as_str(),
            Self::Delete(decl) => decl.tool_name.as_str(),
            Self::Query(decl) => decl.tool_name.as_str(),
        }
    }

    pub fn collection(&self) -> &str {
        match self {
            Self::Create(decl) => decl.collection.as_str(),
            Self::Update(decl) => decl.collection.as_str(),
            Self::Delete(decl) => decl.collection.as_str(),
            Self::Query(decl) => decl.collection.as_str(),
        }
    }

    pub fn output_obligation(&self) -> Option<&crate::WriteToolOutputObligation> {
        match self {
            Self::Create(decl) => decl.output_obligation.as_ref(),
            Self::Update(decl) => decl.output_obligation.as_ref(),
            Self::Delete(_) | Self::Query(_) => None,
        }
    }

    pub fn is_well_formed(&self) -> bool {
        self.validate().is_ok()
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Create(decl) => {
                decl.validate()?;
                if !decl.output_obligation_is_well_formed() {
                    anyhow::bail!(
                        "entry {:?} output_obligation.minimum_writes must be greater than zero and output_obligation.expected_count_field, when present, must name a required model-provided field",
                        decl.tool_name,
                    );
                }
                Ok(())
            }
            Self::Update(decl) => {
                decl.validate()?;
                if !decl.output_obligation_is_well_formed() {
                    anyhow::bail!(
                        "entry {:?} output_obligation.minimum_writes must be greater than zero and output_obligation.expected_count_field, when present, must name a required model-provided field",
                        decl.tool_name,
                    );
                }
                Ok(())
            }
            Self::Delete(decl) => decl.validate(),
            Self::Query(decl) => {
                validate_query_tool_declarations(std::slice::from_ref(decl), &[], &[])
            }
        }
    }

    pub fn has_runtime_fill(&self) -> bool {
        let is_runtime = |field: &WriteToolField| {
            field
                .fill
                .as_ref()
                .is_some_and(WriteToolFieldFill::is_runtime_fill)
        };
        match self {
            Self::Create(decl) => decl.fields.iter().any(is_runtime),
            Self::Update(decl) => decl.fields.iter().any(is_runtime),
            Self::Delete(decl) => decl.fields.iter().any(is_runtime),
            Self::Query(decl) => decl.filter_fields.iter().any(is_runtime),
        }
    }
}

/// The authored shape the `Deserialize` impl below accepts. It trims `kind`
/// with `str::trim`: a create entry's `kind` is absent, null, blank, `create`
/// or `write`, an upsert entry's is `upsert`, an update entry's is `update`,
/// a delete entry's is `delete`, and a query entry's is `query`. The canonical
/// values stay an enum, and the padded spellings are one extra pattern member.
#[cfg(feature = "schema-gen")]
impl schemars::JsonSchema for SurfaceToolDecl {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "SurfaceToolDecl".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let create = generator.subschema_for::<WriteToolDecl>();
        let update = generator.subschema_for::<UpdateToolDecl>();
        let delete = generator.subschema_for::<DeleteToolDecl>();
        let query = generator.subschema_for::<QueryToolDecl>();
        let space = trimmed_class();
        let padded_create = super::noted(
            serde_json::json!({
                "type": "string",
                "pattern": format!("^{space}*(create|write)?{space}*$")
            }),
            "Surrounding whitespace is trimmed; blank means create.",
        );
        let padded_upsert = super::noted(
            serde_json::json!({
                "type": "string",
                "pattern": format!("^{space}*upsert{space}*$")
            }),
            "Surrounding whitespace is trimmed.",
        );
        let padded_update = super::noted(
            serde_json::json!({
                "type": "string",
                "pattern": format!("^{space}*update{space}*$")
            }),
            "Surrounding whitespace is trimmed.",
        );
        let padded_delete = super::noted(
            serde_json::json!({
                "type": "string",
                "pattern": format!("^{space}*delete{space}*$")
            }),
            "Surrounding whitespace is trimmed.",
        );
        let padded_query = super::noted(
            serde_json::json!({
                "type": "string",
                "pattern": format!("^{space}*query{space}*$")
            }),
            "Surrounding whitespace is trimmed.",
        );
        schemars::json_schema!({
            "anyOf": [
                {
                    "allOf": [create.clone()],
                    "properties": {
                        "kind": { "anyOf": [
                            { "enum": ["create", "write", null] },
                            padded_create
                        ] },
                        "key_fields": { "type": "null" }
                    }
                },
                {
                    "allOf": [create],
                    "properties": {
                        "kind": { "anyOf": [
                            { "enum": ["upsert"] },
                            padded_upsert
                        ] },
                        "key_fields": { "type": "array" }
                    },
                    "required": ["kind", "key_fields"]
                },
                {
                    "allOf": [update],
                    "properties": { "kind": { "anyOf": [
                        { "enum": ["update"] },
                        padded_update
                    ] } },
                    "required": ["kind"]
                },
                {
                    "allOf": [query],
                    "properties": { "kind": { "anyOf": [
                        { "enum": ["query"] },
                        padded_query
                    ] } },
                    "required": ["kind"]
                },
                {
                    "allOf": [delete],
                    "properties": { "kind": { "anyOf": [
                        { "enum": ["delete"] },
                        padded_delete
                    ] } },
                    "required": ["kind"]
                }
            ]
        })
    }
}

/// The characters `str::trim` removes, as an ECMA-262 class: spelled out
/// because regex engines disagree on what `\s` covers.
#[cfg(feature = "schema-gen")]
fn trimmed_class() -> String {
    let mut class = String::from("[");
    let mut spaces = ('\0'..=char::MAX).filter(|c| c.is_whitespace()).peekable();
    while let Some(first) = spaces.next() {
        let mut last = first;
        while let Some(&next) = spaces.peek() {
            if u32::from(next) != u32::from(last) + 1 {
                break;
            }
            last = next;
            spaces.next();
        }
        class.push_str(&format!("\\u{:04X}", u32::from(first)));
        if last != first {
            class.push_str(&format!("-\\u{:04X}", u32::from(last)));
        }
    }
    class.push(']');
    class
}

impl Serialize for SurfaceToolDecl {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Create(decl) if decl.key_fields.is_some() => {
                #[derive(Serialize)]
                struct Upsert<'a> {
                    kind: &'static str,
                    #[serde(flatten)]
                    decl: &'a WriteToolDecl,
                }
                Upsert {
                    kind: "upsert",
                    decl,
                }
                .serialize(serializer)
            }
            Self::Create(decl) => decl.serialize(serializer),
            Self::Update(decl) => {
                #[derive(Serialize)]
                struct Update<'a> {
                    kind: &'static str,
                    #[serde(flatten)]
                    decl: &'a UpdateToolDecl,
                }
                Update {
                    kind: "update",
                    decl,
                }
                .serialize(serializer)
            }
            Self::Delete(decl) => {
                #[derive(Serialize)]
                struct Delete<'a> {
                    kind: &'static str,
                    #[serde(flatten)]
                    decl: &'a DeleteToolDecl,
                }
                Delete {
                    kind: "delete",
                    decl,
                }
                .serialize(serializer)
            }
            Self::Query(decl) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(6))?;
                map.serialize_entry("kind", "query")?;
                map.serialize_entry("tool_name", &decl.tool_name)?;
                map.serialize_entry("collection", &decl.collection)?;
                map.serialize_entry("description", &decl.description)?;
                map.serialize_entry("fields", &decl.fields)?;
                map.serialize_entry("filter_fields", &decl.filter_fields)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for SurfaceToolDecl {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let kind = value
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
            .unwrap_or("create")
            .to_owned();
        match kind.as_str() {
            "query" => Ok(Self::Query(
                serde_path_to_error::deserialize(value).map_err(serde::de::Error::custom)?,
            )),
            "update" => {
                let decl: UpdateToolDecl = serde_path_to_error::deserialize(value)
                    .map_err(format_surface_entry_error)?;
                Ok(Self::Update(decl))
            }
            "delete" => {
                let decl: DeleteToolDecl = serde_path_to_error::deserialize(value)
                    .map_err(format_surface_entry_error)?;
                Ok(Self::Delete(decl))
            }
            kind @ ("create" | "write" | "upsert") => {
                let decl: WriteToolDecl = serde_path_to_error::deserialize(value)
                    .map_err(format_surface_entry_error)?;
                match (kind, decl.key_fields.is_some()) {
                    ("upsert", false) => Err(serde::de::Error::custom(
                        "an upsert entry needs key_fields: the fields that find its document",
                    )),
                    ("create" | "write", true) => Err(serde::de::Error::custom(
                        "key_fields belong to an upsert entry; set kind \"upsert\"",
                    )),
                    _ => Ok(Self::Create(decl)),
                }
            }
            other => Err(serde::de::Error::custom(format!(
                "surface entry kind must be \"create\", \"upsert\", \"update\", \"delete\" or \"query\", got {other:?}"
            ))),
        }
    }
}

fn format_surface_entry_error<E>(error: serde_path_to_error::Error<serde_json::Error>) -> E
where
    E: serde::de::Error,
{
    let path = error.path().to_string();
    let detail = error.into_inner().to_string();
    let rendered = if path.is_empty() || path == "." {
        detail
    } else {
        format!("{path}: {detail}")
    };
    if path.contains("key_fields") {
        E::custom(format!(
            "{rendered}; key_fields must be an array of field name strings like [\"id\"], not objects"
        ))
    } else {
        E::custom(rendered)
    }
}

pub(crate) fn deserialize_optional_surface_tools<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<SurfaceToolDecl>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    use serde_json::Value;

    let value = Option::<Value>::deserialize(deserializer)?;
    if matches!(value, None | Some(Value::Null)) {
        return Ok(None);
    }
    let value = match value {
        Some(Value::Object(mut envelope))
            if envelope.len() == 1 && envelope.contains_key("entries") =>
        {
            envelope.remove("entries").or(Some(Value::Object(envelope)))
        }
        value => value,
    };
    serde_helpers::deserialize_dual_shape(
        value,
        "DatastoreToolSurface.entries must be a list of create/query tool objects or JSON strings",
    )
    .map(Some)
    .map_err(D::Error::custom)
}

/// Schema for [`deserialize_optional_surface_tools`]: entries as a list, as
/// the stored `{"entries": ...}` envelope, or null; an entry may also be the
/// JSON text of one declaration.
#[cfg(feature = "schema-gen")]
pub(crate) fn surface_tools_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let entry = generator.subschema_for::<SurfaceToolDecl>();
    let entries = schemars::json_schema!({
        "anyOf": [
            { "type": "array", "items": { "anyOf": [entry, { "type": "string" }] } },
            { "type": "string" },
            { "type": "null" }
        ]
    });
    schemars::json_schema!({
        "anyOf": [
            entries.clone(),
            {
                "type": "object",
                "properties": { "entries": entries },
                "required": ["entries"],
                "additionalProperties": false
            }
        ]
    })
}

pub(crate) fn serialize_optional_surface_tools<S>(
    value: &Option<Vec<SurfaceToolDecl>>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    #[derive(Serialize)]
    struct StoredSurfaceTools<'a> {
        entries: &'a [SurfaceToolDecl],
    }

    match value {
        Some(entries) => StoredSurfaceTools { entries }.serialize(serializer),
        None => serializer.serialize_none(),
    }
}

pub(crate) fn validate_query_tool_declarations(
    decls: &[QueryToolDecl],
    cli_tool_names: &[String],
    additional_tool_names: &[String],
) -> Result<()> {
    let cli_tool_names = cli_tool_names
        .iter()
        .map(|name| name.trim())
        .collect::<rapidhash::RapidHashSet<_>>();
    let additional_tool_names = additional_tool_names
        .iter()
        .map(|name| name.trim())
        .collect::<rapidhash::RapidHashSet<_>>();
    let mut seen_tool_names = rapidhash::RapidHashSet::default();
    for (i, decl) in decls.iter().enumerate() {
        if !decl.is_well_formed() {
            return Err(anyhow::anyhow!(
                "query_tools[{i}] is malformed (tool_name, collection, and at least one projection field are required): tool_name={:?}, collection={:?}, fields={}",
                decl.tool_name,
                decl.collection,
                decl.fields.len()
            ));
        }
        reject_tool_name_surface_collisions(
            "query_tools",
            i,
            &decl.tool_name,
            "query tools",
            &cli_tool_names,
            &additional_tool_names,
        )?;
        gents_store::graphql::validate_collection_identifier(&decl.collection).map_err(
            |error| {
                anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) has invalid collection {:?}: {error}",
                    decl.tool_name,
                    decl.collection
                )
            },
        )?;
        reject_protected_collection_name(&decl.collection)?;
        let mut seen_field_names = rapidhash::RapidHashSet::default();
        for (j, field) in decl.fields.iter().enumerate() {
            gents_store::graphql::validate_graphql_name(field).map_err(|error| {
                anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) fields[{j}] {:?} is not a GraphQL name: {error}",
                    decl.tool_name,
                    field
                )
            })?;
            if !seen_field_names.insert(field.as_str()) {
                return Err(anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) has a duplicate projection field {:?}; each field must be unique",
                    decl.tool_name,
                    field
                ));
            }
        }
        let mut seen_filter_names = rapidhash::RapidHashSet::default();
        for (j, field) in decl.filter_fields.iter().enumerate() {
            if field.name.trim().is_empty() {
                return Err(anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) has a filter_fields[{j}] with an empty name",
                    decl.tool_name
                ));
            }
            gents_store::graphql::validate_graphql_name(&field.name).map_err(|error| {
                anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) filter_fields[{j}] {:?} is not a GraphQL name: {error}",
                    decl.tool_name,
                    field.name
                )
            })?;
            if matches!(
                field.name.trim(),
                "fields" | "limit" | "offset" | "order" | "field_page"
            ) {
                return Err(anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) filter_fields[{j}] {:?} collides with a reserved query argument",
                    decl.tool_name,
                    field.name.trim()
                ));
            }
            if !seen_filter_names.insert(field.name.trim()) {
                return Err(anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) has a duplicate filter field {:?}; each filter_fields name must be unique",
                    decl.tool_name,
                    field.name.trim()
                ));
            }
            if field.fill.is_some() && field.required {
                let reason = if matches!(field.fill, Some(WriteToolFieldFill::Literal(_))) {
                    "fixed by the surface"
                } else {
                    "runtime-filled"
                };
                return Err(anyhow::anyhow!(
                    "query_tools[{i}] (tool {:?}) filter_fields[{j}] {:?} is {reason} and cannot be required",
                    decl.tool_name,
                    field.name
                ));
            }
            if let Some(WriteToolFieldFill::SourceField(source_field)) = &field.fill {
                gents_store::graphql::validate_graphql_name(source_field).map_err(|error| {
                    anyhow::anyhow!(
                        "query_tools[{i}] (tool {:?}) filter_fields[{j}] has invalid source_field {:?}: {error}",
                        decl.tool_name,
                        source_field
                    )
                })?;
            }
            if let Some(WriteToolFieldFill::Literal(value)) = &field.fill {
                anyhow::ensure!(
                    is_scalar_literal(value),
                    "query_tools[{i}] (tool {:?}) filter_fields[{j}] literal fill must be a scalar string, number, or boolean",
                    decl.tool_name
                );
            }
        }
        if !seen_tool_names.insert(decl.tool_name.trim()) {
            return Err(anyhow::anyhow!(
                "query_tools has a duplicate tool_name {:?}; each declared query tool must have a unique tool_name",
                decl.tool_name.trim()
            ));
        }
    }
    Ok(())
}

pub fn validate_surface_tool_names(
    write_tools: &[WriteToolDecl],
    update_tools: &[UpdateToolDecl],
    delete_tools: &[DeleteToolDecl],
    query_tools: &[QueryToolDecl],
    cli_tool_names: &[String],
    additional_tool_names: &[String],
) -> Result<()> {
    validate_write_tool_declarations(write_tools, cli_tool_names, additional_tool_names)?;
    let mut extra = additional_tool_names.to_vec();
    extra.extend(write_tools.iter().map(|decl| decl.tool_name.clone()));
    validate_update_tool_declarations(update_tools, cli_tool_names, &extra)?;
    extra.extend(update_tools.iter().map(|decl| decl.tool_name.clone()));
    validate_delete_tool_declarations(delete_tools, cli_tool_names, &extra)?;
    extra.extend(delete_tools.iter().map(|decl| decl.tool_name.clone()));
    validate_query_tool_declarations(query_tools, cli_tool_names, &extra)?;
    Ok(())
}
