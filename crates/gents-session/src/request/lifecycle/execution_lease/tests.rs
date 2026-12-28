use super::*;
use crate::request::lifecycle::test_support::{
    agent_access, agent_identity, agent_signer, agent_write_value, expire_observed_execution,
    observed_case_request, observed_execution, output_segment_snapshot, request_row, test_node,
};
use crate::test_support::{ClaimedRequest, ClaimedRequestBuilder, Stage};
use anyhow::Result;
use std::{sync::Arc, time::Duration};

mod generated_policy;

/// Lease fixtures act as the Agent that owns the request: the wait record and
/// every lifecycle write are that Agent's documents.
struct LeaseFixture {
    access: gents_store::config_client::ConfigAccess,
    agent: gents_protocol::agent_identity::AgentIdentityBinding,
    identity: Arc<dyn gents_store::identity::NodeIdentity>,
    home: gents_documents::test_support::SignedHome,
    node: Arc<EmbeddedNode>,
}

impl LeaseFixture {
    async fn start() -> Self {
        let (node, home, identity, agent) = test_node().await;
        let access = agent_access(&node, &identity, &agent);
        Self {
            access,
            agent,
            identity,
            home,
            node,
        }
    }

    async fn executing() -> (Self, RequestLifecycle) {
        let fx = Self::start().await;
        let lifecycle = fx.drive(Stage::Executing).await;
        (fx, lifecycle)
    }

    fn request(&self) -> ClaimedRequestBuilder<'_> {
        ClaimedRequest::self_signed(&self.home, &self.agent).backend("lease-test")
    }

    async fn drive(&self, stage: Stage) -> RequestLifecycle {
        self.request().drive(stage).await.lifecycle
    }

    fn existing(&self, doc_id: &str) -> ClaimedRequestBuilder<'_> {
        ClaimedRequest::existing(&self.home, &self.agent, doc_id)
    }

    fn managed(&self) -> Arc<dyn gents_store::identity::NodeIdentity> {
        agent_identity(&self.identity, &self.agent)
    }

    fn writer(&self) -> crate::request::streaming::DefraStreamWriter {
        crate::request::streaming::DefraStreamWriter::new_managed(
            self.node.clone(),
            self.managed().as_ref(),
            Duration::ZERO,
        )
        .unwrap()
    }

    async fn woken(
        &self,
        doc_id: &str,
    ) -> (
        RequestLifecycle,
        crate::request::streaming::DefraStreamWriter,
    ) {
        let mut resumed = self
            .existing(doc_id)
            .backend("lease-test")
            .drive(Stage::Admitted)
            .await
            .lifecycle;
        let writer = self.writer();
        assert!(resumed
            .wake_for_backend(&writer, Some(chrono::Utc::now()))
            .await
            .unwrap()
            .resumed());
        (resumed, writer)
    }

    async fn row(&self, doc_id: &str) -> AgentRequestRow {
        request_row(&self.access, doc_id).await
    }

    async fn signed_input(
        &self,
        session_id: &str,
        request_id: &str,
        content: &str,
    ) -> gents_protocol::request_admission::AgentRequestCreate {
        use gents_protocol::request_admission::{
            AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
        };
        let agent_did = &self.agent.agent_did;
        let mut create = AgentRequestCreate::base(
            RequestPurpose::Normal,
            request_id,
            RequestScope::new(self.identity.did(), agent_did, agent_did, session_id),
            content,
            "interactive",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            AgentRequestAdmissionRecord::local_self(agent_did),
        );
        crate::request::admission::sign_agent_request_create(self.managed().as_ref(), &mut create)
            .await
            .unwrap();
        create
    }

    async fn write_input(
        &self,
        operation: &'static str,
        create: &gents_protocol::request_admission::AgentRequestCreate,
    ) -> String {
        let response = self
            .access
            .write(
                operation,
                &gents_store::test_support::filed_rows_as(
                    &self.access,
                    &create.graphql_mutation().unwrap(),
                )
                .await,
            )
            .await
            .unwrap();
        gents_store::graphql::created_doc_id(&response, "AgentRequest").unwrap()
    }

    async fn recover_all_at(&self, now: DateTime<Utc>) -> usize {
        RequestLifecycle::recover_all_with_identities_at(
            &self.node,
            self.identity.did(),
            &[self.managed()],
            now,
        )
        .await
        .unwrap()
        .requests_recovered
    }

    async fn recover_observed(&self, row: &AgentRequestRow) -> Result<TerminalizeResult> {
        let node_did = row
            .node_did
            .as_deref()
            .context("observed request missing agent")?;
        let before_generation = row.execution_generation.as_deref();
        let report =
            RequestLifecycle::recover_all_with_identities(&self.node, node_did, &[self.managed()])
                .await?;
        let after = self
            .row(
                row.doc_id
                    .as_deref()
                    .context("observed request missing document")?,
            )
            .await;
        let recovered_exact_request = after
            .lifecycle_state
            .is_some_and(|state| state.is_terminal())
            && after.execution_generation.as_deref() != before_generation;
        Ok(
            if report.requests_recovered == 1 && recovered_exact_request {
                TerminalizeResult::Won
            } else {
                TerminalizeResult::Lost
            },
        )
    }
}

async fn publish_turn(
    writer: &crate::request::streaming::DefraStreamWriter,
    lifecycle: &RequestLifecycle,
    turn: usize,
    text: &str,
) -> crate::request::streaming::canonical::PublishedProviderTurn {
    let doc_id = &lifecycle.request().doc_id;
    writer
        .start_provider_attempt(doc_id, turn, 0, "inference.1".parse().unwrap())
        .await;
    writer
        .publish_native_turn(
            lifecycle,
            turn,
            0,
            &gents_protocol::message::Message::assistant(text),
        )
        .await
        .unwrap()
}

async fn request_composite_version(
    access: &gents_store::config_client::ConfigAccess,
    doc_id: &str,
) -> String {
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ _version {{ cid height fieldName }} }} }}"#,
            escape_graphql_string(doc_id),
        ))
        .await
        .expect("AgentRequest version read as its Agent");
    let row = &response["data"]["AgentRequest"][0];
    gents_store::graphql::document_composite_version(row, "AgentRequest begin replay")
        .unwrap()
        .expect("AgentRequest composite version")
        .cid
}

fn lease_tuple(row: &AgentRequestRow) -> (Option<String>, Option<String>) {
    (
        row.execution_generation.clone(),
        row.execution_lease_expires_at.clone(),
    )
}

async fn await_expired(access: &gents_store::config_client::ConfigAccess, doc_id: &str) {
    gents_store::test_support::read_when_changed(
        access,
        "AgentRequest",
        "dropped owner must promptly expire its lease",
        async || {
            let row = request_row(access, doc_id).await;
            let deadline =
                DateTime::parse_from_rfc3339(row.execution_lease_expires_at.as_deref().unwrap())
                    .unwrap();
            if deadline < Utc::now() {
                assert_eq!(
                    row.lifecycle_state,
                    Some(RequestLifecycleState::Processing),
                    "drop relinquishes; recovery terminalizes"
                );
                Ok(())
            } else {
                Err(format!(
                    "lease deadline {deadline} still >= now (state={:?})",
                    row.lifecycle_state
                ))
            }
        },
    )
    .await;
}

#[nuclei::test]
async fn execution_owner_drop_panic_and_abort_expire_for_recovery() {
    let fx = LeaseFixture::start().await;
    for exit in ["drop", "panic", "abort"] {
        let lifecycle = fx.drive(Stage::Executing).await;
        let doc_id = lifecycle.request().doc_id.clone();
        let before = fx.row(&doc_id).await;
        assert!(
            DateTime::parse_from_rfc3339(before.execution_lease_expires_at.as_deref().unwrap())
                .unwrap()
                > Utc::now() + chrono::Duration::seconds(10)
        );
        match exit {
            "drop" => drop(lifecycle),
            "panic" => {
                let joined = nuclei::spawn(async move {
                    let _owned_lifecycle = lifecycle;
                    panic!("simulated execution panic");
                })
                .join()
                .await;
                assert!(joined.unwrap_err().is_panic());
            }
            "abort" => {
                let (ready, started) = nuclei::sync::oneshot::channel();
                let task = nuclei::spawn(async move {
                    let _owned_lifecycle = lifecycle;
                    ready.send(()).unwrap();
                    std::future::pending::<()>().await;
                });
                started.await.unwrap();
                task.abort();
                assert!(task.join().await.unwrap_err().is_cancelled());
            }
            _ => unreachable!(),
        }
        await_expired(&fx.access, &doc_id).await;
        assert_eq!(fx.recover_all_at(Utc::now()).await, 1, "{exit}");
        assert_eq!(
            fx.row(&doc_id).await.lifecycle_state,
            Some(RequestLifecycleState::Failed),
            "{exit}"
        );
    }
}

#[nuclei::test]
async fn native_relinquishment_follows_generated_drop_cases() {
    let fx = LeaseFixture::start().await;
    for case in gents_lean_vocab::families::request_execution_lease_contracts_relinquishment::cases::<
        RequestLifecycleState,
    >() {
        let mut lifecycle = fx.drive(Stage::Executing).await;
        drop(lifecycle.renewal_task.take());
        lifecycle.state = LocalLifecycleState::Completed;
        let doc_id = lifecycle.request().doc_id.clone();
        let pre = &case.input.pre;
        let observed_generation = pre.lease.generation.unwrap().to_string();
        let deadline = DateTime::from_timestamp_millis(
            pre.lease.explicit_deadline.unwrap().try_into().unwrap(),
        )
        .unwrap();
        let now = DateTime::from_timestamp_millis(pre.now.try_into().unwrap()).unwrap();
        fx.access.write("test.generated_drop_case",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{
                    lifecycle_state: "{}", execution_generation: "{}", execution_lease_expires_at: "{}"
                }}) {{ _docID }} }}"#,
                escape_graphql_string(&doc_id),
                escape_graphql_string(pre.request.as_str()),
                escape_graphql_string(&observed_generation),
                escape_graphql_string(&deadline.to_rfc3339()),
            ),
        ).await.unwrap();
        let before = lease_tuple(&fx.row(&doc_id).await);
        let relinquished = relinquish_execution_lease(
            &fx.access,
            &doc_id,
            &case.input.action.generation.unwrap().to_string(),
            now,
        )
        .await;
        let observed = match relinquished {
            Ok(()) => {
                let row = fx.row(&doc_id).await;
                let status = if lease_tuple(&row) == before {
                    "active"
                } else if DateTime::parse_from_rfc3339(
                    row.execution_lease_expires_at.as_deref().unwrap(),
                )
                .unwrap()
                    < now
                {
                    "recoverable"
                } else {
                    "renewed"
                };
                Some(gents_lean_vocab::families::request_execution_lease_contracts_relinquishment::RelinquishOutput {
                    request: row.lifecycle_state.expect("relinquished request state"),
                    generation: row
                        .execution_generation
                        .as_deref()
                        .map(|generation| generation.parse().unwrap()),
                    status: status.to_owned(),
                })
            }
            Err(_) => None,
        };
        case.check(observed);
    }
    fx.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn owned_stream_appends_do_not_renew_execution_lease() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let request = lifecycle.request().clone();
    let writer = fx.writer();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    let doc_id = lifecycle.request().doc_id.clone();
    let initial = lease_tuple(&fx.row(&request.doc_id).await);
    writer
        .start_provider_attempt(&doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    assert!(writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("durable text"),
        )
        .await
        .unwrap());
    assert_eq!(
        lease_tuple(&fx.row(&request.doc_id).await),
        initial,
        "output flushes do not renew the execution lease"
    );
    drop(lifecycle);
}

#[nuclei::test]
async fn renewal_timer_advances_durable_deadline_while_provider_and_tool_reads_wait() {
    use nuclei::io::AsyncReadExt;

    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx
        .request()
        .lease(Duration::from_secs(2))
        .drive(Stage::Claimed)
        .await
        .lifecycle;
    let writer = fx.writer();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    let doc_id = lifecycle.request().doc_id.clone();

    let (mut provider_reader, _provider_writer) = nuclei::io::duplex(64);
    let (mut tool_reader, _tool_writer) = nuclei::io::duplex(64);
    let provider_read = nuclei::spawn(async move {
        let mut byte = [0];
        provider_reader.read_exact(&mut byte).await
    });
    let tool_read = nuclei::spawn(async move {
        let mut byte = [0];
        tool_reader.read_exact(&mut byte).await
    });
    nuclei::task::yield_now().await;
    assert!(!provider_read.is_finished());
    assert!(!tool_read.is_finished());
    let before = fx.row(&doc_id).await;
    let generation = before.execution_generation.clone();
    let first_deadline =
        DateTime::parse_from_rfc3339(before.execution_lease_expires_at.as_deref().unwrap())
            .unwrap();

    gents_store::test_support::read_when_changed(
        &fx.access,
        "AgentRequest",
        "the actual renewal timer must advance the durable deadline while reads wait",
        async || {
            let row = fx.row(&doc_id).await;
            let deadline =
                DateTime::parse_from_rfc3339(row.execution_lease_expires_at.as_deref().unwrap())
                    .unwrap();
            if deadline > first_deadline {
                assert_eq!(row.lifecycle_state, Some(RequestLifecycleState::Processing));
                assert_eq!(row.execution_generation, generation);
                assert!(!provider_read.is_finished());
                assert!(!tool_read.is_finished());
                Ok(())
            } else {
                Err(format!(
                    "deadline {deadline} not past {first_deadline} (state={:?})",
                    row.lifecycle_state
                ))
            }
        },
    )
    .await;

    provider_read.abort();
    tool_read.abort();
    drop(lifecycle);
}

