use super::admission::SESSION_COLLECTIONS;
use super::{selection::load_canonical_selection_in_txn, *};
use crate::file_inventory::SessionCollection;
use gents_protocol::enrollment::canonical_domain_payload;
use gents_protocol::file_inventory::{
    coherent_inventory_entries, FileChangeMetadata, FileImageScope, FileInventoryAdmission,
    FileInventoryBinding, FileInventoryCoverage, FileInventoryCursor, FileInventoryEntry,
    FileInventoryPage, FILE_INVENTORY_PAGE_LIMIT,
};
use gents_protocol::tool_call::ToolCallState;
use gents_session::tool_call::query::result::load_tool_call_read_in_txn;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::required_rows;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct InventoryRejection(&'static str);

#[cfg(any(test, feature = "test-fixtures"))]
pub fn refusal_reason(
    error: &anyhow::Error,
) -> gents_protocol::file_inventory::FileInventoryRefusalReason {
    use gents_protocol::file_inventory::FileInventoryRefusalReason;
    if error.is::<InventoryRejection>() {
        FileInventoryRefusalReason::Rejected
    } else {
        FileInventoryRefusalReason::Unavailable
    }
}

/// Reads accepted tools, projections and authenticated owners in one
/// transaction without reading retained image bytes.
#[derive(Debug, Clone)]
pub struct FileInventorySnapshot {
    binding: FileInventoryBinding,
    entries: Vec<FileInventoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileInventoryPageError {
    #[error("file inventory snapshot changed; restart enumeration")]
    StaleSnapshot,
    #[error("file inventory cursor is not a continuation boundary")]
    InvalidCursor,
}

impl FileInventoryPageError {
    pub fn refusal_reason(&self) -> gents_protocol::file_inventory::FileInventoryRefusalReason {
        match self {
            Self::StaleSnapshot => {
                gents_protocol::file_inventory::FileInventoryRefusalReason::Stale
            }
            Self::InvalidCursor => {
                gents_protocol::file_inventory::FileInventoryRefusalReason::Rejected
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Projection {
    #[serde(rename = "_docID")]
    doc_id: String,
    tool_call_doc_id: String,
    observation_doc_id: Option<String>,
    verified_unchanged: Option<bool>,
    request_doc_id: String,
    node_did: String,
    session_id: String,
    requester_did: String,
    #[serde(deserialize_with = "decode_changes")]
    changes: Vec<FileChangeMetadata>,
}

fn decode_changes<'de, D>(decoder: D) -> std::result::Result<Vec<FileChangeMetadata>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<FileChangeMetadata>>::deserialize(decoder)?.unwrap_or_default())
}

#[derive(Serialize)]
#[serde(tag = "capture")]
enum Capture {
    Pending,
    Unknown,
    Observed {
        projection: Box<Projection>,
        owner: String,
    },
}

#[derive(Serialize)]
struct ToolFact {
    tool_call_doc_id: String,
    request_doc_id: String,
    scope: FileImageScope,
    state: String,
    accepted_header_doc_id: Option<String>,
    execution_generation: Option<String>,
    capture: Capture,
    order: Option<super::order::Window>,
}

/// Enumeration uses the source actor to establish complete membership, then
/// checks those exact dependencies as the reader in the same snapshot. A
/// reader-filtered enumeration cannot distinguish hidden rows from an empty
/// conversation. Public visibility does not require registered ownership.
async fn require_reader_visibility(
    txn: &ConfigApplyTxn<'_>,
    reader: &identity::Did,
    collection: &str,
    documents: &[String],
) -> Result<()> {
    for ids in documents.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
        let observed = txn.document_owners_as(reader, collection, ids).await?;
        anyhow::ensure!(
            observed.len() == ids.len()
                && observed
                    .iter()
                    .zip(ids)
                    .all(|(row, id)| row.doc_id == *id && row.visible),
            InventoryRejection("file inventory dependencies are unavailable to this reader")
        );
    }
    Ok(())
}

/// DefraDB's current owner of the admission's session document, observed in the
/// read transaction as its reader; never an authored session field.
async fn observed_session_owner(
    txn: &ConfigApplyTxn<'_>,
    reader: Option<&identity::Did>,
    session_doc_id: &str,
) -> Result<Option<String>> {
    let ids = [session_doc_id.to_owned()];
    let observed = if let Some(reader) = reader {
        txn.document_owners_as(reader, "AgentSession", &ids).await?
    } else {
        txn.document_owners("AgentSession", &ids).await?
    };
    Ok(observed
        .into_iter()
        .find(|row| row.doc_id == session_doc_id)
        .and_then(|row| row.owner)
        .map(|owner| owner.as_str().to_owned()))
}

struct CopiedFactsInput<'a> {
    reader: Option<&'a identity::Did>,
    owner: &'a str,
    scope: &'a gents_protocol::session::SessionScope,
    selected: &'a SessionSelection,
    native: &'a [ToolFact],
}

/// Refines `FileInventory.copiedFacts`: a self-contained fork's inherited
/// facts are the projections in its own session, owned by its observed owner,
/// for tools its selected headers name but its canonical closure does not
/// select. Another owner's projection of an unselected tool is unselected work.
async fn load_copied_facts(
    txn: &ConfigApplyTxn<'_>,
    input: CopiedFactsInput<'_>,
) -> Result<Vec<(ToolFact, Projection)>> {
    let session_id = &input.scope.session_id;
    let requester = input
        .scope
        .requester_did
        .as_deref()
        .context("file inventory session omitted its requester")?;
    let retained = input
        .selected
        .documents
        .iter()
        .filter(|document| {
            document.collection == SessionCollection::AgentMessage
                && document.session_id == *session_id
        })
        .map(|document| document.doc_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let named = input
        .selected
        .headers
        .iter()
        .filter(|row| retained.contains(row.doc_id.as_str()))
        .flat_map(|row| gents_session::session::message_tool_references(&row.message))
        .filter(|tool| {
            !input
                .native
                .iter()
                .any(|fact| fact.tool_call_doc_id == *tool)
        })
        .collect::<std::collections::BTreeSet<_>>();
    if named.is_empty() {
        return Ok(Vec::new());
    }
    let response = {
        use gents_protocol::document_query::{
            fields::tool_file_inventory as fields, Filter, Query, Selection,
        };
        let value = txn
            .run(
                &Query::select(
                    Selection::doc_id()
                        .field(fields::TOOL_CALL_DOC_ID)
                        .field(fields::OBSERVATION_DOC_ID)
                        .field(fields::REQUEST_DOC_ID)
                        .field(fields::NODE_DID)
                        .field(fields::SESSION_ID)
                        .field(fields::REQUESTER_DID)
                        .field(fields::CHANGES)
                        .field(fields::VERIFIED_UNCHANGED),
                )
                .filter(Filter::eq(fields::SESSION_ID, session_id))
                .filter(Filter::eq(fields::NODE_DID, &input.scope.node_did))
                .render(),
            )
            .await?;
        query::QueryResponse::success(
            value
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
    };
    let candidates = required_rows::<Projection>(&response, "ToolFileInventory")?
        .into_iter()
        .filter(|projection| named.contains(&projection.tool_call_doc_id))
        .collect::<Vec<_>>();
    let mut owned = Vec::new();
    for chunk in candidates.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
        let ids = chunk
            .iter()
            .map(|projection| projection.doc_id.clone())
            .collect::<Vec<_>>();
        let owners = if let Some(reader) = input.reader {
            txn.document_owners_as(reader, "ToolFileInventory", &ids)
                .await?
        } else {
            txn.document_owners("ToolFileInventory", &ids).await?
        };
        anyhow::ensure!(
            owners.len() == ids.len() && owners.iter().zip(&ids).all(|(row, id)| row.doc_id == *id),
            InventoryRejection("file inventory owner observation lost its projection binding")
        );
        owned.extend(
            chunk
                .iter()
                .zip(owners)
                .filter(|(_, row)| {
                    row.owner
                        .as_ref()
                        .is_some_and(|owner| owner.as_str() == input.owner)
                })
                .map(|(projection, _)| projection.doc_id.clone()),
        );
    }
    let copies = candidates
        .into_iter()
        .filter(|projection| owned.contains(&projection.doc_id))
        .collect::<Vec<_>>();
    let mut facts = Vec::with_capacity(copies.len());
    for projection in &copies {
        anyhow::ensure!(
            copies
                .iter()
                .filter(|other| other.tool_call_doc_id == projection.tool_call_doc_id)
                .count()
                == 1
                && !projection.doc_id.is_empty()
                && !projection.request_doc_id.is_empty()
                && projection.node_did == input.scope.node_did
                && projection.session_id == *session_id
                && projection.requester_did == requester
                && if projection.verified_unchanged == Some(true) {
                    projection.observation_doc_id.is_none() && projection.changes.is_empty()
                } else {
                    projection
                        .observation_doc_id
                        .as_ref()
                        .is_some_and(|id| !id.is_empty())
                        && !projection.changes.is_empty()
                },
            InventoryRejection("file inventory copy conflicts with its fork session")
        );
    }
    for projection in copies {
        let scope = FileImageScope {
            node_did: projection.node_did.clone(),
            session_id: projection.session_id.clone(),
            requester_did: projection.requester_did.clone(),
        };
        facts.push((
            ToolFact {
                tool_call_doc_id: projection.tool_call_doc_id.clone(),
                request_doc_id: projection.request_doc_id.clone(),
                scope,
                state: ToolCallState::Completed.as_str().to_owned(),
                accepted_header_doc_id: None,
                execution_generation: None,
                capture: Capture::Unknown,
                order: None,
            },
            projection,
        ));
    }
    Ok(facts)
}

/// Coverage groups by the physical tool's own scope and request; an inherited
/// entry's scope is the fork's, so it is joined through its tool.
fn apply_request_coverage(facts: &[ToolFact], entries: &mut [FileInventoryEntry]) {
    let mut coverage = rapidhash::RapidHashMap::default();
    let key = |scope: &FileImageScope, request: &str| {
        (
            scope.node_did.clone(),
            scope.session_id.clone(),
            scope.requester_did.clone(),
            request.to_owned(),
        )
    };
    for fact in facts {
        let value = coverage
            .entry(key(&fact.scope, &fact.request_doc_id))
            .or_insert(FileInventoryCoverage {
                entries: 0,
                pending: 0,
                unknown: 0,
            });
        match &fact.capture {
            Capture::Pending => value.pending += 1,
            Capture::Unknown => value.unknown += 1,
            Capture::Observed { projection, .. } => {
                value.entries += projection.changes.len() as u64
            }
        }
    }
    for entry in entries {
        entry.request_coverage = facts
            .iter()
            .find(|fact| fact.tool_call_doc_id == entry.tool_call_doc_id)
            .and_then(|fact| coverage.get(&key(&fact.scope, &fact.request_doc_id)))
            .cloned();
    }
}

impl FileInventorySnapshot {
    pub fn binding(&self) -> &FileInventoryBinding {
        &self.binding
    }

    pub fn entries(&self) -> &[FileInventoryEntry] {
        &self.entries
    }

    /// A page never grants retained-image access.
    pub fn page(
        &self,
        cursor: Option<&FileInventoryCursor>,
    ) -> std::result::Result<FileInventoryPage, FileInventoryPageError> {
        let offset = match cursor {
            None => 0,
            Some(cursor) => {
                if cursor.binding != self.binding {
                    return Err(FileInventoryPageError::StaleSnapshot);
                }
                if cursor.offset == 0
                    || cursor.offset % FILE_INVENTORY_PAGE_LIMIT as u64 != 0
                    || cursor.offset >= self.binding.coverage.entries
                {
                    return Err(FileInventoryPageError::InvalidCursor);
                }
                usize::try_from(cursor.offset).map_err(|_| FileInventoryPageError::InvalidCursor)?
            }
        };
        let following = offset
            .saturating_add(FILE_INVENTORY_PAGE_LIMIT)
            .min(self.entries.len());
        Ok(FileInventoryPage {
            binding: self.binding.clone(),
            offset: offset as u64,
            entries: self.entries[offset..following].to_vec(),
            next: (following < self.entries.len()).then(|| FileInventoryCursor {
                binding: self.binding.clone(),
                offset: following as u64,
            }),
        })
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn load(
        node: &std::sync::Arc<defra_node::Node>,
        admission: &FileInventoryAdmission,
    ) -> Result<Self> {
        anyhow::ensure!(
            node.node_identity_did() == Some(admission.request.node_did.as_str())
                && [
                    admission.session_doc_id.as_str(),
                    &admission.request.request_key,
                    &admission.request.requester_did,
                    &admission.request.session_id
                ]
                .iter()
                .all(|value| !value.is_empty()),
            InventoryRejection("file inventory requires an exact source-local session reference")
        );
        // Projection owner observation requires an actor. The source-local
        // loader reads as the runtime Node, which the session and each
        // projection grant as their reader; projection ownership is then
        // checked against the session's Agent, never assumed from the reader.
        ConfigAccess::transact_local_readonly(
            node,
            Some(identity::Did::new(&admission.request.node_did)?),
            "file_inventory.snapshot",
            |txn| Box::pin(Self::load_in_txn(txn, admission, false)),
        )
        .await
    }

    /// Authenticated native reads carry their own actor. Session requester
    /// fields remain provenance and never select an elevated read identity.
    pub async fn load_on(
        access: &ConfigAccess,
        admission: &FileInventoryAdmission,
    ) -> Result<Self> {
        let actor = access
            .actor_did()
            .context("file inventory requires an authenticated reader")?;
        anyhow::ensure!(
            actor == admission.request.requester_did,
            InventoryRejection("file inventory reader differs from the authenticated actor")
        );
        anyhow::ensure!(
            !admission.session_doc_id.is_empty(),
            InventoryRejection("file inventory requires a physical session reference")
        );
        access
            .transact_readonly("file_inventory.direct_snapshot", |txn| {
                Box::pin(Self::load_in_txn(txn, admission, true))
            })
            .await
    }

    async fn load_in_txn(
        txn: &ConfigApplyTxn<'_>,
        admission: &FileInventoryAdmission,
        native_reader: bool,
    ) -> Result<Self> {
        let request = &admission.request;
        let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
            txn,
            &request.node_did,
            &request.session_id,
        )
        .await?
        .context("file inventory session is unavailable")?;
        anyhow::ensure!(
            session.doc_id == admission.session_doc_id,
            InventoryRejection("file inventory session identity changed")
        );
        let scope = gents_protocol::session::SessionScope::from(&session.session);
        let reader: Option<identity::Did> = if native_reader
            || scope.requester_did.as_deref() == Some(request.requester_did.as_str())
        {
            None
        } else {
            Some(request.requester_did.parse().map_err(|_| {
                InventoryRejection("file inventory reader is not an authenticated DID")
            })?)
        };
        if let Some(reader) = &reader {
            require_reader_visibility(
                txn,
                reader,
                "AgentSession",
                std::slice::from_ref(&session.doc_id),
            )
            .await?;
        }
        let selected = load_canonical_selection_in_txn(txn, &scope).await?;
        if let Some(reader) = &reader {
            for collection in SESSION_COLLECTIONS {
                let documents = selected
                    .documents
                    .iter()
                    .filter(|document| document.collection == *collection)
                    .map(|document| document.doc_id.clone())
                    .collect::<Vec<_>>();
                require_reader_visibility(
                    txn,
                    reader,
                    session_collection_name(*collection),
                    &documents,
                )
                .await?;
            }
        }
        // A fork's inherited tools are covered only by the fork's own projection
        // copies, owned by the fork session's current ACP owner.
        let mut session_owner: Option<Option<String>> = None;
        let mut facts = Vec::new();
        let mut admissions = Vec::new();
        let mut entries = Vec::new();
        let mut pending = 0;
        let mut unknown = 0;
        for document in &selected.documents {
            if document.collection != SessionCollection::AgentToolCall {
                continue;
            }
            let tool = load_tool_call_read_in_txn(
                txn,
                &document.doc_id,
                &document.node_did,
                &document.session_id,
                Some(&document.requester_did),
            )
            .await?;
            let request_doc_id = tool.request_doc_id.clone();
            let source_session =
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn,
                    &document.node_did,
                    &document.session_id,
                )
                .await?
                .context("file inventory source session is unavailable")?;
            anyhow::ensure!(
                source_session.session.requester_did.as_deref()
                    == Some(document.requester_did.as_str()),
                InventoryRejection("file inventory source session scope changed")
            );
            let agent_did = source_session.session.agent_did;
            let scope = FileImageScope {
                node_did: document.node_did.clone(),
                session_id: document.session_id.clone(),
                requester_did: document.requester_did.clone(),
            };
            let inherited = document.session_id != request.session_id;
            let response = {
                use gents_protocol::document_query::{
                    fields::tool_file_inventory as fields, Filter, Query, Selection,
                };
                let value = txn
                    .run(
                        &Query::select(
                            Selection::doc_id()
                                .field(fields::TOOL_CALL_DOC_ID)
                                .field(fields::OBSERVATION_DOC_ID)
                                .field(fields::REQUEST_DOC_ID)
                                .field(fields::NODE_DID)
                                .field(fields::SESSION_ID)
                                .field(fields::REQUESTER_DID)
                                .field(fields::CHANGES)
                                .field(fields::VERIFIED_UNCHANGED),
                        )
                        .filter(Filter::eq(fields::TOOL_CALL_DOC_ID, &document.doc_id))
                        .filter(Filter::eq(fields::SESSION_ID, &request.session_id))
                        .limit(2)
                        .render(),
                    )
                    .await?;
                query::QueryResponse::success(
                    value
                        .get("data")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                )
            };
            let mut projections = required_rows::<Projection>(&response, "ToolFileInventory")?;
            anyhow::ensure!(
                projections.len() <= 1,
                InventoryRejection("file inventory has ambiguous projections")
            );
            let capture = if !tool.lifecycle_state.is_terminal() {
                anyhow::ensure!(
                    projections.is_empty(),
                    InventoryRejection("active tool has an uncommitted file inventory")
                );
                pending += 1;
                Capture::Pending
            } else if let Some(projection) = projections.pop() {
                anyhow::ensure!(
                    !projection.doc_id.is_empty()
                        && projection.tool_call_doc_id == document.doc_id
                        && projection.request_doc_id == request_doc_id
                        && projection.node_did == scope.node_did
                        && projection.session_id == request.session_id
                        && projection.requester_did == scope.requester_did
                        && if projection.verified_unchanged == Some(true) {
                            projection.observation_doc_id.is_none() && projection.changes.is_empty()
                        } else {
                            projection
                                .observation_doc_id
                                .as_ref()
                                .is_some_and(|id| !id.is_empty())
                                && !projection.changes.is_empty()
                        },
                    InventoryRejection(
                        "file inventory projection conflicts with its accepted physical tool"
                    )
                );
                let ids = std::slice::from_ref(&projection.doc_id);
                let owners = if let Some(reader) = &reader {
                    txn.document_owners_as(reader, "ToolFileInventory", ids)
                        .await?
                } else {
                    txn.document_owners("ToolFileInventory", ids).await?
                };
                let expected_owner = if inherited {
                    if session_owner.is_none() {
                        session_owner = Some(
                            observed_session_owner(txn, reader.as_ref(), &session.doc_id).await?,
                        );
                    }
                    session_owner.clone().flatten()
                } else {
                    Some(agent_did.clone())
                };
                anyhow::ensure!(
                    owners.len() == 1
                        && owners[0].doc_id == projection.doc_id
                        && expected_owner.as_deref().is_some_and(|expected| {
                            owners[0]
                                .owner
                                .as_ref()
                                .is_some_and(|owner| owner.as_str() == expected)
                        }),
                    InventoryRejection(
                        "file inventory projection is not owned by its session's owner"
                    )
                );
                let entry_scope = FileImageScope {
                    session_id: projection.session_id.clone(),
                    ..scope.clone()
                };
                entries.extend(projection.changes.iter().map(|change| {
                    FileInventoryEntry {
                        request_coverage: None,
                        order: None,
                        tool_call_doc_id: document.doc_id.clone(),
                        request_doc_id: request_doc_id.clone(),
                        scope: entry_scope.clone(),
                        projection_doc_id: projection.doc_id.clone(),
                        observation_doc_id: projection
                            .observation_doc_id
                            .clone()
                            .expect("validated image projection"),
                        change: change.clone(),
                    }
                }));
                Capture::Observed {
                    projection: Box::new(projection),
                    owner: agent_did.clone(),
                }
            } else {
                unknown += 1;
                Capture::Unknown
            };
            facts.push(ToolFact {
                tool_call_doc_id: document.doc_id.clone(),
                request_doc_id,
                scope,
                state: tool.lifecycle_state.as_str().to_owned(),
                accepted_header_doc_id: Some(tool.accepted_header_doc_id),
                execution_generation: Some(tool.execution_generation),
                capture,
                order: None,
            });
            let fact = facts
                .last()
                .expect("the observed tool fact was just retained");
            admissions.push(super::order::Admission {
                document: fact.tool_call_doc_id.clone(),
                request: fact.request_doc_id.clone(),
                scope: fact.scope.clone(),
                state: tool.lifecycle_state,
                accepted: true,
            });
        }
        if session_owner.is_none() {
            session_owner =
                Some(observed_session_owner(txn, reader.as_ref(), &session.doc_id).await?);
        }
        if let Some(owner) = session_owner.flatten() {
            let copied = load_copied_facts(
                txn,
                CopiedFactsInput {
                    reader: reader.as_ref(),
                    owner: &owner,
                    scope: &scope,
                    selected: &selected,
                    native: &facts,
                },
            )
            .await?;
            for (fact, projection) in copied {
                entries.extend(projection.changes.iter().map(|change| {
                    FileInventoryEntry {
                        request_coverage: None,
                        order: None,
                        tool_call_doc_id: fact.tool_call_doc_id.clone(),
                        request_doc_id: fact.request_doc_id.clone(),
                        scope: fact.scope.clone(),
                        projection_doc_id: projection.doc_id.clone(),
                        observation_doc_id: projection
                            .observation_doc_id
                            .clone()
                            .expect("validated image projection"),
                        change: change.clone(),
                    }
                }));
                admissions.push(super::order::Admission {
                    document: fact.tool_call_doc_id.clone(),
                    request: fact.request_doc_id.clone(),
                    scope: fact.scope.clone(),
                    state: ToolCallState::Completed,
                    accepted: true,
                });
                facts.push(ToolFact {
                    capture: Capture::Observed {
                        projection: Box::new(projection),
                        owner: owner.clone(),
                    },
                    ..fact
                });
            }
            let mut paired = facts.into_iter().zip(admissions).collect::<Vec<_>>();
            paired.sort_by(|left, right| left.0.tool_call_doc_id.cmp(&right.0.tool_call_doc_id));
            (facts, admissions) = paired.into_iter().unzip();
            entries.sort_by(|left, right| left.tool_call_doc_id.cmp(&right.tool_call_doc_id));
        }
        let actual = FileInventoryAdmission {
            request: request.clone(),
            session_doc_id: session.doc_id,
        };
        let publications =
            super::order::Publications::new(admission, &actual, &selected, &admissions);
        for (fact, observed) in facts.iter_mut().zip(&admissions) {
            fact.order = publications.window(observed);
        }
        let ordering = facts
            .iter()
            .map(|fact| fact.order.clone())
            .collect::<Vec<_>>();
        super::order::project(&mut entries, &ordering);
        apply_request_coverage(&facts, &mut entries);
        anyhow::ensure!(
            coherent_inventory_entries(&entries),
            InventoryRejection("file inventory entries are incoherent")
        );
        let documents = selected
            .documents
            .iter()
            .map(|document| {
                (
                    document.collection,
                    &document.doc_id,
                    &document.requester_did,
                    &document.node_did,
                    &document.session_id,
                )
            })
            .collect::<Vec<_>>();
        let preimage = serde_json::to_string(&(admission, documents, &facts))?;
        let digest = bs58::encode(Sha256::digest(canonical_domain_payload(
            "gents-file-inventory-snapshot-v2",
            [preimage.as_str()],
        )))
        .into_string();
        Ok(Self {
            binding: FileInventoryBinding {
                admission: admission.clone(),
                digest,
                coverage: FileInventoryCoverage {
                    entries: entries.len() as u64,
                    pending,
                    unknown,
                },
            },
            entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_request_coverage_uses_only_selected_physical_scope() {
        gents_lean_vocab::families::file_inventory_contracts_request_coverage::replay(|input| {
            let document = |id: u64| format!("document-{id:020}");
            let image = |image: &gents_lean_vocab::families::file_inventory_contracts_request_coverage::ImageWire| match (image.kind.as_str(), &image.content_hash) {
                ("file", Some(content_hash)) => gents_protocol::file_inventory::FileImageMetadata::File {
                    content_hash: content_hash.clone(),
                },
                ("missing", None) => gents_protocol::file_inventory::FileImageMetadata::Missing {},
                _ => panic!("unmodeled image {image:?}"),
            };
            let mut facts = Vec::new();
            let mut probes = Vec::new();
            for row in &input.snapshot.tools {
                let tool = &row.tool;
                let scope = FileImageScope {
                    node_did: tool.scope.node.clone(),
                    session_id: tool.scope.session.clone(),
                    requester_did: tool.scope.requester.clone(),
                };
                let capture = match (row.capture.kind.as_str(), &row.capture.projection) {
                    ("pending", None) => Capture::Pending,
                    ("unknown", None) => Capture::Unknown,
                    ("observed", Some(value)) => Capture::Observed {
                        projection: Box::new(Projection {
                            doc_id: document(value.id),
                            tool_call_doc_id: document(tool.id),
                            observation_doc_id: value.observation.map(document),
                            verified_unchanged: Some(value.verified_unchanged)
                                .filter(|value| *value),
                            request_doc_id: document(tool.request),
                            node_did: scope.node_did.clone(),
                            session_id: scope.session_id.clone(),
                            requester_did: scope.requester_did.clone(),
                            changes: value
                                .changes
                                .iter()
                                .map(|change| FileChangeMetadata {
                                    root: change.root.clone(),
                                    path: change.path.clone(),
                                    before: image(&change.before),
                                    after: image(&change.after),
                                })
                                .collect(),
                        }),
                        owner: scope.node_did.clone(),
                    },
                    other => panic!("unmodeled capture {other:?}"),
                };
                probes.push(FileInventoryEntry {
                    tool_call_doc_id: document(tool.id),
                    request_doc_id: document(tool.request),
                    scope: scope.clone(),
                    projection_doc_id: String::new(),
                    observation_doc_id: String::new(),
                    change: FileChangeMetadata {
                        root: String::new(),
                        path: String::new(),
                        before: gents_protocol::file_inventory::FileImageMetadata::Missing {},
                        after: gents_protocol::file_inventory::FileImageMetadata::Missing {},
                    },
                    order: None,
                    request_coverage: None,
                });
                facts.push(ToolFact {
                    tool_call_doc_id: document(tool.id),
                    request_doc_id: document(tool.request),
                    scope,
                    state: tool.state.clone(),
                    accepted_header_doc_id: Some("accepted".into()),
                    execution_generation: Some("generation".into()),
                    capture,
                    order: None,
                });
            }
            apply_request_coverage(&facts, &mut probes);
            probes
                .into_iter()
                .map(|probe| {
                    let coverage = probe.request_coverage.expect("every selected tool has coverage");
                    gents_lean_vocab::families::file_inventory_contracts_request_coverage::ToolCoverage {
                        tool: probe
                            .tool_call_doc_id
                            .strip_prefix("document-")
                            .unwrap()
                            .parse()
                            .unwrap(),
                        coverage: gents_lean_vocab::families::file_inventory_contracts_request_coverage::Coverage {
                            entries: coverage.entries,
                            pending: coverage.pending,
                            unknown: coverage.unknown,
                        },
                    }
                })
                .collect()
        });
    }
}
