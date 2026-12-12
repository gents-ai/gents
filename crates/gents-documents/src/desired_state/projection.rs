use anyhow::{Context, Result};
use gents_store::collection::Collection;
use gents_store::graphql::escape_graphql_string;
use serde::{
    de::{DeserializeOwned, Visitor},
    Serialize,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Default)]
struct RootFields(Option<&'static [&'static str]>);
impl<'de> serde::Deserializer<'de> for &mut RootFields {
    type Error = serde::de::value::Error;
    fn deserialize_any<V>(self, _: V) -> std::result::Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(serde::de::Error::custom(
            "configuration must derive struct deserialization",
        ))
    }
    fn deserialize_struct<V>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> std::result::Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.0 = Some(fields);
        Err(serde::de::Error::custom(
            "configuration field inspection complete",
        ))
    }
    serde::forward_to_deserialize_any! { bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any }
}

pub fn canonical_struct_fields<T>() -> Result<&'static [&'static str]>
where
    T: DeserializeOwned,
{
    let mut fields = RootFields::default();
    let _ = T::deserialize(&mut fields);
    fields
        .0
        .filter(|fields| !fields.is_empty())
        .context("canonical configuration root has no struct fields")
}

/// Remove transport/schema-only tenant metadata fields (`tenant_id`,
/// `provisioned_as_node_admin`) from a JSON configuration document before
/// deserializing into strict `#[serde(deny_unknown_fields)]` document structs.
pub fn strip_tenant_metadata(value: &Value) -> Value {
    let mut cleaned = value.clone();
    if let Some(obj) = cleaned.as_object_mut() {
        obj.remove("tenant_id");
        obj.remove("provisioned_as_node_admin");
    }
    cleaned
}

/// Collections whose composite unique index includes `tenant_id` (`["node_did", "tenant_id", ...]`)
/// and whose documents may be parented to a `Tenant`.
pub fn collection_supports_tenant_id(collection: Collection) -> bool {
    matches!(
        collection,
        Collection::DefaultAgentSelection
            | Collection::Agent
            | Collection::AgentContext
            | Collection::Compaction
            | Collection::Tools
            | Collection::AgentTarget
            | Collection::Skill
            | Collection::DatastoreToolSurface
            | Collection::InferenceProfile
            | Collection::InferenceSampling
            | Collection::InferenceExecution
            | Collection::InferenceRetryPolicy
            | Collection::Task
            | Collection::Trigger
            | Collection::Schedule
            | Collection::EventSource
            | Collection::Callback
            | Collection::CallbackBinding
            | Collection::CallbackModule
            | Collection::Page
            | Collection::PluginSource
    )
}

fn project<T>(
    collection: Collection,
    value: Option<&Value>,
) -> Result<(&'static [&'static str], Option<Value>)>
where
    T: DeserializeOwned + Serialize,
{
    let fields = canonical_struct_fields::<T>()?;
    let normalized = value
        .map(|value| -> Result<Value> {
            let mut input = value.clone();
            let preserved_tenant_id = if collection_supports_tenant_id(collection) {
                input
                    .as_object_mut()
                    .and_then(|obj| obj.remove("tenant_id"))
            } else {
                None
            };
            let preserved_admin_prov = if collection == Collection::Agent {
                input
                    .as_object_mut()
                    .and_then(|obj| obj.remove("provisioned_as_node_admin"))
            } else {
                None
            };
            let config: T = serde_path_to_error::deserialize(input)
                .context("decode canonical desired configuration (field path)")?;
            let mut config = serde_json::to_value(config)?;
            let object = config
                .as_object_mut()
                .context("canonical configuration did not serialize as an object")?;
            for field in fields {
                object.entry((*field).to_owned()).or_insert_with(|| {
                    if *field == "enabled" {
                        Value::Bool(true)
                    } else {
                        Value::Null
                    }
                });
            }
            object.remove("updated_at");
            let _: T = serde_json::from_value(config.clone())
                .context("canonical replacement defaults do not roundtrip")?;
            let object = config
                .as_object_mut()
                .context("canonical configuration did not serialize as an object")?;
            if let Some(Value::String(tenant_id)) = preserved_tenant_id {
                object.insert("tenant_id".to_owned(), Value::String(tenant_id));
            }
            if let Some(prov) = preserved_admin_prov {
                object.insert("provisioned_as_node_admin".to_owned(), prov);
            }
            Ok(config)
        })
        .transpose()?;
    Ok((fields, normalized))
}