#[nuclei::test]
async fn renewal_after_a_simulated_scheduling_gap_cannot_revive_expired_owner() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx
        .request()
        .lease(Duration::from_secs(2))
        .drive(Stage::Claimed)
        .await
        .lifecycle;
    let writer = fx.writer();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    let doc_id = lifecycle.request().doc_id.clone();
    let generation = fx
        .row(&doc_id)
        .await
        .execution_generation
        .expect("claimed generation");

    drop(lifecycle.renewal_task.take());
    let before = fx.row(&doc_id).await;
    let deadline =
        DateTime::parse_from_rfc3339(before.execution_lease_expires_at.as_deref().unwrap())
            .unwrap()
            .with_timezone(&Utc);
    let observed_now = deadline + chrono::Duration::milliseconds(50);
    assert!(observed_now >= deadline);

    assert_eq!(
        crate::request::lifecycle::renew_execution_lease_once_at_with_access(
            &fx.access,
            &doc_id,
            &generation,
            deadline,
            observed_now,
        )
        .await
        .unwrap(),
        crate::request::lifecycle::RenewalAttemptOutcome::Lost,
    );
    assert_eq!(lease_tuple(&fx.row(&doc_id).await), lease_tuple(&before));
    assert_eq!(fx.recover_all_at(observed_now).await, 1);
    let recovered = fx.row(&doc_id).await;
    assert_eq!(
        recovered.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    assert_ne!(
        recovered.execution_generation.as_deref(),
        Some(generation.as_str())
    );
    drop(lifecycle);
}

async fn output_segment_count(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
) -> usize {
    let response = access
        .execute(&format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            escape_graphql_string(request_doc_id),
        ))
        .await
        .expect("AgentOutputSegment read as its Agent");
    response["data"]["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .len()
}

#[nuclei::test]
async fn owned_begin_rejects_expiry_without_materializing_response() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let doc_id = lifecycle.request.doc_id.clone();
    let expired = (Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
    fx.access
        .write(
            "test.agent_graphql_mutation",
            &format!(r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ execution_lease_expires_at: "{}" }}) {{ _docID }} }}"#,
        escape_graphql_string(&doc_id), escape_graphql_string(&expired),
    ),
        )
        .await
        .unwrap();
    let before = fx.row(&doc_id).await;
    let writer = fx.writer();
    assert!(lifecycle.begin_owned_execution(&writer).await.is_err());
    let after = fx.row(&doc_id).await;
    assert_eq!(after.lifecycle_state, Some(RequestLifecycleState::Claimed));
    assert_eq!(lease_tuple(&after), lease_tuple(&before));
    assert_eq!(output_segment_count(&fx.access, &doc_id).await, 0);
}

#[nuclei::test]
async fn owned_begin_uses_only_its_own_claim_and_rechecks_its_generation() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let doc_id = lifecycle.request.doc_id.clone();
    let writer = fx.writer();
    let claimed = fx.row(&doc_id).await;

    let mut unclaimed = fx.existing(&doc_id).drive(Stage::Submitted).await.lifecycle;
    unclaimed.bind_managed_agent(fx.managed().as_ref()).unwrap();
    assert!(unclaimed.begin_owned_execution(&writer).await.is_err());
    let after = fx.row(&doc_id).await;
    assert_eq!(after.lifecycle_state, Some(RequestLifecycleState::Claimed));
    assert_eq!(lease_tuple(&after), lease_tuple(&claimed));

    fx.access
        .write(
            "test.agent_graphql_mutation",
            &format!(
                r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ execution_generation: "another-claim" }}) {{ _docID }} }}"#,
                escape_graphql_string(&doc_id),
            ),
        )
        .await
        .unwrap();
    let reclaimed = fx.row(&doc_id).await;
    assert!(lifecycle.begin_owned_execution(&writer).await.is_err());
    let after = fx.row(&doc_id).await;
    assert_eq!(after.lifecycle_state, Some(RequestLifecycleState::Claimed));
    assert_eq!(lease_tuple(&after), lease_tuple(&reclaimed));
    assert_eq!(output_segment_count(&fx.access, &doc_id).await, 0);
}

#[nuclei::test]
async fn racing_owned_begins_commit_one_processing_transition_without_renewal() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let before = fx.row(&lifecycle.request.doc_id).await;
    let mut competitor = fx
        .existing(&lifecycle.request.doc_id)
        .drive(Stage::Submitted)
        .await
        .lifecycle;
    competitor
        .bind_managed_agent(fx.managed().as_ref())
        .unwrap();
    competitor.state = LocalLifecycleState::Claimed;
    competitor.execution_lease = lifecycle.execution_lease.clone();
    let first_writer = fx.writer();
    let second_writer = fx.writer();
    let (first, second) = nuclei::join!(
        lifecycle.begin_owned_execution(&first_writer),
        competitor.begin_owned_execution(&second_writer),
    );
    assert!(first.is_ok(), "first={first:?}; second={second:?}");
    assert!(second.is_ok(), "first={first:?}; second={second:?}");
    let after = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        after.lifecycle_state,
        Some(RequestLifecycleState::Processing)
    );
    assert_eq!(
        lease_tuple(&after),
        lease_tuple(&before),
        "begin is not semantic renewal"
    );
    assert_eq!(
        output_segment_count(&fx.access, &lifecycle.request.doc_id).await,
        0
    );
    let committed_version = request_composite_version(&fx.access, &lifecycle.request.doc_id).await;
    lifecycle
        .begin_owned_execution(&first_writer)
        .await
        .unwrap();
    assert_eq!(
        request_composite_version(&fx.access, &lifecycle.request.doc_id).await,
        committed_version,
        "acknowledgement replay must not create another durable request version"
    );
    assert_eq!(
        lease_tuple(&fx.row(&lifecycle.request.doc_id).await),
        lease_tuple(&after),
        "acknowledgement replay must not renew the lease"
    );
}

#[nuclei::test]
async fn revocation_preserves_latest_published_header_for_supersession_and_dead_child() {
    for outcome in [
        RequestTerminalOutcome::Superseded,
        RequestTerminalOutcome::Dead,
    ] {
        let fx = LeaseFixture::start().await;
        let mut lifecycle = fx.drive(Stage::Claimed).await;
        let writer = fx.writer();
        lifecycle.begin_owned_execution(&writer).await.unwrap();
        let doc_id = lifecycle.request().doc_id.clone();
        let mut latest = None;
        for turn in 0..2 {
            let text = format!("published turn {turn}");
            latest = Some(publish_turn(&writer, &lifecycle, turn, &text).await);
        }
        let segments_before = output_segment_snapshot(&fx.access, &doc_id).await;
        let observed = observed_execution(&fx.access, &doc_id).await;
        assert_eq!(
            revoke_execution_preserving_output_with_access(
                &fx.access,
                &observed,
                outcome,
                "policy revocation",
            )
            .await
            .unwrap(),
            TerminalizeResult::Won
        );
        let terminal = fx.row(&doc_id).await;
        assert_eq!(terminal.lifecycle_state, Some(outcome.request_state()));
        assert_eq!(
            terminal.terminal_output,
            Some(TerminalOutput::Message {
                message_doc_id: latest.unwrap().message_doc_id,
            })
        );
        assert_ne!(terminal.execution_generation, observed.execution_generation);
        assert_eq!(
            output_segment_snapshot(&fx.access, &doc_id).await,
            segments_before
        );
    }
}

#[nuclei::test]
async fn expired_conflicting_source_is_revoked_without_rewriting_its_records() {
    use gents_protocol::output::rows::{
        decode_output_segment_row, output_segment_create_variables, AGENT_OUTPUT_SEGMENT_FIELDS,
        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let writer = fx.writer();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    let doc_id = lifecycle.request().doc_id.clone();
    writer
        .start_provider_attempt(&doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("retained bytes"),
        )
        .await
        .unwrap();
    let response = fx.access
        .execute(&format!("{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: \"{}\" }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}",
        escape_graphql_string(&doc_id),
    ))
        .await
        .expect("read as its Agent");
    let rows = response["data"]["AgentOutputSegment"].as_array().unwrap();
    let mut twin = rows
        .iter()
        .map(|row| decode_output_segment_row(row).unwrap())
        .find(|row| {
            matches!(
                row.segment.source,
                gents_protocol::output::OutputSource::ProviderTurn { .. }
            )
        })
        .unwrap()
        .segment;
    twin.payload = "conflict bytes".into();
    agent_write_value(
        &fx.access,
        "test.canonical_fixture_write",
        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
        output_segment_create_variables(&twin).unwrap(),
    )
    .await;
    let before = output_segment_snapshot(&fx.access, &doc_id).await;
    let observed = expire_observed_execution(&fx.access, &doc_id).await;
    assert_eq!(fx.recover_all_at(Utc::now()).await, 1);
    let terminal = fx.row(&doc_id).await;
    assert_eq!(terminal.lifecycle_state, Some(RequestLifecycleState::Dead));
    assert_ne!(terminal.execution_generation, observed.execution_generation);
    assert_eq!(terminal.terminal_output, Some(TerminalOutput::NoMessage));
    assert_eq!(output_segment_snapshot(&fx.access, &doc_id).await, before);
}

#[nuclei::test]
async fn revoked_execution_rejects_stale_progress_stream_write_and_terminalization() {
    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx.drive(Stage::Claimed).await;
    let writer = fx.writer();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    let response_doc_id = lifecycle.request().doc_id.clone();
    writer
        .start_provider_attempt(&response_doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("preserved partial"),
        )
        .await
        .unwrap();
    let doc_id = lifecycle.request().doc_id.clone();
    let observed = observed_execution(&fx.access, &doc_id).await;
    assert_eq!(
        revoke_execution_generation(
            &fx.access,
            &observed,
            RequestTerminalOutcome::Superseded,
            TerminalOutput::NoMessage,
            "newer request"
        )
        .await
        .unwrap(),
        TerminalizeResult::Won
    );
    let terminal = fx.row(&doc_id).await;
    let response = output_segment_snapshot(&fx.access, &doc_id).await;
    assert_ne!(terminal.execution_generation, observed.execution_generation);
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Superseded)
    );
    assert!(response.to_string().contains("preserved partial"));
    assert!(lifecycle.validate_owned_execution().await.is_err());
    assert!(writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("preserved partial stale overwrite"),
        )
        .await
        .is_err());
    assert_eq!(
        lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Completed,
                TerminalOutput::NoMessage,
                None
            )
            .await
            .unwrap(),
        TerminalizeResult::Lost
    );
    assert_eq!(lease_tuple(&fx.row(&doc_id).await), lease_tuple(&terminal));
    assert_eq!(output_segment_snapshot(&fx.access, &doc_id).await, response);
}

#[nuclei::test]
async fn expired_owner_racing_recovery_cannot_win_terminalization() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    let observed = expire_observed_execution(&fx.access, &doc_id).await;
    let (owner_result, recovery_result) = nuclei::join!(
        lifecycle.terminalize_owned(
            RequestTerminalOutcome::Completed,
            TerminalOutput::NoMessage,
            None
        ),
        fx.recover_observed(&observed),
    );
    assert_eq!(owner_result.unwrap(), TerminalizeResult::Lost);
    assert_eq!(recovery_result.unwrap(), TerminalizeResult::Won);
    let terminal = fx.row(&doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    assert_ne!(terminal.execution_generation, observed.execution_generation);
    assert_eq!(terminal.terminal_output, Some(TerminalOutput::NoMessage));
}

#[nuclei::test]
async fn expired_stored_deadline_blocks_old_publication_and_tool_admission_after_recovery() {
    use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};

    let (fx, lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    let writer = fx.writer();
    writer
        .start_provider_attempt(&doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    let before = fx.row(&doc_id).await;
    let observed = expire_observed_execution(&fx.access, &doc_id).await;
    assert_eq!(observed.execution_generation, before.execution_generation);
    assert_eq!(
        observed.lifecycle_state,
        Some(RequestLifecycleState::Processing)
    );

    let tool_turn = Message::Assistant {
        request_id: None,
        id: None,
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: "stale-tool".into(),
            call_id: None,
            function: ToolFunction::new("echo".into(), serde_json::json!({"value":"stale"})),
            signature: None,
            additional_params: None,
        })],
    };
    assert!(writer
        .flush_native_partial(&lifecycle, &Message::assistant("stale bytes"))
        .await
        .is_err());
    assert!(writer
        .publish_native_turn(&lifecycle, 0, 0, &tool_turn)
        .await
        .is_err());
    assert_eq!(output_segment_count(&fx.access, &doc_id).await, 0);

    assert_eq!(
        fx.recover_observed(&observed).await.unwrap(),
        TerminalizeResult::Won
    );
    let recovered = fx.row(&doc_id).await;
    assert_eq!(
        recovered.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    assert_ne!(
        recovered.execution_generation,
        observed.execution_generation
    );
    assert!(writer
        .publish_native_turn(&lifecycle, 0, 0, &tool_turn)
        .await
        .is_err());
    assert_eq!(output_segment_count(&fx.access, &doc_id).await, 0);
    assert_eq!(
        fx.row(&doc_id).await.execution_generation,
        recovered.execution_generation
    );

    for collection in ["AgentMessage", "AgentToolCall"] {
        let query = format!(
            r#"{{ {collection}(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            escape_graphql_string(&doc_id)
        );
        let response = fx.access.execute(&query).await.expect(collection);
        assert!(response["data"][collection].as_array().unwrap().is_empty());
    }
}

