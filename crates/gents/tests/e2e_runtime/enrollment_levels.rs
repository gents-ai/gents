//! What each enrollment level reaches on a running home: the Lean
//! `Identity.EnrollmentGrant.reaches` cases, probed over HTTP as the member
//! whose signed enrollment the Node's owner approved at that level.

use std::time::Duration;

use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents::DocumentRuntimeOptions;
use gents_inference::backends::registry::HEALTHY_PROBE_STATUS;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_lean_vocab::families::identity_enrollment_grant_reaches as family;
use gents_p2p::p2p_reconcile::GraphqlEnrollmentStore;
use gents_p2p::test_support::enrollment::{
    pending_enrollment_request, wait_for_peer_identity, EnrollmentGeneration,
};
use gents_protocol::enrollment::{EnrollmentDecisionKind, EnrollmentRequestRecord};
use gents_protocol::operations::p2p::EnrollmentLevel;
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_session::request::lifecycle::{
    build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
    RequestSigner, RequestSpec,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::{
    approve_enrollment, settle_owed_withdrawals, EnrollmentApproval, EnrollmentApprovalError,
    EnrollmentGrantError, EnrollmentLevelError, GrantSet, NodeIdentity,
};
use gents_store::test_support::{rows_when, TestStore};
use serde_json::json;

/// How many cases the model emits for each admission.
const PROBES: usize = 13;

const QUESTION: &str = "enrollment-levels-question";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Admission {
    Peer,
    Participant,
    Operator,
    EndedParticipant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Probe {
    ReadNode,
    UpdateNode,
    AdministerNode,
    ReadConfiguration,
    UpdateConfiguration,
    ReadSharedAgent,
    UpdateSharedAgent,
    InvokeSharedAgent,
    InvokeOtherAgent,
    ShareSharedAgent,
    ReadOwnersSession,
    ReadOwnSession,
    UpdateOwnSession,
}

/// A User joining from a device of its own, whose transport identity is the
/// User's.
struct Candidate {
    device: TestStore,
}

impl Candidate {
    async fn new(name: &str) -> Self {
        Self {
            device: gents_session::test_support::test_p2p_db(name).await,
        }
    }

    fn identity(&self) -> &dyn NodeIdentity {
        self.device.node_identity.as_ref()
    }
}

struct Member {
    name: &'static str,
    candidate: Candidate,
    access: ConfigAccess,
    session: String,
    enrollment: EnrollmentRequestRecord,
}

struct Documents {
    node: String,
    configuration: String,
    shared: String,
    shared_did: String,
    other_did: String,
    owners_session: String,
}

/// A served home whose owner administers the Node through its one Agent, the
/// Engineer.
struct EngineerHome {
    runtime_home: AgentRuntimeHome,
    node: String,
}

/// An [`EngineerHome`] with two more Agents, neither administering the Node.
struct Home {
    engineer: EngineerHome,
    documents: Documents,
}

impl std::ops::Deref for Home {
    type Target = EngineerHome;

    fn deref(&self) -> &EngineerHome {
        &self.engineer
    }
}

async fn doc_id(access: &ConfigAccess, collection: &str, field: &str, value: &str) -> String {
    let value = escape_graphql_string(value);
    let rows = access
        .execute(&format!(
            r#"{{ {collection}(filter: {{ {field}: {{ _eq: "{value}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    rows["data"][collection][0]["_docID"]
        .as_str()
        .unwrap_or_else(|| panic!("no {collection} {value}: {rows}"))
        .to_owned()
}

async fn reads(access: &ConfigAccess, collection: &str, doc: &str) -> bool {
    let escaped = escape_graphql_string(doc);
    match access
        .execute(&format!(
            r#"{{ {collection}(docID: "{escaped}") {{ _docID }} }}"#
        ))
        .await
    {
        Ok(rows) => rows["data"][collection][0]["_docID"] == doc,
        Err(error) if error.is_permission_denied() => false,
        Err(error) => panic!("unexpected read error on {collection} {doc}: {error:?}"),
    }
}

/// Whether `member`'s signed update of the document took effect, as `owner`
/// then reads it.
async fn updates(
    owner: &ConfigAccess,
    member: &Member,
    admission: Admission,
    collection: Collection,
    doc: &str,
) -> bool {
    let name = collection.graphql_type();
    let escaped_doc = escape_graphql_string(doc);
    let probed = format!("probed as {admission:?}");
    let attempt = member
        .access
        .transact_signed_conflict_rebuild("test.enrollment_levels.update", |txn| {
            let mutation = format!(
                r#"mutation($input: {name}MutationInputArg!) {{ update_{name}(docID: "{escaped_doc}", input: $input) {{ _docID }} }}"#
            );
            let variables = json!({"input": {"display_name": probed}});
            Box::pin(async move {
                txn.execute_desired_state_mutation(&mutation, &variables, collection, false)
                    .await
            })
        })
        .await;
    if let Err(ref error) = attempt {
        assert!(
            error.is_permission_denied()
                || matches!(
                    error,
                    gents_store::config_client::ConfigClientError::ConfigurationMutationNotApplied { .. }
                        | gents_store::config_client::ConfigClientError::ClientSignedSnapshotHistory(_)
                )
                || matches!(
                    error,
                    gents_store::config_client::ConfigClientError::Database(failure)
                        if failure.to_string().contains("not authorized to access")
                ),
            "unexpected update error on {name} {doc}: {error:?}"
        );
    }
    let rows = owner
        .execute(&format!(
            r#"{{ {name}(docID: "{escaped_doc}") {{ display_name }} }}"#
        ))
        .await
        .unwrap();
    let changed = rows["data"][name][0]["display_name"] == probed;
    assert!(!changed || attempt.is_ok(), "{attempt:?}");
    changed
}

async fn shares(access: &ConfigAccess, collection: &str, doc: &str, relation: &str) -> bool {
    let another = gents_store::test_support::test_identity("enrollment-levels");
    match access
        .add_actor_relationship(collection, doc, relation, &another.did().parse().unwrap())
        .await
    {
        Ok(()) => true,
        Err(error)
            if error.is_permission_denied()
                || matches!(
                    &error,
                    gents_store::config_client::ConfigClientError::DocumentRelationshipStatus {
                        status,
                        body,
                    } if *status == net::http::StatusCode::BAD_REQUEST
                        && body.contains("actor is not a manager of relation")
                ) =>
        {
            false
        }
        Err(error) => panic!("unexpected share error on {collection} {doc}: {error:?}"),
    }
}

fn is_expected_access_refusal(error: &anyhow::Error) -> bool {
    if gents_protocol::error_chain::find_map_source(error.as_ref(), |cause| {
        gents_protocol::error_chain::as_owner::<gents_store::config_client::ConfigClientError>(
            cause,
        )
        .filter(|store| {
            store.is_permission_denied()
                || matches!(
                    store,
                    gents_store::config_client::ConfigClientError::ConfigurationMutationNotApplied { .. }
                )
        })
    })
    .is_some()
    {
        return true;
    }
    let text = format!("{error:#}");
    text.contains("not found") || text.contains("unavailable") || text.contains("not authorized")
}

impl EngineerHome {
    async fn start(name: &str, backend: &ScriptedBackend) -> Self {
        let runtime_home = AgentRuntimeHome::start_with_p2p(name, backend.endpoint()).await;
        GrantSet::HouseholdOwner
            .grant(
                &runtime_home.home.node_access(),
                &runtime_home.home.user.did().parse().unwrap(),
            )
            .await
            .unwrap();
        let owner = &runtime_home.home.user_access;
        let node = doc_id(owner, "Node", "node_did", runtime_home.home.node_did()).await;
        owner
            .add_actor_relationship(
                "Node",
                &node,
                "administrator",
                &runtime_home.binding.agent_did.parse().unwrap(),
            )
            .await
            .unwrap();
        Self { runtime_home, node }
    }

    /// The document and DID of a new Agent that does not administer the Node.
    async fn add_agent(&self, name: &str, backend: &ScriptedBackend) -> (String, String) {
        let (agent, _) = self
            .runtime_home
            .add_agent_with_backend(
                name,
                backend.endpoint(),
                1,
                json!({"kind": "unauthenticated"}),
                HEALTHY_PROBE_STATUS,
            )
            .await;
        let owner = &self.runtime_home.home.user_access;
        (
            doc_id(owner, "Agent", "agent_did", &agent.agent_did).await,
            agent.agent_did,
        )
    }

    async fn holds(&self, collection: &str, doc: &str, relation: &str, member: &Candidate) -> bool {
        self.runtime_home
            .home
            .user_access
            .observe_actor_relationship(
                collection,
                doc,
                relation,
                &member.identity().did().parse().unwrap(),
            )
            .await
            .unwrap()
    }
}

impl Home {
    async fn start(name: &str, backend: &ScriptedBackend) -> Self {
        let engineer = EngineerHome::start(name, backend).await;
        let (shared, shared_did) = engineer.add_agent("shared", backend).await;
        let (_, other_did) = engineer.add_agent("other", backend).await;
        engineer
            .runtime_home
            .submit_request(&shared_did, "owners", "owners-session", QUESTION)
            .await;
        let owner = &engineer.runtime_home.home.user_access;
        let documents = Documents {
            node: engineer.node.clone(),
            configuration: doc_id(owner, "Tools", "tools_id", &format!("{shared_did}:tools")).await,
            shared,
            shared_did,
            other_did,
            owners_session: doc_id(owner, "AgentSession", "session_id", "owners-session").await,
        };
        Self {
            engineer,
            documents,
        }
    }
}

impl EngineerHome {
    fn enrollments(&self) -> GraphqlEnrollmentStore {
        let store = &self.runtime_home.home.store;
        GraphqlEnrollmentStore::new(store.node.clone(), store.node_identity.clone())
    }

    async fn request_to_join(&self, member: &Candidate, label: &str) -> EnrollmentRequestRecord {
        let store = &self.runtime_home.home.store;
        let (peer, address) = wait_for_peer_identity(&member.device.node).await;
        pending_enrollment_request(
            &store.node,
            &EnrollmentGeneration {
                network_id: "enrollment-levels",
                network_name: "Enrollment levels",
                label,
                lease: Duration::from_secs(3600),
            },
            store.node_identity.as_ref(),
            member.identity(),
            &peer,
            &address,
        )
        .await
    }

    async fn approve(
        &self,
        request: &EnrollmentRequestRecord,
        level: &EnrollmentLevel,
    ) -> Result<(), Box<EnrollmentApprovalError>> {
        self.approve_with_lease(request, level, 3600).await
    }

    async fn approve_with_lease(
        &self,
        request: &EnrollmentRequestRecord,
        level: &EnrollmentLevel,
        lease_seconds: u64,
    ) -> Result<(), Box<EnrollmentApprovalError>> {
        let home = &self.runtime_home.home;
        let runtime = home.node_access();
        approve_enrollment(
            EnrollmentApproval {
                approver: &home.user_access,
                runtime: &runtime,
                nac_owner: &home.user_access,
                node: home.store.node_identity.as_ref(),
                request,
                level,
                lease_seconds: Some(lease_seconds),
                expected: None,
            },
            || async {
                self.enrollments()
                    .decide_request_with_lease(
                        &request.request_id,
                        EnrollmentDecisionKind::Approved,
                        Duration::from_secs(lease_seconds),
                    )
                    .await
                    .map_err(anyhow::Error::reallocate_into_boxed_dyn_error_without_backtrace)
            },
        )
        .await
        .map(|_| ())
        .map_err(Box::new)
    }
}

impl Home {
    async fn ask(
        &self,
        member: &dyn NodeIdentity,
        access: &ConfigAccess,
        agent_did: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let create = build_signed_client_request(
            access,
            RequestSpec::new(
                RequestPurpose::Normal,
                RequestIdentity {
                    request_id: name.to_owned(),
                    node_did: self.runtime_home.home.node_did().to_owned(),
                    requester_did: Some(member.did().to_owned()),
                    agent_did: agent_did.to_owned(),
                    session_id: format!("{name}-session"),
                    content: QUESTION.to_owned(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                },
                AgentRequestAdmissionRecord::client(member.did()),
            ),
            RequestSigner::Identity(member),
        )
        .await?;
        submit_client_request(access, &create).await?;
        Ok(())
    }

    async fn completed(&self, access: &ConfigAccess, request: &str) {
        let escaped = escape_graphql_string(request);
        rows_when(
            access,
            "AgentRequest",
            &format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state }} }}"#
            ),
            |data| data["AgentRequest"][0]["lifecycle_state"] == "completed",
        )
        .await;
    }

    /// A member approved at `level`, whose first question the shared Agent
    /// answered.
    async fn admit(&self, name: &'static str, level: &EnrollmentLevel) -> Member {
        let candidate = Candidate::new(name).await;
        let enrollment = self.request_to_join(&candidate, name).await;
        self.approve(&enrollment, level).await.unwrap();
        let access = self
            .runtime_home
            .home
            .store
            .client_access(candidate.identity());
        self.ask(
            candidate.identity(),
            &access,
            &self.documents.shared_did,
            name,
        )
        .await
        .unwrap();
        self.completed(&access, name).await;
        let session = doc_id(
            &access,
            "AgentSession",
            "session_id",
            &format!("{name}-session"),
        )
        .await;
        Member {
            name,
            candidate,
            access,
            session,
            enrollment,
        }
    }

    async fn probe(&self, member: &Member, admission: Admission, probe: Probe) -> bool {
        let (documents, access) = (&self.documents, &member.access);
        let owner = &self.runtime_home.home.user_access;
        match probe {
            Probe::ReadNode => reads(access, "Node", &documents.node).await,
            Probe::UpdateNode => {
                updates(owner, member, admission, Collection::Node, &documents.node).await
            }
            Probe::AdministerNode => shares(access, "Node", &documents.node, "administrator").await,
            Probe::ReadConfiguration => reads(access, "Tools", &documents.configuration).await,
            Probe::UpdateConfiguration => {
                updates(
                    owner,
                    member,
                    admission,
                    Collection::Tools,
                    &documents.configuration,
                )
                .await
            }
            Probe::ReadSharedAgent => reads(access, "Agent", &documents.shared).await,
            Probe::UpdateSharedAgent => {
                updates(
                    owner,
                    member,
                    admission,
                    Collection::Agent,
                    &documents.shared,
                )
                .await
            }
            Probe::InvokeSharedAgent | Probe::InvokeOtherAgent => {
                let agent = if probe == Probe::InvokeSharedAgent {
                    &documents.shared_did
                } else {
                    &documents.other_did
                };
                match self
                    .ask(
                        member.candidate.identity(),
                        access,
                        agent,
                        &format!("{admission:?}-{probe:?}"),
                    )
                    .await
                {
                    Ok(()) => true,
                    Err(error) if is_expected_access_refusal(&error) => false,
                    Err(error) => {
                        panic!("unexpected invoke error for {admission:?}/{probe:?}: {error:#}")
                    }
                }
            }
            Probe::ShareSharedAgent => {
                shares(access, "Agent", &documents.shared, "session_writer").await
            }
            Probe::ReadOwnersSession => {
                reads(access, "AgentSession", &documents.owners_session).await
            }
            Probe::ReadOwnSession => reads(access, "AgentSession", &member.session).await,
            Probe::UpdateOwnSession => {
                match gents_session::session::update_session_title_with_source(
                    access,
                    self.runtime_home.home.node_did(),
                    Some(member.candidate.identity().did()),
                    &format!("{}-session", member.name),
                    "probed",
                    gents_protocol::session::SessionTitleSource::User,
                )
                .await
                {
                    Ok(_) => true,
                    Err(error) if is_expected_access_refusal(&error) => false,
                    Err(error) => {
                        panic!("unexpected session update error for {admission:?}: {error:#}")
                    }
                }
            }
        }
    }

    async fn replay(
        &self,
        cases: &mut family::Cases<Admission, Probe>,
        member: &Member,
        admission: Admission,
    ) {
        let (probed, rest): (Vec<_>, Vec<_>) = std::mem::take(cases)
            .into_iter()
            .partition(|case| case.input.admission == admission);
        assert_eq!(probed.len(), PROBES, "{admission:?}");
        *cases = rest;
        for case in probed {
            case.check(self.probe(member, admission, case.input.probe).await);
        }
    }
}

