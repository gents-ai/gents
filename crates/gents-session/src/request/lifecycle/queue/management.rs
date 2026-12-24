use super::intake::pending_in_txn;
use super::*;
use crate::request::lifecycle::{RequestIdentity, RequestSigner, RequestSpec, WorkspaceLineage};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose,
};
use gents_protocol::request_input::{QueueDelivery, QueuePosition};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use serde::{Deserialize, Serialize};

pub const REPLACED_REASON: &str = "pending message replaced";
pub const REMOVED_REASON: &str = "Pending message removed by its author";

pub use gents_protocol::session_input_edit::{
    PendingMessageEdit, PendingQueueEdit, PendingQueueReceipt,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PendingQueueSnapshot {
    pub entries: Vec<PendingQueueEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PendingQueueEntry {
    pub request_doc_id: String,
    pub request_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_skill_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captured_context: Vec<gents_protocol::request_input::CapturedContext>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<gents_protocol::request_input::AttachmentReference>,
    pub editable: bool,
    pub steerable: bool,
    pub edit_group: Option<String>,
}

pub async fn pending_user_queue(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: &str,
) -> Result<PendingQueueSnapshot> {
    Ok(
        pending_user_queue_projection(access, node_did, session_id, requester_did, &[])
            .await?
            .pending,
    )
}

pub struct PendingQueueProjection {
    pub pending: PendingQueueSnapshot,
    pub arrival_order: Vec<String>,
}

/// Pending controls and receipt-validated arrival order share one read snapshot.
/// Arrival evidence includes requests a concurrent claim already took out of
/// the pending listing; their earlier client observations still need ordering.
pub async fn pending_user_queue_projection(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: &str,
    observed_doc_ids: &[String],
) -> Result<PendingQueueProjection> {
    access
        .transact_readonly("queue.pending_user_snapshot", |txn| {
            Box::pin(async move {
                let rows = pending_in_txn(txn, node_did, session_id).await?;
                let entries = rows
                    .into_iter()
                    .map(|row| {
                        let can_edit = editable(&row, requester_did);
                        let edit_group = can_edit
                            .then(|| {
                                serde_json::to_string(&(
                                    &row.agent_did,
                                    &row.workspace_id,
                                    &row.workspace_owner_node_did,
                                    &row.workspace_authority,
                                    &row.workspace_seal_hash,
                                    row.input.as_ref().map(|input| {
                                        (
                                            &input.cwd,
                                            &input.selected_skill_ids,
                                            input.queue.as_ref().map(|queue| queue.delivery),
                                        )
                                    }),
                                ))
                            })
                            .transpose()?;
                        Ok(PendingQueueEntry {
                            request_doc_id: row
                                .doc_id
                                .context("pending row lacks physical identity")?,
                            request_id: row.request_id,
                            content: if row.requester_did.as_deref() == Some(requester_did) {
                                row.content.unwrap_or_default()
                            } else {
                                String::new()
                            },
                            selected_skill_ids: if row.requester_did.as_deref()
                                == Some(requester_did)
                            {
                                row.input
                                    .as_ref()
                                    .map(|input| input.selected_skill_ids.clone())
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                            captured_context: if row.requester_did.as_deref() == Some(requester_did)
                            {
                                row.input
                                    .as_ref()
                                    .map(|input| input.captured_context.clone())
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                            attachments: if row.requester_did.as_deref() == Some(requester_did) {
                                row.input
                                    .as_ref()
                                    .map(|input| input.attachments.clone())
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                            editable: can_edit,
                            steerable: can_edit
                                && row
                                    .input
                                    .as_ref()
                                    .and_then(|input| input.queue.as_ref())
                                    .is_some_and(|queue| queue.delivery == QueueDelivery::Queue),
                            edit_group,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let arrival_order = crate::request::lifecycle::arrival_order::visible_arrivals(
                    txn,
                    observed_doc_ids,
                )
                .await?;
                Ok(PendingQueueProjection {
                    pending: PendingQueueSnapshot { entries },
                    arrival_order,
                })
            })
        })
        .await
}

fn authored_queued_row(row: &AgentRequestRow, requester: &str) -> bool {
    row.requester_did.as_deref() == Some(requester)
        && (row.admission_kind.as_deref() == Some("client")
            || row.admission_signer_did.as_deref() == Some(requester))
        && gents_store::identity::request_receipt::verify_request_receipt_signature(row).is_ok()
        && row.execution_generation.is_none()
        && row.execution_origin.as_deref() == Some("interactive")
        && row.retry_parent_request.is_none()
        && row.caused_by_trigger_id.is_none()
        && row.caused_by_source_doc_id.is_none()
        && row.caused_by_parent_tool_call_doc_id.is_none()
        && row.input.as_ref().is_some_and(|input| {
            input.goal_continuation.is_none()
                && input.queue.as_ref().is_some_and(|queue| {
                    queue.source == QueueSource::User
                        && queue.policy == QueuePolicy::Append
                        && queue.key.is_none()
                        && queue.interrupted_request_id.is_none()
                })
        })
}

fn editable_author(row: &AgentRequestRow, requester: &str) -> bool {
    authored_queued_row(row, requester)
        && matches!(
            crate::request::lifecycle::parse_valid_until(
                row.valid_until.as_deref(),
                chrono::Utc::now()
            ),
            crate::request::lifecycle::TtlOutcome::NotSet
                | crate::request::lifecycle::TtlOutcome::Live(_)
        )
}

fn editable(row: &AgentRequestRow, requester: &str) -> bool {
    editable_author(row, requester) && row.lifecycle_state == Some(RequestLifecycleState::Pending)
}

/// A removal whose selected messages are already interrupted by removal has
/// reached its postcondition. It names no replacement, so the terminal rows
/// are the only available evidence; another matching command must not turn
/// that completed removal into a queue-conflict error.
pub async fn pending_removal_completed_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: &str,
    edit: &PendingQueueEdit,
) -> Result<bool> {
    if !edit.messages.is_empty() || edit.selected_request_doc_ids.is_empty() {
        return Ok(false);
    }
    let mut selected = rapidhash::RapidHashSet::default();
    if edit
        .selected_request_doc_ids
        .iter()
        .any(|id| !selected.insert(id.as_str()))
        || edit
            .selected_request_doc_ids
            .iter()
            .any(|id| !edit.expected_request_doc_ids.contains(id))
    {
        return Ok(false);
    }
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
        };
        Query::select(
            Selection::owned(gents_protocol::request_admission::SIGNED_REQUEST_FIELDS)
                .field(fields::FAILURE_REASON),
        )
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .filter(Filter::eq(fields::SESSION_ID, session_id))
        .filter(filed_under_session(node_did, session_id))
        .filter(Filter::any_of(
            fields::DOC_ID,
            edit.selected_request_doc_ids.iter().map(String::as_str),
        ))
        .render()
    };
    let response = txn.run(&rendered).await?;
    let rows = crate::views::requests::decode_request_rows(
        response["data"]["AgentRequest"].clone(),
        |_| None,
    )
    .context("decode removed session requests")?;
    if rows.len() != selected.len() {
        return Ok(false);
    }
    Ok(rows.iter().all(|row| {
        row.doc_id
            .as_deref()
            .is_some_and(|id| selected.contains(id))
            && authored_queued_row(row, requester_did)
            && row.lifecycle_state == Some(RequestLifecycleState::Interrupted)
            && row.failure_reason.as_deref() == Some(REMOVED_REASON)
    }))
}

fn selected_group<'a>(
    rows: &'a [AgentRequestRow],
    edit: &PendingQueueEdit,
    requester: &str,
) -> Result<&'a [AgentRequestRow]> {
    let ids = rows
        .iter()
        .map(|row| row.doc_id.clone().unwrap_or_default())
        .collect::<Vec<_>>();
    anyhow::ensure!(
        ids == edit.expected_request_doc_ids,
        "The message queue changed. Refresh it and try again."
    );
    anyhow::ensure!(
        !edit.selected_request_doc_ids.is_empty(),
        "Select a pending message first."
    );
    let count = edit.selected_request_doc_ids.len();
    let start = ids
        .windows(count)
        .position(|group| group == edit.selected_request_doc_ids)
        .context("Selected messages are no longer adjacent in the queue.")?;
    let selected = &rows[start..start + count];
    anyhow::ensure!(
        selected.iter().all(|row| editable(row, requester)),
        "A selected message has started or cannot be edited by this user."
    );
    let first = &selected[0];
    anyhow::ensure!(
        selected.iter().all(|row| row.agent_did == first.agent_did
            && row.workspace_id == first.workspace_id
            && row.workspace_authority == first.workspace_authority
            && row.workspace_owner_node_did == first.workspace_owner_node_did
            && row.workspace_seal_hash == first.workspace_seal_hash
            && row
                .input
                .as_ref()
                .map(|input| (&input.cwd, &input.selected_skill_ids))
                == first
                    .input
                    .as_ref()
                    .map(|input| (&input.cwd, &input.selected_skill_ids))),
        "Messages with different execution settings cannot be reordered together."
    );
    anyhow::ensure!(
        edit.messages.is_empty() || edit.messages.len() == count,
        "Replacement must preserve the selected message count."
    );
    let mut sources = rapidhash::RapidHashSet::default();
    for message in &edit.messages {
        anyhow::ensure!(
            edit.selected_request_doc_ids
                .contains(&message.request_doc_id)
                && sources.insert(message.request_doc_id.as_str()),
            "Replacement messages must name each selected message once."
        );
        anyhow::ensure!(
            message.authored_input.as_ref().map_or_else(
                || selected
                    .iter()
                    .find(|row| row.doc_id.as_deref() == Some(message.request_doc_id.as_str()))
                    .and_then(|row| row.input.as_ref())
                    .is_some_and(|input| input.has_authored_input(&message.content)),
                |input| input.has_authored_input(&message.content),
            ),
            "A message cannot be empty. Remove it instead."
        );
    }
    Ok(selected)
}

pub(super) fn replacement_delivery_allowed(before: QueueDelivery, after: QueueDelivery) -> bool {
    before == after || (before == QueueDelivery::Queue && after == QueueDelivery::Steer)
}

struct ReplacementIdentity<'a> {
    node_did: &'a str,
    session_id: &'a str,
    requester_did: &'a str,
    request_id: String,
    created_at: String,
    delivery: QueueDelivery,
}

fn replacement_spec(
    selected: &[AgentRequestRow],
    slot: &AgentRequestRow,
    message: &PendingMessageEdit,
    admission: AgentRequestAdmissionRecord,
    identity: ReplacementIdentity<'_>,
) -> Result<RequestSpec> {
    let ReplacementIdentity {
        node_did,
        session_id,
        requester_did,
        request_id,
        created_at,
        delivery,
    } = identity;
    let source = selected
        .iter()
        .find(|row| row.doc_id.as_deref() == Some(message.request_doc_id.as_str()))
        .unwrap();
    let mut input = source.input.clone().unwrap_or_default().reissued(
        source
            .doc_id
            .as_deref()
            .context("selected message has no physical identity")?,
    );
    input.initial_title = None;
    let slot_id = slot
        .doc_id
        .clone()
        .context("selected slot has no identity")?;
    let old_queue = slot
        .input
        .as_ref()
        .and_then(|input| input.queue.as_ref())
        .context("selected slot has no queue input")?;
    let queue = input
        .queue
        .as_mut()
        .context("selected message has no queue input")?;
    anyhow::ensure!(
        replacement_delivery_allowed(old_queue.delivery, delivery),
        "Steering input cannot be changed back to queued delivery."
    );
    queue.delivery = delivery;
    queue.position = Some(QueuePosition {
        slot_request_doc_id: old_queue
            .position
            .as_ref()
            .map(|position| position.slot_request_doc_id.clone())
            .unwrap_or_else(|| slot_id.clone()),
        replaces_request_doc_id: slot_id,
    });
    if let Some(authored) = &message.authored_input {
        input = input.edited(
            authored,
            source
                .doc_id
                .as_deref()
                .context("selected message has no physical identity")?,
            input
                .queue
                .clone()
                .context("selected message has no queue input")?,
        );
    }
    let mut spec = RequestSpec::new(
        RequestPurpose::Normal,
        RequestIdentity {
            requester_did: Some(requester_did.to_owned()),
            request_id,
            node_did: node_did.to_owned(),
            agent_did: source.agent_did.clone().context("message has no agent")?,
            session_id: session_id.to_owned(),
            content: message.content.trim().to_owned(),
            execution_origin: ExecutionOrigin::Interactive,
            created_at,
        },
        admission,
    );
    spec.input = input;
    spec.valid_until = source.valid_until.clone();
    spec.workspace = Some(WorkspaceLineage {
        workspace_id: source.workspace_id.clone(),
        workspace_owner_node_did: source.workspace_owner_node_did.clone(),
        workspace_authority: source.workspace_authority.clone(),
        workspace_seal_hash: source.workspace_seal_hash.clone(),
    });
    Ok(spec)
}

/// The session whose pending queue an edit rewrites, and the requester whose
/// messages it selects.
pub(super) struct PendingEditActor<'a> {
    pub(super) node_did: &'a str,
    pub(super) session_id: &'a str,
    pub(super) requester_did: &'a str,
}

pub async fn prepare_pending_user_edit(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    admission: AgentRequestAdmissionRecord,
    node_did: &str,
    session_id: &str,
    requester_did: &str,
    edit: &PendingQueueEdit,
) -> Result<Vec<AgentRequestCreate>> {
    prepare_pending_user_edit_with_deliveries(
        access,
        signer,
        admission,
        PendingEditActor {
            node_did,
            session_id,
            requester_did,
        },
        edit,
        None,
        None,
    )
    .await
}

pub(super) async fn prepare_pending_user_edit_with_deliveries(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    admission: AgentRequestAdmissionRecord,
    actor: PendingEditActor<'_>,
    edit: &PendingQueueEdit,
    deliveries: Option<&[QueueDelivery]>,
    first_request_id: Option<&str>,
) -> Result<Vec<AgentRequestCreate>> {
    let PendingEditActor {
        node_did,
        session_id,
        requester_did,
    } = actor;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(signer.did()) && admission.signer_did == signer.did(),
        "Pending edit signer must match the authenticated caller."
    );
    anyhow::ensure!(
        deliveries.is_none_or(|values| values.len() == edit.messages.len()),
        "Replacement delivery count changed."
    );
    let (rows, removal_completed) = access
        .transact_readonly("queue.read_pending_edit", |txn| {
            Box::pin(async move {
                let rows = pending_in_txn(txn, node_did, session_id).await?;
                let removal_completed = pending_removal_completed_in_txn(
                    txn,
                    node_did,
                    session_id,
                    requester_did,
                    edit,
                )
                .await?;
                Ok::<_, anyhow::Error>((rows, removal_completed))
            })
        })
        .await?;
    if removal_completed {
        return Ok(Vec::new());
    }
    let selected = selected_group(&rows, edit, requester_did)?;
    let mut creates = Vec::new();
    for (index, (slot, message)) in selected.iter().zip(&edit.messages).enumerate() {
        let delivery = match deliveries {
            Some(values) => values[index],
            None => {
                selected
                    .iter()
                    .find(|row| row.doc_id.as_deref() == Some(message.request_doc_id.as_str()))
                    .and_then(|row| row.input.as_ref())
                    .and_then(|input| input.queue.as_ref())
                    .context("Selected message has no queue input.")?
                    .delivery
            }
        };
        let spec = replacement_spec(
            selected,
            slot,
            message,
            admission.clone(),
            ReplacementIdentity {
                node_did,
                session_id,
                requester_did,
                request_id: (index == 0)
                    .then_some(first_request_id)
                    .flatten()
                    .map(str::to_owned)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                delivery,
            },
        )?;
        let create = crate::request::lifecycle::materialize::build_request(spec)?;
        creates.push(
            access
                .transact_readonly("queue.edit.bind_targets", |txn| {
                    let create = create.clone();
                    Box::pin(async move {
                        crate::request::lifecycle::client::build_signed_edit_request_in_txn(
                            txn,
                            create,
                            RequestSigner::Identity(signer),
                        )
                        .await
                    })
                })
                .await?,
        );
    }
    Ok(creates)
}

pub struct ValidatedPendingEdit {
    node_did: String,
    selected: Vec<AgentRequestRow>,
    creates: Vec<AgentRequestCreate>,
}

#[cfg(test)]
mod input_reissuance_tests {
    use super::*;

    #[test]
    fn generated_edits_keep_the_execution_directory() {
        gents_lean_vocab::families::request_input_contracts_edit_directory::replay(|case| {
            let source: RequestInput = gents_lean_vocab::production_request_input(&case.input);
            let authored: RequestInput =
                gents_lean_vocab::production_request_input(&case.edit_authored_input);
            let authored = gents_protocol::request_input::AuthoredRequestInput {
                selected_skill_ids: authored.selected_skill_ids,
                captured_context: authored.captured_context,
                attachments: authored.attachments,
            };
            let queue: RequestQueue = gents_lean_vocab::family::recode(&case.edit_queue);
            let mut changed_directory = source.clone();
            changed_directory.cwd = Some("/gents-edit-different".into());
            gents_lean_vocab::families::request_input_contracts_edit_directory::EditDirectory {
                edit_directory_same: super::super::position::same_execution_directory(
                    &source,
                    &source.edited(&authored, "physical:parent", queue),
                ),
                edit_directory_changed: super::super::position::same_execution_directory(
                    &source,
                    &changed_directory,
                ),
            }
        });
    }

    #[nuclei::test]
    async fn generated_replacements_keep_reordered_messages_goal_and_captures() {
        let temp = tempfile::tempdir().unwrap();
        let signer =
            gents_store::identity::KeyIdentity::load_or_create(temp.path().join("node.key"), None)
                .unwrap();
        for case in gents_lean_vocab::families::request_input_contracts_replacement::cases() {
            let mut input: RequestInput =
                gents_lean_vocab::production_request_input(&case.input.input);
            input.queue = Some(RequestQueue {
                source: QueueSource::User,
                policy: QueuePolicy::Append,
                delivery: QueueDelivery::Queue,
                position: None,
                key: None,
                queued_after_request_id: Some("active".into()),
                interrupted_request_id: None,
                background_completion_wake_version: None,
            });
            let source = AgentRequestRow {
                doc_id: Some(case.input.reissued_source_doc_id.clone()),
                request_id: "source-message".into(),
                agent_did: Some("coding".into()),
                input: Some(input.clone()),
                ..Default::default()
            };
            let slot = AgentRequestRow {
                doc_id: Some("physical:different-slot".into()),
                request_id: "slot-message".into(),
                ..source.clone()
            };
            let selected = [slot.clone(), source.clone()];
            let spec = replacement_spec(
                &selected,
                &slot,
                &PendingMessageEdit {
                    authored_input: None,
                    request_doc_id: source.doc_id.clone().unwrap(),
                    content: "Edited text in the other slot".into(),
                },
                AgentRequestAdmissionRecord::local_self(signer.did()),
                ReplacementIdentity {
                    node_did: signer.did(),
                    session_id: "session",
                    requester_did: signer.did(),
                    request_id: "replacement".into(),
                    created_at: "2026-10-21T00:00:00Z".into(),
                    delivery: QueueDelivery::Steer,
                },
            )
            .unwrap();
            let Ok(create) = crate::request::lifecycle::build_signed_request(
                spec,
                RequestSigner::Identity(&signer),
            )
            .await
            else {
                case.check(
                    gents_lean_vocab::families::request_input_contracts_replacement::Replacement {
                        replacement_input: None,
                    },
                );
                continue;
            };
            assert!(gents_store::identity::verify_did_signature(
                signer.did(),
                &create.signing_payload(),
                &create.admission.signature,
            )
            .unwrap());
            let position = create
                .input
                .queue
                .as_ref()
                .unwrap()
                .position
                .clone()
                .unwrap();
            assert_eq!(position.slot_request_doc_id, slot.doc_id.clone().unwrap());
            assert_eq!(position.replaces_request_doc_id, slot.doc_id.unwrap());
            assert_eq!(source.input, Some(input), "source input remains immutable");
            let mut replacement_input = create.input;
            replacement_input.queue = None;
            case.check(
                gents_lean_vocab::families::request_input_contracts_replacement::Replacement {
                    replacement_input: Some(gents_lean_vocab::request_input_wire(
                        &replacement_input,
                    )),
                },
            );
        }
    }
}

pub async fn validate_pending_user_edit_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: &str,
    signer_did: &str,
    edit: &PendingQueueEdit,
    creates: &[AgentRequestCreate],
) -> Result<std::result::Result<ValidatedPendingEdit, String>> {
    let current = pending_in_txn(txn, node_did, session_id).await?;
    let checked = (|| -> Result<ValidatedPendingEdit> {
        let selected = selected_group(&current, edit, requester_did)?;
        anyhow::ensure!(
            creates.len() == edit.messages.len(),
            "Replacement request count changed."
        );
        let mut ids = rapidhash::RapidHashSet::default();
        for ((slot, message), create) in selected.iter().zip(&edit.messages).zip(creates) {
            anyhow::ensure!(
                ids.insert(&create.request_id) && !create.request_id.is_empty(),
                "Replacement request identity is not fresh."
            );
            anyhow::ensure!(
                create.admission.signer_did == signer_did,
                "Replacement signer differs from the signed edit caller."
            );
            create.admission.validate_canonical_fields()?;
            create
                .admission
                .validate_branch_fields()
                .map_err(anyhow::Error::msg)?;
            let mut expected = super::super::materialize::build_request(replacement_spec(
                selected,
                slot,
                message,
                create.admission.clone(),
                ReplacementIdentity {
                    node_did,
                    session_id,
                    requester_did,
                    request_id: create.request_id.clone(),
                    created_at: create.created_at.clone(),
                    delivery: create
                        .input
                        .queue
                        .as_ref()
                        .context("Replacement has no queue input.")?
                        .delivery,
                },
            )?)?;
            expected.session_doc_id.clone_from(&create.session_doc_id);
            expected.agent_doc_id.clone_from(&create.agent_doc_id);
            anyhow::ensure!(
                create == &expected,
                "Replacement request does not match the selected message."
            );
            create.graphql_input_fields().map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                gents_store::identity::verify_did_signature(
                    signer_did,
                    &create.signing_payload(),
                    &create.admission.signature
                )?,
                "Replacement request signature is invalid."
            );
        }
        Ok(ValidatedPendingEdit {
            node_did: node_did.to_owned(),
            selected: selected.to_vec(),
            creates: creates.to_vec(),
        })
    })();
    let validated = match checked {
        Ok(validated) => validated,
        Err(error) => return Ok(Err(error.to_string())),
    };
    for (message, create) in edit.messages.iter().zip(creates) {
        if message.authored_input.is_none() {
            continue;
        }
        if let Err(error) = crate::request::admission::validate_authored_content(&create.input) {
            return Ok(Err(error.to_string()));
        }
        let (context, _, _) = match crate::request::admission::load_request_context_in_txn(
            txn,
            node_did,
            &create.agent_did,
        )
        .await
        {
            Ok(context) => context,
            Err(error) => {
                let error = crate::request::admission::classify_context_error(error);
                if error.is_denied() {
                    return Ok(Err(error.to_string()));
                }
                return Err(error.into());
            }
        };
        let skills = context
            .as_ref()
            .map(|context| context.skill_ids.as_slice())
            .unwrap_or_default();
        if let Err(error) =
            crate::request::admission::validate_authored_skills(&create.input, skills)
        {
            return Ok(Err(error.to_string()));
        }
    }
    if persisted_replacements_in_txn(txn, node_did, creates, None).await?
        != PersistedReplacements::None
    {
        return Ok(Err("Replacement request identity already exists.".into()));
    }
    Ok(Ok(validated))
}

