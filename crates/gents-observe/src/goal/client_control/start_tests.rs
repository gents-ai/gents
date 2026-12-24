use super::contract_tests::{
    persist_command, persist_unauthorized_command, receipt, try_persist_command,
};
use super::*;
use crate::goal::session_goal_control::process_command;
use crate::goal::test_helpers::grant_node_permissions;
use gents_lean_vocab::families::goal_client_start_contracts_starts::{StartInput, StartOutput};
use gents_protocol::goal_control::{GoalRevision, SESSION_GOAL_CONTROL_VERSION};
use gents_protocol::request_admission::AgentRequestAdmissionRecord;
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_admission::RequestScope;
use gents_protocol::request_input::{QueueDelivery, RequestInput};
use gents_protocol::session::SessionTitle;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde_json::{json, Value};
use std::sync::Arc;

#[path = "replacement_tests.rs"]
mod replacement_tests;

const SESSION: &str = "start-session";

fn time(value: u64) -> String {
    format!("2026-01-01T00:00:{value:02}Z")
}

#[nuclei::test]
async fn generated_goal_starts_commit_the_session_goal_and_first_request_together() {
    for modeled in gents_lean_vocab::families::goal_client_start_contracts_starts::cases::<String>()
    {
        let published = drive_start(&modeled.input).await;
        modeled.check(StartOutput { published });
    }
}

