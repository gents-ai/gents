#[cfg(feature = "embedded-node")]
use std::collections::BTreeMap;
#[cfg(feature = "embedded-node")]
use std::sync::Arc;
#[cfg(feature = "embedded-node")]
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::DateTime;
#[cfg(feature = "embedded-node")]
use chrono::Utc;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use gents_documents::mailbox_write_decl::{MailboxAction, MailboxKind};
#[cfg(feature = "embedded-node")]
use gents_documents::mailbox_write_decl::{MailboxWriteOutcome, NotificationIdentity};
#[cfg(feature = "embedded-node")]
use gents_protocol::row::MAILBOX_COLLECTION;
#[cfg(feature = "embedded-node")]
use gents_store::graphql::{escape_graphql_string, rows, single_mutation_document};
use gents_store::graphql::{validate_collection_identifier, validate_graphql_name};

#[cfg(feature = "embedded-node")]
mod domain;
#[cfg(all(test, feature = "embedded-node"))]
mod native_policy_conformance;
#[cfg(feature = "embedded-node")]
mod notification;
#[cfg(feature = "embedded-node")]
mod recipient;
#[cfg(feature = "embedded-node")]
pub use recipient::{resolve_node_owner, resolve_tenant_mailbox_recipient};
#[cfg(feature = "embedded-node")]
mod reply;
#[cfg(feature = "embedded-node")]
mod tool;
mod waiting;
#[cfg(feature = "embedded-node")]
pub(crate) use reply::claim_reply_in_txn;
#[cfg(feature = "embedded-node")]
pub use tool::{MailboxParams, MailboxTool, MailboxToolError};
pub use waiting::awaiting_question_ids;
pub use waiting::required_question_in_txn;
#[cfg(all(test, feature = "embedded-node"))]
mod reply_tests;
#[cfg(feature = "embedded-node")]
pub use notification::MailboxWriteReceipt;
#[cfg(all(test, feature = "embedded-node"))]
mod notification_tests;

pub const MAILBOX_FIELDS: &str = r#"
    _docID
    item_key
    requester_did
    node_did
    status
    kind
    action
    title
    summary
    payload
    source_kind
    source_id
    session_id
    request_id
    cause_doc_id
    target_node_did
    target_agent_did
    expected_collection
    parent_item_id
    deadline_at
    created_at
    updated_at
    resolved_at
    resolved_doc_id
    answer_scope
    responded_by
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxStatus {
    Open,
    Acted,
    Dismissed,
    Expired,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxAnswerScope {
    #[default]
    RequesterOnly,
    SessionRepliers,
}

impl MailboxAnswerScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RequesterOnly => "requester_only",
            Self::SessionRepliers => "session_repliers",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "requester_only" => Some(Self::RequesterOnly),
            "session_repliers" => Some(Self::SessionRepliers),
            _ => None,
        }
    }
}

impl MailboxStatus {
    pub const ALL: [Self; 4] = [Self::Open, Self::Acted, Self::Dismissed, Self::Expired];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Acted => "acted",
            Self::Dismissed => "dismissed",
            Self::Expired => "expired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }

    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Open)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxSourceKind {
    Session,
    Agent,
    Runtime,
    Tool,
}

impl MailboxSourceKind {
    pub const ALL: [Self; 4] = [Self::Session, Self::Agent, Self::Runtime, Self::Tool];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Agent => "agent",
            Self::Runtime => "runtime",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MailboxItem {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub item_key: String,
    pub requester_did: String,
    pub node_did: String,
    pub status: String,
    #[serde(default)]
    pub answer_scope: Option<String>,
    pub kind: String,
    pub action: String,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub payload: Option<String>,
    pub source_kind: String,
    pub source_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub cause_doc_id: Option<String>,
    pub target_node_did: String,
    pub target_agent_did: String,
    #[serde(default)]
    pub expected_collection: Option<String>,
    #[serde(default)]
    pub parent_item_id: Option<String>,
    #[serde(default)]
    pub deadline_at: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<String>,
    #[serde(default)]
    pub resolved_doc_id: Option<String>,
    #[serde(default)]
    pub responded_by: Option<String>,
}

impl MailboxItem {
    pub fn parsed_status(&self) -> Option<MailboxStatus> {
        MailboxStatus::parse(&self.status)
    }

    pub fn parsed_action(&self) -> Option<MailboxAction> {
        MailboxAction::parse(&self.action)
    }