#[derive(Debug, PartialEq, Eq)]
pub enum PersistedReplacements {
    None,
    Exact(Vec<String>),
    Conflicting,
}

pub async fn persisted_replacements_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    creates: &[AgentRequestCreate],
    expected_docs: Option<&[String]>,
) -> Result<PersistedReplacements> {
    anyhow::ensure!(
        expected_docs.is_none_or(|docs| docs.len() == creates.len()),
        "replacement evidence count changed"
    );
    let mut exact = Vec::new();
    let mut missing = 0;
    for (index, create) in creates.iter().enumerate() {
        let response = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
            };
            txn.run(
                &Query::select(Selection::doc_id().field(fields::ADMISSION_SIGNATURE))
                    .filter(Filter::eq(fields::NODE_DID, node_did))
                    .filter(filed_under_session(node_did, &create.session_id))
                    .filter(Filter::eq(fields::REQUEST_ID, &create.request_id))
                    .limit(2)
                    .render(),
            )
            .await?
        };
        let existing = response["data"]["AgentRequest"]
            .as_array()
            .context("replacement identity lookup missing")?;
        if existing.len() > 1 {
            return Ok(PersistedReplacements::Conflicting);
        }
        match existing.first() {
            None => missing += 1,
            Some(row)
                if expected_docs
                    .is_none_or(|docs| row["_docID"].as_str() == Some(docs[index].as_str()))
                    && row["admission_signature"].as_str()
                        == Some(
                            bs58::encode(&create.admission.signature)
                                .into_string()
                                .as_str(),
                        ) =>
            {
                let doc = row["_docID"]
                    .as_str()
                    .context("replacement lacks physical identity")?
                    .to_owned();
                if expected_docs.is_some() {
                    let owners = txn
                        .document_owners("AgentRequest", std::slice::from_ref(&doc))
                        .await?;
                    let [owner] = owners.as_slice() else {
                        anyhow::bail!("replacement native owner observation is unavailable");
                    };
                    anyhow::ensure!(
                        owner.doc_id == doc && owner.visible,
                        "replacement native owner observation is unavailable"
                    );
                    let Some(owner) = owner.owner.as_ref() else {
                        anyhow::bail!("replacement native owner observation is unavailable");
                    };
                    if owner.as_str() != create.admission.signer_did {
                        return Ok(PersistedReplacements::Conflicting);
                    }
                }
                exact.push(doc);
            }
            Some(_) => return Ok(PersistedReplacements::Conflicting),
        }
    }
    Ok(match (missing, exact.is_empty()) {
        (_, true) => PersistedReplacements::None,
        (0, false) => PersistedReplacements::Exact(exact),
        _ => PersistedReplacements::Conflicting,
    })
}

