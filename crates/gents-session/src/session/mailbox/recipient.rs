use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_admission::{AgentRequestAdmissionKind, RuntimeInternalSourceKind};
use gents_protocol::row::AgentRequestRow;
use gents_store::config_client::ConfigAccess;

/// Lean `Identity.MailboxAccess.Admission`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Admission {
    Client,
    AutomatedTrigger,
    LocalControl,
    Other,
}

impl Admission {
    fn of(row: &AgentRequestRow) -> Self {
        let kind = row
            .admission_kind
            .as_deref()
            .and_then(|kind| AgentRequestAdmissionKind::try_from(kind).ok());
        let source = row
            .runtime_source_kind
            .as_deref()
            .and_then(|source| RuntimeInternalSourceKind::try_from(source).ok());
        match (kind, source) {
            (Some(AgentRequestAdmissionKind::Client), _) => Self::Client,
            (
                Some(AgentRequestAdmissionKind::RuntimeInternal),
                Some(RuntimeInternalSourceKind::AutomatedTrigger),
            ) => Self::AutomatedTrigger,
            (
                Some(AgentRequestAdmissionKind::RuntimeInternal),
                Some(RuntimeInternalSourceKind::LocalControl),
            ) => Self::LocalControl,
            _ => Self::Other,
        }
    }
}

/// Lean `Identity.MailboxAccess.Hop`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hop {
    pub(crate) admission: Admission,
    pub(crate) signer: String,
}

/// Lean `Identity.MailboxAccess.LineageRoot`.
enum LineageRoot<'a> {
    Signed(&'a str),
    AutomatedTrigger,
    Other,
}

/// Lean `Identity.MailboxAccess.lineageRoot`: the first admission past the
/// filing request's continuations.
fn lineage_root(lineage: &[Hop]) -> LineageRoot<'_> {
    match lineage
        .iter()
        .find(|hop| hop.admission != Admission::LocalControl)
    {
        Some(Hop {
            admission: Admission::Client,
            signer,
        }) => LineageRoot::Signed(signer),
        Some(Hop {
            admission: Admission::AutomatedTrigger,
            ..
        }) => LineageRoot::AutomatedTrigger,
        _ => LineageRoot::Other,
    }
}

/// Lean `Identity.MailboxAccess.filingRecipient`: the filing request's
/// admitted signer; for a continuation, the signer of its lineage's root; for
/// a run a trigger started, the Node's owner; else no one. `lineage` holds the
/// filing request's admission, then its parents'.
pub(crate) fn filing_recipient(
    claimed_signer: Option<&str>,
    lineage: &[Hop],
    node_owner: Option<&str>,
) -> Option<String> {
    let continues = lineage
        .first()
        .is_some_and(|hop| hop.admission == Admission::LocalControl);
    match (claimed_signer, lineage_root(lineage)) {
        (Some(signer), _) => Some(signer.to_owned()),
        (None, LineageRoot::AutomatedTrigger) => node_owner.map(str::to_owned),
        (None, LineageRoot::Signed(signer)) if continues => Some(signer.to_owned()),
        (None, _) => None,
    }
}

/// Set-invariant unique-element extractor (`Identity.TenantMailbox.uniqueDid`):
/// returns `Some(d)` iff `dids` is non-empty and every element equals `d`;
/// returns `None` for empty or ambiguous (>=2 distinct) sets with zero
/// lexicographic key-grinding bias.
fn unique_did(dids: &[String]) -> Option<String> {
    let first = dids.first()?;
    if dids.iter().all(|candidate| candidate == first) {
        Some(first.clone())
    } else {
        None
    }
}

/// Multi-tenant mailbox recipient resolution
/// (`Identity.TenantMailbox.resolveMailboxRecipientFromAcp` & `filingRecipient`):
/// - Refuses when `!tenant_active`.
/// - For human-signed sessions, delivers to `human_signer`.
/// - For `.automatedTrigger`, delivers to the unique designated
///   `tenants#mailbox_recipient`, or else the unique sole `tenants#tenant_owner`;
///   fails closed (`None`) if ambiguous or empty.
pub fn resolve_tenant_mailbox_recipient(
    tenant_active: bool,
    designated_recipients: &[String],
    tenant_owners: &[String],
    human_signer: Option<&str>,
) -> Option<String> {
    if !tenant_active {
        return None;
    }
    if let Some(signer) = human_signer {
        return Some(signer.to_owned());
    }
    if !designated_recipients.is_empty() {
        unique_did(designated_recipients)
    } else {
        unique_did(tenant_owners)
    }
}

async fn automated_trigger_owner(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    let tier = gents_store::identity::resolve_agent_tier(node, node_did, agent_did).await?;
    if let Some(tenant_id) = tier.tenant_id.as_deref() {
        let (active, designated, owners) =
            gents_store::identity::observe_tenant_mailbox_candidates(
                node, node_did, tenant_id, access,
            )
            .await?;
        Ok(resolve_tenant_mailbox_recipient(
            active,
            &designated,
            &owners,
            None,
        ))
    } else if tier.is_tenant_bounded() {
        Ok(None)
    } else {
        node_owner(node, node_did).await
    }
}

