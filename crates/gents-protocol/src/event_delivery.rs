use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventConsumer {
    Trigger { trigger_id: String },
    CallbackBinding { binding_id: String },
}

impl EventConsumer {
    pub fn consumer_kind(&self) -> &'static str {
        match self {
            Self::Trigger { .. } => "trigger",
            Self::CallbackBinding { .. } => "callback_binding",
        }
    }

    pub fn consumer_id(&self) -> &str {
        match self {
            Self::Trigger { trigger_id } => trigger_id,
            Self::CallbackBinding { binding_id } => binding_id,
        }
    }

    pub fn tenant_id(&self) -> Option<&str> {
        let (tenant_id, _) =
            crate::trigger_delivery::split_scoped_automation_key(self.consumer_id());
        (!tenant_id.is_empty()).then_some(tenant_id)
    }

    pub fn cursor_key(&self, owner_did: &str, source_collection: &str) -> String {
        match self {
            Self::Trigger { trigger_id } => crate::trigger_delivery::durable_fire_key(
                "arrival-cursor",
                &[owner_did, trigger_id, source_collection],
            ),
            Self::CallbackBinding { binding_id } => crate::trigger_delivery::durable_fire_key(
                "callback-arrival-cursor",
                &[owner_did, binding_id, source_collection],
            ),
        }
    }

    pub fn verified_cursor_scope<'v>(
        node_did: &str,
        row: &'v serde_json::Value,
    ) -> Option<(Self, &'v str)> {
        let cursor_key = row.get("cursor_key").and_then(serde_json::Value::as_str)?;
        let owner_did = row.get("owner_did").and_then(serde_json::Value::as_str)?;
        let source_collection = row
            .get("source_collection")
            .and_then(serde_json::Value::as_str)?;
        if owner_did != node_did || source_collection.is_empty() {
            return None;
        }
        let consumer = Self::deserialize(row.get("consumer")?).ok()?;
        if cursor_key != consumer.cursor_key(owner_did, source_collection) {
            return None;
        }
        Some((consumer, source_collection))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventGroupState {
    pub group_key: String,
    pub node_did: String,
    pub consumer: EventConsumer,
    pub correlation: String,
    pub consumer_config_key: String,
    pub first_seen_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiesced_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiesced_reason: Option<String>,
}