fn answering_backend() -> ScriptedBackend {
    ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::current_authored_user(
            QUESTION,
            vec![StreamResponse::text("answered")],
        )],
    )
    .unwrap()
}

#[nuclei::test(threads = 2)]
async fn each_enrollment_level_reaches_what_the_model_admits() {
    let backend = answering_backend();
    let home = Home::start("enrollment-levels", &backend).await;
    let runtime = BootedRuntime::boot(&home.runtime_home, DocumentRuntimeOptions::default()).await;
    let shared = EnrollmentLevel::Participant {
        agents: vec![home.documents.shared_did.clone()],
    };

    let mut cases = family::cases::<Admission, Probe>();
    let participant = home.admit("participant", &shared).await;
    home.replay(&mut cases, &participant, Admission::Participant)
        .await;
    let operator = home.admit("operator", &EnrollmentLevel::Operator).await;
    home.replay(&mut cases, &operator, Admission::Operator)
        .await;

    home.enrollments()
        .revoke_request(&participant.enrollment.request_id)
        .await
        .unwrap();
    home.replay(&mut cases, &participant, Admission::EndedParticipant)
        .await;

    let owner = &home.runtime_home.home.user_access;
    let node_access = home.runtime_home.home.node_access();
    settle_owed_withdrawals(owner, &node_access, &home.documents.node)
        .await
        .unwrap();
    assert!(
        !home
            .holds(
                "Agent",
                &home.documents.shared,
                "session_writer",
                &participant.candidate
            )
            .await
    );

    let rejoined = home.request_to_join(&participant.candidate, "peer").await;
    home.approve(&rejoined, &EnrollmentLevel::Peer)
        .await
        .unwrap();
    home.replay(&mut cases, &participant, Admission::Peer).await;
    assert!(cases.is_empty());
    runtime.shutdown().await.unwrap();
}

