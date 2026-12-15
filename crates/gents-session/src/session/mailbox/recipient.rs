use std::sync::Arc;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use gents_store::config_client::ConfigAccess;

use crate::session::question::addressee;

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

/// The recipient of an item the claimed `request` files.
pub(crate) async fn observed_recipient(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    request: &gents_loop::tool::ToolRequestContext,
) -> Result<Option<String>> {
    crate::session::question::addressee(node, access, request).await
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
    let lineage = addressee::lineage(access, request_doc_id).await?;
    let claimed_signer = match lineage.first() {
        Some(addressee::Hop {
            admission: addressee::Admission::Client,
            signer,
        }) if !signer.is_empty() => Some(signer.as_str()),
        _ => None,
    };
    let owner = match (claimed_signer, addressee::lineage_root(&lineage)) {
        (None, addressee::LineageRoot::AutomatedTrigger) => {
            addressee::automated_trigger_owner(node, access, node_did, agent_did).await?
        }
        _ => None,
    };
    Ok(addressee::filing_recipient(
        claimed_signer,
        &lineage,
        owner.as_deref(),
    ))
}

/// The Node document's native owner, as the runtime reading its own Node
/// observes it.
pub async fn resolve_node_owner(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
) -> Result<Option<String>> {
    addressee::node_owner(node, node_did).await
}

#[cfg(test)]
mod conformance {
    use super::resolve_tenant_mailbox_recipient;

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