async fn drive_start(case: &StartInput<String>) -> bool {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "generated-goal-start",
        crate::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let node = db.node.clone();
    let identity = db.node_identity.clone();
    let foreign = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("goal-start-foreign")
    })
    .await;
    let foreign_access = db.client_access(&foreign);
    let user_did = ::identity::Did::new(user.did()).unwrap();
    let other_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        identity.as_ref(),
        &user_did,
    )
    .await
    .unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        identity.did(),
        "second goal agent",
        &other_binding,
        &access,
    )
    .await;
    let agent_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
    let other_agent_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &other_binding).unwrap();
    let admin = ConfigAccess::local_as(node.clone(), ::identity::Did::new(identity.did()).unwrap());
    for principal in [agent_identity.did(), other_agent_identity.did()] {
        let principal = ::identity::Did::new(principal).unwrap();
        grant_node_permissions(
            &admin,
            &principal,
            [
                gents_store::config_client::NodePermission::CollectionGet,
                gents_store::config_client::NodePermission::DocumentRead,
                gents_store::config_client::NodePermission::DocumentUpdate,
                gents_store::config_client::NodePermission::DocumentDelete,
                gents_store::config_client::NodePermission::DacRelationAdd,
                gents_store::config_client::NodePermission::DacRelationDelete,
            ],
        )
        .await;
    }
    let foreign_did = ::identity::Did::new(foreign.did()).unwrap();
    grant_node_permissions(
        &admin,
        &foreign_did,
        [
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::DocumentRead,
            gents_store::config_client::NodePermission::DocumentUpdate,
            gents_store::config_client::NodePermission::DacRelationAdd,
        ],
    )
    .await;
    for agent_did in [&binding.agent_did, &other_binding.agent_did] {
        let doc = super::agent_document_for_test(&access, identity.did(), agent_did).await;
        access
            .add_actor_relationship(
                "Agent",
                &doc,
                "session_writer",
                &::identity::Did::new(foreign.did()).unwrap(),
            )
            .await
            .unwrap();
    }
    let revoked_relation = if !case.requester_authorized
        || case.authority_version != case.committed_authority_version
    {
        Some("administrator")
    } else if !case.requester_may_invoke || case.invoke_version != case.committed_invoke_version {
        Some("session_writer")
    } else {
        None
    };
    let revoked_during_processing = case.authority_version != case.committed_authority_version
        || case.invoke_version != case.committed_invoke_version;
    let delegated_authority = revoked_relation == Some("administrator");
    let (user, access, foreign, foreign_access) =
        if case.name == "foreign_requester" || revoked_relation.is_some() {
            (foreign, foreign_access, user, access)
        } else {
            (user, access, foreign, foreign_access)
        };
    let agent_did = |agent: u64| {
        if agent == 4 {
            other_binding.agent_did.clone()
        } else {
            binding.agent_did.clone()
        }
    };
    let requested_agent = agent_did(case.requested.agent);
    if let Some(session) = &case.existing_session {
        let session_agent = agent_did(session.agent);
        let title = session
            .title
            .as_ref()
            .map(gents_lean_vocab::family::recode::<_, SessionTitle>);
        let foreign_owner = session.scope.requester != Some(1) || delegated_authority;
        let (requester, session_access) = if foreign_owner {
            (foreign.did(), &foreign_access)
        } else {
            (user.did(), &access)
        };
        let session_doc = session_access.transact_write("test.seed_goal_session", |txn| {
            let title = title.clone();
            let identity = identity.as_ref();
            let session_agent = &session_agent;
            Box::pin(async move {
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: SESSION,
                        node_did: identity.did(),
                        agent_did: session_agent,
                        requester_did: Some(requester),
                        title,
                        provenance: None,
                        created_at: &time(session.created_at),
                    },
                ).await?;
                let record = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, identity.did(), SESSION)
                    .await?.expect("created modeled session");
                let tags = if session.tags.is_empty() { Value::Null } else { json!(session.tags) };
                let closed = session.closed_at.map(time);
                if !tags.is_null() || closed.is_some() {
                    let mutation = format!("mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: \"{}\", input: $input) {{ _docID }} }}", escape_graphql_string(&record.doc_id));
                    txn.execute_client_signed_update(&mutation, &json!({"input":{"closed_at":closed,"tags":tags}}), gents_protocol::schemas::AGENT_SESSION).await?;
                }
                Ok::<_, anyhow::Error>(record.doc_id)
            })
        }).await.unwrap();
        let agent_doc =
            super::agent_document_for_test(&access, identity.did(), &session_agent).await;
        gents_session::session::grant_created_session_relationships(
            session_access,
            &session_doc,
            &agent_doc,
            &session_agent,
        )
        .await
        .unwrap();
        if foreign_owner {
            session_access
                .add_actor_relationship(
                    "AgentSession",
                    &session_doc,
                    "reader",
                    &::identity::Did::new(user.did()).unwrap(),
                )
                .await
                .unwrap();
        }
        if matches!(case.name.as_str(), "wrong_signed_agent" | "foreign_agent") {
            let selected_agent = if case.name == "wrong_signed_agent" {
                &other_binding.agent_did
            } else {
                &binding.agent_did
            };
            session_access
                .add_actor_relationship(
                    "AgentSession",
                    &session_doc,
                    "reader",
                    &::identity::Did::new(selected_agent).unwrap(),
                )
                .await
                .unwrap();
        }
    }
    let session_before = access
        .transact_readonly("test.session_before", |txn| {
            Box::pin(async {
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn,
                    identity.did(),
                    SESSION,
                )
                .await
            })
        })
        .await
        .unwrap();
    if case.name == "foreign_requester" {
        let session = session_before.as_ref().unwrap();
        let owners = access
            .transact_readonly("test.foreign_session_owner", |txn| {
                Box::pin(txn.document_owners("AgentSession", std::slice::from_ref(&session.doc_id)))
            })
            .await
            .unwrap();
        assert_eq!(owners.len(), 1);
        assert!(owners[0].visible);
        assert!(owners[0].owner.is_none());
        let owners = foreign_access
            .transact_readonly("test.foreign_session_creator", |txn| {
                Box::pin(txn.document_owners("AgentSession", std::slice::from_ref(&session.doc_id)))
            })
            .await
            .unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(
            owners[0].owner.as_ref().map(::identity::Did::as_str),
            Some(foreign.did())
        );
        assert_ne!(foreign.did(), user.did());
    }
    let signed_session_doc_id = if let Some(session) = session_before.as_ref().filter(|session| {
        session.session.requester_did.as_deref() == Some(user.did())
            || case.name == "foreign_requester"
            || delegated_authority
    }) {
        session.doc_id.clone()
    } else {
        access
            .transact_write("test.goal_signing_session", |txn| {
                let selected_agent = requested_agent.clone();
                let identity = identity.as_ref();
                let user = &user;
                Box::pin(async move {
                    gents_session::session::ensure_session_in_txn(
                        txn,
                        gents_session::session::NewAgentSession {
                            session_id: "separate-signing-session",
                            node_did: identity.did(),
                            agent_did: &selected_agent,
                            requester_did: Some(user.did()),
                            title: None,
                            provenance: None,
                            created_at: "2026-01-01T00:00:00Z",
                        },
                    )
                    .await?;
                    let session =
                        gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                            txn,
                            identity.did(),
                            "separate-signing-session",
                        )
                        .await?
                        .expect("created signing session");
                    Ok::<_, anyhow::Error>(session.doc_id)
                })
            })
            .await
            .unwrap()
    };
    let signed_agent = if case.name == "wrong_signed_agent" {
        other_binding.agent_did.clone()
    } else {
        requested_agent.clone()
    };
    let signed_agent_doc_id =
        super::agent_document_for_test(&access, identity.did(), &signed_agent).await;
    if session_before
        .as_ref()
        .is_none_or(|session| session.doc_id != signed_session_doc_id)
    {
        gents_session::session::grant_created_session_relationships(
            &access,
            &signed_session_doc_id,
            &signed_agent_doc_id,
            &requested_agent,
        )
        .await
        .unwrap();
    }
    if case.existing_goal || case.claim.is_some() {
        let objective = case
            .claim
            .as_ref()
            .map(|claim| claim.objective.as_str())
            .unwrap_or("existing");
        let budget = case
            .claim
            .as_ref()
            .and_then(|claim| claim.token_budget)
            .or(Some(1000));
        let actor = case
            .existing_session
            .as_ref()
            .map(|session| agent_did(session.agent))
            .unwrap_or_else(|| binding.agent_did.clone());
        let selected = if actor == binding.agent_did {
            &agent_identity
        } else {
            &other_agent_identity
        };
        let agent_access = ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(&actor).unwrap(),
            selected.as_ref(),
        )
        .unwrap();
        let existing = seed_goal_from_access(
            &agent_access,
            identity.did(),
            SESSION,
            Some(objective),
            Some(GoalStatus::Active),
            Some(budget),
            None,
        )
        .await
        .unwrap();
        let creation_key = deterministic_goal_creation_key(identity.did(), SESSION);
        agent_access.transact_write("test.seed_goal_claim", |txn| Box::pin(async {
            txn.execute_with_variables(
                "mutation($input: GoalCreationClaimMutationInputArg!) { create_GoalCreationClaim(input: $input) { _docID } }",
                &json!({"input": {"creation_key": creation_key, "goal_id": existing.goal_id,
                    "node_did": identity.did(), "session_id": SESSION,
                    "_filed_underID": session_before.as_ref().unwrap().doc_id, "session_doc_id": session_before.as_ref().unwrap().doc_id, "agent_did": actor,
                    "objective": objective.trim(), "token_budget": budget,
                    "created_at": "2026-01-01T00:00:00Z"}}),
            ).await?;
            Ok::<_, anyhow::Error>(())
        })).await.unwrap();
        if !case.existing_goal {
            agent_access
                .write(
                    "test.remove_seed_goal",
                    &format!(
                        "mutation {{ delete_Goal(docID: \"{}\") {{ _docID }} }}",
                        escape_graphql_string(&existing.doc_id),
                    ),
                )
                .await
                .unwrap();
        }
    }
    if case.busy {
        let mut busy = AgentRequestCreate::base(
            RequestPurpose::Normal,
            "busy",
            RequestScope::new(identity.did(), user.did(), &requested_agent, SESSION),
            "Earlier work",
            "interactive",
            time(2),
            AgentRequestAdmissionRecord::client(user.did()),
        );
        busy.session_doc_id = Some(signed_session_doc_id.clone());
        busy.agent_doc_id = Some(signed_agent_doc_id.clone());
        gents_session::request::admission::sign_agent_request_create(&user, &mut busy)
            .await
            .unwrap();
        gents_session::request::lifecycle::submit_client_request(&access, &busy)
            .await
            .unwrap();
    }
    let command_id = uuid::Uuid::new_v4().to_string();
    let mut initial = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "first",
        RequestScope::new(
            identity.did(),
            session_before
                .as_ref()
                .and_then(|session| session.session.requester_did.as_deref())
                .unwrap_or(user.did()),
            &signed_agent,
            SESSION,
        ),
        "Work on this goal",
        "interactive",
        time(case.requested.created_at),
        AgentRequestAdmissionRecord::client(user.did()),
    );
    initial.session_doc_id = Some(signed_session_doc_id);
    initial.agent_doc_id = Some(signed_agent_doc_id);
    initial.input = gents_session::request::lifecycle::prepare_user_message_input(
        &access,
        identity.did(),
        SESSION,
        RequestInput::default(),
        QueueDelivery::Queue,
    )
    .await
    .unwrap();
    initial.input.goal_assignment =
        case.first_goal
            .as_ref()
            .map(|goal| gents_protocol::request_input::GoalAssignmentInput {
                goal_id: if goal == "initial-assignment" {
                    deterministic_goal_id(identity.did(), SESSION)
                } else {
                    goal.clone()
                },
                root_request_doc_id: case.first_root.clone(),
            });
    initial.retry_key = Some(format!("session-goal:{command_id}"));
    gents_session::request::admission::sign_agent_request_create(&user, &mut initial)
        .await
        .unwrap();
    if !case.first_request_valid {
        initial.admission.signature[0] ^= 1;
    }
    let now = Utc::now();
    let expired = case.now >= case.expires_at;
    let mut command = SessionGoalControl {
        version: SESSION_GOAL_CONTROL_VERSION,
        command_id,
        requester_did: user.did().into(),
        requester_peer_id: None,
        node_did: identity.did().into(),
        agent_did: if case.selected_agent == 4 {
            other_binding.agent_did.clone()
        } else {
            binding.agent_did.clone()
        },
        agent_doc_id: super::agent_document_for_test(
            &access,
            identity.did(),
            if case.selected_agent == 4 {
                &other_binding.agent_did
            } else {
                &binding.agent_did
            },
        )
        .await,
        session_id: SESSION.into(),
        session_doc_id: case.expected_session_document.as_deref().map(|document| {
            if matches!(document, "session-document" | "old-header") {
                session_before.as_ref().unwrap().doc_id.clone()
            } else {
                document.into()
            }
        }),
        issued_at: (now - chrono::Duration::seconds(20)).to_rfc3339(),
        expires_at: (now + chrono::Duration::seconds(if expired { -10 } else { 300 })).to_rfc3339(),
        expected: None::<GoalRevision>,
        operation: GoalOperation::Create {
            objective: case.objective.clone(),
            token_budget: case.budget,
        },
        initial_request: Some(Box::new(initial)),
        native_evidence: None,
        signature: Vec::new(),
    };
    let initial = command.initial_request.as_deref().unwrap();
    command.native_evidence = Some(gents_protocol::goal_control::GoalNativeEvidence {
        request: gents_store::config_client::prepare_request_evidence(
            &user,
            gents_store::config_client::client_request_input(initial).unwrap(),
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )
        .await
        .unwrap(),
        replacement_delete: None,
        request_credentials: Vec::new(),
    });
    command.signature = user
        .sign(&command.signing_payload().unwrap())
        .await
        .unwrap();
    let selected_identity = if command.agent_did == binding.agent_did {
        agent_identity.as_ref()
    } else {
        other_agent_identity.as_ref()
    };
    if !case.signature_valid {
        command.signature[0] ^= 1;
    }
    if matches!(
        case.name.as_str(),
        "unreserved_session"
            | "wrong_signed_agent"
            | "foreign_agent"
            | "recreated_session"
            | "unexpected_session"
    ) {
        let published = if command.session_doc_id.is_none() {
            assert!(
                try_persist_command(&access, &command).await.is_err(),
                "{}",
                case.name
            );
            false
        } else {
            let doc_id = persist_command(&access, &command).await;
            if case.name == "recreated_session" {
                let old_session = session_before.as_ref().unwrap().doc_id.clone();
                assert_eq!(
                    command.session_doc_id.as_deref(),
                    Some(old_session.as_str())
                );
                let initial = command.initial_request.as_deref().unwrap();
                assert_eq!(
                    initial.session_doc_id.as_deref(),
                    Some(old_session.as_str())
                );
                let signed_session = &session_before.as_ref().unwrap().session;
                assert_eq!(initial.node_did, signed_session.node_did);
                assert_eq!(initial.session_id, signed_session.session_id);
                assert_eq!(initial.agent_did, signed_session.agent_did);
                assert_eq!(
                    Some(initial.requester_did.as_str()),
                    signed_session.requester_did.as_deref()
                );
                assert!(user
                    .verify(
                        user.did(),
                        &initial.signing_payload(),
                        &initial.admission.signature
                    )
                    .await
                    .unwrap());
                assert!(user
                    .verify(
                        user.did(),
                        &command.signing_payload().unwrap(),
                        &command.signature,
                    )
                    .await
                    .unwrap());
                grant_node_permissions(
                    &admin,
                    &::identity::Did::new(user.did()).unwrap(),
                    [gents_store::config_client::NodePermission::DocumentDelete],
                )
                .await;
                access
                    .transact_write("test.goal.delete_original_session", |txn| {
                        let old_session = &old_session;
                        Box::pin(
                            async move { txn.delete_session_for_native_fixture(old_session).await },
                        )
                    })
                    .await
                    .unwrap();
                let deleted = access
                    .execute(&format!(
                        r#"{{ AgentSession(docID: "{}") {{ _docID }} }}"#,
                        escape_graphql_string(&old_session),
                    ))
                    .await
                    .unwrap();
                assert!(deleted["data"]["AgentSession"]
                    .as_array()
                    .unwrap()
                    .is_empty());
                let recreated = access
                    .transact_write("test.goal.recreate_session", |txn| {
                        Box::pin(async {
                            gents_session::session::ensure_session_in_txn(
                                txn,
                                gents_session::session::NewAgentSession {
                                    session_id: SESSION,
                                    node_did: identity.did(),
                                    agent_did: &command.agent_did,
                                    requester_did: Some(user.did()),
                                    title: None,
                                    provenance: None,
                                    created_at: &time(3),
                                },
                            )
                            .await?;
                            gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                                txn,
                                identity.did(),
                                SESSION,
                            )
                            .await?
                            .context("recreated session is missing")
                        })
                    })
                    .await
                    .unwrap();
                assert_ne!(recreated.session.created_at, signed_session.created_at);
                assert_ne!(recreated.doc_id, old_session);
                gents_session::session::grant_created_session_relationships(
                    &access,
                    &recreated.doc_id,
                    &command.agent_doc_id,
                    &command.agent_did,
                )
                .await
                .unwrap();
                let agent_access = ConfigAccess::local_managed_agent(
                    node.clone(),
                    ::identity::Did::new(&command.agent_did).unwrap(),
                    selected_identity,
                )
                .unwrap();
                let before = agent_access
                    .execute(
                        "{ Goal { _docID } AgentRequest { _docID } GoalCreationClaim { _docID } }",
                    )
                    .await
                    .unwrap();
                for collection in ["Goal", "AgentRequest", "GoalCreationClaim"] {
                    assert!(before["data"][collection].as_array().unwrap().is_empty());
                }
                process_command(&node, &identity, &doc_id, selected_identity, None)
                    .await
                    .unwrap();
                assert!(receipt(&access, &doc_id).await.is_none());
                assert_eq!(
                    agent_access.execute("{ Goal { _docID } AgentRequest { _docID } GoalCreationClaim { _docID } }").await.unwrap(),
                    before,
                    "stale target must not publish any goal or request"
                );
                let after = access
                    .transact_readonly("test.goal.recreated_session_after", |txn| {
                        Box::pin(gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                            txn,
                            identity.did(),
                            SESSION,
                        ))
                    })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(after.doc_id, recreated.doc_id);
                assert_eq!(after.session, recreated.session);
                node.shutdown().await.expect("node shutdown");
                return false;
            }
            process_command(&node, &identity, &doc_id, selected_identity, None)
                .await
                .unwrap();
            let outcome = receipt(&access, &doc_id).await.unwrap().outcome;
            assert!(
                matches!(outcome, GoalControlOutcome::Rejected { .. }),
                "{}",
                case.name
            );
            matches!(outcome, GoalControlOutcome::Applied { .. })
        };
        node.shutdown().await.expect("node shutdown");
        return published;
    }
    if delegated_authority {
        foreign_access
            .add_actor_relationship(
                "Agent",
                &command.agent_doc_id,
                "administrator",
                &::identity::Did::new(user.did()).unwrap(),
            )
            .await
            .unwrap();
    }
    let doc_id = if case.name == "foreign_requester" {
        persist_unauthorized_command(&access, &foreign_access, &command).await
    } else {
        persist_command(&access, &command).await
    };
    let revoke = |relation: &'static str| {
        let foreign_access = &foreign_access;
        let agent_doc = &command.agent_doc_id;
        let requester = ::identity::Did::new(user.did()).unwrap();
        async move {
            foreign_access
                .delete_actor_relationship("Agent", agent_doc, relation, &requester)
                .await
                .unwrap();
        }
    };
    if let (Some(relation), false) = (revoked_relation, revoked_during_processing) {
        revoke(relation).await;
    }
    if case.name == "authority_unavailable" {
        let result = ConfigApplyTxn::with_read_storage_failure(
            "AgentSessionGoalControl",
            process_command(&node, &identity, &doc_id, selected_identity, None),
        )
        .await;
        assert!(result.is_err());
        let published = receipt(&access, &doc_id)
            .await
            .is_some_and(|receipt| matches!(receipt.outcome, GoalControlOutcome::Applied { .. }));
        node.shutdown().await.expect("node shutdown");
        return published;
    }
    let published = if let (Some(relation), true) = (revoked_relation, revoked_during_processing) {
        let reached = Arc::new(nuclei::sync::Notify::new());
        let release = Arc::new(nuclei::sync::Notify::new());
        let mut processing = Box::pin(ConfigApplyTxn::with_embedded_before_commit_pause(
            reached.clone(),
            release.clone(),
            process_command(&node, &identity, &doc_id, selected_identity, None),
        ));
        nuclei::select! {
            _ = reached.notified() => {}
            result = &mut processing => panic!("{}: processing did not reach its commit boundary: {result:?}", case.name),
        }
        revoke(relation).await;
        release.notify_one();
        let result = processing.await;
        let outcome = receipt(&access, &doc_id)
            .await
            .map(|receipt| receipt.outcome);
        assert!(result.is_err() || outcome.is_some(), "{}", case.name);
        matches!(outcome, Some(GoalControlOutcome::Applied { .. }))
    } else if case.commit && (!case.signature_valid || !case.first_request_valid) {
        assert_eq!(
            process_command(&node, &identity, &doc_id, selected_identity, None)
                .await
                .unwrap(),
            None,
            "{}",
            case.name
        );
        assert!(receipt(&access, &doc_id).await.is_none(), "{}", case.name);
        let agent_access = ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(&command.agent_did).unwrap(),
            selected_identity,
        )
        .unwrap();
        let claims = agent_access
            .execute("{ GoalCreationClaim { _docID } }")
            .await
            .unwrap();
        assert!(
            claims["data"]["GoalCreationClaim"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{}",
            case.name
        );
        false
    } else if case.commit {
        assert_eq!(
            process_command(&node, &identity, &doc_id, selected_identity, None)
                .await
                .unwrap(),
            None,
            "{}",
            case.name
        );
        let receipt = receipt(&access, &doc_id).await.unwrap();
        receipt.validate_for(&command).unwrap();
        assert!(identity
            .verify(
                &receipt.agent_did,
                &receipt.signing_payload().unwrap(),
                &receipt.signature
            )
            .await
            .unwrap());
        let applied = matches!(receipt.outcome, GoalControlOutcome::Applied { .. });
        if case.signature_valid {
            let query = "{ AgentSessionGoalControl { _docID intent_json } AgentSessionGoalReceipt { _docID receipt_json } AgentRequest { _docID request_id admission_signature } Goal { _docID status objective } }";
            let before = access.execute(query).await.unwrap();
            assert_eq!(
                crate::goal::recover_session_goal_control(&access, &user, &command)
                    .await
                    .unwrap(),
                Some(receipt.clone()),
                "{}: recover the exact signed creation result",
                case.name
            );
            assert_eq!(
                crate::goal::submit_prepared_session_goal_control(&access, &user, &command, &[])
                    .await
                    .unwrap(),
                receipt,
                "{}: resumption retains the original first request",
                case.name
            );
            assert_eq!(
                access.execute(query).await.unwrap(),
                before,
                "{}",
                case.name
            );
        }
        applied
    } else {
        let txn = ConfigApplyTxn::begin_local_with_signer(
            &node,
            ::identity::Did::new(&command.agent_did).unwrap(),
            selected_identity.managed_agent_signer().unwrap(),
        )
        .await
        .unwrap();
        let mut prepared = prepare_goal_control(&txn, &command, true)
            .await
            .unwrap()
            .unwrap();
        attach_client_goal_graphs(&txn, &command, &mut prepared)
            .await
            .unwrap()
            .unwrap();
        stage_goal_control(&txn, selected_identity, prepared)
            .await
            .unwrap();
        assert!(load_canonical_goal_in_txn(&txn, identity.did(), SESSION)
            .await
            .unwrap()
            .is_some());
        assert!(
            gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                &txn,
                identity.did(),
                SESSION
            )
            .await
            .unwrap()
            .is_some()
        );
        txn.discard().await.unwrap();
        assert!(receipt(&access, &doc_id).await.is_none());
        false
    };
    let requests = access
        .execute(&format!(
            "{{ AgentRequest(filter: {{request_id: {{_eq: \"first\"}}}}) {{ {} }} }}",
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    assert_eq!(
        !requests["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty(),
        published,
        "{} first request",
        case.name
    );
    for value in requests["data"]["AgentRequest"].as_array().unwrap() {
        let initial = command.initial_request.as_deref().unwrap();
        assert_eq!(
            value["admission_signature"],
            bs58::encode(&initial.admission.signature).into_string()
        );
        let expected_graph = gents_store::config_client::verify_request_evidence(
            gents_store::config_client::client_request_input(initial).unwrap(),
            command.native_evidence.as_ref().unwrap().request.clone(),
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )
        .await
        .unwrap();
        let physical = value["_docID"].as_str().unwrap().to_owned();
        assert_eq!(physical, expected_graph.doc_id());
        let owners = access
            .transact_readonly("test.goal_first_native_owner", |txn| {
                Box::pin(txn.document_owners("AgentRequest", std::slice::from_ref(&physical)))
            })
            .await
            .unwrap();
        assert_eq!(
            owners[0].owner.as_ref().map(|owner| owner.as_str()),
            Some(user.did())
        );
        let request = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            super::super::load_applied_opening_goal_id(&access, &request)
                .await
                .unwrap(),
            Some(deterministic_goal_id(identity.did(), SESSION)),
            "{} applied opening provenance",
            case.name,
        );
    }
    let goal = access
        .transact_readonly("test.goal_start.result", |txn| {
            Box::pin(load_canonical_goal_in_txn(txn, identity.did(), SESSION))
        })
        .await
        .unwrap();
    assert_eq!(
        goal.is_some(),
        published || case.existing_goal,
        "{} goal",
        case.name
    );
    let after = access
        .transact_readonly("test.session_after", |txn| {
            Box::pin(async {
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn,
                    identity.did(),
                    SESSION,
                )
                .await
            })
        })
        .await
        .unwrap();
    if let Some(before) = session_before {
        assert_eq!(
            after.unwrap().session,
            before.session,
            "{} preserves existing session",
            case.name
        );
    } else {
        assert_eq!(after.is_some(), published, "{} session", case.name);
    }
    node.shutdown().await.expect("node shutdown");
    published
}