/// A peer is admitted to the network of a Node whose only Agent administers
/// it, holds no relation and no node permission, is widened by a later
/// approval and is never narrowed to while a wider enrollment is live.
#[nuclei::test(threads = 2)]
async fn a_peer_joins_an_engineer_only_node_and_holds_nothing() {
    let backend = answering_backend();
    let home = EngineerHome::start("enrollment-peer", &backend).await;
    let runtime = home.runtime_home.home.node_access();
    let engineer = doc_id(
        &home.runtime_home.home.user_access,
        "Agent",
        "agent_did",
        &home.runtime_home.binding.agent_did,
    )
    .await;
    let member = Candidate::new("peer-member").await;
    let member_did: identity::Did = member.identity().did().parse().unwrap();
    let approved = async |request: &EnrollmentRequestRecord| {
        home.enrollments()
            .load_projection()
            .await
            .unwrap()
            .active
            .iter()
            .any(|entry| entry.request.request_id == request.request_id)
    };
    let receipt = async |request: &EnrollmentRequestRecord| {
        gents_store::identity::load_enrollment_grant_receipts(&runtime, member_did.as_str())
            .await
            .unwrap()
            .into_iter()
            .find(|receipt| receipt.request_id == request.request_id)
    };

    let first = home.request_to_join(&member, "peer").await;
    let refused = home
        .approve(&first, &EnrollmentLevel::Participant { agents: Vec::new() })
        .await
        .unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Level(EnrollmentLevelError::NoShareableAgent)
        ),
        "{refused:?}"
    );
    home.approve(&first, &EnrollmentLevel::Peer).await.unwrap();
    assert!(approved(&first).await);
    let recorded = receipt(&first).await.unwrap();
    assert!(!recorded.withdrawn);
    assert_eq!(recorded.level(), EnrollmentLevel::Peer);
    assert!(recorded.tuples.is_empty() && recorded.requested.is_empty());
    assert!(
        !home
            .holds("Node", &home.node, "administrator", &member)
            .await
    );
    assert!(
        !home
            .holds("Agent", &engineer, "session_writer", &member)
            .await
    );
    assert!(runtime
        .explain_node_subject(&member_did)
        .await
        .unwrap()
        .is_empty());

    let (worker, _) = home.add_agent("worker", &backend).await;
    let second = home.request_to_join(&member, "participant").await;
    home.approve(
        &second,
        &EnrollmentLevel::Participant { agents: Vec::new() },
    )
    .await
    .unwrap();
    assert!(
        home.holds("Agent", &worker, "session_writer", &member)
            .await
    );
    assert!(
        !home
            .holds("Node", &home.node, "administrator", &member)
            .await
    );

    let third = home.request_to_join(&member, "operator").await;
    home.approve(&third, &EnrollmentLevel::Operator)
        .await
        .unwrap();
    assert!(
        home.holds("Node", &home.node, "administrator", &member)
            .await
    );

    let narrower = home.request_to_join(&member, "peer-again").await;
    let refused = home
        .approve(&narrower, &EnrollmentLevel::Peer)
        .await
        .unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Grant(EnrollmentGrantError::LevelExceeded)
        ),
        "{refused:?}"
    );
    assert!(receipt(&narrower).await.is_none());
    home.enrollments()
        .revoke_request(&third.request_id)
        .await
        .unwrap();
    home.approve(&narrower, &EnrollmentLevel::Peer)
        .await
        .unwrap();
    assert!(approved(&narrower).await);
    assert!(
        !home
            .holds("Node", &home.node, "administrator", &member)
            .await
    );
    assert!(
        !home
            .holds("Agent", &worker, "session_writer", &member)
            .await
    );
    assert!(runtime
        .explain_node_subject(&member_did)
        .await
        .unwrap()
        .is_empty());
}