    pub fn parsed_answer_scope(&self) -> MailboxAnswerScope {
        self.answer_scope
            .as_deref()
            .and_then(MailboxAnswerScope::parse)
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxStampContext {
    pub requester_did: String,
    pub node_did: String,
    pub agent_did: String,
    pub session_id: Option<String>,
}

impl MailboxStampContext {
    fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("requester_did", self.requester_did.as_str()),
            ("node_did", self.node_did.as_str()),
            ("agent_did", self.agent_did.as_str()),
        ] {
            if value.trim().is_empty() {
                bail!("mailbox stamping requires non-empty {name}");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileMailboxItemArgs {
    pub kind: MailboxKind,
    pub action: MailboxAction,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub payload: Option<String>,
    pub source_kind: MailboxSourceKind,
    pub source_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub cause_doc_id: Option<String>,
    #[serde(default)]
    pub expected_collection: Option<String>,
    #[serde(default)]
    pub parent_item_id: Option<String>,
    #[serde(default)]
    pub deadline_at: Option<String>,
    #[serde(default)]
    pub answer_scope: MailboxAnswerScope,
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    })
}

fn item_key_occurrence(item_key: &str) -> Option<u64> {
    item_key.rsplit_once(':')?.1.parse().ok()
}

#[cfg(feature = "embedded-node")]
async fn load_prefix_items(
    access: &gents_store::config_client::ConfigAccess,
    requester_did: &str,
    source_kind: MailboxSourceKind,
    source_id: &str,
    kind: MailboxKind,
) -> Result<Vec<MailboxItem>> {
    let query = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(MAILBOX_FIELDS))
            .filter(Filter::eq(fields::REQUESTER_DID, requester_did))
            .filter(Filter::eq(fields::SOURCE_KIND, source_kind.as_str()))
            .filter(Filter::eq(fields::SOURCE_ID, source_id))
            .filter(Filter::eq(fields::KIND, kind.as_str()))
            .render()
    };
    let response = access.read(&query).await?;
    Ok(serde_json::from_value(
        response["data"][MAILBOX_COLLECTION].clone(),
    )?)
}

#[cfg(feature = "embedded-node")]
pub async fn load_mailbox_item(node: &EmbeddedNode, doc_id: &str) -> Result<Option<MailboxItem>> {
    let response =
        gents_store::graphql::read_rendered(node, &mailbox_item_query(doc_id), "load mailbox item")
            .await?;
    single_mailbox_item(rows::<MailboxItem>(&response, MAILBOX_COLLECTION)?)
}

pub async fn load_mailbox_item_with_access(
    access: &gents_store::config_client::ConfigAccess,
    doc_id: &str,
) -> Result<Option<MailboxItem>> {
    let response = access.read(&mailbox_item_query(doc_id)).await?;
    let rows = response
        .pointer("/data/MailboxItem")
        .context("mailbox lookup omitted rows")?;
    single_mailbox_item(serde_json::from_value(rows.clone())?)
}

fn mailbox_item_query(doc_id: &str) -> gents_protocol::document_query::Rendered {
    use gents_protocol::document_query::{
        fields::mailbox_item as fields, Filter, Query, Selection,
    };
    Query::select(Selection::owned(MAILBOX_FIELDS))
        .filter(Filter::eq(fields::DOC_ID, doc_id))
        .limit(2)
        .render()
}

fn single_mailbox_item(mut found: Vec<MailboxItem>) -> Result<Option<MailboxItem>> {
    if found.len() > 1 {
        bail!("MailboxItem _docID lookup returned more than one row");
    }
    Ok(found.pop())
}

#[cfg(feature = "embedded-node")]
async fn load_mailbox_item_by_key(
    access: &gents_store::config_client::ConfigAccess,
    item_key: &str,
) -> Result<Option<MailboxItem>> {
    let query = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(MAILBOX_FIELDS))
            .filter(Filter::eq(fields::ITEM_KEY, item_key))
            .limit(2)
            .render()
    };
    let response = access.read(&query).await?;
    let mut found: Vec<MailboxItem> =
        serde_json::from_value(response["data"][MAILBOX_COLLECTION].clone())?;
    if found.len() > 1 {
        bail!("MailboxItem item_key lookup returned more than one row");
    }
    Ok(found.pop())
}

