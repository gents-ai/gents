#[cfg(feature = "embedded-node")]
use std::sync::Arc;

#[cfg(feature = "embedded-node")]
use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_admission::{AgentRequestAdmissionKind, RuntimeInternalSourceKind};
use gents_protocol::row::AgentRequestRow;
#[cfg(feature = "embedded-node")]
use gents_store::config_client::ConfigAccess;
use gents_store::config_client::{ConfigApplyTxn, ConfigClientError};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};

/// Lean `Question.Addressee.Admission`.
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

/// Lean `Question.Addressee.Hop`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hop {
    pub(crate) admission: Admission,
    pub(crate) signer: String,
}

/// Lean `Question.Addressee.LineageRoot`.
pub(crate) enum LineageRoot<'a> {
    Signed(&'a str),
    AutomatedTrigger,
    Other,
}

/// Lean `Question.Addressee.lineageRoot`: the first admission past the
/// filing request's continuations.
pub(crate) fn lineage_root(lineage: &[Hop]) -> LineageRoot<'_> {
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

/// Lean `Question.Addressee.addressee`: the filing request's
/// admitted signer; for a continuation, the signer of its lineage's root; for
/// a run a trigger started, the Node's owner; else no one. `lineage` holds the
/// filing request's admission, then its parents'.
#[cfg(any(test, feature = "embedded-node"))]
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

/// Lean `Question.Addressee.asksOnly`.
pub(crate) fn asks_only(reader: &str, lineage: &[Hop], node_owner: Option<&str>) -> bool {
    match lineage_root(lineage) {
        LineageRoot::Signed(signer) => signer == reader,
        LineageRoot::AutomatedTrigger => node_owner == Some(reader),
        LineageRoot::Other => false,
    }
}

/// A request to read and, for a parent, the source its continuation names.
type Step = (String, Option<Option<String>>);

fn hop(row: &AgentRequestRow, named_source: Option<Option<String>>) -> (Hop, Option<Step>) {
    let named = named_source.is_none_or(|source| source.as_deref() == Some(&row.request_id));
    let admission = match named {
        true => Admission::of(row),
        false => Admission::Other,
    };
    let hop = Hop {
        admission,
        signer: row.admission_signer_did.clone().unwrap_or_default(),
    };
    let parent = row
        .caused_by_parent_request_doc_id
        .clone()
        .filter(|_| admission == Admission::LocalControl)
        .map(|parent| (parent, Some(row.runtime_source_request_id.clone())));
    (hop, parent)
}

/// Who the claimed `request` asks: the run's signer, the root of
/// its continuations, or for a trigger run the Node's owner.
#[cfg(feature = "embedded-node")]
pub(crate) async fn addressee(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    request: &gents_loop::tool::ToolRequestContext,
) -> Result<Option<String>> {
    if let Some(admitted) = &request.admitted_client {
        anyhow::ensure!(
            admitted.request_doc_id == request.request_doc_id,
            "question request provenance does not match the claimed request"
        );
        return Ok(filing_recipient(Some(&admitted.signer_did), &[], None));
    }
    let lineage = lineage_with_claim(access, &request.request_doc_id).await?;
    if lineage.ask_withheld {
        return Ok(None);
    }
    let owner = match lineage_root(&lineage.hops) {
        LineageRoot::AutomatedTrigger => {
            automated_trigger_owner(node, &request.node_did, &request.agent_did).await?
        }
        LineageRoot::Signed(_) | LineageRoot::Other => None,
    };
    Ok(filing_recipient(None, &lineage.hops, owner.as_deref()))
}

/// Who a question asked on behalf of the stored request `request_doc_id` is
/// for, outside a live tool request (a backgrounded MCP task asking for
/// input): `None` when the request withholds asking, else the request's
/// admitted signer once its claim has committed, or else as
/// [`filing_recipient`] decides from its lineage.
#[cfg(feature = "embedded-node")]
pub async fn addressee_for_request_doc(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    request_doc_id: &str,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    let lineage = lineage_with_claim(access, request_doc_id).await?;
    if lineage.ask_withheld {
        return Ok(None);
    }
    let claimed_signer = match lineage.hops.first() {
        Some(Hop {
            admission: Admission::Client,
            signer,
        }) if lineage.head_claimed && !signer.is_empty() => Some(signer.as_str()),
        _ => None,
    };
    let owner = match (claimed_signer, lineage_root(&lineage.hops)) {
        (None, LineageRoot::AutomatedTrigger) => {
            automated_trigger_owner(node, node_did, agent_did).await?
        }
        _ => None,
    };
    Ok(filing_recipient(
        claimed_signer,
        &lineage.hops,
        owner.as_deref(),
    ))
}

/// The owner a trigger's run asks. A Node-tier Agent's run asks the Node's
/// owner. A tenant's Agent has no owner the runtime observes for it, so its
/// run asks no one.
#[cfg(feature = "embedded-node")]
pub(crate) async fn automated_trigger_owner(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    let tier = gents_store::identity::resolve_agent_tier(node, node_did, agent_did).await?;
    if tier.tenant_id.is_some() || tier.is_tenant_bounded() {
        Ok(None)
    } else {
        node_owner(node, node_did).await
    }
}

#[cfg(feature = "embedded-node")]
pub(crate) struct RequestLineage {
    pub(crate) hops: Vec<Hop>,
    pub(crate) head_claimed: bool,
    pub(crate) ask_withheld: bool,
}

