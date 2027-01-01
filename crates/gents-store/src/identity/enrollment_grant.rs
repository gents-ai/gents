use std::borrow::Cow;

use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Filter};
use gents_protocol::operations::p2p::EnrollmentLevel;
use rapidhash::RapidHashMap;
use serde_json::{json, Value};

use crate::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError, NodePermission};
use crate::identity::{GrantSet, Recipient};

#[path = "enrollment_grant/level.rs"]
mod level;
#[path = "enrollment_grant/settlement.rs"]
mod settlement;

pub(super) use level::resolve_level_with_reader;
pub use level::{
    ensure_participant_agents_stay_unprivileged, level_step, reach_change_admitted, resolve_level,
    shareable_agents, AgentReach, EnrollmentLevelError, LevelStep,
};

pub use settlement::{
    after_removal, lapse_clock, membership_lapsed, owed_removals, permission_grant_admitted,
    restoration_step, settle_owed_withdrawals, settlement_step, AfterRemoval, RestorationStep,
    SettlementStep,
};
#[cfg(feature = "embedded-node")]
pub(crate) use settlement::{close_owed_removal, owed_removal_receipts};

const RECEIPT_COLLECTION: &str = gents_protocol::schemas::NETWORK_ENROLLMENT_GRANT_NAME;
pub(crate) const NODE_ADMINISTRATOR_RELATION: &str = "administrator";
const AGENT_INVOKER_RELATION: &str = "session_writer";
const NODE_ADMINISTRATOR: &str = "node-administrator";
const AGENT_INVOKER_PREFIX: &str = "agent-invoker:";

/// One native tuple an explicit enrollment grant derives for its member
/// (Lean `Identity.EnrollmentGrant.Tuple`): the Node document's
/// `administrator` relation, `session_writer` on one Agent document, or one
/// direct node permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollmentGrantTuple {
    NodeAdministrator,
    AgentInvoker(String),
    Permission(NodePermission),
}

/// The document relation a tuple is.
pub(crate) struct TupleRelation<'a> {
    pub(crate) collection: &'static str,
    pub(crate) doc_id: &'a str,
    pub(crate) relation: &'static str,
}

impl EnrollmentGrantTuple {
    pub fn name(&self) -> Cow<'static, str> {
        match self {
            Self::NodeAdministrator => NODE_ADMINISTRATOR.into(),
            Self::AgentInvoker(agent) => format!("{AGENT_INVOKER_PREFIX}{agent}").into(),
            Self::Permission(permission) => permission.as_str().into(),
        }
    }

    /// A tuple a receipt names: one this build derives, or a native node
    /// permission the enrolled-User set no longer contains (Lean `retired`).
    /// A name that is no native node permission is refused, so a permission
    /// dropped from the native set fails the receipt's load.
    pub fn parse(name: &str) -> Option<Self> {
        if name == NODE_ADMINISTRATOR {
            return Some(Self::NodeAdministrator);
        }
        if let Some(agent) = name.strip_prefix(AGENT_INVOKER_PREFIX) {
            return (!agent.is_empty()).then(|| Self::AgentInvoker(agent.to_owned()));
        }
        NodePermission::parse(name).map(Self::Permission)
    }

    /// Exactly the authority an approval at `level` derives (Lean
    /// `Level.tuples`), a participant's Agents being Agent documents.
    pub fn of_level(level: &EnrollmentLevel) -> Vec<Self> {
        let (relations, recipient) = match level {
            EnrollmentLevel::Peer => return Vec::new(),
            EnrollmentLevel::Operator => (vec![Self::NodeAdministrator], Recipient::EnrolledUser),
            EnrollmentLevel::Participant { agents } => (
                agents.iter().cloned().map(Self::AgentInvoker).collect(),
                Recipient::ParticipantUser,
            ),
        };
        relations
            .into_iter()
            .chain(
                GrantSet::for_recipient(recipient)
                    .direct
                    .iter()
                    .flat_map(|set| set.permissions())
                    .copied()
                    .map(Self::Permission),
            )
            .collect()
    }

    /// Lean `derivable`.
    pub(super) fn derivable(&self) -> bool {
        matches!(self, Self::AgentInvoker(_))
            || Self::of_level(&EnrollmentLevel::Operator).contains(self)
    }

    /// Lean `Tuple.relation`: a relation only a manager of the User-owned
    /// document may change, or none for a node permission.
    pub(crate) fn relation<'a>(&'a self, node_doc_id: &'a str) -> Option<TupleRelation<'a>> {
        match self {
            Self::NodeAdministrator => Some(TupleRelation {
                collection: "Node",
                doc_id: node_doc_id,
                relation: NODE_ADMINISTRATOR_RELATION,
            }),
            Self::AgentInvoker(agent) => Some(TupleRelation {
                collection: "Agent",
                doc_id: agent,
                relation: AGENT_INVOKER_RELATION,
            }),
            Self::Permission(_) => None,
        }
    }

    pub(crate) fn is_relation(&self) -> bool {
        !matches!(self, Self::Permission(_))
    }
}

/// The durable receipt one grant writes before issuing any tuple (Lean
/// `Receipt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentGrantReceipt {
    pub doc_id: String,
    pub request_id: String,
    pub member_did: String,
    /// The full level the approver selected, including independently held tuples.
    pub requested: Vec<EnrollmentGrantTuple>,
    pub tuples: Vec<EnrollmentGrantTuple>,
    pub withdrawn: bool,
    /// The withdrawal of the document relations it recorded is owed (Lean
    /// `Receipt.owed`).
    pub owed: bool,
    /// Those relations' restoration is owed after a takeover (Lean
    /// `Receipt.restore`).
    pub restore: bool,
}

impl EnrollmentGrantReceipt {
    /// The level this receipt's approval named (Lean `Level.named`), a
    /// participant's Agents being the documents it requested.
    pub fn level(&self) -> EnrollmentLevel {
        if self.requested.is_empty() {
            EnrollmentLevel::Peer
        } else if self
            .requested
            .contains(&EnrollmentGrantTuple::NodeAdministrator)
        {
            EnrollmentLevel::Operator
        } else {
            EnrollmentLevel::Participant {
                agents: self
                    .requested
                    .iter()
                    .filter_map(|tuple| match tuple {
                        EnrollmentGrantTuple::AgentInvoker(agent) => Some(agent.clone()),
                        _ => None,
                    })
                    .collect(),
            }
        }
    }