#[nuclei::test]
async fn concurrent_recovery_of_one_observed_execution_commits_one_terminal_winner() {
    let fx = LeaseFixture::start().await;
    for processing in [false, true] {
        let lifecycle = if processing {
            fx.drive(Stage::Executing).await
        } else {
            fx.drive(Stage::Claimed).await
        };
        let doc_id = lifecycle.request().doc_id.clone();
        let observed = expire_observed_execution(&fx.access, &doc_id).await;
        let (first, second) = nuclei::join!(
            fx.recover_observed(&observed),
            fx.recover_observed(&observed),
        );
        let outcomes = [first.unwrap(), second.unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == TerminalizeResult::Won)
                .count(),
            1,
            "{outcomes:?}"
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == TerminalizeResult::Lost)
                .count(),
            1,
            "{outcomes:?}"
        );
        let terminal = fx.row(&doc_id).await;
        let response = output_segment_snapshot(&fx.access, &doc_id).await;
        assert_eq!(
            terminal.lifecycle_state,
            Some(RequestLifecycleState::Failed)
        );
        assert_eq!(terminal.terminal_output, Some(TerminalOutput::NoMessage));
        assert_eq!(
            fx.recover_observed(&observed).await.unwrap(),
            TerminalizeResult::Lost
        );
        assert_eq!(lease_tuple(&fx.row(&doc_id).await), lease_tuple(&terminal));
        assert_eq!(output_segment_snapshot(&fx.access, &doc_id).await, response);
    }
}

#[nuclei::test]
async fn cancel_racing_provider_eof_commits_one_agreeing_terminal_pair() {
    let fx = LeaseFixture::start().await;
    for ordering in 0..3 {
        let mut lifecycle = fx.drive(Stage::Executing).await;
        let doc_id = lifecycle.request().doc_id.clone();
        let node_did = lifecycle.request().node_did.clone();
        let requester_did = lifecycle.request().requester_did.clone();
        let outcome = match ordering {
            0 => {
                crate::request::interrupt::interrupt_request_by_doc_id_with_access(
                    &fx.access,
                    &doc_id,
                    &node_did,
                    requester_did.as_deref(),
                )
                .await
                .unwrap();
                lifecycle
                    .terminalize_owned(
                        RequestTerminalOutcome::Failed,
                        TerminalOutput::NoMessage,
                        Some("provider EOF without terminal event"),
                    )
                    .await
                    .unwrap()
            }
            1 => {
                let result = lifecycle
                    .terminalize_owned(
                        RequestTerminalOutcome::Failed,
                        TerminalOutput::NoMessage,
                        Some("provider EOF without terminal event"),
                    )
                    .await
                    .unwrap();
                crate::request::interrupt::interrupt_request_by_doc_id_with_access(
                    &fx.access,
                    &doc_id,
                    &node_did,
                    requester_did.as_deref(),
                )
                .await
                .unwrap();
                result
            }
            _ => {
                let (cancel, eof) = nuclei::join!(
                    crate::request::interrupt::interrupt_request_by_doc_id_with_access(
                        &fx.access,
                        &doc_id,
                        &node_did,
                        requester_did.as_deref()
                    ),
                    lifecycle.terminalize_owned(
                        RequestTerminalOutcome::Failed,
                        TerminalOutput::NoMessage,
                        Some("provider EOF without terminal event"),
                    ),
                );
                cancel.unwrap();
                eof.unwrap()
            }
        };
        assert_eq!(outcome, TerminalizeResult::Won);
        let terminal = fx.row(&doc_id).await;
        match ordering {
            0 => assert_eq!(
                terminal.lifecycle_state,
                Some(RequestLifecycleState::Interrupted)
            ),
            1 => assert_eq!(
                terminal.lifecycle_state,
                Some(RequestLifecycleState::Failed)
            ),
            _ => assert!(matches!(
                terminal.lifecycle_state,
                Some(RequestLifecycleState::Failed | RequestLifecycleState::Interrupted)
            )),
        }
        let response = output_segment_snapshot(&fx.access, &doc_id).await;
        assert_eq!(terminal.terminal_output, Some(TerminalOutput::NoMessage));
        let replay = lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Failed,
                TerminalOutput::NoMessage,
                Some("replayed provider EOF"),
            )
            .await
            .unwrap();
        assert_ne!(replay, TerminalizeResult::Won);
        assert_eq!(output_segment_snapshot(&fx.access, &doc_id).await, response);
        assert_eq!(
            fx.row(&doc_id).await.lifecycle_state,
            terminal.lifecycle_state
        );
    }
}

#[nuclei::test]
async fn native_doc_id_targeting_preserves_request_update_filters() {
    let fx = LeaseFixture::start().await;
    let target = fx.drive(Stage::Claimed).await;
    let unrelated = fx.drive(Stage::Claimed).await;
    let before = fx.row(&target.request.doc_id).await;
    let unrelated_before = fx.row(&unrelated.request.doc_id).await;
    let doc_id = escape_graphql_string(&target.request.doc_id);
    let generation = before.execution_generation.as_deref().unwrap();
    let expiry = before.execution_lease_expires_at.as_deref().unwrap();
    let next = (Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    for (state, observed_generation, expected_rows) in [
        ("processing", generation, 0),
        ("claimed", "superseded-generation", 0),
        ("claimed", generation, 1),
    ] {
        let mutation = format!(
            r#"mutation {{ update_AgentRequest(
            docID: "{doc_id}",
            filter: {{ _docID: {{ _eq: "{doc_id}" }}, lifecycle_state: {{ _eq: "{state}" }},
                execution_generation: {{ _eq: "{observed_generation}" }}, execution_lease_expires_at: {{ _eq: "{expiry}" }} }},
            input: {{ execution_lease_expires_at: "{next}" }}
        ) {{ _docID }} }}"#,
            state = escape_graphql_string(state),
            observed_generation = escape_graphql_string(observed_generation),
            expiry = escape_graphql_string(expiry),
            next = escape_graphql_string(&next),
        );
        let response = fx
            .access
            .write("test.request_doc_id_filters", &mutation)
            .await
            .unwrap();
        let rows = response["data"]["update_AgentRequest"].as_array().unwrap();
        assert_eq!(rows.len(), expected_rows);
        let observed = fx.row(&target.request.doc_id).await;
        assert_eq!(observed.lifecycle_state, before.lifecycle_state);
        assert_eq!(observed.execution_generation, before.execution_generation);
        if expected_rows == 0 {
            assert_eq!(
                observed.execution_lease_expires_at,
                before.execution_lease_expires_at
            );
        } else {
            assert_eq!(rows[0]["_docID"], target.request.doc_id);
            assert_eq!(
                DateTime::parse_from_rfc3339(
                    observed.execution_lease_expires_at.as_deref().unwrap()
                )
                .unwrap(),
                DateTime::parse_from_rfc3339(&next).unwrap()
            );
        }
        let unrelated_after = fx.row(&unrelated.request.doc_id).await;
        assert_eq!(
            unrelated_after.lifecycle_state,
            unrelated_before.lifecycle_state
        );
        assert_eq!(
            lease_tuple(&unrelated_after),
            lease_tuple(&unrelated_before)
        );
    }
}