/// The recipient of an item the claimed `request` files.
pub(crate) async fn observed_recipient(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    request: &gents_loop::tool::ToolRequestContext,
) -> Result<Option<String>> {
    if let Some(admitted) = &request.admitted_client {
        anyhow::ensure!(
            admitted.request_doc_id == request.request_doc_id,
            "mailbox request provenance does not match the claimed request"
        );
        return Ok(filing_recipient(Some(&admitted.signer_did), &[], None));
    }
    let lineage = lineage(access, &request.request_doc_id).await?;
    let owner = match lineage_root(&lineage) {
        LineageRoot::AutomatedTrigger => {
            automated_trigger_owner(node, access, &request.node_did, &request.agent_did).await?
        }
        LineageRoot::Signed(_) | LineageRoot::Other => None,
    };
    Ok(filing_recipient(None, &lineage, owner.as_deref()))
}

/// The recipient of an item filed on behalf of `request_doc_id` outside a
/// live foreground `ToolRequestContext` (for example, a backgrounded MCP task
/// entering `input_required`), evaluated solely through
/// `Identity.MailboxAccess.filingRecipient`.
pub(crate) async fn observed_recipient_for_request_doc(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    request_doc_id: &str,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    let lineage = lineage(access, request_doc_id).await?;
    let claimed_signer = match lineage.first() {
        Some(Hop {
            admission: Admission::Client,
            signer,
        }) if !signer.is_empty() => Some(signer.as_str()),
        _ => None,
    };
    let owner = match (claimed_signer, lineage_root(&lineage)) {
        (None, LineageRoot::AutomatedTrigger) => {
            automated_trigger_owner(node, access, node_did, agent_did).await?
        }
        _ => None,
    };
    Ok(filing_recipient(claimed_signer, &lineage, owner.as_deref()))
}

/// The filing request's admission, then each parent's while the request
/// before it is a continuation: through its stored parent link, and only when
/// its signed source request is that parent; a parent it does not name reads
/// as `Other`.
async fn lineage(access: &ConfigAccess, request_doc_id: &str) -> Result<Vec<Hop>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let mut lineage = Vec::new();
    let mut seen = rapidhash::RapidHashSet::default();
    let mut next = Some((request_doc_id.to_owned(), None::<Option<String>>));
    while let Some((doc_id, named_source)) = next.take() {
        if !seen.insert(doc_id.clone()) {
            break;
        }
        let query = Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_ID)
                .field(fields::ADMISSION_KIND)
                .field(fields::ADMISSION_SIGNER_DID)
                .field(fields::RUNTIME_SOURCE_KIND)
                .field(fields::RUNTIME_SOURCE_REQUEST_ID)
                .field(fields::CAUSED_BY_PARENT_REQUEST_DOC_ID),
        )
        .filter(Filter::eq(fields::DOC_ID, &doc_id))
        .limit(1)
        .render();
        let response = access.read(&query).await?;
        let Some(row) = response.pointer("/data/AgentRequest/0") else {
            break;
        };
        let row: AgentRequestRow =
            serde_json::from_value(row.clone()).context("decode filing request lineage")?;
        let named = named_source.is_none_or(|source| source.as_deref() == Some(&row.request_id));
        let admission = match named {
            true => Admission::of(&row),
            false => Admission::Other,
        };
        lineage.push(Hop {
            admission,
            signer: row.admission_signer_did.clone().unwrap_or_default(),
        });
        if admission == Admission::LocalControl {
            next = row
                .caused_by_parent_request_doc_id
                .map(|parent| (parent, Some(row.runtime_source_request_id.clone())));
        }
    }
    Ok(lineage)
}

/// The Node document's native owner, as the runtime reading its own Node
/// observes it.
pub async fn resolve_node_owner(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
) -> Result<Option<String>> {
    node_owner(node, node_did).await
}

async fn node_owner(node: &Arc<EmbeddedNode>, node_did: &str) -> Result<Option<String>> {
    let runtime = identity::Did::new(node_did)?;
    ConfigAccess::transact_local_readonly(node, Some(runtime), "mailbox.node_owner", |txn| {
        Box::pin(async move {
            let Some((doc_id, _)) = gents_documents::read_desired_state_record_in_txn(
                txn,
                gents_store::collection::Collection::Node,
                node_did,
                node_did,
            )
            .await?
            else {
                return Ok::<_, anyhow::Error>(None);
            };
            let owners = txn
                .document_owners("Node", std::slice::from_ref(&doc_id))
                .await?;
            Ok(owners
                .into_iter()
                .find(|observed| observed.doc_id == doc_id && observed.visible)
                .and_then(|observed| observed.owner)
                .map(|owner| owner.as_str().to_owned()))
        })
    })
    .await
}

#[cfg(test)]
mod conformance {
    use super::{filing_recipient, resolve_tenant_mailbox_recipient, Admission, Hop};

    #[test]
    fn filing_recipient_matches_lean() {
        gents_lean_vocab::families::mailbox_access_filing::replay::<Admission>(|input| {
            let lineage: Vec<Hop> = input
                .lineage
                .iter()
                .map(|hop| Hop {
                    admission: hop.admission,
                    signer: hop.signer.clone(),
                })
                .collect();
            filing_recipient(
                input.claimed_signer.as_deref(),
                &lineage,
                input.node_owner.as_deref(),
            )
        });
    }

    #[test]
    fn tenant_mailbox_recipient_resolution_matches_lean() {
        use gents_lean_vocab::families::multi_tenant_mailbox_recipient_resolution as fam;
        fam::replay(|input: &fam::RecipientInput| {
            resolve_tenant_mailbox_recipient(
                input.tenant_active,
                &input.designated_recipients,
                &input.tenant_owners,
                input.human_signer.as_deref(),
            )
        });
    }
}