    /// Lean `accounts`.
    pub fn accounts(&self, member: &str, tuple: &EnrollmentGrantTuple) -> bool {
        !self.withdrawn && self.member_did == member && self.tuples.contains(tuple)
    }
}

/// Lean `owedFor`.
pub fn withdrawal_owed(member: &str, receipts: &[EnrollmentGrantReceipt]) -> bool {
    receipts
        .iter()
        .any(|receipt| receipt.owed && receipt.member_did == member)
}

/// Lean `owes`.
pub fn owes_tuple(
    member: &str,
    tuple: &EnrollmentGrantTuple,
    receipts: &[EnrollmentGrantReceipt],
) -> bool {
    tuple.is_relation()
        && receipts.iter().any(|receipt| {
            receipt.owed && receipt.member_did == member && receipt.tuples.contains(tuple)
        })
}

/// The tuples of `want` a new grant for `member` records (Lean `record`):
/// every one except those held independently, that is, natively present,
/// accounted for by no live receipt and not an owed withdrawal.
pub fn plan_grant(
    member: &str,
    want: &[EnrollmentGrantTuple],
    held: &[EnrollmentGrantTuple],
    receipts: &[EnrollmentGrantReceipt],
) -> Vec<EnrollmentGrantTuple> {
    want.iter()
        .filter(|tuple| {
            !held.contains(tuple)
                || receipts
                    .iter()
                    .any(|receipt| receipt.accounts(member, tuple))
                || owes_tuple(member, tuple, receipts)
        })
        .cloned()
        .collect()
}

/// The tuples revoking `revoked` withdraws (Lean `removedBy`): those it
/// recorded that no other live receipt still accounts for.
pub fn plan_withdrawal(
    revoked: &EnrollmentGrantReceipt,
    receipts: &[EnrollmentGrantReceipt],
) -> Vec<EnrollmentGrantTuple> {
    revoked
        .tuples
        .iter()
        .filter(|tuple| {
            !receipts.iter().any(|receipt| {
                receipt.request_id != revoked.request_id
                    && receipt.accounts(&revoked.member_did, tuple)
            })
        })
        .cloned()
        .collect()
}

/// The tuples revoking `member`'s membership withdraws (Lean `revokeMember`):
/// every tuple any of its live receipts recorded, retired ones included.
pub fn plan_membership_withdrawal(
    member: &str,
    receipts: &[EnrollmentGrantReceipt],
) -> Vec<EnrollmentGrantTuple> {
    let mut tuples = Vec::new();
    for tuple in receipts
        .iter()
        .filter(|receipt| !receipt.withdrawn && receipt.member_did == member)
        .flat_map(|receipt| receipt.tuples.iter().cloned())
    {
        if !tuples.contains(&tuple) {
            tuples.push(tuple);
        }
    }
    tuples
}

/// Lean `Identity.EnrollmentGrant.retryAdmitted`.
fn retry_admitted(
    requested: &[EnrollmentGrantTuple],
    recorded: &[EnrollmentGrantTuple],
    held: &[EnrollmentGrantTuple],
) -> bool {
    requested
        .iter()
        .all(|tuple| recorded.contains(tuple) || held.contains(tuple))
}

/// The tuples a repeated grant of a live receipt issues again (Lean
/// `reissued`): those it recorded and requested that this build still derives.
/// Lean also skips tuples the member holds; issuing a held native tuple changes
/// nothing.
pub fn plan_reissue(receipt: &EnrollmentGrantReceipt) -> Vec<EnrollmentGrantTuple> {
    receipt
        .tuples
        .iter()
        .filter(|tuple| tuple.derivable() && receipt.requested.contains(tuple))
        .cloned()
        .collect()
}

/// The still-derived node permissions accounted for by `member`'s surviving
/// live receipts (Lean `survivingPermissions`), re-issued once settlement
/// clears `member`'s owed relation removals.
pub fn surviving_permissions(
    member: &str,
    receipts: &[EnrollmentGrantReceipt],
) -> Vec<NodePermission> {
    let mut permissions = Vec::new();
    for tuple in receipts
        .iter()
        .filter(|receipt| !receipt.withdrawn && receipt.member_did == member)
        .flat_map(|receipt| &receipt.tuples)
    {
        if let EnrollmentGrantTuple::Permission(permission) = tuple {
            if tuple.derivable() && !permissions.contains(permission) {
                permissions.push(*permission);
            }
        }
    }
    permissions
}

/// The receipts a withdrawal the runtime runs leaves owing the withdrawal of
/// their document relations (Lean `oweRevoke`, `oweRevokeMember`): those of
/// `retired` that accounted for one the withdrawal removes.
pub fn plan_owing(
    member: &str,
    retired: &[&EnrollmentGrantReceipt],
    removed: &[EnrollmentGrantTuple],
) -> Vec<String> {
    retired
        .iter()
        .filter(|receipt| {
            removed
                .iter()
                .any(|tuple| tuple.is_relation() && receipt.accounts(member, tuple))
        })
        .map(|receipt| receipt.doc_id.clone())
        .collect()
}

/// Close a receipt's restoration once the withdrawal removes every relation
/// it could restore (Lean `clearRestoreWhen`).
fn plan_closed_restorations(
    member: &str,
    receipts: &[EnrollmentGrantReceipt],
    removed: &[EnrollmentGrantTuple],
) -> Vec<String> {
    receipts
        .iter()
        .filter(|receipt| {
            receipt.restore
                && receipt.member_did == member
                && receipt.tuples.iter().any(EnrollmentGrantTuple::is_relation)
                && receipt
                    .tuples
                    .iter()
                    .all(|tuple| !tuple.is_relation() || removed.contains(tuple))
        })
        .map(|receipt| receipt.doc_id.clone())
        .collect()
}

fn decode_receipt(row: &Value) -> Result<EnrollmentGrantReceipt, EnrollmentGrantError> {
    let malformed = EnrollmentGrantError::MalformedReceipt;
    let field = |name: &str| {
        row[name]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| malformed(format!("no {name}")))
    };
    let tuples = |key: &str| match &row[key] {
        Value::Null => Ok(Vec::new()),
        Value::Array(names) => names
            .iter()
            .map(|name| {
                name.as_str()
                    .and_then(EnrollmentGrantTuple::parse)
                    .ok_or_else(|| malformed(format!("unknown tuple {name}")))
            })
            .collect(),
        other => Err(malformed(format!("{key} is {other}"))),
    };
    Ok(EnrollmentGrantReceipt {
        doc_id: field("_docID")?,
        request_id: field("request_id")?,
        member_did: field("member_did")?,
        requested: tuples("requested")?,
        tuples: tuples("tuples")?,
        withdrawn: !row["withdrawn_at"].is_null(),
        owed: !row["withdrawal_owed_at"].is_null(),
        restore: !row["restoration_owed_at"].is_null(),
    })
}