#[nuclei::test]
async fn generated_renewal_invalidates_real_publication_point_read_transaction() {
    use gents_protocol::output::rows::{
        output_segment_create_variables, transcript_message_create_variables,
        CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource,
        OutputWriter, SegmentRun, SourceClose, StreamDeclaration, StreamPayload, TranscriptMessage,
    };
    for case in
        gents_lean_vocab::families::request_execution_lease_contracts_observed_publication::cases::<
            RequestLifecycleState,
        >()
    {
        let fx = LeaseFixture::start().await;
        let epoch = Utc::now();
        let lifecycle = observed_case_request(
            &fx.home,
            &fx.agent,
            case.input.pre.lease.duration.unwrap(),
            case.input.pre.lease.explicit_deadline.unwrap(),
            epoch,
        )
        .await;
        let row = fx.row(&lifecycle.request.doc_id).await;
        let request = escape_graphql_string(&lifecycle.request.doc_id);
        let txn = gents_store::config_client::ConfigApplyTxn::begin_local_with_signer(
            &fx.node,
            identity::Did::new(&fx.agent.agent_did).unwrap(),
            agent_signer(&fx.identity, &fx.agent),
        )
        .await
        .unwrap();
        txn.execute(&format!(r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{request}" }} }}) {{ execution_generation execution_lease_expires_at }} }}"#)).await.unwrap();
        let now = epoch.to_rfc3339();
        let generation = row.execution_generation.as_deref().unwrap();
        let message_key = format!("renewal-publication:{}", lifecycle.request.doc_id);
        let payload = "publication staged before renewal";
        let segment = OutputSegment {
            node_did: lifecycle.request.node_did.clone(),
            requester_did: lifecycle.request.requester_did.clone(),
            session_id: lifecycle.request.session_id.clone(),
            request_doc_id: lifecycle.request.doc_id.clone(),
            source: OutputSource::Authored {
                key: message_key.clone(),
            },
            writer: OutputWriter::RequestExecution {
                execution_generation: generation.to_owned(),
            },
            ordinal: Some(0),
            runs: vec![SegmentRun {
                stream: 0,
                bytes: payload.len().try_into().unwrap(),
                declaration: Some(StreamDeclaration {
                    block_index: 0,
                    part_index: 0,
                    payload: StreamPayload::Text,
                }),
            }],
            stream_bytes_after: None,
            payload: payload.to_owned(),
            close: Some(SourceClose::Closed {
                outcome: OutputOutcome::Complete,
                segments: 1,
                stream_bytes: vec![payload.len() as u64],
            }),
            created_at: now.clone(),
        };
        let segment_result = txn
            .execute_with_variables(
                CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                &gents_store::test_support::filed_variables_in_txn(
                    &txn,
                    "AgentOutputSegment",
                    output_segment_create_variables(&segment).unwrap(),
                )
                .await,
            )
            .await
            .unwrap();
        let segment_doc_id =
            gents_store::graphql::created_doc_id(&segment_result, "AgentOutputSegment").unwrap();
        let message = TranscriptMessage {
            native_request_id: None,
            message_key: message_key.clone(),
            session_id: lifecycle.request.session_id.clone(),
            node_did: lifecycle.request.node_did.clone(),
            requester_did: lifecycle.request.requester_did.clone(),
            request_doc_id: Some(lifecycle.request.doc_id.clone()),
            publication: MessagePublication::RequestExecution {
                execution_generation: generation.to_owned(),
            },
            outcome: OutputOutcome::Complete,
            sequence: 0,
            role: MessageRole::Assistant,
            native_id: None,
            blocks: vec![MessageBlock::Text {
                text: gents_protocol::output::PresentedPayload {
                    output: gents_protocol::output::PayloadRef {
                        close_doc_id: segment_doc_id,
                        stream: 0,
                    },
                    presentation: gents_protocol::output::PayloadPresentation::Full,
                },
            }],
            created_at: now,
        };
        txn.execute_with_variables(
            CREATE_AGENT_MESSAGE_MUTATION,
            &gents_store::test_support::filed_variables_in_txn(
                &txn,
                "AgentMessage",
                transcript_message_create_variables(&message).unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
        let [renewal] = case.input.intervening.as_slice() else {
            panic!("generated renewal interleaving")
        };
        let Some(expected_deadline) = renewal
            .expected_deadline
            .filter(|_| renewal.kind == "renew")
        else {
            panic!("generated renewal interleaving")
        };
        let renewed = nuclei::time::timeout(
            Duration::from_secs(10),
            crate::request::lifecycle::renew_execution_lease_once_at_with_access(
                &fx.access,
                &lifecycle.request.doc_id,
                row.execution_generation.as_deref().unwrap(),
                epoch + chrono::Duration::seconds(expected_deadline as i64),
                epoch + chrono::Duration::seconds(case.input.pre.now as i64),
            ),
        )
        .await
        .expect("renewal must not wait for the held ordinary gate")
        .unwrap();
        let result = txn.commit().await;
        let committed = result.is_ok();
        if let Err(error) = &result {
            assert!(gents_store::config_client::is_classified_transaction_conflict(error));
        }
        let request = escape_graphql_string(&lifecycle.request.doc_id);
        let key = escape_graphql_string(&message_key);
        let published = fx.access
        .execute(
            &format!(r#"{{ AgentMessage(filter: {{ message_key: {{ _eq: "{key}" }} }}) {{ _docID }} AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{request}" }} }}) {{ _docID source }} }}"#),
        )
    .await
    .unwrap();
        assert_eq!(
            published["data"]["AgentMessage"].as_array().unwrap().len(),
            0
        );
        assert!(published["data"]["AgentOutputSegment"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["source"]["key"] != message_key));
        case.check(
        gents_lean_vocab::families::request_execution_lease_contracts_observed_publication::PublicationOutput {
            renewed: renewed == crate::request::lifecycle::RenewalAttemptOutcome::Committed,
            committed,
        },
    );
    }
}

#[nuclei::test]
async fn generated_recovery_invalidates_real_admitted_renewal_transaction() {
    for case in
        gents_lean_vocab::families::request_execution_lease_contracts_observed_recovery::cases::<
            RequestLifecycleState,
        >()
    {
        let fx = LeaseFixture::start().await;
        let epoch = Utc::now();
        let lifecycle = observed_case_request(
            &fx.home,
            &fx.agent,
            case.input.pre.lease.duration.unwrap(),
            case.input.pre.lease.explicit_deadline.unwrap(),
            epoch,
        )
        .await;
        let row = fx.row(&lifecycle.request.doc_id).await;
        let generation = row.execution_generation.as_deref().unwrap();
        let expiry = row.execution_lease_expires_at.as_deref().unwrap();
        let deadline = DateTime::parse_from_rfc3339(expiry)
            .unwrap()
            .with_timezone(&Utc);
        let txn =
        gents_store::config_client::ConfigApplyTxn::begin_execution_renewal_for_test_with_signer(
            &fx.node,
            identity::Did::new(&fx.agent.agent_did).unwrap(),
            agent_signer(&fx.identity, &fx.agent),
        )
        .await
        .unwrap();
        let renewed = crate::request::lifecycle::renew_in_transaction(
            &txn,
            &lifecycle.request.doc_id,
            generation,
            Some(deadline),
            Some(epoch + chrono::Duration::seconds(case.input.pre.now as i64)),
        )
        .await
        .unwrap();
        let [advance, recovery] = case.input.intervening.as_slice() else {
            panic!("generated recovery interleaving")
        };
        let (Some(now), Some(fresh_generation)) = (
            advance.now.filter(|_| advance.kind == "advance_time"),
            recovery
                .fresh_generation
                .filter(|_| recovery.kind == "recover_expired_and_fail"),
        ) else {
            panic!("generated recovery interleaving")
        };
        let fresh = format!("modeled-recovery-{fresh_generation}");
        let recovered = crate::request::lifecycle::recover_expired_generation_with_access_for_test(
            &fx.access,
            &row,
            generation,
            expiry,
            crate::request::lifecycle::RecoveryFacts {
                fresh_generation: fresh.clone(),
                observed_now: epoch + chrono::Duration::seconds(now as i64),
                selection_choice: Some(
                    crate::request::lifecycle::RecoverySelectionChoice::NoMessage,
                ),
                expected_outcome: Some(RequestLifecycleState::Failed),
            },
        )
        .await
        .unwrap();
        let result = txn.commit().await;
        if let Err(error) = &result {
            assert!(gents_store::config_client::is_classified_transaction_conflict(error));
        }
        let terminal = fx.row(&lifecycle.request.doc_id).await;
        case.check(gents_lean_vocab::families::request_execution_lease_contracts_observed_recovery::RecoveryOutput {
            staged: renewed == crate::request::lifecycle::RenewalAttemptOutcome::Committed,
            recovered: matches!(
                recovered,
                crate::request::lifecycle::RecoveryResult::Won { .. }
            ),
            committed: result.is_ok(),
            request: terminal.lifecycle_state,
            generation: terminal
                .execution_generation
                .as_deref()
                .and_then(|label| label.strip_prefix("modeled-recovery-"))
                .map(|generation| generation.parse().unwrap()),
        });
    }
}

#[nuclei::test]
async fn renewal_expiring_during_mutation_rolls_back_before_commit_admission() {
    for case in
        gents_lean_vocab::families::request_execution_lease_contracts_observed_recheck::cases::<
            RequestLifecycleState,
        >()
    {
        let (admitted, expired) = (&case.input.admitted, &case.input.recheck);
        let fx = LeaseFixture::start().await;
        let epoch = Utc::now();
        let lifecycle = observed_case_request(
            &fx.home,
            &fx.agent,
            admitted.pre.lease.duration.unwrap(),
            admitted.pre.lease.explicit_deadline.unwrap(),
            epoch,
        )
        .await;
        let before = fx.row(&lifecycle.request.doc_id).await;
        let deadline =
            epoch + chrono::Duration::seconds(admitted.pre.lease.explicit_deadline.unwrap() as i64);
        let result = crate::request::lifecycle::renew_with_recheck_at(
            &fx.access,
            &lifecycle.request.doc_id,
            before.execution_generation.as_deref().unwrap(),
            deadline,
            epoch + chrono::Duration::seconds(admitted.pre.now as i64),
            epoch + chrono::Duration::seconds(expired.pre.now as i64),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            crate::request::lifecycle::RenewalAttemptOutcome::Lost
        );
        let after = fx.row(&lifecycle.request.doc_id).await;
        assert_eq!(lease_tuple(&after), lease_tuple(&before));
        assert_eq!(after.lifecycle_state, before.lifecycle_state);
        case.check(result == crate::request::lifecycle::RenewalAttemptOutcome::Committed);
    }
}

#[nuclei::test]
async fn natural_finish_retries_changed_pending_snapshot_and_selects_exact_saved_header() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let saved = publish_turn(&fx.writer(), &lifecycle, 0, "saved provider response").await;
    let pending = fx
        .signed_input(&lifecycle.request.session_id, "late-input", "late input")
        .await;
    let pending_doc_id = fx.write_input("test.same_session_pending", &pending).await;

    assert!(!lifecycle
        .finish_natural_turn(&saved.message_doc_id, &[], None)
        .await
        .unwrap());
    let active = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        active.lifecycle_state,
        Some(RequestLifecycleState::Processing)
    );
    assert!(active.terminal_output.is_none());
    assert!(lifecycle
        .finish_natural_turn(
            &saved.message_doc_id,
            std::slice::from_ref(&pending_doc_id),
            None
        )
        .await
        .unwrap());
    let terminal = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    assert_eq!(
        terminal.terminal_output,
        Some(TerminalOutput::Message {
            message_doc_id: saved.message_doc_id,
        })
    );
    // A run that answered records no stop, so the completion reads as its own.
    assert_eq!(terminal.end_reason, None);
    assert_eq!(
        fx.row(&pending_doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Pending)
    );
}

/// A run the budget cut short ends `completed` like one that answered, so the
/// recorded stop is what tells them apart.
#[nuclei::test]
async fn natural_finish_records_the_budget_stop_as_the_end_reason() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let saved = publish_turn(&fx.writer(), &lifecycle, 0, "wrap-up response").await;

    assert!(lifecycle
        .finish_natural_turn(
            &saved.message_doc_id,
            &[],
            Some(gents_loop::loop_stream::LoopStopReason::TurnBudget),
        )
        .await
        .unwrap());
    let terminal = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    assert_eq!(terminal.end_reason.as_deref(), Some("turn_budget"));
}

/// A wrap-up turn that already spent the budget's last turn completes with
/// `turn_budget` even when a queued steer committed after the snapshot,
/// leaving that steer pending for the next turn.
#[nuclei::test]
async fn budget_stop_natural_finish_leaves_concurrent_pending_steer_for_next_turn() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let saved = publish_turn(&fx.writer(), &lifecycle, 0, "wrap-up response").await;
    let steer = fx
        .signed_input(&lifecycle.request.session_id, "wrap-up-steer", "late steer")
        .await;
    let steer_doc_id = fx.write_input("test.wrap_up_pending_steer", &steer).await;

    assert!(!lifecycle
        .finish_natural_turn(
            &saved.message_doc_id,
            &[],
            Some(gents_loop::loop_stream::LoopStopReason::TurnBudget),
        )
        .await
        .unwrap());
    assert!(lifecycle
        .finish_natural_turn(
            &saved.message_doc_id,
            std::slice::from_ref(&steer_doc_id),
            Some(gents_loop::loop_stream::LoopStopReason::TurnBudget),
        )
        .await
        .unwrap());
    let terminal = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    assert_eq!(terminal.end_reason.as_deref(), Some("turn_budget"));
    assert_eq!(
        fx.row(&steer_doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Pending),
        "queued steering committed during wrap-up must stay pending for the next turn"
    );
}

/// A session-message child cannot finish naturally, so its stop reaches the
/// terminal write only through the reason the stream processor recorded.
#[nuclei::test]
async fn owned_terminalization_records_the_stop_the_processor_recorded() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let writer = fx.writer();
    let saved = publish_turn(&writer, &lifecycle, 0, "wrap-up response").await;
    let selection = writer.terminal_output(&lifecycle.request.doc_id).await;

    lifecycle.record_end_reason(Some("turn_budget"));
    assert_eq!(
        lifecycle
            .terminalize_owned(RequestTerminalOutcome::Completed, selection, None)
            .await
            .unwrap(),
        TerminalizeResult::Won
    );
    let terminal = fx.row(&lifecycle.request.doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    assert_eq!(
        terminal.terminal_output,
        Some(gents_protocol::output::TerminalOutput::Message {
            message_doc_id: saved.message_doc_id,
        })
    );
    assert_eq!(terminal.end_reason.as_deref(), Some("turn_budget"));
}

async fn agent_update_request(
    access: &gents_store::config_client::ConfigAccess,
    doc_id: &str,
    input: &str,
) {
    let doc_id = escape_graphql_string(doc_id);
    access
        .write(
            "test.update_parked_request",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{doc_id}", input: {{ {input} }}) {{ _docID }} }}"#
            ),
        )
        .await
        .expect("Agent updates its request");
}

async fn agent_set_backend_retry(
    access: &gents_store::config_client::ConfigAccess,
    doc_id: &str,
    retry_at: DateTime<Utc>,
) {
    let doc = escape_graphql_string(doc_id);
    let wait = access
        .execute(&format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .expect("Agent reads its backend wait");
    let wait_doc = escape_graphql_string(
        wait["data"]["AgentRequestBackendWait"][0]["_docID"]
            .as_str()
            .expect("backend wait visible to its Agent"),
    );
    let retry_at = escape_graphql_string(&retry_at.to_rfc3339());
    access
        .write(
            "test.set_backend_retry",
            &format!(
                r#"mutation {{ update_AgentRequestBackendWait(docID: "{wait_doc}", input: {{ retry_at: "{retry_at}" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .expect("Agent updates its backend wait");
}

#[nuclei::test]
async fn backend_park_releases_local_lease_only_after_durable_transition() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    assert!(lifecycle.execution_generation().is_err());
    assert_eq!(lifecycle.state, LocalLifecycleState::Parked);
    drop(lifecycle);
    let row = fx.row(&doc_id).await;
    assert_eq!(
        row.lifecycle_state,
        Some(RequestLifecycleState::WaitingForBackend)
    );
    assert!(row.execution_lease_expires_at.is_none());
}

#[nuclei::test]
async fn store_park_waits_for_backoff_even_when_backend_reports_healthy_and_resumes_when_due() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_store().await.unwrap());
    assert_eq!(lifecycle.state, LocalLifecycleState::Parked);
    let doc_gql = gents_store::graphql::escape_graphql_string(&doc_id);
    let wait_response = fx
        .access
        .execute(&format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc_gql}" }} }}, limit: 1) {{ wait_kind }} }}"#
        ))
        .await
        .unwrap();
    assert_eq!(
        wait_response.pointer("/data/AgentRequestBackendWait/0/wait_kind"),
        Some(&serde_json::json!("store"))
    );
    let now = chrono::Utc::now();
    let early = crate::request::lifecycle::backend_wait::wake_parked_execution(
        &fx.access,
        &doc_id,
        "lease-test",
        Some(now),
        now,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            early,
            crate::request::lifecycle::backend_wait::WakeResult::NotDue
        ),
        "store wait must not wake early on a backend health observation"
    );
    agent_set_backend_retry(&fx.access, &doc_id, now - chrono::Duration::seconds(1)).await;
    let due = crate::request::lifecycle::backend_wait::wake_parked_execution(
        &fx.access,
        &doc_id,
        "lease-test",
        None,
        now,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            due,
            crate::request::lifecycle::backend_wait::WakeResult::Resumed { .. }
        ),
        "store wait must resume once its backoff is due"
    );
}

#[nuclei::test]
async fn shutdown_park_records_shutdown_wait_kind_and_resumes_immediately_when_backend_healthy() {
    use gents_protocol::document_query::{
        fields::{agent_request as request_fields, agent_request_backend_wait as wait_fields},
        Filter, Query, Selection,
    };

    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_shutdown().await.unwrap());
    assert_eq!(lifecycle.state, LocalLifecycleState::Parked);
    let row = fx.row(&doc_id).await;
    assert_eq!(
        row.lifecycle_state,
        Some(RequestLifecycleState::WaitingForBackend)
    );
    assert!(row.execution_lease_expires_at.is_none());
    let wait_query = Query::select(Selection::new().field(wait_fields::WAIT_KIND))
        .filter(Filter::eq(wait_fields::REQUEST_DOC_ID, doc_id.as_str()))
        .limit(1)
        .render();
    let wait_response = fx.access.read(&wait_query).await.unwrap();
    assert_eq!(
        wait_response.pointer("/data/AgentRequestBackendWait/0/wait_kind"),
        Some(&serde_json::json!("shutdown"))
    );
    let now = chrono::Utc::now();
    // Push retry_at well into the future so fallback backoff cannot mask the
    // health-only wake rule under scheduler jitter.
    agent_set_backend_retry(&fx.access, &doc_id, now + chrono::Duration::seconds(60)).await;
    let stale_healthy = now - chrono::Duration::seconds(5);
    let resumed = crate::request::lifecycle::backend_wait::wake_parked_execution(
        &fx.access,
        &doc_id,
        "reconciled-backend",
        Some(stale_healthy),
        now,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            resumed,
            crate::request::lifecycle::backend_wait::WakeResult::Resumed { .. }
        ),
        "shutdown wait must resume immediately on a reconciled backend when healthy is observed"
    );
    let backend_query = Query::select(Selection::new().field(request_fields::BACKEND_ID))
        .filter(Filter::eq(request_fields::DOC_ID, doc_id.as_str()))
        .limit(1)
        .render();
    let backend_response = fx.access.read(&backend_query).await.unwrap();
    assert_eq!(
        backend_response.pointer("/data/AgentRequest/0/backend_id"),
        Some(&serde_json::json!("reconciled-backend")),
        "shutdown wait must rebind to the reconciled backend"
    );
}