fn validate_file_args(
    args: &mut FileMailboxItemArgs,
    context: &MailboxStampContext,
    _close_collections: &[MailboxCloseCollection],
) -> Result<()> {
    context.validate()?;
    args.title = args.title.trim().to_string();
    args.source_id = args.source_id.trim().to_string();
    args.summary = nonempty(args.summary.take());
    args.payload = nonempty(args.payload.take());
    args.session_id = nonempty(args.session_id.take()).or_else(|| context.session_id.clone());
    args.request_id = nonempty(args.request_id.take());
    args.cause_doc_id = nonempty(args.cause_doc_id.take());
    args.expected_collection = nonempty(args.expected_collection.take());
    args.parent_item_id = nonempty(args.parent_item_id.take());
    args.deadline_at = nonempty(args.deadline_at.take());
    if args.title.is_empty() || args.source_id.is_empty() {
        bail!("mailbox title and source_id must not be empty");
    }
    if let Some(deadline) = args.deadline_at.as_deref() {
        DateTime::parse_from_rfc3339(deadline).context("deadline_at must be RFC3339")?;
    }
    if args.answer_scope == MailboxAnswerScope::SessionRepliers {
        if args.action != MailboxAction::StartRequest {
            bail!("session_repliers answer scope applies only to start_request items");
        }
        if args.session_id.is_none() {
            bail!("session_repliers answer scope requires a session_id");
        }
    }
    match args.action {
        MailboxAction::WriteDocument => {
            let expected = args
                .expected_collection
                .as_deref()
                .context("write_document requires expected_collection")?;
            validate_collection_identifier(expected)?;
        }
        MailboxAction::Ack | MailboxAction::StartRequest => {
            if args.expected_collection.is_some() {
                bail!("{} must not set expected_collection", args.action.as_str());
            }
        }
    }
    Ok(())
}

#[cfg(feature = "embedded-node")]
async fn session_repliers_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<identity::Did>> {
    use gents_protocol::document_query::{
        fields::session_access_grant as fields, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::new()
            .field(fields::SUBJECT_DID)
            .field(fields::REVOKED_AT),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .filter(Filter::eq(fields::SESSION_ID, session_id))
    .filter(Filter::eq(
        fields::ROLE,
        gents_protocol::operations::session::SessionAccessRole::Replier.as_str(),
    ))
    .render();
    let response: defra_node::QueryResponse = serde_json::from_value(txn.run(&rendered).await?)?;
    let rows = rows::<ReplierGrantRow>(
        &response,
        gents_protocol::schemas::SESSION_ACCESS_GRANT_NAME,
    )?;
    let mut repliers = Vec::new();
    for row in rows {
        if row.revoked_at.is_none() {
            repliers.push(identity::Did::new(&row.subject_did)?);
        }
    }
    repliers.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    repliers.dedup();
    Ok(repliers)
}

#[derive(Debug, Clone, Deserialize)]
#[cfg(feature = "embedded-node")]
struct ReplierGrantRow {
    subject_did: String,
    #[serde(default)]
    revoked_at: Option<String>,
}

#[cfg(feature = "embedded-node")]
async fn session_owner_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<identity::Did> {
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?
    .context("session_repliers answer scope requires an existing session")?;
    crate::session::touch_session_in_txn(txn, &session, &Utc::now().to_rfc3339()).await?;
    let owners = txn
        .document_owners("AgentSession", std::slice::from_ref(&session.doc_id))
        .await?;
    let [owner] = owners.as_slice() else {
        bail!("session has no unambiguous native owner");
    };
    anyhow::ensure!(owner.visible, "session owner is not observable");
    owner.owner.clone().context("session has no native owner")
}

#[cfg(feature = "embedded-node")]
pub(super) async fn session_replier_is_active_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    subject_did: &str,
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::session_access_grant as fields, Filter, Query, Selection,
    };
    let Some(session) = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?
    else {
        return Ok(false);
    };
    let rendered = Query::select(
        Selection::new()
            .field(fields::SUBJECT_DID)
            .field(fields::REVOKED_AT),
    )
    .filter(Filter::eq(fields::SESSION_DOC_ID, &session.doc_id))
    .filter(Filter::eq(fields::SUBJECT_DID, subject_did))
    .filter(Filter::eq(
        fields::ROLE,
        gents_protocol::operations::session::SessionAccessRole::Replier.as_str(),
    ))
    .render();
    let response = txn.run_local_response(&rendered).await?;
    let grants = rows::<ReplierGrantRow>(
        &response,
        gents_protocol::schemas::SESSION_ACCESS_GRANT_NAME,
    )?;
    Ok(grants.into_iter().any(|grant| grant.revoked_at.is_none()))
}

