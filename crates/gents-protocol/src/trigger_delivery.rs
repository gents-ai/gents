use serde::{Deserialize, Serialize};

/// Composite key for tenant-scoped automation entries (`tasks`, `schedules`,
/// `event_triggers`, and their unavailable sets). Node-tier entries
/// (`tenant_id == ""`) keep their bare logical ID; tenant entries are
/// namespaced as `"{tenant_id}::{id}"` so identical IDs in distinct tenants
/// never collide or disable each other.
pub fn scoped_automation_key(tenant_id: &str, id: &str) -> String {
    if tenant_id.is_empty() {
        id.to_owned()
    } else {
        format!("{tenant_id}::{id}")
    }
}

/// Splits a [`scoped_automation_key`] back into `(tenant_id, logical_id)`.
///
/// Premise: tenant creation (`gents_store::identity::tenant::create_tenant`)
/// rejects `"::"` inside `tenant_id`, so splitting at the first `"::"`
/// unambiguously recovers `(tenant_id, logical_id)` for every tenant-scoped key.
pub fn split_scoped_automation_key(key: &str) -> (&str, &str) {
    key.split_once("::").unwrap_or(("", key))
}

fn take_framed_component(input: &str) -> Option<(&str, &str)> {
    let (len_str, rest) = input.split_once(':')?;
    if len_str.is_empty() || !len_str.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let char_count: usize = len_str.parse().ok()?;
    let byte_end = if char_count == 0 {
        0
    } else {
        rest.char_indices()
            .nth(char_count - 1)
            .map(|(index, ch)| index + ch.len_utf8())?
    };
    Some((&rest[..byte_end], &rest[byte_end..]))
}

/// One source document delivered to one owner's trigger. Human-readable trigger
/// IDs are unique only within an owner; source IDs are scoped by collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireIdentity {
    pub owner_did: String,
    pub trigger_id: String,
    pub source_collection: String,
    pub source_doc_id: String,
}

impl FireIdentity {
    /// The identity of a schedule Trigger's occurrence, whose `occurrence_key`
    /// is [`schedule_occurrence_key`]: the request, session and retry key of
    /// every fire of that occurrence (Lean `Triggers.ScheduleOccurrence.identity`).
    pub fn schedule(owner_did: &str, trigger_id: &str, occurrence_key: &str) -> Self {
        Self {
            owner_did: owner_did.to_owned(),
            trigger_id: trigger_id.to_owned(),
            source_collection: "Schedule".to_owned(),
            source_doc_id: occurrence_key.to_owned(),
        }
    }

    /// The logical `Trigger.trigger_id` without any internal tenant-scoping
    /// prefix from [`scoped_automation_key`].
    pub fn logical_trigger_id(&self) -> &str {
        split_scoped_automation_key(&self.trigger_id).1
    }

    /// The tenant namespace prefix from [`scoped_automation_key`], or `""` for
    /// node-tier triggers.
    pub fn tenant_id(&self) -> &str {
        split_scoped_automation_key(&self.trigger_id).0
    }

    /// Inverse of [`Self::fire_key`]; returns `Some` only for canonical
    /// length-prefixed keys matching Lean `Triggers.Durable.Identity.key`.
    pub fn parse_fire_key(fire_key: &str) -> Option<Self> {
        let (owner_did, rest) = take_framed_component(fire_key)?;
        let (trigger_id, rest) = take_framed_component(rest)?;
        let (source_collection, rest) = take_framed_component(rest)?;
        let (source_doc_id, rest) = take_framed_component(rest)?;
        if !rest.is_empty() {
            return None;
        }
        let parsed = Self {
            owner_did: owner_did.to_owned(),
            trigger_id: trigger_id.to_owned(),
            source_collection: source_collection.to_owned(),
            source_doc_id: source_doc_id.to_owned(),
        };
        (parsed.fire_key() == fire_key).then_some(parsed)
    }