#[nuclei::test]
async fn backend_park_holds_renewal_gate_and_stops_renewal_task() {
    let (_fx, mut lifecycle) = LeaseFixture::executing().await;
    let renewal_gate = lifecycle
        .renewal_task
        .as_ref()
        .expect("claimed request holds a renewal task")
        .gate();
    let gate_held_during_commit = std::sync::atomic::AtomicBool::new(false);
    let (parked, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            lifecycle.park_for_backend(),
            async {
                gate_held_during_commit.store(
                    renewal_gate.try_lock().is_err(),
                    std::sync::atomic::Ordering::SeqCst,
                );
            },
        )
        .await;
    assert!(paused);
    assert!(
        gate_held_during_commit.load(std::sync::atomic::Ordering::SeqCst),
        "renewal gate must stay held across the backend park commit"
    );
    assert!(parked.unwrap());
    assert!(!lifecycle.holds_renewal_task());
    assert!(renewal_gate.try_lock().is_ok());
}

#[nuclei::test]
async fn backend_park_allows_closed_auxiliary_audit_sources_on_normal_request() {
    use gents_protocol::output::rows::{
        output_segment_create_variables, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        OutputOutcome, OutputSegment, OutputSource, OutputWriter, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload,
    };

    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    let managed = fx.managed();
    let created_at = chrono::Utc::now().to_rfc3339();

    let eff_args = "{}";
    let eff_seg = OutputSegment {
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone(),
        session_id: request.session_id.clone(),
        request_doc_id: request.doc_id.clone(),
        source: OutputSource::ToolEffectArguments {
            tool_call_doc_id: "bae-plugin-effect-child".into(),
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: generation.clone(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: eff_args.len() as u32,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::ToolArguments {
                    id: "eff-call-1".into(),
                    call_id: None,
                    name: "read".into(),
                },
            }),
        }],
        stream_bytes_after: Some(vec![eff_args.len() as u64]),
        payload: eff_args.into(),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec![eff_args.len() as u64],
        }),
        created_at: created_at.clone(),
    };
    let seg_vars = output_segment_create_variables(&eff_seg).unwrap();
    fx.access
        .transact_idempotent(
            gents_store::config_client::IdempotentTransactionRetry::Standard,
            "test.write_plugin_effect_args_segment",
            move |txn| {
                let seg_vars = seg_vars.clone();
                Box::pin(async move {
                    txn.execute_with_variables(
                        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentOutputSegment",
                            seg_vars.clone(),
                        )
                        .await,
                    )
                    .await?;
                    Ok::<(), anyhow::Error>(())
                })
            },
        )
        .await
        .unwrap();

    let compaction_seg = OutputSegment {
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone(),
        session_id: request.session_id.clone(),
        request_doc_id: request.doc_id.clone(),
        source: OutputSource::ProviderTurn {
            scope: "compaction.1".parse().unwrap(),
            turn_index: 0,
            attempt: 0,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: generation.clone(),
        },
        ordinal: None,
        runs: Vec::new(),
        stream_bytes_after: None,
        payload: String::new(),
        close: None,
        created_at,
    };
    crate::request::streaming::canonical::close_provider_attempt_with_signer(
        &fx.node,
        identity::Did::new(managed.did().to_owned()).unwrap(),
        managed.managed_agent_signer(),
        &generation,
        &compaction_seg,
        crate::request::streaming::canonical::ProviderAttemptClose::AuxiliaryComplete,
    )
    .await
    .unwrap();

    assert!(
        lifecycle.park_for_backend().await.unwrap(),
        "normal request with closed auxiliary audit sources must park cleanly"
    );
    let row = fx.row(&request.doc_id).await;
    assert_eq!(
        row.lifecycle_state,
        Some(RequestLifecycleState::WaitingForBackend)
    );
}

#[nuclei::test]
async fn backend_park_still_rejects_unpublished_closed_inference_source() {
    use gents_protocol::output::rows::{
        output_segment_create_variables, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        OutputOutcome, OutputSegment, OutputSource, OutputWriter, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload,
    };

    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    let payload = "unpublished assistant reply";
    let seg = OutputSegment {
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone(),
        session_id: request.session_id.clone(),
        request_doc_id: request.doc_id.clone(),
        source: OutputSource::ProviderTurn {
            scope: "inference.1".parse().unwrap(),
            turn_index: 0,
            attempt: 0,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: generation,
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: payload.len() as u32,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        }],
        stream_bytes_after: Some(vec![payload.len() as u64]),
        payload: payload.into(),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec![payload.len() as u64],
        }),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let seg_vars = output_segment_create_variables(&seg).unwrap();
    fx.access
        .transact_idempotent(
            gents_store::config_client::IdempotentTransactionRetry::Standard,
            "test.write_unpublished_inference_segment",
            move |txn| {
                let seg_vars = seg_vars.clone();
                Box::pin(async move {
                    txn.execute_with_variables(
                        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentOutputSegment",
                            seg_vars.clone(),
                        )
                        .await,
                    )
                    .await?;
                    Ok::<(), anyhow::Error>(())
                })
            },
        )
        .await
        .unwrap();

    let err = lifecycle
        .park_for_backend()
        .await
        .expect_err("unpublished closed inference turn must still refuse parking");
    assert!(
        err.to_string()
            .contains("closed provider output has not been published"),
        "unexpected error: {err:#}"
    );
    assert!(
        lifecycle.holds_renewal_task(),
        "a refused park must leave the renewal task alive"
    );
}