#[nuclei::test(threads = 2)]
async fn an_approval_never_shares_node_administration_or_narrows_a_live_member() {
    let backend = answering_backend();
    let home = Home::start("enrollment-level-refusals", &backend).await;
    let owner = &home.runtime_home.home.user_access;
    let (member, second) = (
        Candidate::new("first-member").await,
        Candidate::new("second-member").await,
    );
    let every = EnrollmentLevel::Participant { agents: Vec::new() };
    let naming = |agent: &str| EnrollmentLevel::Participant {
        agents: vec![agent.to_owned()],
    };
    let invokes = async |agent: &str, member: &Candidate| {
        let agent = doc_id(owner, "Agent", "agent_did", agent).await;
        owner
            .observe_actor_relationship(
                "Agent",
                &agent,
                "session_writer",
                &member.identity().did().parse().unwrap(),
            )
            .await
            .unwrap()
    };
    let administrator = home.runtime_home.binding.agent_did.clone();

    let request = home.request_to_join(&member, "first").await;
    let remote = gents_store::identity::grant_as_approver(&EnrollmentApproval {
        approver: owner,
        runtime: owner,
        nac_owner: owner,
        node: home.runtime_home.home.store.node_identity.as_ref(),
        request: &request,
        level: &every,
        lease_seconds: Some(3600),
        expected: None,
    })
    .await
    .unwrap_err();
    assert!(
        matches!(
            remote,
            EnrollmentApprovalError::Level(EnrollmentLevelError::SnapshotRequired)
        ),
        "{remote:?}"
    );
    let refused = home
        .approve(&request, &naming(&administrator))
        .await
        .unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Level(EnrollmentLevelError::AgentAdministers(_))
        ),
        "{refused:?}"
    );

    owner
        .add_actor_relationship(
            "Agent",
            &doc_id(owner, "Agent", "agent_did", &administrator).await,
            "session_writer",
            &home.documents.other_did.parse().unwrap(),
        )
        .await
        .unwrap();
    home.approve(&request, &every).await.unwrap();
    assert!(invokes(&home.documents.shared_did, &member).await);
    assert!(!invokes(&home.documents.other_did, &member).await);
    assert!(!invokes(&administrator, &member).await);

    let operator = home.request_to_join(&second, "second").await;
    home.approve(&operator, &EnrollmentLevel::Operator)
        .await
        .unwrap();
    let narrower = home.request_to_join(&second, "third").await;
    let refused = home.approve(&narrower, &every).await.unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Grant(EnrollmentGrantError::LevelExceeded)
        ),
        "{refused:?}"
    );
    home.enrollments()
        .revoke_request(&operator.request_id)
        .await
        .unwrap();
    home.approve(&narrower, &every).await.unwrap();
    assert!(invokes(&home.documents.shared_did, &second).await);
    assert!(!owner
        .observe_actor_relationship(
            "Node",
            &home.documents.node,
            "administrator",
            &second.identity().did().parse().unwrap(),
        )
        .await
        .unwrap());
}