#[cfg(feature = "embedded-node")]
pub async fn stamp_create(
    node: &Arc<EmbeddedNode>,
    context: &MailboxStampContext,
    args: FileMailboxItemArgs,
) -> Result<MailboxItem> {
    stamp_create_with_close_collections(node, context, args, MAILBOX_CLOSE_COLLECTIONS).await
}

#[cfg(feature = "embedded-node")]
pub async fn stamp_create_with_close_collections(
    node: &Arc<EmbeddedNode>,
    context: &MailboxStampContext,
    args: FileMailboxItemArgs,
    close_collections: &[MailboxCloseCollection],
) -> Result<MailboxItem> {
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(&context.agent_did)?,
    );
    stamp_create_with_access(node, &access, context, args, close_collections).await
}

#[cfg(feature = "embedded-node")]
pub async fn stamp_create_with_access(
    node: &Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    context: &MailboxStampContext,
    args: FileMailboxItemArgs,
    close_collections: &[MailboxCloseCollection],
) -> Result<MailboxItem> {
    anyhow::ensure!(
        access
            .local_node()
            .is_some_and(|owner| Arc::ptr_eq(owner, node)),
        "mailbox access belongs to another node"
    );
    Ok(stamp_notification(
        node,
        access,
        context,
        args,
        &NotificationIdentity::Event,
        close_collections,
    )
    .await?
    .item)
}