/// Every receipt the runtime `runtime` reads for `member`. Only receipts the
/// runtime principal owns count: any actor admitted to create documents can
/// create a row in this collection, and only the runtime writes receipts.
pub async fn load_enrollment_grant_receipts(
    runtime: &ConfigAccess,
    member: &str,
) -> Result<Vec<EnrollmentGrantReceipt>, EnrollmentGrantError> {
    load_enrollment_grant_receipts_owned_by(runtime, &principal(runtime)?, member).await
}

/// [`load_enrollment_grant_receipts`] read as `access`'s actor, keeping the
/// receipts `runtime` owns.
/// Over HTTP the store answers ownership only for the endpoint's own
/// principal, so a reader other than the runtime must be embedded access.
pub async fn load_enrollment_grant_receipts_owned_by(
    access: &ConfigAccess,
    runtime: &identity::Did,
    member: &str,
) -> Result<Vec<EnrollmentGrantReceipt>, EnrollmentGrantError> {
    let rendered = receipt_query(Filter::eq(fields::MEMBER_DID, member));
    let response = access
        .read_for_decision(&rendered)
        .await
        .map_err(EnrollmentGrantError::Read)?;
    keep_runtime_owned(access, runtime, &response).await
}

/// The receipt the runtime `runtime` wrote for each of `request_ids`, keyed by
/// request, in one read and one ownership check. A request without a receipt
/// has no entry.
pub async fn load_enrollment_grant_receipts_for_requests(
    runtime: &ConfigAccess,
    request_ids: &[&str],
) -> Result<RapidHashMap<String, EnrollmentGrantReceipt>, EnrollmentGrantError> {
    let mut receipts = RapidHashMap::default();
    if request_ids.is_empty() {
        return Ok(receipts);
    }
    let rendered = receipt_query(Filter::any_of(
        fields::REQUEST_ID,
        request_ids.iter().copied(),
    ));
    let response = runtime
        .read_for_decision(&rendered)
        .await
        .map_err(EnrollmentGrantError::Read)?;
    for receipt in keep_runtime_owned(runtime, &principal(runtime)?, &response).await? {
        if !request_ids.contains(&receipt.request_id.as_str()) {
            return Err(EnrollmentGrantError::MalformedReceipt(format!(
                "receipt of request {} answered a read that did not name it",
                receipt.request_id
            )));
        }
        if let Some(other) = receipts.insert(receipt.request_id.clone(), receipt) {
            return Err(EnrollmentGrantError::MalformedReceipt(format!(
                "request {} has more than one receipt",
                other.request_id
            )));
        }
    }
    Ok(receipts)
}

pub(crate) fn principal(access: &ConfigAccess) -> Result<identity::Did, EnrollmentGrantError> {
    access
        .actor_did()
        .ok_or(EnrollmentGrantError::UnnamedRuntime)
        .and_then(|did| identity::Did::new(&did).map_err(EnrollmentGrantError::RuntimeIdentity))
}

fn owned_by(
    owners: &[query::owners::DocumentOwnerObservation],
    runtime: &identity::Did,
    doc_id: &str,
) -> bool {
    owners.iter().any(|owner| {
        owner.doc_id == doc_id && owner.visible && owner.owner.as_ref() == Some(runtime)
    })
}

/// The documents of `collection` among `doc_ids` that `runtime` owns. A
/// document's owner never changes, so owners observed in a later snapshot than
/// the rows still decide which rows the runtime wrote.
pub(crate) async fn runtime_owned_ids(
    access: &ConfigAccess,
    runtime: &identity::Did,
    collection: &'static str,
    doc_ids: Vec<String>,
) -> Result<Vec<String>, ConfigClientError> {
    if doc_ids.is_empty() {
        return Ok(doc_ids);
    }
    let owners = access
        .transact_readonly("enrollment_grant.owners", |txn| {
            let doc_ids = &doc_ids;
            Box::pin(async move { txn.document_owners_as(runtime, collection, doc_ids).await })
        })
        .await?;
    Ok(doc_ids
        .into_iter()
        .filter(|doc_id| owned_by(&owners, runtime, doc_id))
        .collect())
}

pub(crate) async fn keep_runtime_owned(
    access: &ConfigAccess,
    runtime: &identity::Did,
    response: &Value,
) -> Result<Vec<EnrollmentGrantReceipt>, EnrollmentGrantError> {
    access
        .transact_readonly("enrollment_grant.owners", |txn| {
            Box::pin(keep_runtime_owned_in_txn(txn, runtime, response))
        })
        .await
}

pub(super) async fn keep_runtime_owned_in_txn(
    txn: &ConfigApplyTxn<'_>,
    runtime: &identity::Did,
    response: &Value,
) -> Result<Vec<EnrollmentGrantReceipt>, EnrollmentGrantError> {
    let rows = gents_protocol::graphql::graphql_rows_from_response(response, RECEIPT_COLLECTION);
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect();
    let owners = txn
        .document_owners_as(runtime, RECEIPT_COLLECTION, &ids)
        .await
        .map_err(EnrollmentGrantError::Read)?;
    rows.iter()
        .filter(|row| {
            row["_docID"]
                .as_str()
                .is_some_and(|id| owned_by(&owners, runtime, id))
        })
        .map(decode_receipt)
        .collect()
}

fn receipt_query(filter: Filter<fields::Doc>) -> gents_protocol::document_query::Rendered {
    use gents_protocol::document_query::{Query, Selection};
    Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::MEMBER_DID)
            .field(fields::REQUESTED)
            .field(fields::TUPLES)
            .field(fields::WITHDRAWN_AT)
            .field(fields::WITHDRAWAL_OWED_AT)
            .field(fields::RESTORATION_OWED_AT),
    )
    .filter(filter)
    .render()
}

