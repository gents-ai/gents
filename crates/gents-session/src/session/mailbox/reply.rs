use super::{MailboxAnswerScope, MailboxItem, MailboxStatus};
use anyhow::{ensure, Context, Result};
use gents_documents::mailbox_write_decl::{MailboxAction, MailboxKind};
use gents_protocol::row::AgentRequest;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::{rows, single_mutation_document};

pub(crate) async fn claim_reply_in_txn(
    txn: &ConfigApplyTxn<'_>,
    request: &AgentRequest,
    now: &str,
) -> Result<()> {
    if request.execution_origin.as_deref() != Some("interactive") {
        return Ok(());
    }
    let Some(source) = request.caused_by_source_doc_id.as_deref() else {
        return Ok(());
    };
    let query = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(super::MAILBOX_FIELDS))
            .filter(Filter::eq(fields::DOC_ID, source))
            .render()
    };
    let response = txn.run_local_response(&query).await?;
    let items = rows::<MailboxItem>(&response, gents_protocol::row::MAILBOX_COLLECTION)?;
    let Some(item) = items.first() else {
        return Ok(());
    };
    if item.parsed_action() != Some(MailboxAction::StartRequest) {
        return Ok(());
    }
    let query = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .filter(Filter::eq(fields::DOC_ID, &request.doc_id))
        .render()
    };
    let response = txn.run_local_response(&query).await?;
    let records = rows::<gents_protocol::row::AgentRequestRow>(&response, "AgentRequest")?;
    let record = records
        .into_iter()
        .next()
        .context("mailbox reply request disappeared")?;
    let signer_did = record.admission_signer_did.clone().unwrap_or_default();
    let authenticated = record.admission_signer_did.is_some()
        && gents_store::identity::request_receipt::verify_request_receipt_signature(&record)
            .is_ok();
    let replay = item.parsed_status() == Some(MailboxStatus::Acted)
        && item.resolved_doc_id.as_deref() == Some(request.doc_id.as_str());
    let mailbox_authorized = if authenticated && !replay {
        let subject = identity::Did::new(&signer_did)?;
        txn.actor_holds_document_permission(
            &subject,
            gents_protocol::row::MAILBOX_COLLECTION,
            std::slice::from_ref(&item.doc_id),
            defra_node::DocumentAccessMode::Named {
                permission: "update".into(),
                node_permission: acp::nac::NodePermission::DocumentUpdate,
            },
        )
        .await?
    } else {
        false
    };
    let needs_grant = item.parsed_answer_scope() == MailboxAnswerScope::SessionRepliers
        && signer_did != item.requester_did;
    let active_grant = if authenticated && !replay && needs_grant {
        let session_id = item.session_id.as_deref().unwrap_or_default();
        !session_id.is_empty()
            && super::session_replier_is_active_in_txn(
                txn,
                &item.target_node_did,
                session_id,
                &signer_did,
            )
            .await?
    } else {
        false
    };
    let reply_authorized = reply_authority(item, &signer_did, mailbox_authorized, active_grant);
    let signed_request = AgentRequest::try_from(record)?;
    let now_time = chrono::Utc::now();
    let deadline_valid = match item.deadline_at.as_deref() {
        None => true,
        Some(deadline) => {
            chrono::DateTime::parse_from_rfc3339(deadline).is_ok_and(|deadline| deadline > now_time)
        }
    };
    let post = validate_reply_claim(
        item,
        &signed_request,
        authenticated,
        &signer_did,
        reply_authorized,
        deadline_valid,
    )
    .map_err(
        |error| crate::request::lifecycle::ClaimAdmissionError::MailboxReplyRejected {
            item_id: item.doc_id.clone(),
            reason: error.to_string(),
        },
    )?;
    ensure!(
        signed_request.node_did == request.node_did
            && signed_request.requester_did == request.requester_did
            && signed_request.agent_did == request.agent_did
            && signed_request.session_id == request.session_id,
        "mailbox reply changed during admission"
    );
    if !post.consumes {
        return Ok(());
    }
    let mutation = {
        use gents_protocol::document_query::{
            fields::mailbox_item as fields, Filter, Input, Update,
        };
        Update::matching(
            Filter::eq(fields::DOC_ID, &item.doc_id).and(Filter::eq(fields::STATUS, "open")),
            Input::new()
                .set(fields::STATUS, post.status.as_str())
                .set(fields::RESOLVED_DOC_ID, &post.resolved_doc_id)
                .set(fields::RESOLVED_AT, now)
                .set(fields::UPDATED_AT, now)
                .set_optional(fields::RESPONDED_BY, post.responded_by.as_deref()),
        )
        .render()
    };
    let response = txn.run_local_response(&mutation).await?;
    ensure!(
        single_mutation_document(&response, "update_MailboxItem")?.is_some(),
        "mailbox reply claim did not consume an open item"
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReplyClaimPost {
    pub(super) status: MailboxStatus,
    pub(super) resolved_doc_id: String,
    pub(super) responded_by: Option<String>,
    pub(super) consumes: bool,
}

pub(super) fn reply_authority(
    item: &MailboxItem,
    signer: &str,
    mailbox_update: bool,
    active_grant: bool,
) -> bool {
    if signer == item.requester_did {
        mailbox_update
    } else {
        item.parsed_answer_scope() == MailboxAnswerScope::SessionRepliers && active_grant
    }
}

pub(super) fn validate_reply_claim(
    item: &MailboxItem,
    request: &AgentRequest,
    authenticated: bool,
    signer_did: &str,
    reply_authorized: bool,
    deadline_valid: bool,
) -> Result<ReplyClaimPost> {
    ensure!(
        item.parsed_action() == Some(MailboxAction::StartRequest),
        "mailbox item does not accept a request reply"
    );
    ensure!(authenticated, "mailbox reply is not authenticated");
    ensure!(!signer_did.is_empty(), "mailbox reply has no signer");
    ensure!(
        !item.requester_did.is_empty(),
        "mailbox reply item requester is missing"
    );
    let replay = item.parsed_status() == Some(MailboxStatus::Acted)
        && item.resolved_doc_id.as_deref() == Some(request.doc_id.as_str());
    let scope = item.parsed_answer_scope();
    let requester_matches = !item.requester_did.is_empty() && item.requester_did == signer_did;
    let allowed = reply_authorized
        && match scope {
            MailboxAnswerScope::RequesterOnly => requester_matches,
            MailboxAnswerScope::SessionRepliers => true,
        };
    if !replay && !allowed {
        if scope == MailboxAnswerScope::RequesterOnly && !requester_matches {
            anyhow::bail!("mailbox reply is limited to the original requester");
        }
        anyhow::bail!("mailbox reply signer is not permitted to answer this item");
    }
    ensure!(
        request.execution_origin.as_deref() == Some("interactive"),
        "mailbox reply must be interactive"
    );
    ensure!(
        deadline_valid
            || (item.parsed_status() == Some(MailboxStatus::Acted)
                && item.resolved_doc_id.as_deref() == Some(request.doc_id.as_str())),
        "mailbox reply deadline has expired"
    );
    ensure!(
        !request.doc_id.is_empty(),
        "mailbox reply is missing its request document ID"
    );
    ensure!(
        request
            .requester_did
            .as_deref()
            .is_some_and(|did| !did.is_empty()),
        "mailbox reply session requester is missing"
    );
    ensure!(
        !request.node_did.is_empty() && request.node_did == item.target_node_did,
        "mailbox reply target node does not match"
    );
    ensure!(
        !item.target_agent_did.is_empty() && request.agent_did == item.target_agent_did,
        "mailbox reply target agent does not match"
    );
    ensure!(
        item.session_id
            .as_ref()
            .is_none_or(|session| session == &request.session_id),
        "mailbox reply session does not match"
    );
    ensure!(
        !item.doc_id.is_empty()
            && request.caused_by_source_doc_id.as_deref() == Some(item.doc_id.as_str()),
        "mailbox reply source does not match"
    );
    ensure!(
        match item.parsed_status() {
            Some(MailboxStatus::Open) => true,
            Some(MailboxStatus::Acted) =>
                item.resolved_doc_id.as_deref() == Some(request.doc_id.as_str()),
            _ => false,
        },
        "mailbox item is closed or was consumed by another request"
    );
    if item.parsed_status() == Some(MailboxStatus::Acted) {
        return Ok(ReplyClaimPost {
            status: MailboxStatus::Acted,
            resolved_doc_id: item.resolved_doc_id.clone().unwrap_or_default(),
            responded_by: item.responded_by.clone(),
            consumes: false,
        });
    }
    let modern_question = item.kind == MailboxKind::Ask.as_str()
        && item
            .payload
            .as_deref()
            .is_some_and(gents_protocol::mailbox_question::question_requires_reply_receipt);
    ensure!(
        !modern_question || request.input.question_reply.is_some(),
        "this question requires a source-bound answer; update the client before replying"
    );
    if let Some(evidence) = &request.input.question_reply {
        ensure!(
            item.kind == MailboxKind::Ask.as_str(),
            "reply evidence does not belong to a question"
        );
        ensure!(
            request.input.captured_context.is_empty() && request.input.attachments.is_empty(),
            "a question answer cannot include unrelated captures or attachments"
        );
        evidence.validate_for(
            &item.doc_id,
            &item.title,
            item.summary.as_deref(),
            item.payload
                .as_deref()
                .context("question payload is unavailable")?,
            item.request_id.as_deref(),
            &request.content,
        )?;
    }
    Ok(ReplyClaimPost {
        status: MailboxStatus::Acted,
        resolved_doc_id: request.doc_id.clone(),
        responded_by: Some(signer_did.to_owned()),
        consumes: true,
    })
}