#[cfg(feature = "embedded-node")]
pub async fn stamp_condition_with_access(
    node: &Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    context: &MailboxStampContext,
    args: FileMailboxItemArgs,
    condition_key: impl Into<String>,
) -> Result<MailboxWriteReceipt> {
    anyhow::ensure!(
        access
            .local_node()
            .is_some_and(|owner| Arc::ptr_eq(owner, node)),
        "mailbox access belongs to another node"
    );
    stamp_notification(
        node,
        access,
        context,
        args,
        &NotificationIdentity::Condition {
            key: condition_key.into(),
        },
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await
}

#[cfg(feature = "embedded-node")]
pub async fn resolve_tool_call_recipient(
    node: &Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    recipient::observed_recipient_for_request_doc(node, access, request_doc_id, node_did, agent_did)
        .await
}

#[cfg(feature = "embedded-node")]
async fn stamp_notification(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    context: &MailboxStampContext,
    args: FileMailboxItemArgs,
    identity: &NotificationIdentity,
    close_collections: &[MailboxCloseCollection],
) -> Result<MailboxWriteReceipt> {
    stamp_notification_with_source(
        node,
        access,
        context,
        args,
        identity,
        close_collections,
        None,
    )
    .await
}

#[cfg(feature = "embedded-node")]
async fn stamp_notification_with_source(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    context: &MailboxStampContext,
    mut args: FileMailboxItemArgs,
    identity: &NotificationIdentity,
    close_collections: &[MailboxCloseCollection],
    source: Option<&gents_documents::DatastoreToolSource>,
) -> Result<MailboxWriteReceipt> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(context.agent_did.as_str()),
        "mailbox actor mismatch"
    );
    validate_close_collections(close_collections)?;
    validate_file_args(&mut args, context, close_collections)?;
    if let Some(collection) = args.expected_collection.as_deref() {
        domain::response_field(node, collection, close_collections)?;
    }
    let existing = load_prefix_items(
        access,
        &context.requester_did,
        args.source_kind,
        &args.source_id,
        args.kind,
    )
    .await?;
    let open = existing
        .iter()
        .filter(|item| item.parsed_status() == Some(MailboxStatus::Open))
        .collect::<Vec<_>>();
    match open.as_slice() {
        [] => {}
        [item] if item.requester_did == context.requester_did => {
            return notification::reuse_or_update_with_source(
                node, access, context, &args, identity, item, source,
            )
            .await;
        }
        [_] => bail!("mailbox open-row owner mismatch"),
        _ => bail!("mailbox invariant violation: more than one owner-matching open row"),
    }
    let occurrence = existing
        .iter()
        .filter_map(|item| item_key_occurrence(&item.item_key))
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .context("mailbox occurrence overflow")?;
    let item_key = format!(
        "{}:{}:{}:{occurrence}",
        args.source_kind.as_str(),
        args.source_id,
        args.kind.as_str()
    );
    let now = Utc::now().to_rfc3339();
    let answer_scope = args.answer_scope;
    let session_id = args.session_id.clone();
    let mutation = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Create, Input, Selection,
        };
        Create::new(
            Input::new()
                .set(fields::ITEM_KEY, &item_key)
                .set(fields::REQUESTER_DID, &context.requester_did)
                .set(fields::NODE_DID, &context.node_did)
                .set(fields::STATUS, "open")
                .set(fields::ANSWER_SCOPE, args.answer_scope.as_str())
                .set(fields::KIND, args.kind.as_str())
                .set(fields::ACTION, args.action.as_str())
                .set(fields::TITLE, &args.title)
                .set_optional(
                    fields::SUMMARY,
                    args.summary
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set_optional(
                    fields::PAYLOAD,
                    args.payload
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set(fields::SOURCE_KIND, args.source_kind.as_str())
                .set(fields::SOURCE_ID, &args.source_id)
                .set_optional(
                    fields::SESSION_ID,
                    args.session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set_optional(
                    fields::REQUEST_ID,
                    args.request_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set_optional(
                    fields::CAUSE_DOC_ID,
                    args.cause_doc_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set(fields::TARGET_NODE_DID, &context.node_did)
                .set(fields::TARGET_AGENT_DID, &context.agent_did)
                .set_optional(
                    fields::EXPECTED_COLLECTION,
                    args.expected_collection
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set_optional(
                    fields::PARENT_ITEM_ID,
                    args.parent_item_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set_optional(
                    fields::DEADLINE_AT,
                    args.deadline_at
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                )
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now)
                .set_null(fields::RESOLVED_AT)
                .set_null(fields::RESOLVED_DOC_ID)
                .set_null(fields::RESPONDED_BY),
        )
        .returning(Selection::owned(MAILBOX_FIELDS))
        .render()
    };
    let recipient = identity::Did::new(&context.requester_did)?;
    let node_did = &context.node_did;
    let response = access
        .transact_write("mailbox.create_stamped_item", |txn| {
            let mutation = &mutation;
            let recipient = &recipient;
            let session_id = session_id.as_deref();
            Box::pin(async move {
                if let Some(source) = source {
                    source.revalidate(txn).await?;
                }
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, MAILBOX_COLLECTION)?;
                txn.add_actor_relationship(MAILBOX_COLLECTION, &doc, "recipient", recipient)
                    .await?;
                if answer_scope == MailboxAnswerScope::SessionRepliers {
                    let session_id = session_id
                        .context("session_repliers answer scope requires a session_id")?;
                    let manager = session_owner_in_txn(txn, node_did, session_id).await?;
                    txn.add_actor_relationship(
                        MAILBOX_COLLECTION,
                        &doc,
                        "responder_manager",
                        &manager,
                    )
                    .await?;
                    for responder in session_repliers_in_txn(txn, node_did, session_id).await? {
                        txn.add_actor_relationship(
                            MAILBOX_COLLECTION,
                            &doc,
                            "responder",
                            &responder,
                        )
                        .await?;
                    }
                }
                Ok::<_, anyhow::Error>(value)
            })
        })
        .await
        .and_then(|value| {
            serde_json::from_value::<defra_node::QueryResponse>(value).map_err(anyhow::Error::from)
        });
    if let Ok(response) = &response {
        let document = single_mutation_document(response, "create_MailboxItem")?
            .context("create stamped mailbox item returned no row")?;
        return Ok(MailboxWriteReceipt {
            outcome: MailboxWriteOutcome::Created,
            item: serde_json::from_value(document.clone()).context("decode created MailboxItem")?,
        });
    }

    // A local unique-index race is idempotent only if the exact key resolves
    // to the same owner/source tuple; any other collision fails closed.
    if let Some(item) = load_mailbox_item_by_key(access, &item_key).await? {
        if item.requester_did == context.requester_did
            && item.parsed_status() == Some(MailboxStatus::Open)
            && item.source_kind == args.source_kind.as_str()
            && item.source_id == args.source_id
            && item.kind == args.kind.as_str()
        {
            return notification::reuse_or_update_with_source(
                node, access, context, &args, identity, &item, source,
            )
            .await;
        }
        bail!("mailbox unique-key collision did not match an open stamped owner/source tuple");
    }
    Err(response.expect_err("successful mailbox write returned above"))
        .context("create stamped mailbox item")
}

const NO_RECIPIENT: &str = "no inbox to file to: neither a person nor a trigger started this run. Put the notice in your reply instead; whoever started you reads it.";

#[derive(Debug, Clone, Copy)]
pub struct MailboxCloseCollection {
    pub collection: &'static str,
    pub correlation_field: &'static str,
}

pub const MAILBOX_CLOSE_COLLECTIONS: &[MailboxCloseCollection] = &[];

fn mailbox_close_collection(
    entries: &[MailboxCloseCollection],
    name: &str,
) -> Option<MailboxCloseCollection> {
    entries
        .iter()
        .copied()
        .find(|entry| entry.collection == name)
}

pub fn validate_close_collections(entries: &[MailboxCloseCollection]) -> Result<()> {
    for entry in entries {
        validate_collection_identifier(entry.collection)?;
        validate_graphql_name(entry.correlation_field)?;
    }
    Ok(())
}

#[cfg(feature = "embedded-node")]
async fn transition_open_item(
    access: &gents_store::config_client::ConfigAccess,
    item: &MailboxItem,
    target: MailboxStatus,
    resolved_doc_id: Option<&str>,
) -> Result<bool> {
    if !target.is_terminal() {
        bail!("mailbox transition target must be terminal");
    }
    let now = Utc::now().to_rfc3339();
    let mutation = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Filter, Input, Update,
        };
        Update::matching(
            Filter::eq(fields::DOC_ID, &item.doc_id).and(Filter::eq(fields::STATUS, "open")),
            Input::new()
                .set(fields::STATUS, target.as_str())
                .set(fields::UPDATED_AT, &now)
                .set(fields::RESOLVED_AT, &now)
                .set_optional(
                    fields::RESOLVED_DOC_ID,
                    resolved_doc_id
                        .map(str::trim)
                        .filter(|value| !value.is_empty()),
                ),
        )
        .render()
    };
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(item.target_agent_did.as_str()),
        "mailbox close actor mismatch"
    );
    let response = access
        .write_rendered("mailbox.close_item", &mutation)
        .await?;
    let response: defra_node::QueryResponse = serde_json::from_value(response)?;
    Ok(single_mutation_document(&response, "update_MailboxItem")?.is_some())
}