    /// Whether `fire_key` is a canonical key for this identity: its owner,
    /// source collection and source document match exactly, and its trigger
    /// component is either `self.trigger_id` (node-tier) or a tenant-scoped
    /// key `"{tenant_id}::{self.trigger_id}"`.
    pub fn matches_fire_key(&self, fire_key: &str) -> bool {
        let Some(parsed) = Self::parse_fire_key(fire_key) else {
            return false;
        };
        parsed.owner_did == self.owner_did
            && parsed.source_collection == self.source_collection
            && parsed.source_doc_id == self.source_doc_id
            && (parsed.trigger_id == self.trigger_id
                || (!parsed.tenant_id().is_empty()
                    && parsed.logical_trigger_id() == self.trigger_id))
    }

    /// Character-count framing is shared with `Triggers.Durable.Identity`.
    /// Every component, including the owner, participates in admission identity.
    pub fn fire_key(&self) -> String {
        [
            &self.owner_did,
            &self.trigger_id,
            &self.source_collection,
            &self.source_doc_id,
        ]
        .into_iter()
        .map(|value| format!("{}:{value}", value.chars().count()))
        .collect()
    }

    pub fn request_id(&self) -> String {
        format!("trigger-request:{}", self.fire_key())
    }

    pub fn session_id(&self) -> String {
        format!("trigger-session:{}", self.fire_key())
    }

    pub fn outcome_id(&self) -> String {
        format!("outcome:{}", self.fire_key())
    }
}

const TASK_GOAL_SESSION_PREFIX: &str = "task-goal-session:";

/// The scope a Goal Task's fire shares across its session, request and retry
/// IDs. Length-prefixing matches `GoalAutomation.taskFireIdentity`.
pub fn task_goal_fire_scope(node_did: &str, task_id: &str, fire_key: &str) -> String {
    format!(
        "{}:{node_did}:{}:{task_id}:{}:{fire_key}",
        node_did.chars().count(),
        task_id.chars().count(),
        fire_key.chars().count()
    )
}

/// Inverse of [`task_goal_fire_scope`]: `(node_did, task_id, fire_key)` of a
/// canonical scope only.
pub fn parse_task_goal_fire_scope(scope: &str) -> Option<(&str, &str, &str)> {
    let (node_did, rest) = take_framed_component(scope)?;
    let (task_id, rest) = take_framed_component(rest.strip_prefix(':')?)?;
    let (fire_key, rest) = take_framed_component(rest.strip_prefix(':')?)?;
    (rest.is_empty() && task_goal_fire_scope(node_did, task_id, fire_key) == scope)
        .then_some((node_did, task_id, fire_key))
}

pub fn task_goal_session_id(node_did: &str, task_id: &str, fire_key: &str) -> String {
    format!(
        "{TASK_GOAL_SESSION_PREFIX}{}",
        task_goal_fire_scope(node_did, task_id, fire_key)
    )
}

/// Whether `session_id` is derived from a tenant-scoped fire, whose internal
/// `"{tenant_id}::{logical_id}"` key must not be rendered into model-facing
/// prompt text: a `trigger-session:` of a tenant-scoped [`FireIdentity`], or a
/// `task-goal-session:` whose [`durable_fire_key`] holds a tenant-scoped
/// component.
pub fn session_id_carries_tenant_scope(session_id: &str) -> bool {
    if let Some(fire_key) = session_id.strip_prefix("trigger-session:") {
        return FireIdentity::parse_fire_key(fire_key)
            .is_some_and(|identity| !identity.tenant_id().is_empty());
    }
    session_id
        .strip_prefix(TASK_GOAL_SESSION_PREFIX)
        .and_then(parse_task_goal_fire_scope)
        .and_then(|(_, _, fire_key)| parse_durable_fire_key(fire_key))
        .is_some_and(|components| {
            components
                .iter()
                .any(|component| !split_scoped_automation_key(component).0.is_empty())
        })
}