#[nuclei::test]
async fn backend_wait_is_invisible_to_an_unrelated_reader() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    let query = format!(
        r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
        escape_graphql_string(&doc_id)
    );
    let as_agent = fx.access.execute(&query).await.unwrap();
    assert_eq!(
        as_agent["data"]["AgentRequestBackendWait"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let as_node = gents_store::test_support::unrelated_document_reader(&fx.node)
        .await
        .execute(&query)
        .await
        .unwrap();
    assert!(as_node["data"]["AgentRequestBackendWait"]
        .as_array()
        .is_none_or(Vec::is_empty));
}

#[nuclei::test]
async fn session_interrupt_finds_parked_backend_request() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    let active = crate::request::interrupt::active_session_request_with_access(
        &fx.access,
        &request.session_id,
        &request.node_did,
        request.requester_did.as_deref(),
    )
    .await
    .unwrap()
    .expect("parked work is active for session control");
    assert_eq!(active.doc_id.as_deref(), Some(request.doc_id.as_str()));
    let interrupted = fx
        .access
        .transact_write("test.interrupt_parked_session", |txn| {
            let request = &request;
            Box::pin(async move {
                crate::request::interrupt::interrupt_active_session_in_txn(
                    txn,
                    &request.session_id,
                    &request.node_did,
                    request.requester_did.as_deref(),
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(interrupted.as_deref(), Some(request.request_id.as_str()));
    assert!(
        crate::request::interrupt::request_interrupted_at_by_doc_id_with_access(
            &fx.access,
            &request.doc_id
        )
        .await
        .unwrap()
        .is_some()
    );
    let wake = crate::request::lifecycle::backend_wait::wake_parked_execution(
        &fx.access,
        &request.doc_id,
        "lease-test",
        Some(chrono::Utc::now()),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    assert!(matches!(
        wake,
        crate::request::lifecycle::backend_wait::WakeResult::Lost
    ));
}

#[nuclei::test]
async fn backend_park_does_not_release_lease_when_interrupted() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    crate::test_support::interrupt_request_doc(&fx.access, &lifecycle.request().doc_id).await;
    assert!(!lifecycle.park_for_backend().await.unwrap());
    assert!(lifecycle.execution_generation().is_ok());
    assert_eq!(lifecycle.state, LocalLifecycleState::Streaming);
}

#[nuclei::test]
async fn backend_resume_continues_from_the_turns_already_completed() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    assert_eq!(lifecycle.resumed_turn_index().await.unwrap(), 0);
    let writer = fx.writer();
    for turn in 0..2 {
        publish_turn(&writer, &lifecycle, turn, &format!("turn {turn}")).await;
    }
    assert!(lifecycle.park_for_backend().await.unwrap());
    assert_eq!(
        lifecycle.resumed_turn_index().await.unwrap(),
        2,
        "a resumed request must not get its turn allowance back"
    );
}

#[nuclei::test]
async fn parked_head_keeps_its_session_closed_to_later_work() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    assert!(lifecycle.park_for_backend().await.unwrap());

    let input = crate::request::lifecycle::queue::prepare_user_message_input(
        &fx.access,
        &request.node_did,
        &request.session_id,
        gents_protocol::request_input::RequestInput::default(),
        gents_protocol::request_input::QueueDelivery::Queue,
    )
    .await
    .unwrap();
    assert_eq!(
        input.queue.unwrap().queued_after_request_id.as_deref(),
        Some(request.request_id.as_str()),
        "a message sent during parking queues behind the parked head"
    );

    let (node_did, session_id) = (&request.node_did, &request.session_id);
    let identity = fx.identity.as_ref();
    let resume = fx
        .access
        .transact_write("test.resume_over_parked_head", move |txn| {
            Box::pin(async move {
                crate::session::stage_session_resume_in_txn(txn, identity, node_did, session_id)
                    .await
            })
        })
        .await;
    assert!(resume
        .unwrap_err()
        .to_string()
        .contains("session work is still settling"));
}

#[nuclei::test]
async fn parked_request_can_be_interrupted_once_without_a_live_lease() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    assert!(lifecycle.park_for_backend().await.unwrap());
    assert_eq!(
        terminalize_parked_request(&fx.access, &doc_id, &generation, true)
            .await
            .unwrap(),
        TerminalizeResult::Lost
    );
    crate::test_support::interrupt_request_doc(&fx.access, &doc_id).await;
    assert_eq!(
        terminalize_parked_request(&fx.access, &doc_id, &generation, true)
            .await
            .unwrap(),
        TerminalizeResult::Won
    );
    assert_eq!(
        terminalize_parked_request(&fx.access, &doc_id, &generation, true)
            .await
            .unwrap(),
        TerminalizeResult::Lost
    );
    assert_eq!(
        fx.row(&doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Interrupted)
    );
}

#[nuclei::test]
async fn watcher_settles_interrupted_parked_work() {
    use crate::request::watcher::Watcher;
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    crate::test_support::interrupt_request_doc(&fx.access, &request.doc_id).await;
    let mut watcher = crate::request::watcher::DefraWatcher::for_agents(
        fx.node.clone(),
        &request.node_did,
        vec![fx.managed()],
    )
    .unwrap();
    let _ = nuclei::time::timeout(Duration::from_secs(2), watcher.next_request()).await;
    assert_eq!(
        fx.row(&request.doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Interrupted)
    );
}

#[nuclei::test]
async fn watcher_finds_due_parked_work_after_recreation() {
    use crate::request::watcher::Watcher;
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let request = lifecycle.request().clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    agent_set_backend_retry(
        &fx.access,
        &request.doc_id,
        chrono::Utc::now() - chrono::Duration::seconds(1),
    )
    .await;
    let mut watcher = crate::request::watcher::DefraWatcher::for_agents(
        fx.node.clone(),
        &request.node_did,
        vec![fx.managed()],
    )
    .unwrap();
    let found = nuclei::time::timeout(Duration::from_secs(3), watcher.next_request())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(found.doc_id, request.doc_id);
}

#[nuclei::test]
async fn expired_backend_resume_is_reparked_and_old_generation_is_fenced() {
    use crate::request::lifecycle::backend_wait::{
        repark_expired_resume, wake_parked_execution, WakeResult,
    };
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    let WakeResult::Resumed { generation, .. } = wake_parked_execution(
        &fx.access,
        &doc_id,
        "lease-test",
        Some(chrono::Utc::now()),
        chrono::Utc::now(),
    )
    .await
    .unwrap() else {
        panic!("request did not wake")
    };
    let expired = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
    let expiry = escape_graphql_string(&expired);
    agent_update_request(
        &fx.access,
        &doc_id,
        &format!(r#"execution_lease_expires_at: "{expiry}""#),
    )
    .await;
    assert!(
        !repark_expired_resume(&fx.access, &doc_id, "wrong-generation", &expired)
            .await
            .unwrap()
    );
    assert!(
        repark_expired_resume(&fx.access, &doc_id, &generation, &expired)
            .await
            .unwrap()
    );
    let row = fx.row(&doc_id).await;
    assert_eq!(
        row.lifecycle_state,
        Some(RequestLifecycleState::WaitingForBackend)
    );
    assert!(row.execution_lease_expires_at.is_none());
    assert!(!RequestExecutionLease::new(
        generation,
        identity::Did::new(&fx.agent.agent_did).unwrap(),
        &fx.node,
    )
    .owns_execution(&fx.node, &doc_id)
    .await
    .unwrap());
}

#[nuclei::test]
async fn parked_admission_requires_the_original_claimed_deadline() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    assert!(lifecycle.park_for_backend().await.unwrap());
    let doc = escape_graphql_string(&doc_id);
    let read = || async {
        let query = format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ {} }} }}"#,
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        );
        let response = fx.access.execute(&query).await.unwrap();
        serde_json::from_value::<AgentRequestRow>(response["data"]["AgentRequest"][0].clone())
            .unwrap()
    };
    let row = read().await;
    assert!(
        crate::request::admission::verify_resumed_claim_version(&fx.access, &row)
            .await
            .unwrap()
    );
    let changed =
        escape_graphql_string(&(chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339());
    agent_update_request(&fx.access, &doc_id, &format!(r#"deadline: "{changed}""#)).await;
    let changed_row = read().await;
    assert!(
        !crate::request::admission::verify_resumed_claim_version(&fx.access, &changed_row)
            .await
            .unwrap()
    );
}

#[nuclei::test]
async fn backend_wake_adopts_fresh_lease_and_preserves_claim_binding() {
    let (fx, mut original) = LeaseFixture::executing().await;
    let doc_id = original.request().doc_id.clone();
    let old_generation = original.execution_generation().unwrap().to_owned();
    let claim_cid = original.request_commit_cid().unwrap().to_owned();
    let deadline = original.claimed_deadline_at();
    assert!(original.park_for_backend().await.unwrap());
    drop(original);
    let (mut resumed, writer) = fx.woken(&doc_id).await;
    assert_ne!(resumed.execution_generation().unwrap(), old_generation);
    assert_eq!(resumed.request_commit_cid(), Some(claim_cid.as_str()));
    assert_eq!(resumed.claimed_deadline_at(), deadline);
    assert!(resumed.resumed_from_backend());
    resumed.begin_owned_execution(&writer).await.unwrap();
    assert!(resumed.owns_execution().await.unwrap());
}

#[nuclei::test]
async fn backend_wake_restores_published_assistant_terminal_output_on_immediate_failure() {
    terminalize_after_wake(false).await;
}

#[nuclei::test]
async fn backend_wake_interrupt_before_execution_keeps_the_published_assistant() {
    terminalize_after_wake(true).await;
}

async fn terminalize_after_wake(interrupted: bool) {
    let (fx, mut original) = LeaseFixture::executing().await;
    let doc_id = original.request().doc_id.clone();
    let initial_writer = fx.writer();
    let published = publish_turn(&initial_writer, &original, 0, "turn 0 output").await;
    assert!(original.park_for_backend().await.unwrap());
    drop(initial_writer);
    drop(original);

    let (mut resumed, fresh_writer) = fx.woken(&doc_id).await;
    if interrupted {
        crate::test_support::interrupt_request_doc(&fx.access, &doc_id).await;
    } else {
        resumed.begin_owned_execution(&fresh_writer).await.unwrap();
    }
    let selection = fresh_writer.terminal_output(&doc_id).await;
    assert_eq!(
        selection,
        gents_protocol::output::TerminalOutput::Message {
            message_doc_id: published.message_doc_id.clone(),
        }
    );
    let (outcome, reason) = if interrupted {
        (RequestTerminalOutcome::Interrupted, "interrupted")
    } else {
        (
            RequestTerminalOutcome::Failed,
            "provider 402 payment required",
        )
    };
    assert_eq!(
        resumed
            .terminalize_owned(outcome, selection, Some(reason))
            .await
            .unwrap(),
        TerminalizeResult::Won
    );
    let row = fx.row(&doc_id).await;
    assert_eq!(row.lifecycle_state, Some(outcome.request_lifecycle_state()));
    assert_eq!(row.failure_reason.as_deref(), Some(reason));
    assert_eq!(
        row.terminal_output,
        Some(gents_protocol::output::TerminalOutput::Message {
            message_doc_id: published.message_doc_id,
        })
    );
}

#[nuclei::test]
async fn backend_wake_replaces_restored_selection_when_new_turn_publishes() {
    let (fx, mut original) = LeaseFixture::executing().await;
    let doc_id = original.request().doc_id.clone();
    let initial_writer = fx.writer();
    let turn0 = publish_turn(&initial_writer, &original, 0, "turn 0 output").await;
    assert!(original.park_for_backend().await.unwrap());
    drop(initial_writer);
    drop(original);

    let (mut resumed, fresh_writer) = fx.woken(&doc_id).await;
    resumed.begin_owned_execution(&fresh_writer).await.unwrap();
    assert_eq!(
        fresh_writer.terminal_output(&doc_id).await,
        gents_protocol::output::TerminalOutput::Message {
            message_doc_id: turn0.message_doc_id,
        }
    );
    let turn1 = publish_turn(&fresh_writer, &resumed, 1, "turn 1 output").await;
    let selection = fresh_writer.terminal_output(&doc_id).await;
    assert_eq!(
        selection,
        gents_protocol::output::TerminalOutput::Message {
            message_doc_id: turn1.message_doc_id.clone(),
        }
    );
    assert_eq!(
        resumed
            .terminalize_owned(
                RequestTerminalOutcome::Failed,
                selection,
                Some("failed on turn 2"),
            )
            .await
            .unwrap(),
        TerminalizeResult::Won
    );
    let row = fx.row(&doc_id).await;
    assert_eq!(
        row.terminal_output,
        Some(gents_protocol::output::TerminalOutput::Message {
            message_doc_id: turn1.message_doc_id,
        })
    );
}

#[nuclei::test]
async fn backend_wait_parks_once_and_fences_the_execution_generation() {
    use crate::request::lifecycle::backend_wait::{
        park_owned_execution, wake_parked_execution, ParkResult, WakeResult,
    };
    let (fx, lifecycle) = LeaseFixture::executing().await;
    let doc_id = lifecycle.request().doc_id.clone();
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    let claim_cid = lifecycle.request_commit_cid().unwrap().to_owned();
    let before = chrono::Utc::now();
    assert_eq!(
        park_owned_execution(
            &fx.access,
            &doc_id,
            "another-generation",
            &claim_cid,
            before
        )
        .await
        .unwrap(),
        ParkResult::Lost
    );
    assert_eq!(
        park_owned_execution(&fx.access, &doc_id, &generation, &claim_cid, before)
            .await
            .unwrap(),
        ParkResult::Parked
    );
    assert_eq!(
        park_owned_execution(&fx.access, &doc_id, &generation, &claim_cid, before)
            .await
            .unwrap(),
        ParkResult::AlreadyParked
    );
    assert_eq!(
        park_owned_execution(&fx.access, &doc_id, &generation, "another-claim", before)
            .await
            .unwrap(),
        ParkResult::Lost
    );
    let data = fx.access.execute(&format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{0}" }} }}) {{ lifecycle_state deadline execution_lease_expires_at retry_count terminal_output }} AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{0}" }} }}) {{ _docID attempts retry_at claim_cid }} }}"#,
        escape_graphql_string(&doc_id),
    )).await.unwrap();
    let row = &data["data"]["AgentRequest"][0];
    let wait = &data["data"]["AgentRequestBackendWait"][0];
    assert_eq!(row["lifecycle_state"], "waitingForBackend");
    assert_eq!(wait["attempts"], 1);
    assert_eq!(row["retry_count"], 0);
    assert!(wait["retry_at"].as_str().is_some());
    assert_eq!(wait["claim_cid"], claim_cid);
    assert!(row["deadline"].as_str().is_some());
    assert!(row["execution_lease_expires_at"].is_null());
    assert!(row["terminal_output"].is_null());
    assert!(!lifecycle.owns_execution().await.unwrap());
    agent_set_backend_retry(
        &fx.access,
        &doc_id,
        chrono::Utc::now() + chrono::Duration::seconds(10),
    )
    .await;
    assert_eq!(
        wake_parked_execution(
            &fx.access,
            &doc_id,
            "lease-test",
            Some(before - chrono::Duration::seconds(1)),
            before
        )
        .await
        .unwrap(),
        WakeResult::NotDue,
    );
    assert_eq!(
        wake_parked_execution(
            &fx.access,
            &doc_id,
            "wrong-backend",
            Some(chrono::Utc::now()),
            before
        )
        .await
        .unwrap(),
        WakeResult::OtherBackend {
            bound: "lease-test".to_owned()
        }
    );
    let resumed = wake_parked_execution(
        &fx.access,
        &doc_id,
        "lease-test",
        Some(chrono::Utc::now()),
        before,
    )
    .await
    .unwrap();
    let WakeResult::Resumed {
        generation: new_generation,
        claim_cid: resumed_claim_cid,
        ..
    } = resumed
    else {
        panic!("expected a resumed generation");
    };
    assert_eq!(resumed_claim_cid, claim_cid);
    assert_ne!(new_generation, generation);
    let resumed_row = fx.row(&doc_id).await;
    assert_eq!(
        resumed_row.lifecycle_state,
        Some(RequestLifecycleState::ResumingBackend)
    );
    assert_eq!(
        resumed_row.execution_generation.as_deref(),
        Some(new_generation.as_str())
    );
    assert!(!lifecycle.owns_execution().await.unwrap());
}

/// The modeled `caller_timed_out` step is an ordering fact on the runtime's
/// own clock, so this driver observes it on that clock: it advances past the
/// storage-step timeout and awaits the owner's abandonment while time is
/// still paused. Auto-advance can fire a timer inside that paused window
/// only once no task is runnable, which is sound here because the
/// abandonment needs nothing off the runtime; `native_returned` does need
/// DefraDB's own threads, so it runs after the clock resumes and its bound
/// is a liveness backstop, not an ordering assertion.
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn lean_periodic_renewal_waits_for_abandoned_native_operation_before_next_attempt() {
    for case in gents_lean_vocab::families::native_completion_renewal_scenario::cases::<String>() {
        let mut views = Vec::new();
        let mut attempt_return_observed = false;
        let mut next_renewal_started = false;
        let (fx, mut lifecycle) = LeaseFixture::executing().await;
        lifecycle.drop_renewal_task();
        let doc_id = lifecycle.request().doc_id.clone();
        let row = fx.row(&doc_id).await;
        let generation = row
            .execution_generation
            .clone()
            .expect("active execution generation");
        let deadline = DateTime::parse_from_rfc3339(
            row.execution_lease_expires_at
                .as_deref()
                .expect("active execution deadline"),
        )
        .unwrap()
        .with_timezone(&Utc);

        let entered = Arc::new(nuclei::sync::Notify::new());
        let release = Arc::new(nuclei::sync::Notify::new());
        let observation =
            Arc::new(gents_store::config_client::NativeOperationObservation::default());
        let access_for_attempt = fx.access.clone();
        let request_for_attempt = doc_id.clone();
        let generation_for_attempt = generation.clone();
        let mut first_attempt = nuclei::spawn(
            gents_store::config_client::ConfigApplyTxn::with_observed_native_operation_pause(
                Arc::clone(&entered),
                Arc::clone(&release),
                Arc::clone(&observation),
                async move {
                    crate::request::lifecycle::renew_execution_lease_once_at_with_access(
                        &access_for_attempt,
                        &request_for_attempt,
                        &generation_for_attempt,
                        deadline,
                        Utc::now(),
                    )
                    .await
                },
            ),
        );

        let mut first_result = None;
        for event in &case.input.events {
            match event.as_str() {
                "native_started" => {
                    nuclei::time::timeout(Duration::from_secs(10), entered.notified())
                        .await
                        .expect("renewal admitted one native operation");
                }
                "caller_timed_out" => {
                    nuclei::time::pause();
                    nuclei::time::advance(
                        gents_store::config_client::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT
                            + Duration::from_secs(1),
                    )
                    .await;
                    nuclei::time::timeout(Duration::from_secs(60), observation.abandoned())
                        .await
                        .expect("the expired storage step abandons the native registry");
                    nuclei::time::resume();
                }
                "native_returned" => {
                    release.notify_one();
                    first_result = Some(
                        nuclei::time::timeout(Duration::from_secs(10), &mut first_attempt)
                            .await
                            .expect("renewal owner drains after native completion"),
                    );
                }
                "renewal_attempt_returned" => {
                    if first_result.is_none() {
                        if let Ok(result) =
                            nuclei::time::timeout(Duration::from_millis(50), &mut first_attempt)
                                .await
                        {
                            first_result = Some(result);
                        }
                    }
                    attempt_return_observed = first_result.is_some() || first_attempt.is_finished();
                }
                "renewal_requested" => {
                    attempt_return_observed = first_result.is_some() || first_attempt.is_finished();
                    if attempt_return_observed {
                        let current = fx.row(&doc_id).await;
                        let next_deadline = DateTime::parse_from_rfc3339(
                            current
                                .execution_lease_expires_at
                                .as_deref()
                                .expect("active execution deadline after rollback"),
                        )
                        .unwrap()
                        .with_timezone(&Utc);
                        let next =
                            crate::request::lifecycle::renew_execution_lease_once_at_with_access(
                                &fx.access,
                                &doc_id,
                                &generation,
                                next_deadline,
                                Utc::now(),
                            )
                            .await
                            .unwrap();
                        next_renewal_started = matches!(
                            next,
                            crate::request::lifecycle::RenewalAttemptOutcome::Skipped
                                | crate::request::lifecycle::RenewalAttemptOutcome::Committed
                        );
                    }
                }
                other => panic!("unexpected Lean native-completion event: {other}"),
            }
            views.push(
                gents_lean_vocab::families::native_completion_renewal_scenario::RenewalView {
                    poisoned: observation.is_abandoned(),
                    caller_abandonment_observed: observation.is_abandoned(),
                    native_outstanding: observation.in_flight() as u64,
                    renewal_attempt_returned: attempt_return_observed,
                    next_renewal_started,
                },
            );
        }

        if first_result.is_none() {
            release.notify_one();
            first_result = Some(
                nuclei::time::timeout(Duration::from_secs(10), &mut first_attempt)
                    .await
                    .expect("renewal owner drains after native completion"),
            );
        }
        let first_error = first_result
            .take()
            .expect("native completion releases the owner")
            .expect_err("the timed-out attempt must not replay or commit");
        assert!(
            gents_store::config_client::is_transaction_step_unavailable(&first_error),
            "{}: abandoned native renewal remains an availability failure",
            case.input.name
        );
        case.check(views);
    }
}