#[cfg(feature = "embedded-node")]
async fn domain_document_satisfying_item(
    node: &EmbeddedNode,
    access: &gents_store::config_client::ConfigAccess,
    item: &MailboxItem,
    entries: &[MailboxCloseCollection],
) -> Result<Option<String>> {
    let Some(expected) = item.expected_collection.as_deref() else {
        bail!("write_document MailboxItem is missing expected_collection");
    };
    let field = domain::response_field(node, expected, entries)?;
    let query = format!(
        r#"{{ {collection}(filter: {{ {field}: {{ _eq: "{item_key}" }} }}, limit: 2) {{ _docID }} }}"#,
        collection = expected,
        item_key = escape_graphql_string(&item.item_key),
    );
    let response = access.execute(&query).await?;
    let found: Vec<Value> = serde_json::from_value(
        response
            .get("data")
            .and_then(|data| data.get(expected))
            .context("mailbox-correlated document query omitted rows")?
            .clone(),
    )?;
    if found.len() > 1 {
        bail!(
            "more than one {expected} row satisfies mailbox key {}",
            item.item_key
        );
    }
    Ok(found
        .first()
        .and_then(|row| row.get("_docID"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MailboxSweepReport {
    pub scanned: usize,
    pub acted: usize,
    pub expired: usize,
    pub skipped_unsupported: usize,
    pub skipped_errors: usize,
}

pub struct MailboxSweepPage {
    pub report: MailboxSweepReport,
    pub next_cursor: Option<String>,
}

#[cfg(feature = "embedded-node")]
const MAILBOX_SWEEP_PAGE_SIZE: usize = 16;
#[cfg(feature = "embedded-node")]
const MAILBOX_SWEEP_TIME_BUDGET: Duration = Duration::from_millis(500);

#[cfg(feature = "embedded-node")]
pub async fn sweep_open_mailbox_items(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
    identities: &[Arc<dyn gents_store::identity::NodeIdentity>],
    after_doc_id: Option<&str>,
) -> Result<MailboxSweepPage> {
    sweep_open_mailbox_items_with_close_collections(
        node,
        local_did,
        identities,
        after_doc_id,
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await
}

// Keep this complete order aligned with the ordinary index: Defra only seeks
// cursor pages when the declared order is fully covered by one index.
#[cfg(feature = "embedded-node")]
fn open_mailbox_page_query(local_did: &str, agent_did: &str, after_cursor: Option<&str>) -> String {
    let after_arg = after_cursor
        .map(|cursor| format!(", after: \"{}\"", escape_graphql_string(cursor)))
        .unwrap_or_default();
    format!(
        r#"{{ _cursor {{ MailboxItem(
            first: {MAILBOX_SWEEP_PAGE_SIZE}{after_arg},
            filter: {{ node_did: {{ _eq: "{}" }}, target_agent_did: {{ _eq: "{}" }}, status: {{ _eq: "open" }} }},
            order: [{{ node_did: ASC }}, {{ status: ASC }}, {{ item_key: ASC }}]
        ) {{ {MAILBOX_FIELDS} }}
        _pageInfo {{ hasNext }} }} }}"#,
        escape_graphql_string(local_did),
        escape_graphql_string(agent_did),
    )
}