/// The fire key and task of a `TriggerFire` row, when the row is the fire
/// `trigger` admitted for `request_id` into `session` on `node`: its key and
/// request id must be the ones its identity derives.
pub fn verified_task_fire<'a>(
    fire: &'a serde_json::Value,
    node: &str,
    session: &str,
    request_id: &str,
    trigger: &str,
) -> Option<(&'a str, &'a str)> {
    let key = fire["fire_key"]
        .as_str()
        .filter(|value| !value.is_empty())?;
    let task = fire["task_id"].as_str().filter(|value| !value.is_empty())?;
    let expected = FireIdentity {
        owner_did: node.to_owned(),
        trigger_id: trigger.to_owned(),
        source_collection: fire["source_collection"].as_str()?.to_owned(),
        source_doc_id: fire["source_doc_id"].as_str()?.to_owned(),
    };
    let canonical = FireIdentity::parse_fire_key(key)?;
    if fire["trigger_id"].as_str() != Some(trigger)
        || fire["session_id"].as_str() != Some(session)
        || !expected.matches_fire_key(key)
        || request_id != canonical.request_id()
    {
        return None;
    }
    Some((key, task))
}

/// Admission fields are immutable and committed atomically with their AgentRequest.
/// The sole mutable claim marker is set with the deferred Goal assignment; it
/// records which assignment owns the outcome, not a second execution lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerFire {
    pub fire_key: String,
    #[serde(flatten)]
    pub identity: FireIdentity,
    pub task_id: String,
    pub request_id: String,
    pub session_id: String,
    pub goal_id: Option<String>,
    pub goal_objective: Option<String>,
    pub goal_token_budget: Option<i64>,
    pub goal_max_infrastructure_retries: Option<i64>,
    /// Only the winning request claim may mark the queued assignment applied,
    /// in the transaction that updates its Goal and acquires execution.
    #[serde(default)]
    pub goal_assignment_applied: bool,
    pub emit_outcome: bool,
    pub queued_serial: bool,
    pub source_handoff_id: Option<String>,
    pub reply_session_id: Option<String>,
    pub shard_id: Option<String>,
    pub attempt: Option<i64>,
    pub created_at: String,
}

impl TriggerFire {
    /// Canonical outcome handoff ID derived directly from the immutable
    /// `fire_key`, preserving tenant scoping even after `trigger_id` is
    /// persisted in logical form.
    pub fn outcome_id(&self) -> String {
        format!("outcome:{}", self.fire_key)
    }

    /// Identity with its logical `Trigger.trigger_id` for persisted
    /// `TriggerFire` and `FireOutcome` documents.
    pub fn persisted_identity(&self) -> FireIdentity {
        FireIdentity {
            owner_did: self.identity.owner_did.clone(),
            trigger_id: self.identity.logical_trigger_id().to_owned(),
            source_collection: self.identity.source_collection.clone(),
            source_doc_id: self.identity.source_doc_id.clone(),
        }
    }
}

/// Immutable terminal observation for an opted-in fire. A goal-backed fire
/// observes its Goal assignment after claim; before claim, request termination
/// ends the handoff. Ordinary continuing request boundaries do not end a Goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireOutcome {
    pub handoff_id: String,
    pub fire_key: String,
    #[serde(flatten)]
    pub identity: FireIdentity,
    pub request_id: String,
    pub session_id: String,
    pub goal_id: Option<String>,
    pub terminal_state: String,
    pub reason: String,
    pub source_handoff_id: String,
    pub reply_session_id: Option<String>,
    pub shard_id: Option<String>,
    pub attempt: Option<i64>,
    pub created_at: String,
}

/// The handoff route a native workflow document (CallbackResult,
/// IsolatedWorkspace, WorkspaceReceipt) carries so that an outcome-enabled
/// consumer reads it from the observed document alone, never from the
/// producer's CallbackInvocation (Lean `Triggers.NativeRoute`). Its fields are
/// the same `handoff_id`, `reply_session_id` and `attempt` columns authored
/// collections declare.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRoute {
    #[serde(default)]
    pub handoff_id: Option<String>,
    #[serde(default)]
    pub reply_session_id: Option<String>,
    #[serde(default)]
    pub attempt: Option<i64>,
}