#[nuclei::test(threads = 2)]
async fn an_approval_retry_refuses_a_lost_independent_agent_grant() {
    let backend = answering_backend();
    let home = Home::start("enrollment-level-retry", &backend).await;
    let owner = &home.runtime_home.home.user_access;
    let member = Candidate::new("member").await;
    let did = member.identity().did().parse().unwrap();
    let agent = doc_id(owner, "Agent", "agent_did", &home.documents.shared_did).await;
    owner
        .add_actor_relationship("Agent", &agent, "session_writer", &did)
        .await
        .unwrap();
    let request = home.request_to_join(&member, "first").await;
    let level = EnrollmentLevel::Participant {
        agents: vec![agent.clone()],
    };
    home.approve(&request, &level).await.unwrap();
    owner
        .delete_actor_relationship("Agent", &agent, "session_writer", &did)
        .await
        .unwrap();
    let refused = home.approve(&request, &level).await.unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Grant(EnrollmentGrantError::IndependentAccessLost { .. })
        ),
        "{refused:?}"
    );
    assert!(!owner
        .observe_actor_relationship("Agent", &agent, "session_writer", &did)
        .await
        .unwrap());
}

/// Denying an operator upgrade while a narrower participant receipt survives
/// immediately suspends all accounted node permissions (so the member cannot
/// exercise Node administration before settlement removes `Node#administrator`),
/// and settlement cleanly restores participant access once `Node#administrator`
/// is removed (Lean `no_effective_excess_authority_while_owed`,
/// `settle_restores_surviving_permissions`).
#[nuclei::test(threads = 2)]
async fn denying_operator_upgrade_over_surviving_participant_strips_admin_until_settlement() {
    let backend = answering_backend();
    let home = Home::start("enrollment-deny-upgrade", &backend).await;
    let booted = BootedRuntime::boot(&home.runtime_home, DocumentRuntimeOptions::default()).await;
    let owner = &home.runtime_home.home.user_access;
    let runtime = home.runtime_home.home.node_access();
    let candidate = Candidate::new("upgrade-member").await;
    let member_did: identity::Did = candidate.identity().did().parse().unwrap();
    let member_access = home
        .runtime_home
        .home
        .store
        .client_access(candidate.identity());

    let p_req = home.request_to_join(&candidate, "participant").await;
    home.approve(
        &p_req,
        &EnrollmentLevel::Participant {
            agents: vec![home.documents.shared_did.clone()],
        },
    )
    .await
    .unwrap();
    assert!(reads(&member_access, "Agent", &home.documents.shared).await);
    assert!(!reads(&member_access, "Node", &home.documents.node).await);

    // Grant an operator upgrade (without committing approval), then deny it.
    let op_req = home.request_to_join(&candidate, "operator-upgrade").await;
    gents_store::identity::grant_as_approver(&EnrollmentApproval {
        approver: owner,
        runtime: &runtime,
        nac_owner: owner,
        node: home.runtime_home.home.store.node_identity.as_ref(),
        request: &op_req,
        level: &EnrollmentLevel::Operator,
        lease_seconds: Some(3600),
        expected: None,
    })
    .await
    .unwrap();
    assert!(reads(&member_access, "Node", &home.documents.node).await);

    let denied = home
        .enrollments()
        .decide_request(&op_req.request_id, EnrollmentDecisionKind::Denied)
        .await
        .unwrap();
    assert!(denied.administration_removal_pending);

    // Before settlement: DAC `Node#administrator` is still owed, but ALL
    // accounted node permissions are suspended so effective Node administration
    // is completely blocked.
    assert!(owner
        .observe_actor_relationship("Node", &home.documents.node, "administrator", &member_did)
        .await
        .unwrap());
    let direct_perms: Vec<_> = runtime
        .explain_node_subject(&member_did)
        .await
        .unwrap()
        .into_iter()
        .filter(|p| matches!(p.via, acp::nac::PermissionVia::Direct))
        .collect();
    assert!(
        direct_perms.is_empty(),
        "denying operator upgrade must suspend all direct node permissions until settlement: {direct_perms:?}"
    );
    assert!(
        !reads(&member_access, "Node", &home.documents.node).await,
        "denied operator upgrade must not read Node before settlement"
    );
    assert!(
        !shares(
            &member_access,
            "Node",
            &home.documents.node,
            "administrator"
        )
        .await,
        "denied operator upgrade must not administer Node before settlement"
    );

    // Settlement removes `Node#administrator` and restores surviving participant permissions.
    settle_owed_withdrawals(owner, &runtime, &home.documents.node)
        .await
        .unwrap();
    assert!(!owner
        .observe_actor_relationship("Node", &home.documents.node, "administrator", &member_did)
        .await
        .unwrap());
    assert!(owner
        .observe_actor_relationship(
            "Agent",
            &home.documents.shared,
            "session_writer",
            &member_did
        )
        .await
        .unwrap());
    assert!(
        reads(&member_access, "Agent", &home.documents.shared).await,
        "surviving participant access must be restored after settlement"
    );
    assert!(
        !reads(&member_access, "Node", &home.documents.node).await,
        "member must no longer read Node after settlement"
    );
    booted.shutdown().await.unwrap();
}