/// What an explicit enrollment grant recorded and issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentGrantOutcome {
    pub recorded: Vec<EnrollmentGrantTuple>,
    /// The request already had a live receipt; its still-derived tuples were
    /// reissued.
    pub reissued: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentGrantError {
    #[error("enrollment {request_id} was revoked; its grant is not reissued")]
    Withdrawn { request_id: String },
    #[error("enrollment {request_id} was already denied; nothing was granted")]
    RequestDenied { request_id: String },
    #[error(
        "Agent {agent_doc_id} is shared with a live participant enrollment ({request_id}); \
         revoking that participant enrollment is required before giving the Agent reach to \
         Node administration"
    )]
    ParticipantAgentWouldReachAdministration {
        agent_doc_id: String,
        request_id: String,
    },
    #[error("enrollment grant receipt is malformed: {0}")]
    MalformedReceipt(String),
    #[error("enrollment grant receipt names an invalid member")]
    MemberIdentity(#[source] identity::Error),
    #[error("the runtime access names no principal, so its receipts cannot be told from others")]
    UnnamedRuntime,
    #[error("the runtime access names an invalid principal")]
    RuntimeIdentity(#[source] identity::Error),
    #[error("reading enrollment grant receipts failed")]
    Read(#[source] ConfigClientError),
    #[error(
        "enrollment {request_id} was already granted other authority; approve it at the level \
         and with the Agents it was granted, or deny it"
    )]
    LevelDiffers { request_id: String },
    #[error(
        "an earlier enrollment of this member still owes the withdrawal of access outside this \
         level, and the approver may not settle it; connect as the Node owner, then approve again"
    )]
    LevelUnsettled,
    #[error("enrollment {request_id} depended on access that has since been withdrawn; deny it and approve a new request")]
    IndependentAccessLost { request_id: String },
    #[error("settlement requires access to the same embedded Node as the runtime")]
    SettlementRequiresLocal,
    #[error(
        "an earlier enrollment of this member owes a withdrawal that the runtime did not settle \
         for the approver; nothing was granted"
    )]
    Settle(#[source] crate::identity::RemoteAgentProvisionError),
    #[error("the enrollment operation stopped before it finished")]
    Interrupted,
    #[error(
        "this member's current enrollment grants more than this level; revoke that enrollment, \
         then approve this one"
    )]
    LevelExceeded,
    #[error("the requested Agents could not be verified in the enrollment transaction")]
    LevelCheck(#[source] EnrollmentLevelError),
    #[error("observing what the enrollment member already holds failed; nothing was granted")]
    Observe(#[source] ConfigClientError),
    #[error("recording the enrollment grant receipt failed; nothing was granted")]
    Record(#[source] ConfigClientError),
    #[error("the enrollment grant receipt create returned no document")]
    RecordUnconfirmed(#[source] gents_protocol::graphql::GraphqlError),
    #[error(
        "issuing {tuple} failed; the authority this grant had issued was removed and its \
         receipt kept, so approving the request again reissues it"
    )]
    Issue {
        tuple: Box<str>,
        #[source]
        source: ConfigClientError,
    },
    #[error(
        "issuing {tuple} failed, and removing {removing} afterwards failed too; the receipt \
         is kept, so approving the request again reissues its tuples and denying or revoking \
         it withdraws them"
    )]
    IssueNotAbandoned {
        tuple: Box<str>,
        removing: Box<str>,
        #[source]
        source: ConfigClientError,
    },
    #[error("revoking the derived {tuple} failed; the revocation was not published")]
    Revoke {
        tuple: Box<str>,
        #[source]
        source: ConfigClientError,
    },
    #[error("retiring the enrollment grant receipt failed")]
    Retire(#[source] ConfigClientError),
    #[error("the enrollment grant receipt was not retired")]
    RetireUnconfirmed,
}

impl crate::config_client::TransactionFailure for EnrollmentGrantError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::LevelCheck(error) => error.config_client_error(),
            Self::Read(error)
            | Self::Observe(error)
            | Self::Record(error)
            | Self::Retire(error)
            | Self::Issue { source: error, .. }
            | Self::IssueNotAbandoned { source: error, .. }
            | Self::Revoke { source: error, .. } => Some(error),
            _ => None,
        }
    }
}

impl From<ConfigClientError> for EnrollmentGrantError {
    fn from(error: ConfigClientError) -> Self {
        Self::Record(error)
    }
}

/// Grant `member` the authority `want` one verified client enrollment derives
/// (Lean `Identity.EnrollmentGrant.grant`, `levelStep`). `owner` manages the
/// Node and Agent documents, so it can observe and add their relations;
/// `runtime` is the runtime principal that writes the receipt; `nac_owner`
/// issues the node permissions as the NAC owner, the only actor native admits
/// for the admin-class ones (`Identity.NodeProvisioning.nacOwner`): the
/// runtime principal in process, whose NAC changes are issued as the owner, or
/// the owning User's own client. A relation withdrawal outside `want` that an
/// earlier enrollment of the member owes is settled first as `owner` (Lean
/// `LevelStep.settleFirst`): in process under the client-access gate, and for
/// a client over HTTP by one owed-settlement pass of the runtime it reaches.
/// The receipt is committed before any tuple is issued, so an interrupted
/// grant never leaves authority that revocation cannot find; a repeated grant of a request with a live receipt reissues
/// its still-derived tuples.
pub async fn grant_enrollment_authority(
    owner: &ConfigAccess,
    runtime: &ConfigAccess,
    nac_owner: &ConfigAccess,
    node_doc_id: &str,
    request_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<EnrollmentGrantOutcome, EnrollmentGrantError> {
    #[cfg(feature = "embedded-node")]
    if let Some(node) = runtime.local_node() {
        let owner = crate::identity::enrollment_gate::on_node(node, owner).await?;
        let node = node.clone();
        let (owner, runtime, nac_owner) = (owner, runtime.clone(), nac_owner.clone());
        let (node_doc_id, request_id, member, want) = (
            node_doc_id.to_owned(),
            request_id.to_owned(),
            member.clone(),
            want.to_vec(),
        );
        return super::enrollment_gate::to_completion(
            async move {
                let decision = super::enrollment_gate::lock_client_access_gate(&node).await;
                grant_serialized(
                    &decision,
                    NativeTuples {
                        owner: &owner,
                        runtime: &runtime,
                        nac_owner: &nac_owner,
                        node_doc_id: &node_doc_id,
                        member: &member,
                    },
                    &request_id,
                    &want,
                )
                .await
            },
            EnrollmentGrantError::Interrupted,
        )
        .await;
    }
    if let ConfigAccess::Graphql(endpoint) = owner {
        let receipts = load_enrollment_grant_receipts(runtime, member.as_str()).await?;
        if level_step(&receipts, request_id, member.as_str(), want) == LevelStep::SettleFirst {
            use crate::config_client::owed::OwedPass as _;
            crate::config_client::owed::EndpointPass {
                endpoint,
                node_did: principal(runtime)?.as_str(),
            }
            .pass()
            .await
            .map_err(EnrollmentGrantError::Settle)?;
        }
    }
    let tuples = NativeTuples {
        owner,
        runtime,
        nac_owner,
        node_doc_id,
        member,
    };
    grant_with(
        &tuples,
        owner,
        runtime,
        node_doc_id,
        request_id,
        member,
        want,
    )
    .await
}

#[cfg(feature = "embedded-node")]
pub(super) async fn grant_serialized(
    _decision: &super::enrollment_gate::ClientAccessGuard,
    tuples: NativeTuples<'_>,
    request_id: &str,
    want: &[EnrollmentGrantTuple],
) -> Result<EnrollmentGrantOutcome, EnrollmentGrantError> {
    let NativeTuples {
        owner,
        runtime,
        node_doc_id,
        member,
        ..
    } = tuples;
    let receipts = load_enrollment_grant_receipts(runtime, member.as_str()).await?;
    if level_step(&receipts, request_id, member.as_str(), want) == LevelStep::SettleFirst {
        settlement::settle_member(owner, runtime, node_doc_id, member.as_str()).await?;
    }
    grant_with(
        &tuples,
        owner,
        runtime,
        node_doc_id,
        request_id,
        member,
        want,
    )
    .await
}

/// One member's native tuples on one Node: the document relations, written by
/// a manager of the documents, and node permissions, written by the NAC
/// owner.
pub(crate) trait TupleChanges {
    async fn issue(&self, tuple: &EnrollmentGrantTuple) -> Result<(), ConfigClientError>;
    async fn remove(&self, tuple: &EnrollmentGrantTuple) -> Result<(), ConfigClientError>;
}

pub(crate) struct NativeTuples<'a> {
    pub(crate) owner: &'a ConfigAccess,
    pub(crate) runtime: &'a ConfigAccess,
    pub(crate) nac_owner: &'a ConfigAccess,
    pub(crate) node_doc_id: &'a str,
    pub(crate) member: &'a identity::Did,
}

