#[cfg(feature = "embedded-node")]
use anyhow::{anyhow, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde::{Deserialize, Serialize};

#[cfg(feature = "embedded-node")]
use gents_store::graphql::escape_graphql_string;

pub const TRIGGER_CURSOR_BATCH_SIZE: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct TriggerRuntimeUpdate {
    pub next_run_at: Option<String>,
    pub last_attempt_at: Option<String>,
    pub last_fired_source_doc_id: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub fire_count_delta: Option<i64>,
}

#[cfg(feature = "embedded-node")]
fn trigger_runtime_input(
    updates: &TriggerRuntimeUpdate,
) -> gents_protocol::document_query::Input<gents_protocol::document_query::fields::trigger::Doc> {
    use gents_protocol::document_query::{fields::trigger as fields, Input};
    let mut input = Input::new();
    if let Some(value) = &updates.next_run_at {
        input = input.set(fields::NEXT_RUN_AT, value);
    }
    if let Some(value) = &updates.last_attempt_at {
        input = input.set(fields::LAST_ATTEMPT_AT, value);
    }
    if let Some(value) = &updates.last_fired_source_doc_id {
        input = input.set(fields::LAST_FIRED_SOURCE_DOC_ID, value);
    }
    if let Some(value) = &updates.last_status {
        input = input.set(fields::LAST_STATUS, value);
    }
    if let Some(value) = &updates.last_error {
        input = input.set(fields::LAST_ERROR, value);
    } else if updates.last_status.is_some() {
        input = input.set_null(fields::LAST_ERROR);
    }
    input
}

#[cfg(feature = "embedded-node")]
fn scoped_trigger_filter(
    node_did: &str,
    trigger_id: &str,
) -> gents_protocol::document_query::Filter<gents_protocol::document_query::fields::trigger::Doc> {
    use gents_protocol::document_query::{fields::trigger as fields, Filter};
    let (tenant_id, raw_trigger_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
    let base =
        Filter::eq(fields::NODE_DID, node_did).and(Filter::eq(fields::TRIGGER_ID, raw_trigger_id));
    if tenant_id.is_empty() {
        base.and(Filter::any([
            Filter::eq(fields::TENANT_ID, ""),
            Filter::is_null(fields::TENANT_ID),
        ]))
    } else {
        base.and(Filter::eq(fields::TENANT_ID, tenant_id))
    }
}

#[cfg(feature = "embedded-node")]
struct TriggerDeliveryGates;

/// Serializes embedded store transactions contending on one Trigger's document
/// and its `TriggerFire` sequence partition (`tla/FireBudgetAdmission.tla`).
#[cfg(feature = "embedded-node")]
pub async fn lock_trigger_delivery(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_did: &str,
    trigger_id: &str,
) -> nuclei::sync::OwnedMutexGuard<()> {
    let (_, logical_trigger_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
    let key = format!("{owner_did}\0{logical_trigger_id}");
    gents_store::node_extension::keyed_gate::<TriggerDeliveryGates>(node, &key)
        .lock_owned()
        .await
}

/// Disables a Trigger whose fire budget is spent and records why. Document
/// ACP gives the admitting Agent no write on the Trigger, so the stop is
/// written here, by the owner of the Trigger's runtime fields.
#[cfg(feature = "embedded-node")]
pub async fn stop_trigger_for_budget(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    trigger_id: &str,
    reason: &str,
) -> Result<()> {
    use gents_protocol::document_query::{fields::trigger as fields, Input, Update};
    let _trigger_guard = lock_trigger_delivery(node, node_did, trigger_id).await;
    let rendered = Update::matching(
        scoped_trigger_filter(node_did, trigger_id),
        Input::new()
            .set(fields::ENABLED, false)
            .set(fields::LAST_STATUS, super::BUDGET_EXHAUSTED_STATUS)
            .set(fields::LAST_ERROR, reason),
    )
    .render();
    gents_store::config_client::ConfigAccess::write_local_rendered(
        node,
        "document.stop_trigger_for_budget",
        &rendered,
    )
    .await?;
    Ok(())
}

/// Records a command Task's run on the Trigger that fired it. It writes only
/// `last_run`, which no fire observation touches, so it never races the
/// fire's own runtime update.
#[cfg(feature = "embedded-node")]
pub async fn record_trigger_command_run(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    trigger_id: &str,
    run: &super::CommandRun,
) -> Result<()> {
    use gents_protocol::document_query::{fields::trigger as fields, Input, Update};
    let _trigger_guard = lock_trigger_delivery(node, node_did, trigger_id).await;
    let rendered = Update::matching(
        scoped_trigger_filter(node_did, trigger_id),
        Input::new().set(fields::LAST_RUN, serde_json::to_value(run)?),
    )
    .render();
    gents_store::config_client::ConfigAccess::write_local_rendered(
        node,
        "document.record_trigger_command_run",
        &rendered,
    )
    .await?;
    Ok(())
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerCursor {
    Active(Option<String>),
    Disabled,
}

#[cfg(feature = "embedded-node")]
pub async fn load_trigger_next_run_at_batch(
    node: &EmbeddedNode,
    scopes: &[(String, String)],
) -> Vec<Result<Option<String>>> {
    load_trigger_cursors_batch(node, scopes)
        .await
        .into_iter()
        .map(|entry| {
            entry.map(|cursor| match cursor {
                TriggerCursor::Active(next_run_at) => next_run_at,
                TriggerCursor::Disabled => None,
            })
        })
        .collect()
}

#[cfg(feature = "embedded-node")]
pub async fn load_trigger_cursors_batch(
    node: &EmbeddedNode,
    scopes: &[(String, String)],
) -> Vec<Result<TriggerCursor>> {
    let mut results = std::iter::repeat_with(|| None)
        .take(scopes.len())
        .collect::<Vec<Option<Result<TriggerCursor>>>>();

    for (chunk_index, chunk) in scopes.chunks(TRIGGER_CURSOR_BATCH_SIZE).enumerate() {
        let chunk_start = chunk_index * TRIGGER_CURSOR_BATCH_SIZE;
        let mut selections = Vec::new();
        let mut aliases = Vec::new();
        for (index, (node_did, trigger_id)) in chunk.iter().enumerate() {
            let result_index = chunk_start + index;
            if node_did.is_empty() {
                results[result_index] = Some(Err(anyhow!("trigger observation owner is required")));
                continue;
            }
            let alias = format!("trigger_{index}");
            let (tenant_id, raw_trigger_id) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
            let tenant_filter = if tenant_id.is_empty() {
                r#", _or: [{ tenant_id: { _eq: "" } }, { tenant_id: { _eq: null } }]"#.to_owned()
            } else {
                format!(
                    r#", tenant_id: {{ _eq: "{}" }}"#,
                    escape_graphql_string(tenant_id)
                )
            };
            selections.push(format!(
                r#"{alias}: Trigger(filter: {{ node_did: {{ _eq: "{}" }}, trigger_id: {{ _eq: "{}" }}{tenant_filter} }}, limit: 2) {{ enabled next_run_at }}"#,
                escape_graphql_string(node_did),
                escape_graphql_string(raw_trigger_id),
            ));
            aliases.push((result_index, alias));
        }
        if selections.is_empty() {
            continue;
        }
        let query = format!("{{ {} }}", selections.join("\n"));
        #[cfg(any(test, feature = "test-fixtures"))]
        record_trigger_cursor_batch_query();
        let response = match gents_store::graphql::graphql_response_with_transaction_retry(
            node,
            &query,
            "query Trigger cursor batch",
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                for (result_index, _) in aliases {
                    results[result_index] =
                        Some(Err(anyhow!("query Trigger cursor failed: {error:#}")));
                }
                continue;
            }
        };
        let known_aliases = aliases
            .iter()
            .map(|(_, alias)| alias.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let global_errors = response
            .errors
            .iter()
            .filter(|error| {
                error
                    .path
                    .as_ref()
                    .and_then(|path| path.first())
                    .is_none_or(|alias| !known_aliases.contains(alias.as_str()))
            })
            .map(|error| error.message.as_str())
            .collect::<Vec<_>>();

        for (result_index, alias) in aliases {
            let alias_errors = response
                .errors
                .iter()
                .filter(|error| {
                    error
                        .path
                        .as_ref()
                        .and_then(|path| path.first())
                        .is_some_and(|path_alias| path_alias == &alias)
                })
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>();
            if !alias_errors.is_empty() || !global_errors.is_empty() {
                let messages = alias_errors
                    .into_iter()
                    .chain(global_errors.iter().copied())
                    .collect::<Vec<_>>()
                    .join("; ");
                results[result_index] = Some(Err(anyhow!(
                    "query Trigger cursor for {alias} failed: {messages}"
                )));
                continue;
            }

            let rows = response
                .data
                .as_ref()
                .and_then(|data| data.get(alias.as_str()))
                .and_then(serde_json::Value::as_array);
            if let Some(rows) = rows {
                if rows.len() > 1 {
                    results[result_index] =
                        Some(Err(anyhow!("ambiguous scoped trigger observation")));
                    continue;
                }
            }
            let cursor = match rows.and_then(|rows| rows.first()) {
                Some(row)
                    if row.get("enabled").and_then(serde_json::Value::as_bool) == Some(false) =>
                {
                    TriggerCursor::Disabled
                }
                Some(row) => TriggerCursor::Active(
                    row.get("next_run_at")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                ),
                None => TriggerCursor::Active(None),
            };
            results[result_index] = Some(Ok(cursor));
        }
    }

    results
        .into_iter()
        .map(|result| result.unwrap_or_else(|| Err(anyhow!("trigger cursor result was omitted"))))
        .collect()
}

#[cfg(any(test, feature = "test-fixtures"))]
nuclei::task_local! {
    static TRIGGER_CURSOR_BATCH_QUERIES: std::sync::Arc<std::sync::atomic::AtomicUsize>;
}

#[cfg(any(test, feature = "test-fixtures"))]
fn record_trigger_cursor_batch_query() {
    let _ = TRIGGER_CURSOR_BATCH_QUERIES
        .try_with(|queries| queries.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn count_trigger_cursor_batch_queries<F>(future: F) -> (F::Output, usize)
where
    F: std::future::Future,
{
    let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let output = TRIGGER_CURSOR_BATCH_QUERIES
        .scope(queries.clone(), future)
        .await;
    (output, queries.load(std::sync::atomic::Ordering::Relaxed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerRuntimeStatus {
    None,
    Fired,
    Duplicate,
    Skipped,
    Error,
    Unacknowledged,
    BudgetExhausted,
}

impl TriggerRuntimeStatus {
    pub fn from_wire(value: Option<&str>) -> Self {
        match value {
            None | Some("") => Self::None,
            Some("fired") => Self::Fired,
            Some("duplicate") => Self::Duplicate,
            Some("skipped") => Self::Skipped,
            Some("error") => Self::Error,
            Some("unacknowledged") => Self::Unacknowledged,
            Some(value) if value == super::BUDGET_EXHAUSTED_STATUS => Self::BudgetExhausted,
            Some(_) => Self::Error,
        }
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeStatusAction {
    Apply,
    PreserveBudgetStop,
}

#[cfg(feature = "embedded-node")]
fn runtime_status_action(
    enabled: bool,
    current: TriggerRuntimeStatus,
    incoming: TriggerRuntimeStatus,
) -> RuntimeStatusAction {
    if !enabled
        && current == TriggerRuntimeStatus::BudgetExhausted
        && !matches!(
            incoming,
            TriggerRuntimeStatus::None | TriggerRuntimeStatus::BudgetExhausted
        )
    {
        RuntimeStatusAction::PreserveBudgetStop
    } else {
        RuntimeStatusAction::Apply
    }
}

#[cfg(feature = "embedded-node")]
fn one_shot_disarm_applies(enabled: bool, cursor_matches: bool) -> bool {
    enabled && cursor_matches
}

#[cfg(feature = "embedded-node")]
pub async fn update_trigger_runtime_fields(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    trigger_id: &str,
    updates: TriggerRuntimeUpdate,
) -> Result<()> {
    apply_trigger_runtime_update(node, node_did, trigger_id, updates, None).await
}

/// Applies runtime fields for a one-shot schedule trigger that has fired or
/// been deduplicated, atomically clearing `next_run_at` and setting
/// `enabled = false` only if `next_run_at` still matches `expected_next_run_at`
/// (preventing a stale callback from disarming an edited one-shot timestamp).
#[cfg(feature = "embedded-node")]
pub async fn disarm_one_shot_trigger_runtime_fields(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    trigger_id: &str,
    expected_next_run_at: &str,
    updates: TriggerRuntimeUpdate,
) -> Result<()> {
    apply_trigger_runtime_update(
        node,
        node_did,
        trigger_id,
        updates,
        Some(expected_next_run_at),
    )
    .await
}

#[cfg(feature = "embedded-node")]
fn same_rfc3339_instant(left: Option<&str>, right: &str) -> bool {
    let Some(left) = left else {
        return false;
    };
    if left == right {
        return true;
    }
    match (
        chrono::DateTime::parse_from_rfc3339(left),
        chrono::DateTime::parse_from_rfc3339(right),
    ) {
        (Ok(a), Ok(b)) => a.with_timezone(&chrono::Utc) == b.with_timezone(&chrono::Utc),
        _ => false,
    }
}

#[cfg(feature = "embedded-node")]
async fn apply_trigger_runtime_update(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    trigger_id: &str,
    updates: TriggerRuntimeUpdate,
    disarm_expected_next_run_at: Option<&str>,
) -> Result<()> {
    use gents_protocol::document_query::{fields::trigger as fields, Query, Selection, Update};
    anyhow::ensure!(
        !node_did.is_empty(),
        "trigger observation owner is required"
    );
    if disarm_expected_next_run_at.is_none()
        && updates.next_run_at.is_none()
        && updates.last_attempt_at.is_none()
        && updates.last_fired_source_doc_id.is_none()
        && updates.last_status.is_none()
        && updates.last_error.is_none()
        && updates.fire_count_delta.is_none()
    {
        return Ok(());
    }

    let (_, raw_trigger_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
    let _trigger_guard = lock_trigger_delivery(node, node_did, trigger_id).await;

    // Read and write in one transaction so fire_count deltas and the monotonic
    // budget-stop status rule (`Triggers.FireBudget.runtimeStatusAction`)
    // evaluate against the committed Trigger row on every conflict retry.
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "document.update_trigger_runtime",
        |txn| {
            let updates = updates.clone();
            let disarm_expected = disarm_expected_next_run_at.map(str::to_owned);
            let filter = scoped_trigger_filter(node_did, trigger_id);
            Box::pin(async move {
                let query = Query::select(
                    Selection::new()
                        .field(fields::ENABLED)
                        .field(fields::NEXT_RUN_AT)
                        .field(fields::LAST_STATUS)
                        .field(fields::FIRE_COUNT),
                )
                .filter(filter.clone())
                .limit(2)
                .render();
                let response = txn.run(&query).await?;
                let rows = response
                    .get("data")
                    .and_then(|data| data.get("Trigger"))
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                anyhow::ensure!(rows.len() <= 1, "ambiguous scoped trigger observation");
                let Some(row) = rows.first() else {
                    tracing::info!(
                        trigger_id = raw_trigger_id,
                        "Trigger doc missing during runtime update; skipping"
                    );
                    return Ok(());
                };
                let enabled = row
                    .get("enabled")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let current_next_run_at =
                    row.get("next_run_at").and_then(serde_json::Value::as_str);
                let should_disarm = one_shot_disarm_applies(
                    enabled,
                    disarm_expected.as_deref().is_some_and(|expected| {
                        same_rfc3339_instant(current_next_run_at, expected)
                    }),
                );
                let current_status = TriggerRuntimeStatus::from_wire(
                    row.get("last_status").and_then(serde_json::Value::as_str),
                );
                let incoming_status =
                    TriggerRuntimeStatus::from_wire(updates.last_status.as_deref());
                let effective =
                    match runtime_status_action(enabled, current_status, incoming_status) {
                        RuntimeStatusAction::Apply => updates,
                        RuntimeStatusAction::PreserveBudgetStop => TriggerRuntimeUpdate {
                            next_run_at: updates.next_run_at,
                            fire_count_delta: updates.fire_count_delta,
                            ..Default::default()
                        },
                    };
                if !should_disarm
                    && effective.next_run_at.is_none()
                    && effective.last_attempt_at.is_none()
                    && effective.last_fired_source_doc_id.is_none()
                    && effective.last_status.is_none()
                    && effective.last_error.is_none()
                    && effective.fire_count_delta.is_none()
                {
                    return Ok(());
                }
                // Build the input with only the requested fields so apply-owned
                // fields are never overwritten.
                let mut input = trigger_runtime_input(&effective);
                if should_disarm {
                    input = input
                        .set(fields::ENABLED, false)
                        .set_null(fields::NEXT_RUN_AT);
                }
                if let Some(fire_count_delta) = effective.fire_count_delta {
                    let current_fire_count = row
                        .get("fire_count")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0);
                    input = input.set(
                        fields::FIRE_COUNT,
                        current_fire_count.saturating_add(fire_count_delta),
                    );
                }
                let mutation = Update::matching(filter, input).render();
                txn.run(&mutation).await?;
                Ok(())
            })
        },
    )
    .await?;

    Ok(())
}

/// Reusable event-source configuration; the existing event engine owns group
/// state independently per typed trigger/callback consumer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EventSource {
    pub node_did: String,
    pub event_source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    pub source_collection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Absent/null means created, never all events.
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub event_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub correlation_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub group: Option<EventGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub workspace_authority: Option<gents_loop::tool_policy::WorkspaceAuthority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub updated_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

/// Completion conditions for documents sharing an event correlation.
/// Existing group deduplication, bounds, and durable ownership remain
/// authoritative.

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EventGroup {
    /// Fixed count or count supplied by each source document, never both.
    /// Absence retains existing timeout-driven grouping, subject to validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub expected_count: Option<EventGroupCount>,
    /// Time to wait for the group, not the task execution deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub timeout_secs: Option<i64>,
    /// Minimum group size accepted on timeout; unset uses the existing default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub min_count: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(untagged)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EventGroupCount {
    Fixed(i64),
    SourceField { source_field: String },
}

impl EventSource {
    pub fn group_projection(&self) -> (Option<usize>, Option<String>, Option<u64>, usize) {
        let Some(group) = self.group.as_ref() else {
            return (None, None, None, 1);
        };
        let expected_count = match group.expected_count {
            Some(EventGroupCount::Fixed(count)) => usize::try_from(count).ok(),
            Some(EventGroupCount::SourceField { .. }) => None,
            None => None,
        };
        let expected_count_field = match &group.expected_count {
            Some(EventGroupCount::Fixed(_)) => None,
            Some(EventGroupCount::SourceField { source_field }) => Some(source_field.clone()),
            None => None,
        };
        let group_timeout_secs = group
            .timeout_secs
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0);
        let group_min_count = group
            .min_count
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(1);
        (
            expected_count,
            expected_count_field,
            group_timeout_secs,
            group_min_count,
        )
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        gents_store::graphql::validate_collection_identifier(&self.source_collection)?;
        anyhow::ensure!(
            self.event_kind.as_deref().unwrap_or("created") == "created",
            "event source supports only the created event kind"
        );
        if let Some(filter) = self
            .filter
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            gents_store::graphql::validate_graphql_filter_fragment(filter)?;
        }
        if let Some(field) = self
            .correlation_field
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            gents_store::graphql::validate_graphql_name(field)?;
        }
        self.validate_group()
    }

    pub fn validate_group(&self) -> anyhow::Result<()> {
        use super::automation::MAX_EVENT_TRIGGER_GROUP_DOCS;
        let correlation_field = self
            .correlation_field
            .as_deref()
            .filter(|field| !field.trim().is_empty());
        let Some(group) = self.group.as_ref() else {
            return Ok(());
        };

        if correlation_field.is_none() {
            anyhow::bail!("per_group source requires correlation_field");
        }

        let expected_count = match &group.expected_count {
            Some(crate::EventGroupCount::Fixed(count)) => {
                let count = usize::try_from(*count)
                    .map_err(|_| anyhow::anyhow!("expected_count must be a positive count"))?;
                if !(1..=MAX_EVENT_TRIGGER_GROUP_DOCS).contains(&count) {
                    anyhow::bail!(
                        "expected_count {count} exceeds the group bound \
                     {MAX_EVENT_TRIGGER_GROUP_DOCS}"
                    );
                }
                Some(count)
            }
            Some(crate::EventGroupCount::SourceField { source_field }) => {
                if gents_store::graphql::validate_graphql_name(source_field).is_err() {
                    anyhow::bail!("count field is not a GraphQL name");
                }
                None
            }
            None => None,
        };
        let expected_count_field = match &group.expected_count {
            Some(crate::EventGroupCount::SourceField { source_field }) => {
                Some(source_field.clone())
            }
            _ => None,
        };

        let group_timeout_secs = group
            .timeout_secs
            .map(|value| {
                anyhow::ensure!(value > 0, "group timeout_secs must be positive");
                u64::try_from(value)
                    .map_err(|_| anyhow::anyhow!("group timeout_secs exceeds the supported range"))
            })
            .transpose()?;
        let group_min_count = group
            .min_count
            .map(|value| {
                anyhow::ensure!(value > 0, "group min_count must be positive");
                usize::try_from(value)
                    .map_err(|_| anyhow::anyhow!("group min_count exceeds the supported range"))
            })
            .transpose()?;
        if let Some(min_count) = group_min_count {
            if min_count == 0 || min_count > MAX_EVENT_TRIGGER_GROUP_DOCS {
                anyhow::bail!(
                    "min_count {min_count} must be within 1..={MAX_EVENT_TRIGGER_GROUP_DOCS}"
                );
            }
            if group_timeout_secs.is_none() {
                anyhow::bail!("min_count requires a positive group timeout_secs");
            }
        }
        if let (Some(expected), Some(min_count)) = (expected_count, group_min_count) {
            if min_count > expected {
                anyhow::bail!("min_count {min_count} exceeds expected_count {expected}");
            }
        }
        match (expected_count, expected_count_field.as_ref()) {
            (Some(_), None) | (None, Some(_)) => {}
            (None, None) => {
                if group_timeout_secs.is_none() {
                    anyhow::bail!(
                        "per_group without a fixed or source-field count requires \
                     a positive timeout_secs"
                    );
                }
            }
            (Some(_), Some(_)) => {
                anyhow::bail!("expected_count cannot combine a fixed count and a source field");
            }
        }
        Ok(())
    }
}

pub fn outcome_source_allowed(source_collection: &str, emit_outcome: bool) -> bool {
    source_collection != "FireOutcome" || !emit_outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_source(filter: &str) -> EventSource {
        EventSource {
            node_did: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
            event_source_id: "redline-outcomes".into(),
            display_name: None,
            source_collection: "FireOutcome".into(),
            event_kind: Some("created".into()),
            filter: Some(filter.into()),
            correlation_field: None,
            group: None,
            workspace_authority: None,
            created_at: None,
            updated_at: None,
            tags: Vec::new(),
        }
    }

    #[test]
    fn event_source_filter_rejects_unknown_operator_and_guides_to_like() {
        let error = event_source(r#"{source_handoff_id: {_starts_with: "redline-"}}"#)
            .validate()
            .expect_err("unknown filter operator must fail validation");
        assert!(
            error.to_string().contains("_starts_with") && error.to_string().contains("_like"),
            "error should name the rejected operator and _like: {error:#}"
        );
    }

    #[test]
    fn event_source_filter_accepts_like_and_logical_and() {
        event_source(r#"{source_handoff_id: {_like: "redline-%"}}"#)
            .validate()
            .expect("_like filter should pass");
        event_source(
            r#"{_and: [{terminal_state: {_eq: "completed"}}, {source_handoff_id: {_like: "redline-%"}}]}"#,
        )
        .validate()
        .expect("_and with _eq and _like should pass");
    }

    #[cfg(feature = "embedded-node")]
    #[nuclei::test]
    async fn runtime_status_action_conformance_matches_update_trigger_runtime_fields() {
        use gents_lean_vocab::families::triggers_fire_budget_runtime_status_action as family;
        use gents_protocol::document_query::{
            fields::trigger as fields, Input, Query, Selection, Update,
        };

        fn wire_status(status: TriggerRuntimeStatus) -> Option<&'static str> {
            match status {
                TriggerRuntimeStatus::None => None,
                TriggerRuntimeStatus::Fired => Some("fired"),
                TriggerRuntimeStatus::Duplicate => Some("duplicate"),
                TriggerRuntimeStatus::Skipped => Some("skipped"),
                TriggerRuntimeStatus::Error => Some("error"),
                TriggerRuntimeStatus::Unacknowledged => Some("unacknowledged"),
                TriggerRuntimeStatus::BudgetExhausted => Some(crate::BUDGET_EXHAUSTED_STATUS),
            }
        }

        let db = gents_store::test_support::TestStore::start(
            "runtime-status-action",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let owner = db.node_identity.did().to_owned();
        let trigger_id = "trigger-runtime-status-conformance";
        let seed = serde_json::json!({
            "node_did": owner,
            "trigger_id": trigger_id,
            "task_id": "task-conformance",
            "source": { "kind": "event", "event_source_id": "ConformanceSource" },
            "enabled": true,
            "concurrency": "parallel",
            "fire_count": 0,
        });
        gents_store::config_client::ConfigAccess::transact_local_write(
            &db.node,
            None,
            "test.seed_conformance_trigger",
            |txn| {
                let seed = &seed;
                Box::pin(async move {
                    txn.execute_with_variables(
                        "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                        &serde_json::json!({ "input": seed }),
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            },
        )
        .await
        .expect("seed conformance Trigger");

        let cases = family::cases::<RuntimeStatusAction, TriggerRuntimeStatus>();
        assert!(!cases.is_empty());
        for case in cases {
            let current_wire = wire_status(case.input.current);
            let incoming_wire = wire_status(case.input.incoming);
            let mut reset = Input::new()
                .set(fields::ENABLED, case.input.enabled)
                .set(fields::FIRE_COUNT, 0i64);
            reset = match current_wire {
                Some(status) => reset
                    .set(fields::LAST_STATUS, status)
                    .set(fields::LAST_ERROR, "initial-reason"),
                None => reset
                    .set_null(fields::LAST_STATUS)
                    .set_null(fields::LAST_ERROR),
            };
            let reset_mutation =
                Update::matching(scoped_trigger_filter(&owner, trigger_id), reset).render();
            gents_store::config_client::ConfigAccess::write_local_rendered(
                &db.node,
                "test.reset_conformance_trigger",
                &reset_mutation,
            )
            .await
            .expect("reset conformance Trigger");

            update_trigger_runtime_fields(
                &db.node,
                &owner,
                trigger_id,
                TriggerRuntimeUpdate {
                    last_attempt_at: Some("2030-06-01T00:00:00Z".to_owned()),
                    last_status: incoming_wire.map(str::to_owned),
                    last_error: incoming_wire.map(|_| "incoming-reason".to_owned()),
                    fire_count_delta: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("update_trigger_runtime_fields succeeds");

            let read_query = Query::select(
                Selection::new()
                    .field(fields::ENABLED)
                    .field(fields::LAST_STATUS)
                    .field(fields::LAST_ERROR)
                    .field(fields::FIRE_COUNT),
            )
            .filter(scoped_trigger_filter(&owner, trigger_id))
            .limit(2)
            .render();
            let row = gents_store::config_client::ConfigAccess::transact_local_write(
                &db.node,
                None,
                "test.read_conformance_trigger",
                |txn| {
                    let read_query = &read_query;
                    Box::pin(async move {
                        let response = txn.run(read_query).await?;
                        let rows = response["data"]["Trigger"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        anyhow::ensure!(rows.len() == 1, "expected one Trigger row: {rows:?}");
                        Ok::<_, anyhow::Error>(rows[0].clone())
                    })
                },
            )
            .await
            .expect("read Trigger row");
            assert_eq!(
                row["fire_count"].as_i64(),
                Some(1),
                "fire_count delta must apply regardless of status action for case {:?}",
                case.input
            );

            let observed = if incoming_wire.is_some()
                && row["last_error"].as_str() == Some("initial-reason")
            {
                assert_eq!(row["last_status"].as_str(), current_wire);
                RuntimeStatusAction::PreserveBudgetStop
            } else {
                let expected_status = incoming_wire.or(current_wire);
                let expected_error = incoming_wire
                    .map(|_| "incoming-reason")
                    .or_else(|| current_wire.map(|_| "initial-reason"));
                assert_eq!(row["last_status"].as_str(), expected_status);
                assert_eq!(row["last_error"].as_str(), expected_error);
                RuntimeStatusAction::Apply
            };
            case.check(observed);
        }
    }

    #[cfg(feature = "embedded-node")]
    #[nuclei::test]
    async fn one_shot_disarm_applies_conformance_matches_disarm_one_shot_trigger_runtime_fields() {
        use gents_lean_vocab::families::schedule_cadence_one_shot_disarm_applies as family;
        use gents_protocol::document_query::{
            fields::trigger as fields, Input, Query, Selection, Update,
        };

        let db = gents_store::test_support::TestStore::start(
            "one-shot-disarm-applies",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let owner = db.node_identity.did().to_owned();
        let trigger_id = "trigger-one-shot-disarm-conformance";
        let expected_at = "2030-06-01T00:00:00Z";
        let edited_at = "2030-06-02T00:00:00Z";
        let seed = serde_json::json!({
            "node_did": owner,
            "trigger_id": trigger_id,
            "task_id": "task-conformance",
            "source": { "kind": "schedule", "schedule_id": "once-conformance" },
            "enabled": true,
            "concurrency": "serial",
            "fire_count": 0,
        });
        gents_store::config_client::ConfigAccess::transact_local_write(
            &db.node,
            None,
            "test.seed_one_shot_disarm_trigger",
            |txn| {
                let seed = &seed;
                Box::pin(async move {
                    txn.execute_with_variables(
                        "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                        &serde_json::json!({ "input": seed }),
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            },
        )
        .await
        .expect("seed one-shot Trigger");

        let cases = family::cases();
        assert!(!cases.is_empty());
        for case in cases {
            let cursor = if case.input.cursor_matches {
                expected_at
            } else {
                edited_at
            };
            let reset = Input::new()
                .set(fields::ENABLED, case.input.enabled)
                .set(fields::NEXT_RUN_AT, cursor)
                .set_null(fields::LAST_STATUS)
                .set(fields::FIRE_COUNT, 0i64);
            let reset_mutation =
                Update::matching(scoped_trigger_filter(&owner, trigger_id), reset).render();
            gents_store::config_client::ConfigAccess::write_local_rendered(
                &db.node,
                "test.reset_one_shot_disarm_trigger",
                &reset_mutation,
            )
            .await
            .expect("reset one-shot Trigger");

            disarm_one_shot_trigger_runtime_fields(
                &db.node,
                &owner,
                trigger_id,
                expected_at,
                TriggerRuntimeUpdate {
                    last_attempt_at: Some(expected_at.to_owned()),
                    last_status: Some("fired".to_owned()),
                    fire_count_delta: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("disarm_one_shot_trigger_runtime_fields succeeds");

            let read_query = Query::select(
                Selection::new()
                    .field(fields::ENABLED)
                    .field(fields::NEXT_RUN_AT),
            )
            .filter(scoped_trigger_filter(&owner, trigger_id))
            .limit(2)
            .render();
            let row = gents_store::config_client::ConfigAccess::transact_local_write(
                &db.node,
                None,
                "test.read_one_shot_disarm_trigger",
                |txn| {
                    let read_query = &read_query;
                    Box::pin(async move {
                        let response = txn.run(read_query).await?;
                        let rows = response["data"]["Trigger"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        anyhow::ensure!(rows.len() == 1, "expected one Trigger row: {rows:?}");
                        Ok::<_, anyhow::Error>(rows[0].clone())
                    })
                },
            )
            .await
            .expect("read one-shot Trigger row");

            let disarmed = row["enabled"].as_bool() == Some(false) && row["next_run_at"].is_null();
            if !disarmed {
                assert_eq!(row["enabled"].as_bool(), Some(case.input.enabled));
                assert_eq!(row["next_run_at"].as_str(), Some(cursor));
            }
            case.check(disarmed);
        }
    }
}