pub async fn apply_pending_user_edit_in_txn(
    txn: &ConfigApplyTxn<'_>,
    validated: ValidatedPendingEdit,
    graphs: &[std::sync::Arc<db::block::builder::VerifiedClientCreate>],
) -> Result<PendingQueueReceipt> {
    let ValidatedPendingEdit {
        node_did,
        selected,
        creates,
    } = validated;
    let node_did = node_did.as_str();
    #[cfg(feature = "embedded-node")]
    let mut receipt = PendingQueueReceipt {
        request_doc_ids: Vec::new(),
        request_ids: Vec::new(),
    };
    #[cfg(not(feature = "embedded-node"))]
    let receipt = PendingQueueReceipt {
        request_doc_ids: Vec::new(),
        request_ids: Vec::new(),
    };
    anyhow::ensure!(
        graphs.len() == creates.len(),
        "replacement graph count changed"
    );
    #[cfg(not(feature = "embedded-node"))]
    if !creates.is_empty() {
        return Err(gents_store::config_client::ConfigClientError::EmbeddedAccessRequired.into());
    }
    #[cfg(feature = "embedded-node")]
    for (create, graph) in creates.iter().zip(graphs) {
        let session = create
            .session_doc_id
            .as_deref()
            .context("replacement session target missing")?;
        let agent = create
            .agent_doc_id
            .as_deref()
            .context("replacement Agent target missing")?;
        let id = txn
            .stage_verified_edit_request(create, graph.clone(), session, agent)
            .await?;
        receipt.request_doc_ids.push(id);
        receipt.request_ids.push(create.request_id.clone());
    }
    for (index, old) in selected.iter().enumerate() {
        let old_id = old.doc_id.as_deref().unwrap();
        let mutation = if let Some(new_id) = receipt.request_doc_ids.get(index) {
            supersede_pending_mutation(
                old_id,
                node_did,
                Some((&receipt.request_ids[index], new_id)),
                REPLACED_REASON,
                None,
            )?
        } else {
            let transition =
                RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Interrupted)?;
            format!(
                r#"mutation($terminal_output: JSON) {{ update_AgentRequest(docID: "{}", filter: {{
                        _docID: {{ _eq: "{}" }}, lifecycle_state: {{ _eq: "{pending}" }}
                    }}, input: {{ lifecycle_state: "{interrupted}",
                        terminalized_at: "{}", failure_reason: "{}",
                        terminal_redrive_attempts: 0, terminal_output: $terminal_output }}) {{ _docID }} }}"#,
                escape_graphql_string(old_id),
                escape_graphql_string(old_id),
                escape_graphql_string(&chrono::Utc::now().to_rfc3339()),
                escape_graphql_string(REMOVED_REASON),
                pending = transition.from().as_str(),
                interrupted = transition.to().as_str()
            )
        };
        let result = if creates.is_empty() {
            txn.execute_with_variables(
                &mutation,
                &serde_json::json!({
                    "terminal_output": gents_protocol::output::TerminalOutput::NoMessage
                }),
            )
            .await?
        } else {
            txn.execute(&mutation).await?
        };
        anyhow::ensure!(
            result["data"]["update_AgentRequest"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1),
            "A selected message started before this edit. Refresh the queue."
        );
        let mut released = serde_json::to_value(old)?;
        released["_docID"] = serde_json::Value::String(old_id.to_owned());
        crate::request::workspace_binding::release_terminal_writer_binding(txn, &released).await?;
        crate::request::hooks::points::request_terminal(
            txn,
            node_did,
            old_id,
            &old.request_id,
            if creates.is_empty() {
                RequestLifecycleState::Interrupted
            } else {
                RequestLifecycleState::Superseded
            },
            if creates.is_empty() {
                REMOVED_REASON
            } else {
                REPLACED_REASON
            },
            &chrono::Utc::now().to_rfc3339(),
        )
        .await?;
    }
    Ok(receipt)
}