#[cfg(feature = "embedded-node")]
fn mailbox_item_cursor(raw_item: &Value) -> Result<String> {
    let doc_id = raw_item
        .get("_docID")
        .and_then(Value::as_str)
        .context("mailbox sweep row lacks physical _docID")?;
    let keys = BTreeMap::from([
        (
            "item_key".to_owned(),
            raw_item
                .get("item_key")
                .cloned()
                .context("mailbox cursor row omitted ordered item_key")?,
        ),
        (
            "node_did".to_owned(),
            raw_item
                .get("node_did")
                .cloned()
                .context("mailbox cursor row omitted ordered node_did")?,
        ),
        (
            "status".to_owned(),
            raw_item
                .get("status")
                .cloned()
                .context("mailbox cursor row omitted ordered status")?,
        ),
    ]);
    Ok(cursor::Cursor {
        doc_id: doc_id.to_owned(),
        keys,
    }
    .encode())
}

#[cfg(feature = "embedded-node")]
async fn sweep_open_mailbox_items_with_close_collections(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
    identities: &[Arc<dyn gents_store::identity::NodeIdentity>],
    after_cursor: Option<&str>,
    close_collections: &[MailboxCloseCollection],
) -> Result<MailboxSweepPage> {
    sweep_open_mailbox_items_with_clock(
        node,
        local_did,
        identities,
        after_cursor,
        close_collections,
        Instant::now,
    )
    .await
}