impl HandoffRoute {
    /// Lean `stamp (projectRoute fields)` over a JSON object: a frozen
    /// invocation input or an observed document. A blank or absent handoff
    /// carries no route; a blank reply session is absent.
    pub fn from_fields(fields: &serde_json::Value) -> Self {
        let non_blank = |field: &str| {
            fields
                .get(field)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
        };
        let Some(handoff_id) = non_blank("handoff_id") else {
            return Self::default();
        };
        Self {
            handoff_id: Some(handoff_id),
            reply_session_id: non_blank("reply_session_id"),
            attempt: fields.get("attempt").and_then(serde_json::Value::as_i64),
        }
    }
}

/// Position in DefraDB's receiving-node document-arrival journal. Each
/// per-document consumer (trigger or callback binding) checkpoints
/// independently in a non-branchable runtime document. Advancement requires a
/// complete prefix of admitted or explicitly excluded arrivals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSourceCursor {
    pub cursor_key: String,
    pub owner_did: String,
    pub consumer: crate::event_delivery::EventConsumer,
    pub source_collection: String,
    pub after: String,
}

/// The occurrence a schedule tick fires: the Trigger and the cursor value it
/// found due (Lean `Triggers.ScheduleOccurrence.occurrenceKey`).
pub fn schedule_occurrence_key(trigger_id: &str, occurrence: &str) -> String {
    durable_fire_key("schedule", &[trigger_id, occurrence])
}

pub fn durable_fire_key(namespace: &str, components: &[&str]) -> String {
    let mut key = format!("{}:{namespace}", namespace.chars().count());
    for component in components {
        key.push_str(&format!(":{}:{component}", component.chars().count()));
    }
    key
}

/// Inverse of [`durable_fire_key`]: the components after the namespace of a
/// canonical key only.
fn parse_durable_fire_key(key: &str) -> Option<Vec<&str>> {
    let (namespace, mut rest) = take_framed_component(key)?;
    let mut components = Vec::new();
    while !rest.is_empty() {
        let (component, tail) = take_framed_component(rest.strip_prefix(':')?)?;
        components.push(component);
        rest = tail;
    }
    (durable_fire_key(namespace, &components) == key).then_some(components)
}