/// Elevating a participant-shared Agent to Node administration (or giving it a
/// `session_writer` edge to a Node-admin Agent) is refused while any live
/// participant receipt shares that Agent (Lean `reachChangeAdmitted`), and
/// succeeds once the participant enrollment is revoked.
#[nuclei::test(threads = 2)]
async fn post_approval_reach_elevation_refused_for_shared_participant_agent() {
    use gents_protocol::operations::permission::{
        AgentPermission, AgentPermissionInput, PermissionChange,
    };

    let backend = answering_backend();
    let home = Home::start("enrollment-reach-invariant", &backend).await;
    let owner = &home.runtime_home.home.user_access;
    let runtime = home.runtime_home.home.node_access();
    let local_owner = home
        .runtime_home
        .home
        .agent_access(&home.runtime_home.binding);
    let candidate = Candidate::new("reach-member").await;
    let p_req = home.request_to_join(&candidate, "participant").await;
    home.approve(
        &p_req,
        &EnrollmentLevel::Participant {
            agents: vec![home.documents.shared_did.clone()],
        },
    )
    .await
    .unwrap();

    // Direct elevation of the shared Agent to NodeAdministration is refused.
    let elevated_error = gents_documents::agent_permission::change_agent_permission(
        &local_owner,
        &AgentPermissionInput {
            node_did: home.runtime_home.home.node_did().to_owned(),
            agent_did: home.documents.shared_did.clone(),
            permission: AgentPermission::NodeAdministration,
            change: PermissionChange::Grant,
        },
    )
    .await
    .expect_err("elevating a participant-shared Agent to NodeAdministration must be refused");
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<EnrollmentGrantError>(&elevated_error),
            Some(EnrollmentGrantError::ParticipantAgentWouldReachAdministration { .. })
        ),
        "expected ParticipantAgentWouldReachAdministration, got: {elevated_error:?}"
    );
    assert!(!owner
        .observe_actor_relationship(
            "Node",
            &home.documents.node,
            "administrator",
            &home.documents.shared_did.parse().unwrap(),
        )
        .await
        .unwrap());

    // Adding a transitive control edge from the shared Agent to the Node-admin
    // Agent is also refused under `ensure_participant_agents_stay_unprivileged`.
    let admin_doc = doc_id(
        owner,
        "Agent",
        "agent_did",
        &home.runtime_home.binding.agent_did,
    )
    .await;
    let node_did = home.runtime_home.home.node_did().to_owned();
    let node_doc = home.documents.node.clone();
    let shared_did = home.documents.shared_did.clone();
    let edge_check = local_owner
        .transact_readonly("test.enrollment_levels.reach_edge", |txn| {
            let (node_did, node_doc, shared_did, admin_doc) =
                (&node_did, &node_doc, &shared_did, &admin_doc);
            Box::pin(async move {
                gents_store::identity::ensure_participant_agents_stay_unprivileged(
                    txn,
                    node_did,
                    node_doc,
                    &[],
                    &[(shared_did.as_str(), admin_doc.as_str())],
                )
                .await
            })
        })
        .await;
    assert!(
        matches!(
            edge_check,
            Err(EnrollmentGrantError::ParticipantAgentWouldReachAdministration { .. })
        ),
        "pointing a shared Agent at a Node-admin Agent must be refused: {edge_check:?}"
    );

    // Revoking the participant enrollment allows elevation to succeed.
    home.enrollments()
        .revoke_request(&p_req.request_id)
        .await
        .unwrap();
    settle_owed_withdrawals(owner, &runtime, &home.documents.node)
        .await
        .unwrap();
    gents_documents::agent_permission::change_agent_permission(
        &local_owner,
        &AgentPermissionInput {
            node_did: home.runtime_home.home.node_did().to_owned(),
            agent_did: home.documents.shared_did.clone(),
            permission: AgentPermission::NodeAdministration,
            change: PermissionChange::Grant,
        },
    )
    .await
    .expect("elevation must succeed after participant enrollment is revoked");
}