#[cfg(feature = "embedded-node")]
async fn sweep_open_mailbox_items_with_clock(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
    identities: &[Arc<dyn gents_store::identity::NodeIdentity>],
    after_cursor: Option<&str>,
    close_collections: &[MailboxCloseCollection],
    read_clock: impl Fn() -> Instant,
) -> Result<MailboxSweepPage> {
    validate_close_collections(close_collections)?;
    let mut raw_items = Vec::new();
    let mut has_more = false;
    let mut seen = std::collections::BTreeSet::new();
    for identity in identities {
        if !seen.insert(identity.did()) {
            continue;
        }
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            identity::Did::new(identity.did())?,
            identity.as_ref(),
        )?;
        let response = access
            .execute(&open_mailbox_page_query(
                local_did,
                identity.did(),
                after_cursor,
            ))
            .await?;
        let cursor_page = response
            .pointer("/data/_cursor")
            .context("mailbox cursor query omitted _cursor")?;
        let page: Vec<Value> = serde_json::from_value(
            cursor_page
                .get(MAILBOX_COLLECTION)
                .context("mailbox cursor query omitted collection rows")?
                .clone(),
        )?;
        anyhow::ensure!(
            page.len() <= MAILBOX_SWEEP_PAGE_SIZE,
            "mailbox cursor query exceeded requested page size"
        );
        let page_has_more = cursor_page
            .get("_pageInfo")
            .and_then(|info| info.get("hasNext"))
            .and_then(Value::as_bool)
            .context("mailbox cursor query omitted _pageInfo.hasNext")?;
        anyhow::ensure!(
            !page_has_more || !page.is_empty(),
            "mailbox cursor query hasNext without returning rows"
        );
        has_more |= page_has_more;
        for item in page {
            raw_items.push((item, access.clone()));
        }
    }
    raw_items.sort_by(|(left, _), (right, _)| {
        left["item_key"]
            .as_str()
            .cmp(&right["item_key"].as_str())
            .then_with(|| left["_docID"].as_str().cmp(&right["_docID"].as_str()))
    });
    has_more |= raw_items.len() > MAILBOX_SWEEP_PAGE_SIZE;
    raw_items.truncate(MAILBOX_SWEEP_PAGE_SIZE);
    let mut report = MailboxSweepReport {
        scanned: 0,
        ..Default::default()
    };
    let now = Utc::now();
    let turn_started = read_clock();
    let mut last_processed_cursor = None;
    let mut stopped_early = false;
    for (raw_item, access) in raw_items {
        if report.scanned > 0
            && read_clock().duration_since(turn_started) >= MAILBOX_SWEEP_TIME_BUDGET
        {
            stopped_early = true;
            break;
        }
        let item_cursor = mailbox_item_cursor(&raw_item)?;
        let item_id = raw_item
            .get("_docID")
            .and_then(Value::as_str)
            .context("mailbox sweep row lacks physical _docID")?
            .to_owned();
        report.scanned += 1;
        last_processed_cursor = Some(item_cursor);
        let item = match serde_json::from_value::<MailboxItem>(raw_item) {
            Ok(item) => item,
            Err(error) => {
                report.skipped_errors += 1;
                tracing::warn!(%item_id, %error, "mailbox item decode failed; leaving item open");
                continue;
            }
        };
        anyhow::ensure!(
            access.actor_did().as_deref() == Some(item.target_agent_did.as_str()),
            "mailbox sweep selected a different Agent actor"
        );
        let Some(action) = item.parsed_action() else {
            report.skipped_unsupported += 1;
            tracing::warn!(
                item_id = %item.doc_id,
                action = %item.action,
                "leaving mailbox item with unsupported action open"
            );
            continue;
        };
        let satisfying = match action {
            // The request claim transaction owns authenticated reply consumption.
            MailboxAction::StartRequest => Ok(None),
            MailboxAction::WriteDocument => {
                domain_document_satisfying_item(node, &access, &item, close_collections).await
            }
            MailboxAction::Ack => Ok(None),
        };
        let satisfying = match satisfying {
            Ok(found) => found,
            Err(error) => {
                report.skipped_errors += 1;
                tracing::warn!(item_id = %item.doc_id, %error, "mailbox item close check failed; leaving item open");
                continue;
            }
        };
        if let Some(doc_id) = satisfying {
            match transition_open_item(&access, &item, MailboxStatus::Acted, Some(&doc_id)).await {
                Ok(true) => report.acted += 1,
                Ok(false) => {}
                Err(error) => {
                    report.skipped_errors += 1;
                    tracing::warn!(item_id = %item.doc_id, %error, "mailbox item acted transition failed; leaving item open");
                }
            }
            continue;
        }
        let deadline_due = item
            .deadline_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|deadline| deadline.with_timezone(&Utc) <= now);
        if deadline_due {
            match transition_open_item(&access, &item, MailboxStatus::Expired, None).await {
                Ok(true) => report.expired += 1,
                Ok(false) => {}
                Err(error) => {
                    report.skipped_errors += 1;
                    tracing::warn!(item_id = %item.doc_id, %error, "mailbox item expiry transition failed; leaving item open");
                }
            }
        }
    }
    let next_cursor = if stopped_early || has_more {
        last_processed_cursor
    } else {
        None
    };
    Ok(MailboxSweepPage {
        report,
        next_cursor,
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn mailbox_statuses_are_the_lean_mailbox_statuses() {
        gents_lean_vocab::families::mailbox_status_vocabulary::replay(&MailboxStatus::ALL);
    }

    #[test]
    fn mailbox_source_kinds_are_the_lean_mailbox_source_kinds() {
        gents_lean_vocab::families::mailbox_source_kind_vocabulary::replay(&MailboxSourceKind::ALL);
    }

    #[test]
    fn mailbox_status_terminal_matches_lean() {
        gents_lean_vocab::families::mailbox_status_terminal::replay(|i| {
            MailboxStatus::is_terminal(i.status)
        });
    }
}