pub fn pending_steer_edit(
    snapshot: &PendingQueueSnapshot,
    expected: Vec<String>,
    request_doc_id: &str,
) -> Result<PendingQueueEdit<gents_protocol::request_input::RequestAttachment>> {
    anyhow::ensure!(
        snapshot
            .entries
            .iter()
            .map(|entry| &entry.request_doc_id)
            .eq(expected.iter()),
        "The message queue changed. Refresh it and try again."
    );
    let index = snapshot
        .entries
        .iter()
        .position(|entry| entry.request_doc_id == request_doc_id)
        .context("This message is no longer pending.")?;
    let target = &snapshot.entries[index];
    anyhow::ensure!(
        target.steerable,
        "This message cannot be steered or is already steering."
    );
    let selected = &snapshot.entries[..=index];
    anyhow::ensure!(
        selected
            .iter()
            .all(|entry| entry.steerable && entry.edit_group == target.edit_group),
        "This message cannot pass earlier input with different execution settings."
    );
    let reordered = std::iter::once(target).chain(snapshot.entries[..index].iter());
    Ok(PendingQueueEdit {
        expected_request_doc_ids: expected,
        selected_request_doc_ids: selected
            .iter()
            .map(|entry| entry.request_doc_id.clone())
            .collect(),
        messages: reordered
            .map(|entry| PendingMessageEdit {
                authored_input: None,
                request_doc_id: entry.request_doc_id.clone(),
                content: entry.content.clone(),
            })
            .collect(),
    })
}