/// Invalid `lease_seconds` (0 or > MAX) must be rejected before creating any
/// receipt or granting any native authority.
#[nuclei::test(threads = 2)]
async fn invalid_lease_seconds_rejected_before_any_grant_or_receipt() {
    let backend = answering_backend();
    let home = Home::start("enrollment-invalid-lease", &backend).await;
    let owner = &home.runtime_home.home.user_access;
    let runtime = home.runtime_home.home.node_access();
    let candidate = Candidate::new("bad-lease-member").await;
    let member_did: identity::Did = candidate.identity().did().parse().unwrap();
    let request = home.request_to_join(&candidate, "bad-lease").await;

    for invalid_lease in [
        0,
        gents_protocol::enrollment::MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS + 1,
    ] {
        let refused = home
            .approve_with_lease(&request, &EnrollmentLevel::Operator, invalid_lease)
            .await
            .unwrap_err();
        assert!(
            matches!(
                *refused,
                EnrollmentApprovalError::Record(
                    gents_protocol::enrollment::EnrollmentError::ApprovalLeaseOutOfRange
                )
            ),
            "lease {invalid_lease} must fail with ApprovalLeaseOutOfRange before granting: {refused:?}"
        );
        let receipts =
            gents_store::identity::load_enrollment_grant_receipts(&runtime, member_did.as_str())
                .await
                .unwrap();
        assert!(
            receipts.is_empty(),
            "invalid lease {invalid_lease} must not create receipts: {receipts:?}"
        );
        assert!(!owner
            .observe_actor_relationship("Node", &home.documents.node, "administrator", &member_did)
            .await
            .unwrap());
        let direct_perms: Vec<_> = runtime
            .explain_node_subject(&member_did)
            .await
            .unwrap()
            .into_iter()
            .filter(|p| matches!(p.via, acp::nac::PermissionVia::Direct))
            .collect();
        assert!(
            direct_perms.is_empty(),
            "invalid lease {invalid_lease} must not grant node permissions: {direct_perms:?}"
        );
    }
}