impl TupleChanges for NativeTuples<'_> {
    async fn issue(&self, tuple: &EnrollmentGrantTuple) -> Result<(), ConfigClientError> {
        if let Some(relation) = tuple.relation(self.node_doc_id) {
            self.owner
                .add_enrollment_relationship(
                    relation.collection,
                    relation.doc_id,
                    relation.relation,
                    self.member,
                )
                .await?;
        }
        if let EnrollmentGrantTuple::Permission(permission) = tuple {
            self.nac_owner
                .grant_node_permission(self.member, *permission)
                .await?;
        }
        Ok(())
    }

    async fn remove(&self, tuple: &EnrollmentGrantTuple) -> Result<(), ConfigClientError> {
        if let Some(relation) = tuple.relation(self.node_doc_id) {
            let removed = self
                .owner
                .delete_actor_relationship(
                    relation.collection,
                    relation.doc_id,
                    relation.relation,
                    self.member,
                )
                .await;
            if let Err(error) = removed {
                if !document_deleted(self.runtime, tuple).await? {
                    return Err(error);
                }
            }
        }
        if let EnrollmentGrantTuple::Permission(permission) = tuple {
            self.nac_owner
                .revoke_node_permission(self.member, *permission)
                .await?;
        }
        Ok(())
    }
}

/// Whether the Agent `tuple` names is authoritatively absent from native DAC
/// registration. An ACP-hidden document is still registered in DAC (`Ok(false)`),
/// so an inaccessible document never closes removal debt or skips cleanup.
async fn document_deleted(
    runtime: &ConfigAccess,
    tuple: &EnrollmentGrantTuple,
) -> Result<bool, ConfigClientError> {
    let EnrollmentGrantTuple::AgentInvoker(agent) = tuple else {
        return Ok(false);
    };
    #[cfg(feature = "embedded-node")]
    if runtime.local_node().is_some() {
        return runtime
            .transact_readonly("enrollment_grant.document_deleted", |txn| {
                Box::pin(async move { txn.document_unregistered_in_dac("Agent", agent).await })
            })
            .await;
    }
    #[cfg(not(feature = "embedded-node"))]
    let _ = (runtime, agent);
    Ok(false)
}

/// Recheck the exact Agents selected before any receipt is written or reissued.
async fn check_shareable(
    txn: &ConfigApplyTxn<'_>,
    owner: &ConfigAccess,
    runtime: &identity::Did,
    node_doc_id: &str,
    want: &[EnrollmentGrantTuple],
) -> Result<(), EnrollmentGrantError> {
    #[cfg(not(feature = "embedded-node"))]
    let _ = (txn, owner, runtime, node_doc_id);
    let agents: Vec<_> = want
        .iter()
        .filter_map(|tuple| match tuple {
            EnrollmentGrantTuple::AgentInvoker(doc_id) => Some(doc_id.clone()),
            _ => None,
        })
        .collect();
    if agents.is_empty() {
        return Ok(());
    }
    #[cfg(feature = "embedded-node")]
    {
        let manager = principal(owner)?;
        let checked =
            level::resolve_participant(txn, &manager, runtime.as_str(), node_doc_id, &agents)
                .await
                .map_err(EnrollmentGrantError::LevelCheck)?;
        if checked == want {
            return Ok(());
        }
    }
    Err(EnrollmentGrantError::LevelCheck(
        EnrollmentLevelError::SnapshotRequired,
    ))
}

/// Whether the runtime has already published a terminal denial for `request_id`.
pub(super) async fn request_is_denied_in_txn(
    txn: &ConfigApplyTxn<'_>,
    runtime_did: &identity::Did,
    request_id: &str,
) -> Result<bool, EnrollmentGrantError> {
    if !txn
        .has_collection(gents_protocol::schemas::NETWORK_ENROLLMENT_DECISION_NAME)
        .map_err(EnrollmentGrantError::Read)?
    {
        return Ok(false);
    }
    use gents_protocol::document_query::{
        fields::network_enrollment_decision as fields, Filter, Query, Selection,
    };
    let query = Query::select(Selection::doc_id().field(fields::DECISION))
        .filter(
            Filter::eq(fields::REQUEST_ID, request_id).and(Filter::eq(fields::DECISION, "denied")),
        )
        .render();
    let response = txn.run(&query).await.map_err(EnrollmentGrantError::Read)?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(
        &response,
        gents_protocol::schemas::NETWORK_ENROLLMENT_DECISION_NAME,
    );
    if rows.is_empty() {
        return Ok(false);
    }
    let ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(false);
    }
    let owners = txn
        .document_owners_as(
            runtime_did,
            gents_protocol::schemas::NETWORK_ENROLLMENT_DECISION_NAME,
            &ids,
        )
        .await
        .map_err(EnrollmentGrantError::Read)?;
    Ok(ids.iter().any(|id| owned_by(&owners, runtime_did, id)))
}