/// One per-document event invocation per binding and arrival; an edit after
/// admission is not another arrival. Keys use `:` separators, unambiguous
/// because collection and document IDs carry none.
pub fn idempotency_key(binding_id: &str, source_collection: &str, source_doc_id: &str) -> String {
    format!("{binding_id}:{source_collection}:{source_doc_id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scoped_fire_identity_derives_distinct_keys_while_persisting_logical_trigger_id() {
        let a = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: scoped_automation_key("tenant-a", "weekly-digest"),
            source_collection: "Report".into(),
            source_doc_id: "bae-doc-1".into(),
        };
        let b = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: scoped_automation_key("tenant-b", "weekly-digest"),
            source_collection: "Report".into(),
            source_doc_id: "bae-doc-1".into(),
        };
        assert_eq!(a.tenant_id(), "tenant-a");
        assert_eq!(a.logical_trigger_id(), "weekly-digest");
        assert_eq!(b.tenant_id(), "tenant-b");
        assert_eq!(b.logical_trigger_id(), "weekly-digest");
        assert_ne!(a.fire_key(), b.fire_key());
        assert_ne!(a.request_id(), b.request_id());
        assert_ne!(a.session_id(), b.session_id());
        assert_ne!(a.outcome_id(), b.outcome_id());
        assert_eq!(FireIdentity::parse_fire_key(&a.fire_key()), Some(a.clone()));
        assert_eq!(FireIdentity::parse_fire_key(&b.fire_key()), Some(b.clone()));

        let persisted = FireIdentity {
            owner_did: a.owner_did.clone(),
            trigger_id: a.logical_trigger_id().to_owned(),
            source_collection: a.source_collection.clone(),
            source_doc_id: a.source_doc_id.clone(),
        };
        assert!(persisted.matches_fire_key(&a.fire_key()));
        assert!(persisted.matches_fire_key(&b.fire_key()));

        let wrong_trigger = FireIdentity {
            trigger_id: "other-trigger".into(),
            ..persisted.clone()
        };
        assert!(!wrong_trigger.matches_fire_key(&a.fire_key()));
        assert!(!persisted.matches_fire_key("noncanonical-fire-key"));
    }

    #[test]
    fn parse_fire_key_rejects_noncanonical_and_trailing_bytes() {
        let id = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: "café::t1".into(),
            source_collection: "Doc".into(),
            source_doc_id: "bae-1".into(),
        };
        let key = id.fire_key();
        assert_eq!(FireIdentity::parse_fire_key(&key), Some(id));
        assert_eq!(FireIdentity::parse_fire_key(&format!("{key}extra")), None);
        assert_eq!(FireIdentity::parse_fire_key(&format!("0{key}")), None);
        assert_eq!(FireIdentity::parse_fire_key("not-a-key"), None);
    }

    #[test]
    fn verified_task_fire_accepts_tenant_scoped_key_with_logical_trigger_id() {
        let scoped = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: scoped_automation_key("tenant-a", "weekly-digest"),
            source_collection: "Report".into(),
            source_doc_id: "bae-1".into(),
        };
        let fire_key = scoped.fire_key();
        let request_id = scoped.request_id();
        let session_id = scoped.session_id();
        let row = json!({
            "fire_key": fire_key,
            "trigger_id": "weekly-digest",
            "task_id": "digest-task",
            "session_id": session_id,
            "source_collection": "Report",
            "source_doc_id": "bae-1",
        });
        assert_eq!(
            verified_task_fire(
                &row,
                "did:key:zNode",
                &session_id,
                &request_id,
                "weekly-digest",
            ),
            Some((fire_key.as_str(), "digest-task"))
        );
        assert_eq!(
            verified_task_fire(
                &row,
                "did:key:zNode",
                &session_id,
                &request_id,
                "other-trigger",
            ),
            None
        );
        assert_eq!(
            verified_task_fire(
                &row,
                "did:key:zOtherNode",
                &session_id,
                &request_id,
                "weekly-digest",
            ),
            None
        );
    }

    #[test]
    fn session_id_carries_tenant_scope_distinguishes_pooled_triggers() {
        let tenant_scoped = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: scoped_automation_key("tenant-a", "weekly-digest"),
            source_collection: "Schedule".into(),
            source_doc_id: "occ-1".into(),
        };
        let node_tier = FireIdentity {
            owner_did: "did:key:zNode".into(),
            trigger_id: "weekly-digest".into(),
            source_collection: "Schedule".into(),
            source_doc_id: "occ-1".into(),
        };
        assert!(session_id_carries_tenant_scope(&tenant_scoped.session_id()));
        assert!(!session_id_carries_tenant_scope(&node_tier.session_id()));
        assert!(!session_id_carries_tenant_scope("sess-regular-123"));
    }

    #[test]
    fn session_id_carries_tenant_scope_reads_goal_task_fire_sessions() {
        let node = "did:key:zNode";
        let occurrence = "2030-01-01T09:00:00.000000000Z";
        let scoped = scoped_automation_key("tenant-a", "remind");
        for (fire_key, carries) in [
            (schedule_occurrence_key(&scoped, occurrence), true),
            (schedule_occurrence_key("remind", occurrence), false),
            (
                durable_fire_key("event-document", &[&scoped, "bae-doc-1"]),
                true,
            ),
            (
                durable_fire_key("event-document", &["remind", "bae-doc-1"]),
                false,
            ),
            (durable_fire_key("event-group", &["9f2c"]), false),
            ("manual-command:run-1".to_owned(), false),
        ] {
            let session_id = task_goal_session_id(node, "standup", &fire_key);
            assert_eq!(
                parse_task_goal_fire_scope(&task_goal_fire_scope(node, "standup", &fire_key)),
                Some((node, "standup", fire_key.as_str()))
            );
            assert_eq!(
                session_id_carries_tenant_scope(&session_id),
                carries,
                "{session_id}"
            );
        }
        let tenant_session = task_goal_session_id(
            node,
            "standup",
            &schedule_occurrence_key(&scoped, occurrence),
        );
        assert!(!session_id_carries_tenant_scope(&format!(
            "{tenant_session}x"
        )));
        assert!(!session_id_carries_tenant_scope(&format!(
            " {tenant_session}"
        )));
        assert!(!session_id_carries_tenant_scope("task-goal-session:chat"));
    }
}