/// Lean `SessionQueue.input_after_the_finish_read_is_a_later_turn`: an input
/// that commits after the natural finish read the pending queue and before the
/// finish commits does not refuse the finish; it stays pending and the claim
/// gate admits it as the next turn.
#[nuclei::test]
async fn input_committed_during_the_natural_finish_runs_as_the_next_turn() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let saved = publish_turn(&fx.writer(), &lifecycle, 0, "saved provider response").await;
    let late = fx
        .signed_input(&lifecycle.request.session_id, "late-input", "late input")
        .await;
    let late_doc_id = std::sync::Mutex::new(None);
    let (finished, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            lifecycle.finish_natural_turn(&saved.message_doc_id, &[], None),
            async {
                let doc_id = fx
                    .write_input("test.input_during_natural_finish", &late)
                    .await;
                *late_doc_id.lock().unwrap() = Some(doc_id);
            },
        )
        .await;
    assert!(paused, "the late input must commit inside the finish");
    assert!(finished.unwrap(), "the finish commits over the late input");
    assert_eq!(
        fx.row(&lifecycle.request.doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    let late_doc_id = late_doc_id.into_inner().unwrap().unwrap();
    let late_row = fx.row(&late_doc_id).await;
    assert_eq!(
        late_row.lifecycle_state,
        Some(RequestLifecycleState::Pending)
    );
    fx.existing(&late_doc_id).drive(Stage::Claimed).await;
}

#[nuclei::test]
async fn large_request_with_derived_effects_terminalizes_in_bounded_statements() {
    use gents_protocol::output::rows::{
        output_segment_create_variables, transcript_message_create_variables,
        CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource,
        OutputWriter, PayloadPresentation, PayloadRef, PresentedPayload, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload, ToolResultPart, TranscriptMessage,
    };

    let fx = LeaseFixture::start().await;
    let mut lifecycle = fx
        .request()
        .deadline_secs(gents_store::test_support::UNREACHED_DEADLINE.as_secs())
        .drive(Stage::Executing)
        .await
        .lifecycle;
    let request_doc_id = lifecycle.request().doc_id.clone();
    let session_id = lifecycle.request().session_id.clone();
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    let node_did = lifecycle.request().node_did.clone();
    let requester_did = lifecycle.request().requester_did.clone();
    let created_at = "2026-11-28T00:00:00Z".to_owned();

    let turns = 150usize;
    let flushes_per_turn = 10u32;
    let derived_effects = 30usize;
    let tool_payload = "x".repeat(2048);

    let requester_gql = requester_did
        .as_deref()
        .map(|d| format!(r#""{}""#, escape_graphql_string(d)))
        .unwrap_or_else(|| "null".to_owned());
    let mut seq = 10u32;
    for batch_start in (0..turns).step_by(10) {
        let batch_end = (batch_start + 10).min(turns);
        fx.access
            .transact_write("test.seed_large_request", |txn| {
                let request_doc_id = request_doc_id.clone();
                let session_id = session_id.clone();
                let generation = generation.clone();
                let node_did = node_did.clone();
                let requester_did = requester_did.clone();
                let requester_gql = requester_gql.clone();
                let created_at = created_at.clone();
                let tool_payload = tool_payload.clone();
                let base_seq = seq;
                Box::pin(async move {
                    let mut s = base_seq;
                    for turn in batch_start..batch_end {
                        let source = OutputSource::ProviderTurn {
                            turn_index: turn as u32,
                            attempt: 0,
                            scope: format!("inference.{}", turn + 1).parse().unwrap(),
                        };
                        let args_text = format!(r#"{{"cmd":"echo turn-{turn}"}}"#);
                        let tool_call_id = format!("call_{turn}");
                        let mut close_doc_id = String::new();
                        for ord in 0..flushes_per_turn {
                            let is_last = ord + 1 == flushes_per_turn;
                            let seg = OutputSegment {
                                node_did: node_did.clone(),
                                requester_did: requester_did.clone(),
                                session_id: session_id.clone(),
                                request_doc_id: request_doc_id.clone(),
                                source: source.clone(),
                                writer: OutputWriter::RequestExecution {
                                    execution_generation: generation.clone(),
                                },
                                ordinal: Some(ord),
                                runs: if ord == 0 {
                                    vec![SegmentRun {
                                        stream: 0,
                                        bytes: args_text.len() as u32,
                                        declaration: Some(StreamDeclaration {
                                            block_index: 0,
                                            part_index: 0,
                                            payload: StreamPayload::ToolArguments {
                                                id: tool_call_id.clone(),
                                                call_id: None,
                                                name: "bash".into(),
                                            },
                                        }),
                                    }]
                                } else {
                                    vec![SegmentRun {
                                        stream: 1,
                                        bytes: 4,
                                        declaration: if ord == 1 {
                                            Some(StreamDeclaration {
                                                block_index: 1,
                                                part_index: 0,
                                                payload: StreamPayload::Text,
                                            })
                                        } else {
                                            None
                                        },
                                    }]
                                },
                                stream_bytes_after: None,
                                payload: if ord == 0 {
                                    args_text.clone()
                                } else {
                                    "abcd".into()
                                },
                                close: is_last.then(|| SourceClose::Closed {
                                    outcome: OutputOutcome::Complete,
                                    segments: flushes_per_turn,
                                    stream_bytes: vec![
                                        args_text.len() as u64,
                                        u64::from((flushes_per_turn - 1) * 4),
                                    ],
                                }),
                                created_at: created_at.clone(),
                            };
                            let resp = txn
                                .execute_with_variables(
                                    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                                    &gents_store::test_support::filed_variables_in_txn(txn, "AgentOutputSegment", output_segment_create_variables(&seg)?).await,
                                )
                                .await?;
                            close_doc_id = gents_store::graphql::created_doc_id(
                                &resp,
                                "AgentOutputSegment",
                            )?;
                        }
                        let assistant_seq = s;
                        s += 1;
                        let key = format!("tc:{request_doc_id}:{turn}");
                        let create_tool = format!(
                            r#"mutation {{ create_AgentToolCall(input: {{
                                tool_call_key: "{key}",
                                request_id: "{}",
                                request_doc_id: "{request_doc_id}",
                                session_id: "{session_id}",
                                node_did: "{node_did}",
                                requester_did: {requester_gql},
                                message_sequence: {assistant_seq},
                                tool_name: "bash",
                                tool_call_id: "{tool_call_id}",
                                status: "completed",
                                lifecycle_state: "completed",
                                started_at: "{created_at}",
                                completed_at: "{created_at}",
                                await_mode: "foreground"
                            }}) {{ _docID }} }}"#,
                            escape_graphql_string(&request_doc_id),
                        );
                        let tool_resp = txn.execute( &gents_store::test_support::filed_rows_in_txn(txn, &create_tool).await).await?;
                        let tool_doc_id =
                            gents_store::graphql::created_doc_id(&tool_resp, "AgentToolCall")?;

                        let assistant_header = TranscriptMessage {
                            native_request_id: None,
                            message_key: format!("turn:{request_doc_id}:{turn}"),
                            session_id: session_id.clone(),
                            node_did: node_did.clone(),
                            requester_did: requester_did.clone(),
                            request_doc_id: Some(request_doc_id.clone()),
                            publication: MessagePublication::RequestExecution {
                                execution_generation: generation.clone(),
                            },
                            outcome: OutputOutcome::Complete,
                            sequence: assistant_seq,
                            role: MessageRole::Assistant,
                            native_id: None,
                            blocks: vec![MessageBlock::ToolCall {
                                tool_call_doc_id: tool_doc_id.clone(),
                                id: tool_call_id.clone(),
                                call_id: None,
                                name: "bash".into(),
                                arguments: PayloadRef {
                                    close_doc_id,
                                    stream: 0,
                                },
                                signature: None,
                                additional_params: None,
                            }],
                            created_at: created_at.clone(),
                        };
                        txn.execute_with_variables(
                            CREATE_AGENT_MESSAGE_MUTATION,
                            &gents_store::test_support::filed_variables_in_txn(txn, "AgentMessage", transcript_message_create_variables(&assistant_header)?).await,
                        )
                        .await?;

                        let tool_seg = OutputSegment {
                            node_did: node_did.clone(),
                            requester_did: requester_did.clone(),
                            session_id: session_id.clone(),
                            request_doc_id: request_doc_id.clone(),
                            source: OutputSource::ToolCall {
                                tool_call_doc_id: tool_doc_id.clone(),
                            },
                            writer: OutputWriter::ToolExecution {
                                tool_call_doc_id: tool_doc_id.clone(),
                            },
                            ordinal: Some(0),
                            runs: vec![SegmentRun {
                                stream: 0,
                                bytes: tool_payload.len() as u32,
                                declaration: Some(StreamDeclaration {
                                    block_index: 0,
                                    part_index: 0,
                                    payload: StreamPayload::ToolOutput,
                                }),
                            }],
                            stream_bytes_after: None,
                            payload: tool_payload.clone(),
                            close: Some(SourceClose::Closed {
                                outcome: OutputOutcome::Complete,
                                segments: 1,
                                stream_bytes: vec![tool_payload.len() as u64],
                            }),
                            created_at: created_at.clone(),
                        };
                        let seg_resp = txn
                            .execute_with_variables(
                                CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                                &gents_store::test_support::filed_variables_in_txn(txn, "AgentOutputSegment", output_segment_create_variables(&tool_seg)?).await,
                            )
                            .await?;
                        let tool_close_id = gents_store::graphql::created_doc_id(
                            &seg_resp,
                            "AgentOutputSegment",
                        )?;

                        let delivery_seq = s;
                        s += 1;
                        let delivery_header = TranscriptMessage {
                            native_request_id: None,
                            message_key: format!("delivery:{request_doc_id}:{turn}"),
                            session_id: session_id.clone(),
                            node_did: node_did.clone(),
                            requester_did: requester_did.clone(),
                            request_doc_id: Some(request_doc_id.clone()),
                            publication: MessagePublication::ToolDelivery {
                                tool_call_doc_id: tool_doc_id.clone(),
                            },
                            outcome: OutputOutcome::Complete,
                            sequence: delivery_seq,
                            role: MessageRole::User,
                            native_id: None,
                            blocks: vec![MessageBlock::ToolResult {
                                tool_call_doc_id: tool_doc_id.clone(),
                                id: tool_call_id,
                                call_id: None,
                                parts: vec![ToolResultPart::Text {
                                    text: PresentedPayload {
                                        output: PayloadRef {
                                            close_doc_id: tool_close_id,
                                            stream: 0,
                                        },
                                        presentation: PayloadPresentation::Full,
                                    },
                                }],
                            }],
                            created_at: created_at.clone(),
                        };
                        txn.execute_with_variables(
                            CREATE_AGENT_MESSAGE_MUTATION,
                            &gents_store::test_support::filed_variables_in_txn(txn, "AgentMessage", transcript_message_create_variables(&delivery_header)?).await,
                        )
                        .await?;

                        if turn < derived_effects {
                            let effect_internal_id =
                                crate::session::plugin_effect_rows::PluginEffectBinding::internal_id(
                                    &tool_doc_id,
                                    1,
                                );
                            let create_effect = format!(
                                r#"mutation {{ create_AgentToolCall(input: {{
                                    tool_call_key: "{effect_internal_id}",
                                    request_id: "{}",
                                    request_doc_id: "{request_doc_id}",
                                    session_id: "{session_id}",
                                    node_did: "{node_did}",
                                    requester_did: {requester_gql},
                                    message_sequence: {assistant_seq},
                                    tool_name: "effect_tool",
                                    tool_call_id: "{effect_internal_id}",
                                    status: "completed",
                                    lifecycle_state: "completed",
                                    started_at: "{created_at}",
                                    completed_at: "{created_at}",
                                    await_mode: "foreground",
                                    plugin_parent_tool_call_doc_id: "{tool_doc_id}",
                                    plugin_effect_ordinal: 1
                                }}) {{ _docID }} }}"#,
                                escape_graphql_string(&request_doc_id),
                            );
                            let eff_resp = txn.execute( &gents_store::test_support::filed_rows_in_txn(txn, &create_effect).await).await?;
                            let eff_doc_id = gents_store::graphql::created_doc_id(
                                &eff_resp,
                                "AgentToolCall",
                            )?;
                            let eff_args = "{}";
                            let eff_args_seg = OutputSegment {
                                node_did: node_did.clone(),
                                requester_did: requester_did.clone(),
                                session_id: session_id.clone(),
                                request_doc_id: request_doc_id.clone(),
                                source: OutputSource::ToolEffectArguments {
                                    tool_call_doc_id: eff_doc_id.clone(),
                                },
                                writer: OutputWriter::RequestExecution {
                                    execution_generation: generation.clone(),
                                },
                                ordinal: Some(0),
                                runs: vec![SegmentRun {
                                    stream: 0,
                                    bytes: eff_args.len() as u32,
                                    declaration: Some(StreamDeclaration {
                                        block_index: 0,
                                        part_index: 0,
                                        payload: StreamPayload::ToolArguments {
                                            id: effect_internal_id,
                                            call_id: None,
                                            name: "effect_tool".into(),
                                        },
                                    }),
                                }],
                                stream_bytes_after: None,
                                payload: eff_args.into(),
                                close: Some(SourceClose::Closed {
                                    outcome: OutputOutcome::Complete,
                                    segments: 1,
                                    stream_bytes: vec![eff_args.len() as u64],
                                }),
                                created_at: created_at.clone(),
                            };
                            txn.execute_with_variables(
                                CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                                &gents_store::test_support::filed_variables_in_txn(txn, "AgentOutputSegment", output_segment_create_variables(&eff_args_seg)?).await,
                            )
                            .await?;

                            let eff_out_seg = OutputSegment {
                                node_did: node_did.clone(),
                                requester_did: requester_did.clone(),
                                session_id: session_id.clone(),
                                request_doc_id: request_doc_id.clone(),
                                source: OutputSource::ToolCall {
                                    tool_call_doc_id: eff_doc_id.clone(),
                                },
                                writer: OutputWriter::ToolExecution {
                                    tool_call_doc_id: eff_doc_id.clone(),
                                },
                                ordinal: Some(0),
                                runs: vec![SegmentRun {
                                    stream: 0,
                                    bytes: 2,
                                    declaration: Some(StreamDeclaration {
                                        block_index: 0,
                                        part_index: 0,
                                        payload: StreamPayload::ToolOutput,
                                    }),
                                }],
                                stream_bytes_after: None,
                                payload: "ok".into(),
                                close: Some(SourceClose::Closed {
                                    outcome: OutputOutcome::Complete,
                                    segments: 1,
                                    stream_bytes: vec![2],
                                }),
                                created_at: created_at.clone(),
                            };
                            let eff_out_resp = txn
                                .execute_with_variables(
                                    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                                    &gents_store::test_support::filed_variables_in_txn(txn, "AgentOutputSegment", output_segment_create_variables(&eff_out_seg)?).await,
                                )
                                .await?;
                            let eff_out_close_id = gents_store::graphql::created_doc_id(
                                &eff_out_resp,
                                "AgentOutputSegment",
                            )?;
                            let presented = PresentedPayload {
                                output: PayloadRef {
                                    close_doc_id: eff_out_close_id,
                                    stream: 0,
                                },
                                presentation: PayloadPresentation::Full,
                            };
                            txn.execute_with_variables(
                                &format!(
                                    r#"mutation($terminal_output: JSON) {{ update_AgentToolCall(docID: "{eff_doc_id}", input: {{ terminal_output: $terminal_output }}) {{ _docID }} }}"#
                                ),
                                &serde_json::json!({ "terminal_output": presented }),
                            )
                            .await?;
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        seq += ((batch_end - batch_start) * 2) as u32;
    }

    let final_seq = seq;
    let final_source = OutputSource::ProviderTurn {
        turn_index: turns as u32,
        attempt: 0,
        scope: format!("inference.{}", turns + 1).parse().unwrap(),
    };
    let final_msg_doc_id = fx
        .access
        .transact_write("test.seed_final", |txn| {
            let request_doc_id = request_doc_id.clone();
            let session_id = session_id.clone();
            let generation = generation.clone();
            let node_did = node_did.clone();
            let requester_did = requester_did.clone();
            let created_at = created_at.clone();
            let final_source = final_source.clone();
            Box::pin(async move {
                let seg = OutputSegment {
                    node_did: node_did.clone(),
                    requester_did: requester_did.clone(),
                    session_id: session_id.clone(),
                    request_doc_id: request_doc_id.clone(),
                    source: final_source,
                    writer: OutputWriter::RequestExecution {
                        execution_generation: generation.clone(),
                    },
                    ordinal: Some(0),
                    runs: vec![SegmentRun {
                        stream: 0,
                        bytes: 4,
                        declaration: Some(StreamDeclaration {
                            block_index: 0,
                            part_index: 0,
                            payload: StreamPayload::Text,
                        }),
                    }],
                    stream_bytes_after: None,
                    payload: "done".into(),
                    close: Some(SourceClose::Closed {
                        outcome: OutputOutcome::Complete,
                        segments: 1,
                        stream_bytes: vec![4],
                    }),
                    created_at: created_at.clone(),
                };
                let seg_resp = txn
                    .execute_with_variables(
                        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentOutputSegment",
                            output_segment_create_variables(&seg)?,
                        )
                        .await,
                    )
                    .await?;
                let close_id =
                    gents_store::graphql::created_doc_id(&seg_resp, "AgentOutputSegment")?;
                let header = TranscriptMessage {
                    native_request_id: None,
                    message_key: format!("turn:{request_doc_id}:final"),
                    session_id,
                    node_did,
                    requester_did,
                    request_doc_id: Some(request_doc_id),
                    publication: MessagePublication::RequestExecution {
                        execution_generation: generation,
                    },
                    outcome: OutputOutcome::Complete,
                    sequence: final_seq,
                    role: MessageRole::Assistant,
                    native_id: None,
                    blocks: vec![MessageBlock::Text {
                        text: PresentedPayload {
                            output: PayloadRef {
                                close_doc_id: close_id,
                                stream: 0,
                            },
                            presentation: PayloadPresentation::Full,
                        },
                    }],
                    created_at,
                };
                let msg_resp = txn
                    .execute_with_variables(
                        CREATE_AGENT_MESSAGE_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentMessage",
                            transcript_message_create_variables(&header)?,
                        )
                        .await,
                    )
                    .await?;
                gents_store::graphql::created_doc_id(&msg_resp, "AgentMessage")
                    .map_err(anyhow::Error::from)
            })
        })
        .await
        .unwrap();

    assert!(lifecycle.holds_renewal_task());
    let (finished, statements) = gents_store::config_client::count_statements(
        lifecycle.finish_natural_turn(&final_msg_doc_id, &[], None),
    )
    .await;
    assert!(finished.unwrap());
    assert!(
        statements.total() <= 20,
        "terminalization statement count must stay O(1) across 150 tool turns and 30 derived effects, got {}",
        statements.total()
    );
    assert!(
        !lifecycle.holds_renewal_task(),
        "winning terminalization must stop the background renewal task"
    );
    let terminal = fx.row(&request_doc_id).await;
    assert_eq!(
        terminal.lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    assert_eq!(
        terminal.terminal_output,
        Some(TerminalOutput::Message {
            message_doc_id: final_msg_doc_id,
        })
    );
}