#[test]
fn modeled_client_goal_actor_binding_requires_the_transaction_signer() {
    gents_lean_vocab::families::household_client_goal_transaction_actor::replay(|input| {
        super::client_goal_transaction_actor_matches(input.actor.as_deref(), &input.requester)
    });
}

#[nuclei::test]
async fn client_goal_control_cannot_publish_user_graph_as_the_agent() {
    use gents_session::request::lifecycle::{
        build_signed_reserved_client_request, ExecutionOrigin, RequestIdentity, RequestSigner,
        RequestSpec,
    };
    let fence = gents_lean_vocab::families::household_client_goal_actor_fence::cases();
    let handoff = gents_lean_vocab::families::household_client_goal_graph_handoff::cases();
    let mut staged = Vec::new();
    let mut handed_off = vec![None; handoff.len()];
    for replacement in [false, true] {
        let signed_home = gents_documents::test_support::SignedHome::start(
            "goal-actor-fence",
            crate::lifecycle_hooks::composition(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, client) = signed_home.into_parts();
        let node = db.node.clone();
        let runtime = db.node_identity.clone();
        let agent =
            gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap();
        let admin =
            ConfigAccess::local_as(node.clone(), ::identity::Did::new(runtime.did()).unwrap());
        grant_node_permissions(
            &admin,
            &::identity::Did::new(user.did()).unwrap(),
            [gents_store::config_client::NodePermission::DocumentDelete],
        )
        .await;
        let actor = ::identity::Did::new(agent.did()).unwrap();
        grant_node_permissions(
            &admin,
            &actor,
            [
                gents_store::config_client::NodePermission::CollectionGet,
                gents_store::config_client::NodePermission::DocumentRead,
                gents_store::config_client::NodePermission::DocumentUpdate,
                gents_store::config_client::NodePermission::DocumentDelete,
                gents_store::config_client::NodePermission::DacRelationAdd,
                gents_store::config_client::NodePermission::DacRelationDelete,
            ],
        )
        .await;
        let agent_access =
            ConfigAccess::local_managed_agent(node.clone(), actor, agent.as_ref()).unwrap();
        let agent_doc = super::agent_document_for_test(&client, runtime.did(), agent.did()).await;
        client
            .add_actor_relationship(
                "Agent",
                &agent_doc,
                "session_writer",
                &::identity::Did::new(user.did()).unwrap(),
            )
            .await
            .unwrap();
        let mut spec = RequestSpec::new(
            RequestPurpose::Normal,
            RequestIdentity {
                node_did: runtime.did().into(),
                requester_did: Some(user.did().into()),
                agent_did: agent.did().into(),
                session_id: SESSION.into(),
                request_id: "user-signed-goal-first".into(),
                content: "User work".into(),
                execution_origin: ExecutionOrigin::Interactive,
                created_at: "2026-11-04T00:00:00Z".into(),
            },
            AgentRequestAdmissionRecord::client(user.did()),
        );
        spec.retry_key = Some("goal-control-actor-fence".into());
        let request =
            build_signed_reserved_client_request(&client, spec, RequestSigner::Identity(&user))
                .await
                .unwrap();
        let old = if replacement {
            let goal = crate::goal::seed_goal_from_access(
                &agent_access,
                runtime.did(),
                SESSION,
                Some("old terminal work"),
                Some(GoalStatus::Complete),
                None,
                None,
            )
            .await
            .unwrap();
            let owners = agent_access
                .transact_readonly("test.control_fence.goal_owner", |txn| {
                    Box::pin(txn.document_owners("Goal", std::slice::from_ref(&goal.doc_id)))
                })
                .await
                .unwrap();
            assert_eq!(
                owners[0].owner.as_ref().map(|did| did.as_str()),
                Some(agent.did())
            );
            Some(goal)
        } else {
            None
        };
        let before = agent_access
            .execute("{Goal {_docID status objective} AgentRequest {_docID}}")
            .await
            .unwrap();
        let result = agent_access
            .transact_write("test.control_fence", |txn| {
                let runtime = &runtime;
                let requested = PreparedGoalControl::Create {
                    objective: "new User work".into(),
                    token_budget: None,
                    request: Box::new(request.clone()),
                    replacement: old.clone().map(|goal| {
                        (
                            goal,
                            replacement_goal_identity(runtime.did(), SESSION, "actor-fence"),
                        )
                    }),
                    client_graphs: None,
                };
                Box::pin(async move { stage_goal_control(txn, runtime.as_ref(), requested).await })
            })
            .await;
        staged.push(result.is_ok());
        if let Err(error) = &result {
            assert!(error
                .to_string()
                .contains("requester's native transaction signer"));
            let after = agent_access
                .execute("{Goal {_docID status objective} AgentRequest {_docID}}")
                .await
                .unwrap();
            assert_eq!(
                after, before,
                "both fresh and replacement writes must remain absent"
            );
        }
        let foreign = nuclei::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("goal-foreign")
        })
        .await;
        for (index, case) in handoff.iter().enumerate() {
            if case.input.replacing != replacement {
                continue;
            }
            let requester: &dyn NodeIdentity = if !case.input.authorized {
                &foreign
            } else {
                &user
            };
            let mut initial = request.clone();
            initial.admission.signer_did = requester.did().into();
            gents_session::request::admission::sign_agent_request_create(requester, &mut initial)
                .await
                .unwrap();
            let request_graph = gents_store::config_client::prepare_request_evidence(
                requester,
                gents_store::config_client::client_request_input(&initial).unwrap(),
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )
            .await
            .unwrap();
            let deletion = if let Some(goal) = &old {
                Some(
                    gents_store::config_client::prepare_goal_delete_evidence(
                        &client,
                        &user,
                        &goal.doc_id,
                    )
                    .await
                    .unwrap(),
                )
            } else {
                None
            };
            let mut command = SessionGoalControl {
                version: SESSION_GOAL_CONTROL_VERSION,
                command_id: "graph-handoff".into(),
                requester_did: requester.did().into(),
                requester_peer_id: None,
                node_did: runtime.did().into(),
                agent_did: agent.did().into(),
                agent_doc_id: initial.agent_doc_id.clone().unwrap(),
                session_id: SESSION.into(),
                session_doc_id: initial.session_doc_id.clone(),
                issued_at: "2026-11-04T00:00:00Z".into(),
                expires_at: "2026-11-04T00:05:00Z".into(),
                expected: old.as_ref().map(|goal| GoalRevision {
                    document: goal.doc_id.clone(),
                    composite: "observed".into(),
                }),
                operation: GoalOperation::Create {
                    objective: "new User work".into(),
                    token_budget: None,
                },
                initial_request: Some(Box::new(initial.clone())),
                native_evidence: Some(gents_protocol::goal_control::GoalNativeEvidence {
                    request: request_graph,
                    replacement_delete: deletion,
                    request_credentials: Vec::new(),
                }),
                signature: Vec::new(),
            };
            if !case.input.command {
                command.agent_doc_id = "different-agent".into();
            }
            if !case.input.create {
                command.native_evidence.as_mut().unwrap().request["composite_signature"][0] =
                    json!(256);
            }
            if !case.input.delete && replacement {
                command
                    .native_evidence
                    .as_mut()
                    .unwrap()
                    .replacement_delete
                    .as_mut()
                    .unwrap()["composite_signature"][0] = json!(256);
            }
            if !case.input.actor {
                let outcome = client
                    .transact_readonly("test.goal_graph_non_agent_actor", |txn| {
                        let initial = initial.clone();
                        let replacement = old.clone().map(|goal| {
                            (
                                goal,
                                replacement_goal_identity(runtime.did(), SESSION, "graph-handoff"),
                            )
                        });
                        let command = &command;
                        let user_did = user.did();
                        Box::pin(async move {
                            assert_eq!(txn.actor_did(), Some(user_did));
                            assert!(txn.managed_agent_signer().is_none());
                            let mut prepared = PreparedGoalControl::Create {
                                objective: "new User work".into(),
                                token_budget: None,
                                request: Box::new(initial),
                                replacement,
                                client_graphs: None,
                            };
                            attach_client_goal_graphs(txn, command, &mut prepared).await
                        })
                    })
                    .await
                    .unwrap();
                handed_off[index] = Some(outcome.is_ok());
                continue;
            }
            let txn = ConfigApplyTxn::begin_local_with_signer(
                &node,
                ::identity::Did::new(agent.did()).unwrap(),
                agent.managed_agent_signer().unwrap(),
            )
            .await
            .unwrap();
            let mut prepared = PreparedGoalControl::Create {
                objective: "new User work".into(),
                token_budget: None,
                request: Box::new(initial),
                replacement: old.clone().map(|goal| {
                    (
                        goal,
                        replacement_goal_identity(runtime.did(), SESSION, "graph-handoff"),
                    )
                }),
                client_graphs: None,
            };
            handed_off[index] = Some(
                attach_client_goal_graphs(&txn, &command, &mut prepared)
                    .await
                    .unwrap()
                    .is_ok(),
            );
            txn.discard().await.unwrap();
        }
        if !replacement {
            let mut opening = request.clone();
            opening.retry_key = Some("session-goal:http-goal-control".into());
            opening.input.goal_assignment =
                Some(gents_protocol::request_input::GoalAssignmentInput {
                    goal_id: deterministic_goal_id(runtime.did(), SESSION),
                    root_request_doc_id: None,
                });
            gents_session::request::admission::sign_agent_request_create(&user, &mut opening)
                .await
                .unwrap();
            let now = Utc::now();
            let command = SessionGoalControl {
                version: SESSION_GOAL_CONTROL_VERSION,
                command_id: "http-goal-control".into(),
                requester_did: user.did().into(),
                requester_peer_id: None,
                node_did: runtime.did().into(),
                agent_did: agent.did().into(),
                agent_doc_id: opening.agent_doc_id.clone().unwrap(),
                session_id: SESSION.into(),
                session_doc_id: opening.session_doc_id.clone(),
                issued_at: now.to_rfc3339(),
                expires_at: (now + chrono::Duration::minutes(5)).to_rfc3339(),
                expected: None,
                operation: GoalOperation::Create {
                    objective: "new User work".into(),
                    token_budget: None,
                },
                initial_request: Some(Box::new(opening)),
                native_evidence: None,
                signature: Vec::new(),
            };
            let command = crate::goal::prepare_session_goal_control(&client, &user, command)
                .await
                .unwrap();
            let command_doc = crate::goal::client_submission::publish(&client, &command, &[])
                .await
                .unwrap();
            crate::goal::client_submission::grant_command_relationships(
                &client,
                &command,
                &command_doc,
            )
            .await
            .unwrap();
            let persisted = client
                .execute(&format!(
                    r#"{{ AgentSessionGoalControl(docID: "{}") {{ intent_json }} }}"#,
                    escape_graphql_string(&command_doc)
                ))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<SessionGoalControl>(
                    persisted["data"]["AgentSessionGoalControl"][0]["intent_json"]
                        .as_str()
                        .unwrap()
                )
                .unwrap(),
                command
            );
            let owners = client
                .transact_readonly("test.goal_command_user_owner", |txn| {
                    Box::pin(txn.document_owners(
                        "AgentSessionGoalControl",
                        std::slice::from_ref(&command_doc),
                    ))
                })
                .await
                .unwrap();
            assert_eq!(
                owners[0].owner.as_ref().map(|owner| owner.as_str()),
                Some(user.did())
            );
            let input = gents_store::config_client::client_request_input(&request).unwrap();
            let evidence = gents_store::config_client::prepare_request_evidence(
                &user,
                input.clone(),
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )
            .await
            .unwrap();
            let graph = Arc::new(
                gents_store::config_client::verify_request_evidence(
                    input.clone(),
                    evidence,
                    gents_protocol::schemas::HomePolicyIds::node_store(),
                )
                .await
                .unwrap(),
            );
            let foreign_doc = agent_access.transact_write("test.foreign_goal_request", |txn| {
                let input = input.clone();
                Box::pin(async move {
                    let result = txn.execute_client_signed_create(
                        "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                        &json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(input)).await}), gents_protocol::schemas::AGENT_REQUEST,
                    ).await?;
                    gents_store::graphql::created_doc_id(&result, "AgentRequest")
                })
            }).await.unwrap();
            let txn = ConfigApplyTxn::begin_local_with_signer(
                &node,
                ::identity::Did::new(agent.did()).unwrap(),
                agent.managed_agent_signer().unwrap(),
            )
            .await
            .unwrap();
            let owners = txn
                .document_owners("AgentRequest", std::slice::from_ref(&foreign_doc))
                .await
                .unwrap();
            assert_eq!(
                owners[0].owner.as_ref().map(|owner| owner.as_str()),
                Some(agent.did())
            );
            let result = stage_goal_backed_request_with_identity_in_txn(
                &txn,
                crate::operations::goal::GoalStart {
                    node_did: runtime.did(),
                    session_id: SESSION,
                    objective: "new User work",
                    token_budget: None,
                    limits: gents_protocol::goal::GoalLimits::default(),
                },
                &request,
                None,
                Some(&graph),
            )
            .await;
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("signed native graph or owner"));
            txn.discard().await.unwrap();
        }
        if let Some(goal) = &old {
            let evidence = gents_store::config_client::prepare_goal_delete_evidence(
                &client,
                &user,
                &goal.doc_id,
            )
            .await
            .unwrap();
            agent_access.write("test.goal_graph_stale", &format!(
                r#"mutation {{ update_Goal(docID: "{}", input: {{ objective: "changed after signing" }}) {{ _docID }} }}"#,
                escape_graphql_string(&goal.doc_id),
            )).await.unwrap();
            let txn = ConfigApplyTxn::begin_local_with_signer(
                &node,
                ::identity::Did::new(agent.did()).unwrap(),
                agent.managed_agent_signer().unwrap(),
            )
            .await
            .unwrap();
            assert!(matches!(
                gents_store::config_client::verify_goal_delete_evidence(
                    &txn,
                    &goal.doc_id,
                    evidence
                )
                .await,
                Err(gents_store::config_client::ConfigClientError::ClientVerifiedMutationGraph(_))
            ));
            txn.discard().await.unwrap();
        }
        node.shutdown().await.unwrap();
    }
    assert_eq!(staged[0], staged[1], "fresh and replacement staging agree");
    for case in fence {
        assert_eq!(
            (case.input.actor.as_deref(), case.input.requester.as_str()),
            (Some("agent"), "user"),
            "the staging scenario signs as the User in the Agent's transaction"
        );
        case.check(staged[0]);
    }
    for (case, observed) in handoff.into_iter().zip(handed_off) {
        let observed = observed.expect("every handoff case runs in its replacement fixture");
        case.check(observed);
    }
}