async fn observe_held_relations_via_owner(
    owner: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<Vec<EnrollmentGrantTuple>, EnrollmentGrantError> {
    let mut held = Vec::new();
    for tuple in want {
        let Some(relation) = tuple.relation(node_doc_id) else {
            continue;
        };
        if owner
            .observe_actor_relationship(
                relation.collection,
                relation.doc_id,
                relation.relation,
                member,
            )
            .await
            .map_err(EnrollmentGrantError::Observe)?
        {
            held.push(tuple.clone());
        }
    }
    Ok(held)
}

#[cfg(feature = "embedded-node")]
async fn observe_held_relations_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<Option<Vec<EnrollmentGrantTuple>>, EnrollmentGrantError> {
    let manager = principal(owner)?;
    let mut held = Vec::new();
    for tuple in want {
        let Some(relation) = tuple.relation(node_doc_id) else {
            continue;
        };
        match txn
            .managed_relations(&manager, relation.collection, relation.doc_id)
            .await
        {
            Ok((_, relations)) => {
                if relations
                    .iter()
                    .any(|rel| rel.relation == relation.relation && rel.subject == member.as_str())
                {
                    held.push(tuple.clone());
                }
            }
            Err(ConfigClientError::TransactionAuthorizationUnsupported) => return Ok(None),
            Err(error) => return Err(EnrollmentGrantError::Observe(error)),
        }
    }
    Ok(Some(held))
}

/// Observe what `member` currently holds among `want` (DAC relations + direct
/// NAC permissions). Inside a local embedded transaction, DAC relations are
/// read in the exact transaction snapshot via `managed_relations`; on Vera or
/// HTTP homes where transaction-local DAC listing is unsupported, falls back to
/// `owner.observe_actor_relationship` on each transaction attempt.
async fn observe_held_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<Vec<EnrollmentGrantTuple>, EnrollmentGrantError> {
    #[cfg(feature = "embedded-node")]
    let mut held = if runtime.local_node().is_some() {
        match observe_held_relations_in_txn(txn, owner, node_doc_id, member, want).await? {
            Some(relations) => relations,
            None => observe_held_relations_via_owner(owner, node_doc_id, member, want).await?,
        }
    } else {
        observe_held_relations_via_owner(owner, node_doc_id, member, want).await?
    };
    #[cfg(not(feature = "embedded-node"))]
    let mut held = {
        let _ = txn;
        observe_held_relations_via_owner(owner, node_doc_id, member, want).await?
    };
    for provenance in runtime
        .explain_node_subject(member)
        .await
        .map_err(EnrollmentGrantError::Observe)?
    {
        if matches!(provenance.via, acp::nac::PermissionVia::Direct) {
            held.push(EnrollmentGrantTuple::Permission(provenance.permission));
        }
    }
    Ok(held)
}

/// Record a new enrollment grant receipt (or load an existing live receipt on
/// retry) inside `transact_signed_conflict_rebuild`, refreshing `held` and
/// validating level/shareability/denial on every attempt.
pub(super) async fn record_or_load_receipt(
    owner: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    request_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<(EnrollmentGrantReceipt, Vec<EnrollmentGrantReceipt>, bool), EnrollmentGrantError> {
    let query = receipt_query(Filter::eq(fields::MEMBER_DID, member.as_str()));
    let runtime_did = principal(runtime)?;
    runtime
        .transact_signed_conflict_rebuild("enrollment_grant.record", |txn| {
            let (query, runtime_did) = (&query, &runtime_did);
            Box::pin(async move {
                if request_is_denied_in_txn(txn, runtime_did, request_id).await? {
                    return Err(EnrollmentGrantError::RequestDenied {
                        request_id: request_id.to_owned(),
                    });
                }
                let mut receipts =
                    keep_runtime_owned_in_txn(txn, runtime_did, &txn.run(query).await?).await?;
                level_step(&receipts, request_id, member.as_str(), want).admitted(request_id)?;
                check_shareable(txn, owner, runtime_did, node_doc_id, want).await?;
                let held =
                    observe_held_in_txn(txn, owner, runtime, node_doc_id, member, want).await?;
                if let Some(existing) = receipts
                    .iter()
                    .find(|receipt| receipt.request_id == request_id)
                    .cloned()
                {
                    if existing.withdrawn {
                        return Err(EnrollmentGrantError::Withdrawn {
                            request_id: request_id.to_owned(),
                        });
                    }
                    if !retry_admitted(&existing.requested, &existing.tuples, &held) {
                        return Err(EnrollmentGrantError::IndependentAccessLost {
                            request_id: request_id.to_owned(),
                        });
                    }
                    return Ok::<_, EnrollmentGrantError>((existing, receipts, true));
                }
                let recorded = plan_grant(member.as_str(), want, &held, &receipts);
                let requested_names: Vec<_> =
                    want.iter().map(EnrollmentGrantTuple::name).collect();
                let names: Vec<_> = recorded.iter().map(EnrollmentGrantTuple::name).collect();
                let input = json!({
                    "request_id": request_id,
                    "member_did": member.as_str(),
                    "requested": if requested_names.is_empty() { Value::Null } else { json!(requested_names) },
                    "tuples": if names.is_empty() { Value::Null } else { json!(names) },
                    "granted_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "node_doc_id": node_doc_id,
                    "parent_linked": true,
                });
                let taken_over: Vec<&str> = receipts
                    .iter()
                    .filter(|receipt| {
                        receipt.owed
                            && receipt
                                .tuples
                                .iter()
                                .all(|tuple| !tuple.is_relation() || recorded.contains(tuple))
                    })
                    .map(|receipt| receipt.doc_id.as_str())
                    .collect();
                take_over_in_txn(txn, &taken_over).await?;
                let result = txn
                    .execute_client_signed_create(
                        "mutation($input: NetworkEnrollmentGrantMutationInputArg!) { create_NetworkEnrollmentGrant(input: $input) { _docID } }",
                        &json!({ "input": input }),
                        gents_protocol::schemas::NETWORK_ENROLLMENT_GRANT,
                    )
                    .await?;
                let doc_id =
                    gents_protocol::graphql::extract_mutation_doc_id(&result, RECEIPT_COLLECTION)
                        .map_err(EnrollmentGrantError::RecordUnconfirmed)?;
                txn.add_resource_relationship(
                    RECEIPT_COLLECTION,
                    &doc_id,
                    "parent",
                    "nodes",
                    node_doc_id,
                )
                .await?;
                let receipt = EnrollmentGrantReceipt {
                    doc_id,
                    request_id: request_id.to_owned(),
                    member_did: member.as_str().to_owned(),
                    requested: want.to_vec(),
                    tuples: recorded,
                    withdrawn: false,
                    owed: false,
                    restore: false,
                };
                receipts.push(receipt.clone());
                Ok::<_, EnrollmentGrantError>((receipt, receipts, false))
            })
        })
        .await
}

/// [`grant_enrollment_authority`] issuing through `tuples`.
pub(crate) async fn grant_with<T>(
    tuples: &T,
    owner: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    request_id: &str,
    member: &identity::Did,
    want: &[EnrollmentGrantTuple],
) -> Result<EnrollmentGrantOutcome, EnrollmentGrantError>
where
    T: TupleChanges,
{
    let (receipt, receipts, reissued) =
        record_or_load_receipt(owner, runtime, node_doc_id, request_id, member, want).await?;
    // Verify the receipt is still live right before issuing native tuples.
    let current = load_enrollment_grant_receipts(runtime, member.as_str()).await?;
    if !current
        .iter()
        .any(|row| row.doc_id == receipt.doc_id && !row.withdrawn)
    {
        return Err(EnrollmentGrantError::Withdrawn {
            request_id: request_id.to_owned(),
        });
    }
    let recorded = receipt.tuples.clone();
    issue_or_abandon(tuples, &receipt, &receipts).await?;
    Ok(EnrollmentGrantOutcome { recorded, reissued })
}

/// Remove every tuple `receipt` alone accounts for while leaving the receipt
/// live (Lean `Identity.EnrollmentGrant.abandon`).
pub(super) async fn abandon_grant<T>(
    tuples: &T,
    receipt: &EnrollmentGrantReceipt,
    receipts: &[EnrollmentGrantReceipt],
) -> Result<(), (EnrollmentGrantTuple, ConfigClientError)>
where
    T: TupleChanges,
{
    for removed in plan_withdrawal(receipt, receipts) {
        if let Err(error) = tuples.remove(&removed).await {
            return Err((removed, error));
        }
    }
    Ok(())
}

/// Issue the tuples of `receipt` this build derives (Lean `reissued`), one at
/// a time; a retired one is never issued again. When one fails, remove every
/// tuple the receipt alone accounts for and keep the receipt live (Lean
/// `Identity.EnrollmentGrant.abandon`), so a failed grant leaves no authority it
/// issued and a retried grant reissues every still-derived tuple. When a removal fails too, the
/// receipt still accounts for whatever remains, which approving the request again
/// reissues and denying or revoking it withdraws.
async fn issue_or_abandon<T>(
    tuples: &T,
    receipt: &EnrollmentGrantReceipt,
    receipts: &[EnrollmentGrantReceipt],
) -> Result<(), EnrollmentGrantError>
where
    T: TupleChanges,
{
    for tuple in &plan_reissue(receipt) {
        if let Err(source) = tuples.issue(tuple).await {
            if let Err((removed, removal)) = abandon_grant(tuples, receipt, receipts).await {
                tracing::warn!(
                    tuple = %tuple.name(),
                    removing = %removed.name(),
                    error = %removal,
                    "an abandoned enrollment grant kept authority it had issued"
                );
                return Err(EnrollmentGrantError::IssueNotAbandoned {
                    tuple: tuple.name().into(),
                    removing: removed.name().into(),
                    source,
                });
            }
            return Err(EnrollmentGrantError::Issue {
                tuple: tuple.name().into(),
                source,
            });
        }
    }
    Ok(())
}

/// The withdrawal one revocation owes (Lean `revoke`): the live receipt it
/// retires and the tuples only that receipt accounted for. When the runtime
/// runs it, the retired receipts in `owing_doc_ids` owe the document
/// relations' withdrawal instead (Lean `oweRevoke`). Those in
/// `restoring_doc_ids` stop owing restoration of the withdrawn relations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentGrantWithdrawal {
    pub receipt_doc_ids: Vec<String>,
    pub owing_doc_ids: Vec<String>,
    pub restoring_doc_ids: Vec<String>,
    pub member: identity::Did,
    pub tuples: Vec<EnrollmentGrantTuple>,
    /// Additional node permissions accounted for by surviving live receipts of
    /// `member` that must be suspended when `owing_doc_ids` is non-empty so
    /// the withdrawn excess DAC relation cannot be exercised before settlement
    /// removes it (Lean `Identity.EnrollmentGrant.oweRevoke`,
    /// `no_effective_excess_authority_while_owed`).
    pub suspended_permissions: Vec<NodePermission>,
}

impl EnrollmentGrantWithdrawal {
    /// Plan the withdrawal of `request_id`'s live receipt, if it has one.
    pub fn plan(
        request_id: &str,
        receipts: &[EnrollmentGrantReceipt],
    ) -> Result<Option<Self>, EnrollmentGrantError> {
        let Some(revoked) = receipts
            .iter()
            .find(|receipt| receipt.request_id == request_id && !receipt.withdrawn)
        else {
            return Ok(None);
        };
        let tuples = plan_withdrawal(revoked, receipts);
        let owing_doc_ids = plan_owing(&revoked.member_did, &[revoked], &tuples);
        let suspended_permissions = if owing_doc_ids.is_empty() {
            Vec::new()
        } else {
            plan_membership_withdrawal(&revoked.member_did, receipts)
                .into_iter()
                .filter_map(|tuple| match tuple {
                    EnrollmentGrantTuple::Permission(permission)
                        if !tuples.contains(&EnrollmentGrantTuple::Permission(permission)) =>
                    {
                        Some(permission)
                    }
                    _ => None,
                })
                .collect()
        };
        Ok(Some(Self {
            receipt_doc_ids: vec![revoked.doc_id.clone()],
            owing_doc_ids,
            restoring_doc_ids: plan_closed_restorations(&revoked.member_did, receipts, &tuples),
            member: identity::Did::new(&revoked.member_did)
                .map_err(EnrollmentGrantError::MemberIdentity)?,
            tuples,
            suspended_permissions,
        }))
    }

    /// Plan the withdrawal a membership's revocation owes (Lean
    /// `revokeMember`): every live receipt of `member`, whichever request or
    /// renewal issued it, and every tuple they recorded.
    pub fn plan_membership(
        member: &str,
        receipts: &[EnrollmentGrantReceipt],
    ) -> Result<Option<Self>, EnrollmentGrantError> {
        let live: Vec<_> = receipts
            .iter()
            .filter(|receipt| receipt.member_did == member && !receipt.withdrawn)
            .collect();
        if live.is_empty() {
            return Ok(None);
        }
        let tuples = plan_membership_withdrawal(member, receipts);
        Ok(Some(Self {
            receipt_doc_ids: live.iter().map(|receipt| receipt.doc_id.clone()).collect(),
            owing_doc_ids: plan_owing(member, &live, &tuples),
            restoring_doc_ids: plan_closed_restorations(member, receipts, &tuples),
            member: identity::Did::new(member).map_err(EnrollmentGrantError::MemberIdentity)?,
            tuples,
            suspended_permissions: Vec::new(),
        }))
    }

    /// Native node permissions are not transactional, so they are revoked
    /// before the revision commits: a failure leaves the member with less
    /// authority, never more, and the receipt stays live for a retry. They are
    /// revoked as the NAC owner, as they were issued. When a DAC relation
    /// removal is owed (`owing_doc_ids` non-empty), `suspended_permissions`
    /// from surviving narrower receipts are also revoked until settlement
    /// removes the excess DAC relation and restores them.
    pub async fn revoke_node_permissions(
        &self,
        nac_owner: &ConfigAccess,
    ) -> Result<(), EnrollmentGrantError> {
        for tuple in &self.tuples {
            if let EnrollmentGrantTuple::Permission(permission) = tuple {
                nac_owner
                    .revoke_node_permission(&self.member, *permission)
                    .await
                    .map_err(|source| EnrollmentGrantError::Revoke {
                        tuple: tuple.name().into(),
                        source,
                    })?;
            }
        }
        for permission in &self.suspended_permissions {
            nac_owner
                .revoke_node_permission(&self.member, *permission)
                .await
                .map_err(|source| EnrollmentGrantError::Revoke {
                    tuple: permission.as_str().into(),
                    source,
                })?;
        }
        Ok(())
    }

    /// Retire the receipts in the runtime's transaction that publishes the
    /// denial or revocation, those that accounted for a document relation
    /// owing its withdrawal (Lean `oweRevoke`): the Node may not remove a
    /// relation on a User-owned document
    /// (`node_alone_neither_grants_nor_withdraws_administration`), so the
    /// owner's client issues it (`ClientAccessOwner::settle_withdrawals`).
    pub async fn retire_owing_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
    ) -> Result<(), EnrollmentGrantError> {
        self.retire_receipts_in_txn(txn, &self.owing_doc_ids).await
    }

    pub async fn withdraw_as(
        &self,
        approver: &ConfigAccess,
        runtime: &ConfigAccess,
        nac_owner: &ConfigAccess,
        node_doc_id: &str,
    ) -> Result<(), EnrollmentGrantError> {
        let tuples = NativeTuples {
            owner: approver,
            runtime,
            nac_owner,
            node_doc_id,
            member: &self.member,
        };
        for tuple in &self.tuples {
            tuples
                .remove(tuple)
                .await
                .map_err(|source| EnrollmentGrantError::Revoke {
                    tuple: tuple.name().into(),
                    source,
                })?;
        }
        runtime
            .transact_write("client_access.retire_grant", |txn| {
                Box::pin(async move { self.retire_receipts_in_txn(txn, &[]).await })
            })
            .await
    }

    async fn retire_receipts_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        owing: &[String],
    ) -> Result<(), EnrollmentGrantError> {
        use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Input};
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        for receipt_doc_id in &self.receipt_doc_ids {
            let input = Input::new().set(fields::WITHDRAWN_AT, now.as_str());
            let input = match owing.contains(receipt_doc_id) {
                true => input.set(fields::WITHDRAWAL_OWED_AT, now.as_str()),
                false => input,
            };
            update_receipt_in_txn(txn, receipt_doc_id, input).await?;
        }
        for receipt_doc_id in &self.restoring_doc_ids {
            update_receipt_in_txn(
                txn,
                receipt_doc_id,
                Input::new().set_null(fields::RESTORATION_OWED_AT),
            )
            .await?;
        }
        Ok(())
    }
}

