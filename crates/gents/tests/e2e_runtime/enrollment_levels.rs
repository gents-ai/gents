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

struct Home {
    runtime_home: AgentRuntimeHome,
    documents: Documents,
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
    access
        .execute(&format!(
            r#"{{ {collection}(docID: "{doc}") {{ _docID }} }}"#
        ))
        .await
        .is_ok_and(|rows| rows["data"][collection][0]["_docID"] == doc)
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
    let probed = format!("probed as {admission:?}");
    let attempt = member
        .access
        .transact_signed_conflict_rebuild("test.enrollment_levels.update", |txn| {
            let mutation = format!(
                r#"mutation($input: {name}MutationInputArg!) {{ update_{name}(docID: "{doc}", input: $input) {{ _docID }} }}"#
            );
            let variables = json!({"input": {"display_name": probed}});
            Box::pin(async move {
                txn.execute_desired_state_mutation(&mutation, &variables, collection, false)
                    .await
            })
        })
        .await;
    let rows = owner
        .execute(&format!(
            r#"{{ {name}(docID: "{doc}") {{ display_name }} }}"#
        ))
        .await
        .unwrap();
    let changed = rows["data"][name][0]["display_name"] == probed;
    assert!(!changed || attempt.is_ok(), "{attempt:?}");
    changed
}

async fn shares(access: &ConfigAccess, collection: &str, doc: &str, relation: &str) -> bool {
    let another = gents_store::test_support::test_identity("enrollment-levels");
    access
        .add_actor_relationship(collection, doc, relation, &another.did().parse().unwrap())
        .await
        .is_ok()
}

impl Home {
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
        let auth = || json!({"kind": "unauthenticated"});
        let (shared, _) = runtime_home
            .add_agent_with_backend(
                "shared",
                backend.endpoint(),
                1,
                auth(),
                HEALTHY_PROBE_STATUS,
            )
            .await;
        let (other, _) = runtime_home
            .add_agent_with_backend("other", backend.endpoint(), 1, auth(), HEALTHY_PROBE_STATUS)
            .await;
        runtime_home
            .submit_request(&shared.agent_did, "owners", "owners-session", QUESTION)
            .await;
        let documents = Documents {
            node,
            configuration: doc_id(
                owner,
                "Tools",
                "tools_id",
                &format!("{}:tools", shared.agent_did),
            )
            .await,
            shared: doc_id(owner, "Agent", "agent_did", &shared.agent_did).await,
            shared_did: shared.agent_did,
            other_did: other.agent_did,
            owners_session: doc_id(owner, "AgentSession", "session_id", "owners-session").await,
        };
        Self {
            runtime_home,
            documents,
        }
    }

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
                expected: None,
            },
            || async {
                self.enrollments()
                    .decide_request_with_lease(
                        &request.request_id,
                        EnrollmentDecisionKind::Approved,
                        Duration::from_secs(3600),
                    )
                    .await
                    .map_err(anyhow::Error::reallocate_into_boxed_dyn_error_without_backtrace)
            },
        )
        .await
        .map(|_| ())
        .map_err(Box::new)
    }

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
        rows_when(
            access,
            "AgentRequest",
            &format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request}" }} }}) {{ lifecycle_state }} }}"#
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
                self.ask(
                    member.candidate.identity(),
                    access,
                    agent,
                    &format!("{admission:?}-{probe:?}"),
                )
                .await
                .is_ok()
            }
            Probe::ShareSharedAgent => {
                shares(access, "Agent", &documents.shared, "session_writer").await
            }
            Probe::ReadOwnersSession => {
                reads(access, "AgentSession", &documents.owners_session).await
            }
            Probe::ReadOwnSession => reads(access, "AgentSession", &member.session).await,
            Probe::UpdateOwnSession => gents_session::session::update_session_title_with_source(
                access,
                self.runtime_home.home.node_did(),
                Some(member.candidate.identity().did()),
                &format!("{}-session", member.name),
                "probed",
                gents_protocol::session::SessionTitleSource::User,
            )
            .await
            .is_ok(),
        }
    }

    async fn replay(
        &self,
        cases: &mut family::Cases<Admission, Probe>,
        member: &Member,
        admission: Admission,
    ) {
        for case in cases.drain(..PROBES) {
            assert_eq!(case.input.admission, admission);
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
    assert!(cases.is_empty());

    let owner = &home.runtime_home.home.user_access;
    let node_access = home.runtime_home.home.node_access();
    settle_owed_withdrawals(owner, &node_access, &home.documents.node)
        .await
        .unwrap();
    assert!(!owner
        .observe_actor_relationship(
            "Agent",
            &home.documents.shared,
            "session_writer",
            &participant.candidate.identity().did().parse().unwrap(),
        )
        .await
        .unwrap());
    runtime.shutdown().await.unwrap();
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