pub fn config_projection(
    collection: Collection,
    value: Option<&Value>,
) -> Result<(&'static [&'static str], Option<Value>)> {
    use crate::*;
    match collection {
<<<<<<< HEAD
        Collection::Node => project::<Node>(value),
        Collection::DefaultAgentSelection => project::<DefaultAgentSelection>(value),
        Collection::Agent => project::<Agent>(value),
        Collection::AgentContext => project::<AgentContext>(value),
        Collection::Compaction => project::<CompactionConfig>(value),
        Collection::Tools => project::<Tools>(value),
        Collection::AgentTarget => project::<AgentTargetDocument>(value),
        Collection::Skill => project::<SkillDocument>(value),
        Collection::DatastoreToolSurface => project::<DatastoreToolSurfaceDocument>(value),
        Collection::InferenceBackend => project::<InferenceBackend>(value),
        Collection::InferenceProfile => project::<InferenceProfile>(value),
        Collection::InferenceSampling => project::<InferenceSampling>(value),
        Collection::InferenceExecution => project::<InferenceExecution>(value),
        Collection::InferenceRetryPolicy => project::<InferenceRetryPolicy>(value),
        Collection::ToolServiceRegistry => project::<ToolServiceRegistry>(value),
        Collection::ProjectionAcpBinding => project::<ProjectionAcpBinding>(value),
        Collection::Task => project::<Task>(value),
        Collection::Trigger => project::<Trigger>(value),
        Collection::Schedule => project::<Schedule>(value),
        Collection::EventSource => project::<EventSource>(value),
        Collection::Callback => project::<Callback>(value),
        Collection::CallbackBinding => project::<CallbackBinding>(value),
        Collection::CallbackModule => project::<CallbackModule>(value),
        Collection::RepositoryPlacement => project::<RepositoryPlacement>(value),
        Collection::EvalDefinition => project::<EvalDefinition>(value),
        Collection::Page => project::<PageDocument>(value),
=======
        Collection::Node => project::<Node>(collection, value),
        Collection::DefaultAgentSelection => project::<DefaultAgentSelection>(collection, value),
        Collection::Agent => project::<Agent>(collection, value),
        Collection::AgentContext => project::<AgentContext>(collection, value),
        Collection::Compaction => project::<CompactionConfig>(collection, value),
        Collection::Tools => project::<Tools>(collection, value),
        Collection::AgentTarget => project::<AgentTargetDocument>(collection, value),
        Collection::Skill => project::<SkillDocument>(collection, value),
        Collection::DatastoreToolSurface => {
            project::<DatastoreToolSurfaceDocument>(collection, value)
        }
        Collection::InferenceBackend => project::<InferenceBackend>(collection, value),
        Collection::InferenceProfile => project::<InferenceProfile>(collection, value),
        Collection::InferenceSampling => project::<InferenceSampling>(collection, value),
        Collection::InferenceExecution => project::<InferenceExecution>(collection, value),
        Collection::InferenceRetryPolicy => project::<InferenceRetryPolicy>(collection, value),
        Collection::ToolServiceRegistry => project::<ToolServiceRegistry>(collection, value),
        Collection::ProjectionAcpBinding => project::<ProjectionAcpBinding>(collection, value),
        Collection::Task => project::<Task>(collection, value),
        Collection::Trigger => project::<Trigger>(collection, value),
        Collection::Schedule => project::<Schedule>(collection, value),
        Collection::EventSource => project::<EventSource>(collection, value),
        Collection::Callback => project::<Callback>(collection, value),
        Collection::CallbackBinding => project::<CallbackBinding>(collection, value),
        Collection::CallbackModule => project::<CallbackModule>(collection, value),
        Collection::RepositoryPlacement => project::<RepositoryPlacement>(collection, value),
        Collection::EvalDefinition => project::<EvalDefinition>(collection, value),
        Collection::Page => project::<PageDocument>(collection, value),
        Collection::PluginSource => project::<PluginSourceDocument>(collection, value),
>>>>>>> a0360d7515 (feat: implement multi-tenant ACP, TenantEngineer ceiling, mailbox routing, and per-actor probe)
    }
}

pub fn desired_state_document_digest(value: &Value) -> Result<String> {
    let mut value = value.clone();
    let root = value
        .as_object_mut()
        .context("desired commitment must be a document object")?;
    root.remove("updated_at");
    root.retain(|_, value| !value.is_null() && !value.as_array().is_some_and(Vec::is_empty));
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&value)?)
    ))
}

pub(super) fn reference_filter(collection: Collection, owner: &str, id: &str) -> Result<String> {
    anyhow::ensure!(
        !owner.trim().is_empty() && !id.trim().is_empty(),
        "configuration reference requires owner and ID"
    );
    if collection.keyed_by_owner() {
        anyhow::ensure!(id == owner, "{collection} reference must match owner");
        Ok(format!(
            r#"{{ node_did: {{ _eq: "{}" }} }}"#,
            escape_graphql_string(owner)
        ))
    } else {
        Ok(format!(
            r#"{{ node_did: {{ _eq: "{}" }}, {}: {{ _eq: "{}" }} }}"#,
            escape_graphql_string(owner),
            collection.unique_field(),
            escape_graphql_string(id)
        ))
    }
}