#[cfg(test)]
pub(super) async fn replace_pending_user_messages(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    admission: AgentRequestAdmissionRecord,
    actor: PendingEditActor<'_>,
    edit: PendingQueueEdit,
    deliveries: &[QueueDelivery],
) -> Result<PendingQueueReceipt> {
    let node_did = actor.node_did;
    let session_id = actor.session_id;
    let requester_did = actor.requester_did;
    let creates = prepare_pending_user_edit_with_deliveries(
        access,
        signer,
        admission,
        actor,
        &edit,
        Some(deliveries),
        None,
    )
    .await?;
    let mut graphs = Vec::with_capacity(creates.len());
    for create in &creates {
        let input = gents_store::config_client::client_request_input(create)?;
        let ids = access.home_policy_ids().await?;
        let evidence =
            gents_store::config_client::prepare_request_evidence(signer, input.clone(), ids)
                .await?;
        graphs.push(std::sync::Arc::new(
            gents_store::config_client::verify_request_evidence(input, evidence, ids).await?,
        ));
    }
    access
        .transact_write("queue.replace_pending_messages", |txn| {
            let edit = &edit;
            let creates = &creates;
            let graphs = &graphs;
            Box::pin(async move {
                let validated = validate_pending_user_edit_in_txn(
                    txn,
                    node_did,
                    session_id,
                    requester_did,
                    signer.did(),
                    edit,
                    creates,
                )
                .await?
                .map_err(anyhow::Error::msg)?;
                apply_pending_user_edit_in_txn(txn, validated, graphs).await
            })
        })
        .await
}