/// An untenanted Agent that holds `tenant_owner` on a `Tenant` containing a
/// tenant-scoped Agent with Node administration reaches Node administration
/// transitively and must NOT be offered or shareable for participant approval.
#[nuclei::test(threads = 2)]
async fn untenanted_agent_controlling_privileged_tenant_agent_is_not_shareable() {
    let backend = answering_backend();
    let home = Home::start("enrollment-tenant-reach", &backend).await;
    let owner = &home.runtime_home.home.user_access;
    let node_did = home.runtime_home.home.node_did().to_owned();
    let node_doc = home.documents.node.clone();

    // Create a registered Tenant with `other` as its `tenant_owner`.
    let runtime = home.runtime_home.home.node_access();
    let created_tenant = gents_store::identity::create_tenant(
        owner,
        &runtime,
        &node_did,
        "priv-tenant",
        "Privileged Tenant",
        &home.documents.other_did,
        false,
    )
    .await
    .unwrap();
    let tenant_doc = created_tenant.tenant_doc_id;

    // Create a tenant-scoped Agent under `priv-tenant` that administers the Node.
    let tenant_agent_id = gents_store::test_support::test_identity("priv-tenant-agent");
    let tenant_agent_did: identity::Did = tenant_agent_id.did().parse().unwrap();
    let agent_input = json!({
        "node_did": node_did,
        "tenant_id": "priv-tenant",
        "agent_did": tenant_agent_did.as_str(),
        "creation_nonce": "priv-tenant-agent-nonce",
        "display_name": "Privileged Tenant Agent",
        "enabled": true,
    });
    let agent_resp = owner
        .transact_write("test.enrollment_levels.tenant_agent", |txn| {
            let input = &agent_input;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                    &json!({"input": input}),
                    gents_protocol::schemas::AGENT,
                )
                .await
            })
        })
        .await
        .unwrap();
    let tenant_agent_doc = gents_store::graphql::created_doc_id(&agent_resp, "Agent").unwrap();
    owner
        .add_resource_relationship(
            "Agent",
            &tenant_agent_doc,
            "tenant_parent",
            "tenants",
            &tenant_doc,
        )
        .await
        .unwrap();
    owner
        .add_actor_relationship(
            "Agent",
            &tenant_agent_doc,
            "host",
            &node_did.parse().unwrap(),
        )
        .await
        .unwrap();
    owner
        .add_actor_relationship("Node", &node_doc, "administrator", &tenant_agent_did)
        .await
        .unwrap();

    // Explicitly naming `other` for participant approval must be refused.
    let candidate = Candidate::new("tenant-reach-member").await;
    let member_did: identity::Did = candidate.identity().did().parse().unwrap();
    let request = home.request_to_join(&candidate, "tenant-reach").await;
    let refused = home
        .approve(
            &request,
            &EnrollmentLevel::Participant {
                agents: vec![home.documents.other_did.clone()],
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            *refused,
            EnrollmentApprovalError::Level(EnrollmentLevelError::AgentAdministers(_))
        ),
        "untenanted Agent controlling privileged tenant Agent must be refused: {refused:?}"
    );

    // Default participant approval (`agents: []`) excludes both `other` and `tenant_agent`.
    home.approve(
        &request,
        &EnrollmentLevel::Participant { agents: Vec::new() },
    )
    .await
    .unwrap();
    let other_doc = doc_id(owner, "Agent", "agent_did", &home.documents.other_did).await;
    assert!(owner
        .observe_actor_relationship(
            "Agent",
            &home.documents.shared,
            "session_writer",
            &member_did
        )
        .await
        .unwrap());
    assert!(!owner
        .observe_actor_relationship("Agent", &other_doc, "session_writer", &member_did)
        .await
        .unwrap());
    assert!(!owner
        .observe_actor_relationship("Agent", &tenant_agent_doc, "session_writer", &member_did)
        .await
        .unwrap());
}