async fn update_receipt_in_txn(
    txn: &ConfigApplyTxn<'_>,
    receipt_doc_id: &str,
    input: gents_protocol::document_query::Input<
        gents_protocol::document_query::fields::network_enrollment_grant::Doc,
    >,
) -> Result<(), EnrollmentGrantError> {
    let rendered = gents_protocol::document_query::Update::doc(receipt_doc_id, input).render();
    let response = txn
        .run(&rendered)
        .await
        .map_err(EnrollmentGrantError::Retire)?;
    let updated = response
        .pointer(&format!("/data/update_{RECEIPT_COLLECTION}"))
        .or_else(|| response.pointer(&format!("/update_{RECEIPT_COLLECTION}")))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if updated != 1 {
        return Err(EnrollmentGrantError::RetireUnconfirmed);
    }
    Ok(())
}

/// Take the owed withdrawals of `receipt_doc_ids` over (Lean `takeOver`):
/// they stop owing the removal and owe the relation's restoration instead,
/// in the same write.
pub(crate) async fn take_over_in_txn(
    txn: &ConfigApplyTxn<'_>,
    receipt_doc_ids: &[&str],
) -> Result<(), EnrollmentGrantError> {
    use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Input};
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for receipt_doc_id in receipt_doc_ids {
        update_receipt_in_txn(
            txn,
            receipt_doc_id,
            Input::new()
                .set_null(fields::WITHDRAWAL_OWED_AT)
                .set(fields::RESTORATION_OWED_AT, now.as_str()),
        )
        .await?;
    }
    Ok(())
}

/// Close the owed withdrawals of `receipt_doc_ids` once issued (Lean
/// `clearOwed`).
pub(crate) async fn close_owed_in_txn(
    txn: &ConfigApplyTxn<'_>,
    receipt_doc_ids: &[&str],
) -> Result<(), EnrollmentGrantError> {
    use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Input};
    for receipt_doc_id in receipt_doc_ids {
        update_receipt_in_txn(
            txn,
            receipt_doc_id,
            Input::new().set_null(fields::WITHDRAWAL_OWED_AT),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "enrollment_grant_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "enrollment_grant/withdrawal_tests.rs"]
mod withdrawal_tests;