#[nuclei::test]
async fn a_goal_command_holds_no_bytes() {
    use gents_protocol::request_input::{GoalAssignmentInput, RequestAttachment, RequestInput};
    let home = gents_session::test_support::AgentHome::start_with(
        "goal-command-bytes",
        crate::lifecycle_hooks::composition(),
    )
    .await;
    let (access, user) = (&home.user_access, &home.user);
    let (node_did, session_id) = (home.node_identity.did(), "goal-bytes");
    let data = "dGhlIGJ5dGVzIG9mIGEgR29hbCBmaWxl";
    let (input, files) = RequestInput {
        goal_assignment: Some(GoalAssignmentInput {
            goal_id: deterministic_goal_id(node_did, session_id),
            root_request_doc_id: None,
        }),
        attachments: vec![RequestAttachment {
            name: "plan.txt".into(),
            media_type: "text/plain".into(),
            data: data.into(),
        }],
        ..Default::default()
    }
    .freeze()
    .unwrap();
    let mut opening = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "goal-bytes-opening",
        RequestScope::new(node_did, user.did(), home.agent_did(), session_id),
        "follow the plan",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(user.did()),
    );
    opening.input = input;
    opening.retry_key = Some("session-goal:goal-bytes".into());
    opening.session_doc_id = Some(
        gents_session::request::lifecycle::reserve_goal_session(access, &opening)
            .await
            .unwrap(),
    );
    opening.agent_doc_id = Some(
        crate::goal::client_control::agent_document_for_test(access, node_did, home.agent_did())
            .await,
    );
    gents_session::request::admission::sign_agent_request_create(user, &mut opening)
        .await
        .unwrap();
    let now = Utc::now();
    let command = SessionGoalControl {
        version: SESSION_GOAL_CONTROL_VERSION,
        command_id: "goal-bytes".into(),
        requester_did: user.did().into(),
        requester_peer_id: None,
        node_did: node_did.into(),
        agent_did: home.agent_did().into(),
        agent_doc_id: opening.agent_doc_id.clone().unwrap(),
        session_id: session_id.into(),
        session_doc_id: opening.session_doc_id.clone(),
        issued_at: now.to_rfc3339(),
        expires_at: (now + chrono::Duration::minutes(5)).to_rfc3339(),
        expected: None,
        operation: GoalOperation::Create {
            objective: "follow the plan".into(),
            token_budget: None,
        },
        initial_request: Some(Box::new(opening)),
        native_evidence: None,
        signature: Vec::new(),
    };
    let command = crate::goal::prepare_session_goal_control(access, user, command)
        .await
        .unwrap();
    crate::goal::client_submission::publish(access, &command, &files)
        .await
        .unwrap();
    let rows = access
        .execute("{ AgentSessionGoalControl { intent_json } Attachment { digest } }")
        .await
        .unwrap();
    let digest = &files[0].reference().digest;
    let intent = rows["data"]["AgentSessionGoalControl"][0]["intent_json"]
        .as_str()
        .unwrap();
    assert!(intent.contains(digest.as_str()) && !intent.contains(data));
    assert_eq!(
        rows["data"]["Attachment"],
        serde_json::json!([{ "digest": digest }])
    );
}