/// The filing request's admission, then each parent's while the request
/// before it is a continuation: through its stored parent link, and only when
/// its signed source request is that parent; a parent it does not name reads
/// as `Other`. Also reports whether the head request has been claimed and
/// whether any hop in the continuation lineage withholds asking.
#[cfg(feature = "embedded-node")]
pub(crate) async fn lineage_with_claim(
    access: &ConfigAccess,
    request_doc_id: &str,
) -> Result<RequestLineage> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    let mut hops = Vec::new();
    let mut head_claimed = false;
    let mut ask_withheld = false;
    let mut seen = rapidhash::RapidHashSet::default();
    let mut next: Option<Step> = Some((request_doc_id.to_owned(), None));
    while let Some((doc_id, named_source)) = next.take() {
        if !seen.insert(doc_id.clone()) {
            break;
        }
        let query = Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_ID)
                .field(fields::INPUT)
                .field(fields::LIFECYCLE_STATE)
                .field(fields::EXECUTION_GENERATION)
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
        if hops.is_empty() {
            head_claimed = row.execution_generation.is_some()
                && row
                    .lifecycle_state
                    .is_some_and(|state| state != RequestLifecycleState::Pending);
        }
        if row.input.as_ref().is_some_and(|input| input.withhold_ask) {
            ask_withheld = true;
        }
        let (hop, parent) = hop(&row, named_source);
        hops.push(hop);
        next = parent;
    }
    Ok(RequestLineage {
        hops,
        head_claimed,
        ask_withheld,
    })
}

/// The lineage of each of `request_docs`. One that cannot be read to its root
/// ends early and so has no root.
pub(crate) async fn lineages_in_txn(
    txn: &ConfigApplyTxn<'_>,
    request_docs: RapidHashSet<String>,
) -> std::result::Result<RapidHashMap<String, Vec<Hop>>, ConfigClientError> {
    const BATCH: usize = 200;
    let mut rows: RapidHashMap<String, AgentRequestRow> = RapidHashMap::default();
    let mut unread: Vec<String> = request_docs.iter().cloned().collect();
    let mut known = request_docs.clone();
    while !unread.is_empty() {
        let mut parents = Vec::new();
        for batch in unread.chunks(BATCH) {
            let ids: Vec<String> = batch
                .iter()
                .map(|id| format!("\"{}\"", escape_graphql_string(id)))
                .collect();
            let read = txn
                .cursor_rows(
                    "AgentRequest",
                    "_docID request_id admission_kind admission_signer_did runtime_source_kind runtime_source_request_id caused_by_parent_request_doc_id",
                    &format!("_docID: {{ _in: [{}] }}", ids.join(", ")),
                )
                .await?;
            for value in read {
                let Some(doc_id) = value["_docID"].as_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(row) = serde_json::from_value::<AgentRequestRow>(value) else {
                    continue;
                };
                if let (_, Some((parent, _))) = hop(&row, None) {
                    if known.insert(parent.clone()) {
                        parents.push(parent);
                    }
                }
                rows.insert(doc_id, row);
            }
        }
        unread = parents;
    }
    Ok(request_docs
        .into_iter()
        .map(|doc_id| {
            let lineage = read_lineage(&rows, &doc_id);
            (doc_id, lineage)
        })
        .collect())
}

fn read_lineage(rows: &RapidHashMap<String, AgentRequestRow>, request_doc: &str) -> Vec<Hop> {
    let mut lineage = Vec::new();
    let mut seen = RapidHashSet::default();
    let mut next: Option<Step> = Some((request_doc.to_owned(), None));
    while let Some((doc_id, named_source)) = next.take() {
        let Some(row) = rows.get(&doc_id) else {
            break;
        };
        if !seen.insert(doc_id) {
            break;
        }
        let (hop, parent) = hop(row, named_source);
        lineage.push(hop);
        next = parent;
    }
    lineage
}

/// The Node document's native owner, as the runtime reading its own Node
/// observes it.
#[cfg(feature = "embedded-node")]
pub(crate) async fn node_owner(node: &Arc<EmbeddedNode>, node_did: &str) -> Result<Option<String>> {
    let runtime = identity::Did::new(node_did)?;
    ConfigAccess::transact_local_readonly(
        node,
        Some(runtime),
        "question.addressee.node_owner",
        |txn| {
            Box::pin(async move { Ok::<_, anyhow::Error>(node_owner_in_txn(txn, node_did).await?) })
        },
    )
    .await
}

/// The Node document's native owner, or `None` when the caller cannot observe it.
pub(crate) async fn node_owner_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> std::result::Result<Option<String>, ConfigClientError> {
    let filter = format!(
        r#"node_did: {{ _eq: "{}" }}"#,
        escape_graphql_string(node_did)
    );
    let nodes = txn.cursor_rows("Node", "_docID", &filter).await?;
    let Some(doc_id) = nodes.first().and_then(|row| row["_docID"].as_str()) else {
        return Ok(None);
    };
    let owners = txn.document_owners("Node", &[doc_id.to_owned()]).await?;
    Ok(owners
        .into_iter()
        .find(|observed| observed.doc_id == doc_id && observed.visible)
        .and_then(|observed| observed.owner)
        .map(|owner| owner.as_str().to_owned()))
}

#[cfg(test)]
mod conformance {
    use super::{asks_only, filing_recipient, Admission, Hop};

    #[test]
    fn a_question_is_addressed_as_the_model_says() {
        gents_lean_vocab::families::question_access_filing::replay::<Admission>(|input| {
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
    fn a_reader_has_seen_every_question_as_the_model_says() {
        gents_lean_vocab::families::question_access_sight::replay::<Admission>(|input| {
            let lineage: Vec<Hop> = input
                .lineage
                .iter()
                .map(|hop| Hop {
                    admission: hop.admission,
                    signer: hop.signer.clone(),
                })
                .collect();
            asks_only(&input.reader, &lineage, input.node_owner.as_deref())
        });
    }
}