#[nuclei::test]
async fn terminalize_holds_renewal_gate_and_preserves_renewal_on_pending_queue_change() {
    let (fx, mut lifecycle) = LeaseFixture::executing().await;
    let saved = publish_turn(&fx.writer(), &lifecycle, 0, "saved provider response").await;

    let pending = fx
        .signed_input(
            &lifecycle.request.session_id,
            "queued-input",
            "queued input",
        )
        .await;
    let pending_doc_id = fx
        .write_input("test.pending_for_renewal_gate", &pending)
        .await;

    let renewal_gate = lifecycle
        .renewal_task
        .as_ref()
        .expect("claimed request holds renewal task")
        .gate();

    // PendingQueueChanged must release the gate and keep the renewal task alive.
    assert!(!lifecycle
        .finish_natural_turn(&saved.message_doc_id, &[], None)
        .await
        .unwrap());
    assert!(lifecycle.holds_renewal_task());
    assert!(
        renewal_gate.try_lock().is_ok(),
        "PendingQueueChanged must release the renewal gate"
    );

    // While finish_natural_turn is inside its transaction (paused before commit),
    // the renewal gate is held so RenewalTask cannot commit a conflicting renewal.
    let gate_held_during_commit = std::sync::atomic::AtomicBool::new(false);
    let (finished, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            lifecycle.finish_natural_turn(
                &saved.message_doc_id,
                std::slice::from_ref(&pending_doc_id),
                None,
            ),
            async {
                gate_held_during_commit.store(
                    renewal_gate.try_lock().is_err(),
                    std::sync::atomic::Ordering::SeqCst,
                );
            },
        )
        .await;
    assert!(paused);
    assert!(
        gate_held_during_commit.load(std::sync::atomic::Ordering::SeqCst),
        "renewal gate must stay held across terminalize_execution commit"
    );
    assert!(finished.unwrap());
    assert!(!lifecycle.holds_renewal_task());
    assert!(renewal_gate.try_lock().is_ok());
}

/// The one consumer of `parkedUnassignedAuthorized`: replays the Lean family
/// against the authorization the `ParkedUnassigned` authority uses.
#[test]
fn parked_unassigned_authorization_matches_lean() {
    gents_lean_vocab::families::parked_unassigned_parked_unassigned_authorized::replay(|input| {
        super::authorize_parked_unassigned(
            input.can_finalize,
            input.leased,
            input.interrupted,
            input.generation_matches,
        )
    });
}

#[nuclei::test]
async fn expired_lease_recovery_releases_active_writer_binding() {
    use gents_protocol::document_query::{
        fields::workspace_binding as binding_fields, Filter, Query, Selection,
    };

    let fx = LeaseFixture::start().await;
    let owner_did = fx.identity.did().to_owned();
    let workspace_id = "ws-expired-lease-recovery";
    let request_id = "req-expired-workspace-binding";
    let workspace_doc = crate::workspace::IsolatedWorkspaceDoc {
        path_capability: crate::workspace::WorkspacePathCapability::exact_paths(Vec::new())
            .unwrap(),
        workspace_id: workspace_id.to_owned(),
        work_unit_id: "unit-expired".to_owned(),
        repository_id: "repo-expired".to_owned(),
        base_sha: "abc123".to_owned(),
        branch: "expired-branch".to_owned(),
        creation_policy: "git_worktree_diff".to_owned(),
        adapter: "git_worktree".to_owned(),
        owner_node_did: owner_did.clone(),
        writer_principal: fx.agent.agent_did.clone(),
        integrator_principal: fx.agent.agent_did.clone(),
        instruction_manifest: "{}".to_owned(),
        seal_hash: None,
        lifecycle_state: "ready".to_owned(),
        caused_by_invocation_id: "inv-expired".to_owned(),
        caused_by_correlation: "corr-expired".to_owned(),
        route: Default::default(),
    };
    let workspace_mutation = crate::workspace::isolated_workspace_upsert_mutation(&workspace_doc);
    fx.access
        .write("test.expired_lease.create_workspace", &workspace_mutation)
        .await
        .unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let placement = crate::workspace::WorkspacePlacementDoc {
        workspace_id: workspace_id.to_owned(),
        owner_node_did: owner_did.clone(),
        host_path: host_dir.path().display().to_string(),
        repository_placement_id: "repo-expired".to_owned(),
        adapter: "git_worktree".to_owned(),
        adapter_version: "gents-workspace-adapter/1".to_owned(),
        dirty_base: false,
        dirty_base_summary: String::new(),
        provisioning_state: "{}".to_owned(),
        observed_tree_hash: "tree-expired".to_owned(),
    };
    let placement_mutation =
        crate::workspace::workspace_placement_upsert_mutation(&placement, &Utc::now().to_rfc3339());
    fx.access
        .write("test.expired_lease.create_placement", &placement_mutation)
        .await
        .unwrap();
    let mut create = fx
        .signed_input(
            "sess-expired-workspace-binding",
            request_id,
            "workspace work",
        )
        .await;
    create.workspace_id = Some(workspace_id.to_owned());
    create.workspace_owner_node_did = Some(owner_did.clone());
    create.workspace_authority = Some("readWrite".to_owned());
    crate::request::admission::sign_agent_request_create(fx.managed().as_ref(), &mut create)
        .await
        .unwrap();
    let doc_id = fx
        .write_input("test.expired_lease.create_workspace_request", &create)
        .await;
    let binding = crate::workspace::WorkspaceBindingDoc {
        workspace_doc_id: None,
        binding_id: crate::workspace::binding_id_for(workspace_id, request_id),
        workspace_id: workspace_id.to_owned(),
        request_id: request_id.to_owned(),
        request_doc_id: doc_id.clone(),
        authority: "readWrite".to_owned(),
        owner_node_did: owner_did.clone(),
        seal_hash: None,
        lifecycle_state: "active".to_owned(),
    };
    let binding_mutation = crate::workspace::workspace_binding_upsert_mutation(&binding);
    fx.access
        .write("test.expired_lease.create_binding", &binding_mutation)
        .await
        .unwrap();
    let _claimed = fx
        .existing(&doc_id)
        .backend("lease-test")
        .drive(Stage::Executing)
        .await;

    expire_observed_execution(&fx.access, &doc_id).await;
    let recovered =
        RequestLifecycle::recover_all_with_identities(&fx.node, &owner_did, &[fx.managed()])
            .await
            .unwrap();
    assert_eq!(recovered.requests_recovered, 1);

    let after_req = fx.row(&doc_id).await;
    assert_eq!(
        after_req.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    assert_eq!(
        after_req.failure_reason.as_deref(),
        Some("execution lease expired")
    );

    let binding_query = Query::select(Selection::new().field(binding_fields::LIFECYCLE_STATE))
        .filter(
            Filter::eq(binding_fields::WORKSPACE_ID, workspace_id)
                .and(Filter::eq(binding_fields::REQUEST_DOC_ID, doc_id.as_str())),
        )
        .limit(1)
        .render();
    let binding_rows = fx.access.read(&binding_query).await.unwrap();
    let state = binding_rows
        .pointer("/data/WorkspaceBinding/0/lifecycle_state")
        .and_then(serde_json::Value::as_str);
    assert_eq!(
        state,
        Some("released"),
        "expired-lease recovery must release the active writer binding atomically: {binding_rows}"
    );
}
