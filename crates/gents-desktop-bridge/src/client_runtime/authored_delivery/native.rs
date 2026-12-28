use super::*;
use anyhow::Context;
use gents_protocol::{
    authored_submission::AuthoredGoal,
    goal_control::GoalOperation,
    operations::request::MessageSendInput,
    request_input::{RequestAttachment, RequestInput},
    runtime_connection::RuntimeConnection,
};
use gents_store::client_journal::outbox;
use gents_store::client_journal::paths::DesktopPaths;

#[nuclei::test(threads = 4)]
async fn disconnected_chat_and_goal_are_delivered_once_after_client_restart() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            "warn,gents_desktop_bridge::client_runtime=debug,gents_observe::client_projection=debug",
        )
        .with_test_writer()
        .try_init();
    let directory = tempfile::tempdir()?;
    let paths = DesktopPaths::from_root(directory.path());
    let options = crate::client_test_support::file_journal_options();
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(paths.clone(), options.clone()).await?,
    );
    core.stop_observer_for_test().await;
    let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(Arc::new(
        core.node_identity().clone(),
    ))
    .await;
    runtime.publish_node(serde_json::json!({})).await;
    let agent = runtime.publish_chat_agent().await;
    core.connect_runtime(RuntimeConnection {
        node_did: runtime.node_did().into(),
        label: "Hosted runtime".into(),
        graphql: "http://127.0.0.1:9/api/v0/graphql".into(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    })
    .await?;
    let invalid = core
        .send_message(MessageSendInput {
            node_did: runtime.node_did().into(),
            request_id: Some("empty-chat-request".into()),
            content: " \n ".into(),
            ..Default::default()
        })
        .await;
    assert!(invalid.is_err());
    assert!(outbox::pending(
        core.journal_store(),
        core.node_identity().did(),
        runtime.node_did()
    )
    .await?
    .is_empty());
    let message = MessageSendInput {
        node_did: runtime.node_did().into(),
        session_id: Some("offline-chat-session".into()),
        request_id: Some("offline-chat-request".into()),
        agent_did: Some(agent.agent_did.clone()),
        content: "Retain this while disconnected".into(),
        ..Default::default()
    };
    let retained = core.send_message(message.clone()).await.unwrap_err();
    assert!(
        retained.downcast_ref::<SavedForDelivery>().is_some(),
        "{retained:#}"
    );
    let goal = GoalOperation::Create {
        objective: "Retain this offline Goal".into(),
        token_budget: None,
    };
    let retained = core
        .control_session_goal_correlated(
            AuthoredGoal {
                node_did: runtime.node_did().into(),
                command_id: "offline-goal-command".into(),
                session_id: "offline-goal-session".into(),
                session_doc_id: None,
                expected: None,
                operation: goal,
                agent_did: Some(agent.agent_did.clone()),
                input: Default::default(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        retained.downcast_ref::<SavedForDelivery>().is_some(),
        "{retained:#}"
    );
    assert_eq!(
        outbox::pending(
            core.journal_store(),
            core.node_identity().did(),
            runtime.node_did()
        )
        .await?
        .len(),
        2
    );
    assert!(runtime
        .user_access()
        .execute("{ AgentRequest { _docID } }")
        .await?["data"]["AgentRequest"]
        .as_array()
        .unwrap()
        .is_empty());
    core.connect_runtime(RuntimeConnection {
        node_did: runtime.node_did().into(),
        label: "Hosted runtime".into(),
        graphql: runtime.graphql().into(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    })
    .await?;
    core.shutdown().await?;
    drop(core);
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(paths.clone(), options.clone()).await?,
    );
    let mut updates = core.journal_store().subscribe();
    let mut controls = gents_store::subscription_source::subscribe_collections(
        runtime.node(),
        ["AgentSessionGoalControl"],
    )?;
    let endpoint = runtime.user_endpoint();
    let node_did = runtime.node_did().to_owned();
    let agent_did = agent.agent_did.clone();
    let goal_answer = nuclei::spawn(async move {
        let document = loop {
            let batch =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, controls.recv())
                    .await
                    .context("no Goal command reached the runtime within the stall ceiling")?
                    .context("Goal command stream closed")?;
            if let Some(change) = batch
                .changes
                .into_iter()
                .find(|change| !change.doc_id.is_empty())
            {
                break change.doc_id;
            }
        };
        let mut url = url::Url::parse(endpoint.url())?;
        url.set_path(gents_protocol::goal_control::APPLY_GOAL_CONTROL_PATH);
        let response = endpoint
            .authorize_runtime(
                net::http::Client::new(gents_store::test_support::test_edge()).post(url),
            )
            .await?
            .json(&gents_protocol::goal_control::ApplyGoalControl {
                node_did,
                command_doc_id: document,
                agent_did,
            })
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        anyhow::ensure!(
            status.is_success(),
            "runtime Goal application failed: {status}: {body}"
        );
        Ok::<_, anyhow::Error>(())
    });
    core.start_authored_delivery();
    let settled = async {
        let delivered = async {
            loop {
                if outbox::pending(
                    core.journal_store(),
                    core.node_identity().did(),
                    runtime.node_did(),
                )
                .await?
                .is_empty()
                {
                    return Ok::<_, anyhow::Error>(());
                }
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, updates.changed())
                    .await
                    .context("the client journal did not change within the stall ceiling")?
                    .context("client journal stream closed")?;
            }
        };
        let answered = async move {
            goal_answer.await?;
            Ok::<_, anyhow::Error>(())
        };
        nuclei::try_join!(delivered, answered)?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = settled {
        let pending = outbox::pending(
            core.journal_store(),
            core.node_identity().did(),
            runtime.node_did(),
        )
        .await?;
        let states = pending
            .iter()
            .map(|record| (&record.submission_id, record.prepared.is_some()))
            .collect::<Vec<_>>();
        return Err(error).with_context(|| {
            format!(
                "retained delivery did not settle; connection={:?}; pending={states:?}",
                core.stores().runtime_connection(runtime.node_did())
            )
        });
    }
    let receipt = core
        .recover_goal_submission(runtime.node_did(), "offline-goal-command")
        .await?
        .context("retained Goal receipt")?;
    assert!(matches!(
        receipt.receipt.as_ref().map(|receipt| &receipt.outcome),
        Some(gents_protocol::goal_control::GoalControlOutcome::Applied { .. })
    ));
    let new_chat = MessageSendInput {
        node_did: runtime.node_did().to_owned(),
        request_id: Some(" default-session ".into()),
        agent_did: Some(agent.agent_did.clone()),
        content: "A new chat".into(),
        ..Default::default()
    };
    let first = core.send_message(new_chat.clone()).await?;
    let replay = core.send_message(new_chat).await?;
    assert_eq!(first.request_id, "default-session");
    assert_eq!(replay.request_id, first.request_id);
    assert_eq!(replay.session_id, first.request_id);
    let response = runtime
        .user_access()
        .execute("{ AgentRequest { request_id session_id content } }")
        .await?;
    let requests = response["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|row| row["request_id"] == "offline-chat-request")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|row| row["session_id"] == "offline-goal-session")
            .count(),
        1
    );
    let replay = core.send_message(message.clone()).await?;
    assert_eq!(replay.request_id, "offline-chat-request");
    assert_eq!(replay.session_id, "offline-chat-session");
    let changed = core
        .send_message(MessageSendInput {
            content: "A different message".into(),
            ..message
        })
        .await;
    assert_eq!(
        changed.unwrap_err().to_string(),
        outbox::OutboxError::Binding.to_string()
    );
    core.shutdown().await?;
    drop(core);
    let core = Arc::new(ClientRuntime::start_with_paths_and_options(paths, options).await?);
    core.start_authored_delivery();
    assert!(outbox::pending(
        core.journal_store(),
        core.node_identity().did(),
        runtime.node_did()
    )
    .await?
    .is_empty());
    assert_eq!(
        runtime
            .user_access()
            .execute("{ AgentRequest { request_id session_id content } }")
            .await?["data"],
        response["data"]
    );
    // Blank request/session IDs are retained under a real identity on an unreachable runtime.
    let unreachable_did = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    core.connect_runtime(RuntimeConnection {
        node_did: unreachable_did.into(),
        label: "Unreachable runtime".into(),
        graphql: "http://127.0.0.1:9/api/v0/graphql".into(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    })
    .await?;
    let blank_saved = core
        .send_message(MessageSendInput {
            node_did: unreachable_did.into(),
            session_id: Some("  ".into()),
            request_id: Some(" ".into()),
            content: "Retain this under a real identity".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    let blank_saved = blank_saved
        .downcast_ref::<SavedForDelivery>()
        .context("the chat is saved for delivery")?;
    assert!(!blank_saved.submission_id.trim().is_empty());
    assert_eq!(blank_saved.submission_id, blank_saved.submission_id.trim());
    assert_eq!(blank_saved.session_id, blank_saved.submission_id);
    let blank_pending = outbox::pending(
        core.journal_store(),
        core.node_identity().did(),
        unreachable_did,
    )
    .await?;
    assert_eq!(blank_pending.len(), 1);
    assert_eq!(blank_pending[0].submission_id, blank_saved.submission_id);

    core.shutdown().await?;
    runtime.shutdown().await;
    Ok(())
}

fn text_file(data: &str) -> RequestAttachment {
    RequestAttachment {
        name: "note.txt".into(),
        media_type: "text/plain".into(),
        data: data.into(),
    }
}

fn with_file(data: &str) -> RequestInput<RequestAttachment> {
    RequestInput {
        attachments: vec![text_file(data)],
        ..Default::default()
    }
}

#[nuclei::test(threads = 4)]
async fn a_saved_send_refuses_bytes_that_differ_from_what_was_signed() -> Result<()> {
    use gents_store::client_journal::{goal_delivery, records};

    const WRITTEN: &str = "bm90ZQ==";
    const SIGNED: &str = "b3RoZXI=";
    let directory = tempfile::tempdir()?;
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(
            DesktopPaths::from_root(directory.path()),
            crate::client_test_support::file_journal_options(),
        )
        .await?,
    );
    let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(Arc::new(
        core.node_identity().clone(),
    ))
    .await;
    runtime.publish_node(serde_json::json!({})).await;
    let agent = runtime.publish_chat_agent().await;
    crate::client_test_support::connect_runtime(&runtime, &core).await;
    let client = core.node_identity().did();

    let message = |data: &str| MessageSendInput {
        node_did: runtime.node_did().into(),
        session_id: Some("signed-chat-session".into()),
        request_id: Some("signed-chat-request".into()),
        agent_did: Some(agent.agent_did.clone()),
        content: "Read this".into(),
        input: with_file(data),
        ..Default::default()
    };
    let saved = AuthoredSubmission::Chat(Box::new(message(WRITTEN)));
    let saved = outbox::reserve(core.journal_store(), client, &saved).await?;
    let (route, body) = message(SIGNED).into_parts();
    let (sign, signed) = nuclei::sync::oneshot::channel();
    gents_session::operations::request::send_retaining(
        &core.session_queue_access(runtime.node_did())?,
        &core.node_identity,
        route,
        |_, _| std::future::ready(Ok(body)),
        |create| {
            sign.send(create).expect("the signed request is read");
            std::future::ready(Err(RequestOperationError::ContentRequired))
        },
    )
    .await
    .expect_err("the request is signed and not sent");
    outbox::prepare(
        core.journal_store(),
        &saved,
        &serde_json::to_string(&signed.await?)?,
    )
    .await?;

    let goal = |data: &str| AuthoredGoal {
        node_did: runtime.node_did().into(),
        command_id: "signed-goal-command".into(),
        session_id: "signed-goal-session".into(),
        session_doc_id: None,
        expected: None,
        operation: GoalOperation::Create {
            objective: "Read this".into(),
            token_budget: None,
        },
        agent_did: Some(agent.agent_did.clone()),
        input: with_file(data),
    };
    let written = goal(WRITTEN);
    let intent = goal_delivery::Intent::new(
        client.into(),
        written.node_did.clone(),
        written.command_id.clone(),
        written.session_id.clone(),
        &serde_json::to_vec(&(
            &written.session_doc_id,
            &written.expected,
            &written.operation,
            written.agent_did.as_deref(),
            &written.input,
        ))?,
    );
    let saved_goal = AuthoredSubmission::Goal(Box::new(written));
    let saved_goal = outbox::reserve(core.journal_store(), client, &saved_goal).await?;
    let (_, command) = core.prepare_session_goal_command(goal(SIGNED)).await?;
    records::goal::reserve(
        core.journal_store(),
        &goal_delivery::Record::proposal(intent, command)?,
    )
    .await?;

    for error in [
        core.deliver_authored_for(runtime.node_did())
            .await
            .unwrap_err(),
        core.deliver_authored_record(&saved_goal).await.unwrap_err(),
    ] {
        assert_eq!(
            error.to_string(),
            "The saved files are not the ones that were signed, so nothing was sent. Discard this and attach the files again."
        );
    }
    let sent = runtime
        .user_access()
        .execute(
            "{ AgentRequest { _docID } AgentSessionGoalControl { _docID } Attachment { _docID } }",
        )
        .await?;
    for collection in ["AgentRequest", "AgentSessionGoalControl", "Attachment"] {
        assert_eq!(sent["data"][collection], serde_json::json!([]), "{sent}");
    }
    assert_eq!(
        outbox::pending(core.journal_store(), client, runtime.node_did())
            .await?
            .len(),
        2
    );
    core.shutdown().await?;
    runtime.shutdown().await;
    Ok(())
}

const REFUSED: &str = "Studio runs an older version of Gents that cannot take files from this app. Update Gents there, then retry.";
const NOTE: &str = "bm90ZQ==";

/// A client and the runtime it names Studio, whose status gives the version
/// the test sets and which the client cannot reach until `online`.
struct Studio {
    core: Arc<ClientRuntime>,
    runtime: gents::client_test_support::ServedRuntimeHome,
    agent_did: String,
    front: crate::tests::support::ServingStatusProxy,
    _directory: tempfile::TempDir,
}

impl Studio {
    async fn start() -> Result<Self> {
        let (core, directory) = crate::tests::support::boot_core().await;
        let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(
            Arc::new(core.node_identity().clone()),
        )
        .await;
        runtime.publish_node(serde_json::json!({})).await;
        let agent_did = runtime.publish_chat_agent().await.agent_did;
        let front =
            crate::tests::support::ServingStatusProxy::start(runtime.graphql(), runtime.node_did())
                .await;
        let studio = Self {
            core,
            runtime,
            agent_did,
            front,
            _directory: directory,
        };
        studio.offline().await?;
        Ok(studio)
    }

    fn node(&self) -> &str {
        self.runtime.node_did()
    }

    async fn connect(&self, graphql: &str) -> Result<Option<RuntimeConnectionStatus>> {
        self.core
            .connect_runtime(RuntimeConnection {
                node_did: self.node().into(),
                label: "Studio".into(),
                graphql: graphql.into(),
                local_node_home: None,
                access_request: None,
                access_state: None,
            })
            .await?;
        Ok(self.core.reconnect_runtime_now(self.node()).await)
    }

    async fn offline(&self) -> Result<()> {
        let status = self.connect("http://127.0.0.1:9/api/v0/graphql").await?;
        assert_eq!(status, Some(RuntimeConnectionStatus::Disconnected));
        Ok(())
    }

    async fn online(&self, version: Option<u64>) -> Result<()> {
        self.front.set_input_version(version);
        let status = self.connect(self.front.url()).await?;
        assert_eq!(status, Some(RuntimeConnectionStatus::Connected));
        Ok(())
    }

    fn message(&self, id: &str, input: RequestInput<RequestAttachment>) -> MessageSendInput {
        MessageSendInput {
            node_did: self.node().into(),
            session_id: Some(format!("{id}-session")),
            request_id: Some(id.into()),
            agent_did: Some(self.agent_did.clone()),
            content: format!("Read {id}"),
            input,
            ..Default::default()
        }
    }

    fn goal(&self, id: &str) -> AuthoredGoal {
        AuthoredGoal {
            node_did: self.node().into(),
            command_id: id.into(),
            session_id: format!("{id}-session"),
            session_doc_id: None,
            expected: None,
            operation: GoalOperation::Create {
                objective: format!("Read {id}"),
                token_budget: None,
            },
            agent_did: Some(self.agent_did.clone()),
            input: with_file(NOTE),
        }
    }

    async fn pending(&self) -> Result<Vec<outbox::Record>> {
        Ok(outbox::pending(
            self.core.journal_store(),
            self.core.node_identity().did(),
            self.node(),
        )
        .await?)
    }

    /// The messages the runtime has.
    async fn arrived(&self) -> Result<std::collections::BTreeSet<String>> {
        let rows = self
            .runtime
            .user_access()
            .execute("{ AgentRequest { request_id } }")
            .await?;
        let rows = rows["data"]["AgentRequest"]
            .as_array()
            .context("requests")?;
        Ok(rows
            .iter()
            .filter_map(|row| row["request_id"].as_str().map(str::to_owned))
            .collect())
    }

    async fn shutdown(self) -> Result<()> {
        self.core.shutdown().await?;
        self.runtime.shutdown().await;
        Ok(())
    }
}

fn refused<T>(result: Result<T>)
where
    T: std::fmt::Debug,
{
    let error = result.expect_err("the runtime cannot take files");
    assert!(error.downcast_ref::<FilesRefused>().is_some(), "{error:#}");
    assert_eq!(error.to_string(), REFUSED);
}

fn saved<T>(result: Result<T>)
where
    T: std::fmt::Debug,
{
    let error = result.expect_err("the runtime cannot be reached");
    assert!(
        error.downcast_ref::<SavedForDelivery>().is_some(),
        "{error:#}"
    );
}

#[nuclei::test(threads = 4)]
async fn an_old_runtime_refuses_a_file_before_it_is_saved() -> Result<()> {
    use gents_protocol::request_input::AuthoredRequestInput;
    use gents_protocol::session_input_edit::{PendingMessageEdit, PendingQueueEdit};

    let studio = Studio::start().await?;
    for version in [Some(3), None] {
        studio.online(version).await?;
        let message = studio.message("file", with_file(NOTE));
        refused(studio.core.send_message(message).await);
        let goal = studio.goal("goal");
        refused(
            studio
                .core
                .control_session_goal_correlated(goal, None)
                .await,
        );
        let edit = PendingQueueEdit {
            expected_request_doc_ids: vec!["queued".into()],
            selected_request_doc_ids: vec!["queued".into()],
            messages: vec![PendingMessageEdit {
                request_doc_id: "queued".into(),
                content: "Read this".into(),
                authored_input: Some(AuthoredRequestInput {
                    attachments: vec![text_file(NOTE)],
                    ..Default::default()
                }),
            }],
        };
        refused(
            studio
                .core
                .edit_pending_queue(studio.node(), "queued-session", edit)
                .await,
        );
        assert!(studio.pending().await?.is_empty());
        assert!(studio.arrived().await?.is_empty());
    }
    studio.shutdown().await
}

#[nuclei::test(threads = 4)]
async fn an_old_runtime_takes_a_message_without_files() -> Result<()> {
    let studio = Studio::start().await?;
    studio.online(Some(3)).await?;
    let asked = studio.front.asked();
    let message = studio.message("plain", Default::default());
    studio.core.send_message(message).await?;
    assert_eq!(studio.front.asked(), asked);
    assert_eq!(studio.arrived().await?, ["plain".to_owned()].into());
    assert!(studio.pending().await?.is_empty());
    studio.shutdown().await
}

#[nuclei::test(threads = 4)]
async fn an_unreachable_runtime_keeps_a_file() -> Result<()> {
    let studio = Studio::start().await?;
    let message = studio.message("file", with_file(NOTE));
    saved(studio.core.send_message(message).await);
    assert_eq!(studio.pending().await?.len(), 1);
    studio.shutdown().await
}

#[nuclei::test(threads = 4)]
async fn a_runtime_that_returns_old_still_gets_later_messages() -> Result<()> {
    for taken_back in [false, true] {
        let studio = Studio::start().await?;
        let core = &studio.core;
        let file = studio.message("file", with_file(NOTE));
        saved(core.send_message(file.clone()).await);
        let plain = studio.message("plain", Default::default());
        saved(core.send_message(plain).await);

        studio.online(Some(3)).await?;
        let asked = studio.front.asked();
        core.deliver_authored_for(studio.node()).await?;
        assert_eq!(studio.front.asked() - asked, 1);
        assert_eq!(studio.arrived().await?, ["plain".to_owned()].into());

        let live = studio.message("live", Default::default());
        core.send_message(live).await?;
        refused(core.send_message(file).await);
        let mut delivered: std::collections::BTreeSet<String> =
            ["live".to_owned(), "plain".to_owned()].into();
        assert_eq!(studio.arrived().await?, delivered);
        let pending = studio.pending().await?;
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].authored()?.input().attachments,
            [text_file(NOTE)]
        );

        if taken_back {
            assert_eq!(
                core.withdraw_submission(studio.node(), "file-session", "file")
                    .await?,
                SubmissionWithdrawal::Withdrawn
            );
        } else {
            delivered.insert("file".into());
        }
        studio.online(Some(4)).await?;
        core.deliver_authored_for(studio.node()).await?;
        assert_eq!(studio.arrived().await?, delivered);
        assert!(studio.pending().await?.is_empty());
        studio.shutdown().await?;
    }
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn a_saved_goal_says_why_it_waits_and_can_be_taken_back() -> Result<()> {
    use crate::types::{GoalSubmissionQuery, GoalSubmissionRecovery};

    let studio = Studio::start().await?;
    let core = &studio.core;
    let why = async || {
        let query = GoalSubmissionQuery {
            client_did: core.node_identity().did().into(),
            node_did: studio.node().into(),
            command_id: "goal".into(),
        };
        match crate::commands::recover_goal_submission(core, query).await? {
            GoalSubmissionRecovery::Retained { refusal, .. } => Ok(refusal),
            other => anyhow::bail!("the Goal is not saved: {other:?}"),
        }
    };
    saved(
        core.control_session_goal_correlated(studio.goal("goal"), None)
            .await,
    );
    assert_eq!(why().await?, None);
    studio.online(Some(3)).await?;
    core.deliver_authored_for(studio.node()).await?;
    assert_eq!(why().await?.as_deref(), Some(REFUSED));
    studio.front.set_input_version(Some(4));
    assert_eq!(why().await?, None);
    assert_eq!(
        core.withdraw_submission(studio.node(), "goal-session", "goal")
            .await?,
        SubmissionWithdrawal::Withdrawn
    );
    assert!(studio.pending().await?.is_empty());
    studio.shutdown().await
}

/// The runtime has both submissions and the client never saw a receipt.
#[nuclei::test(threads = 4)]
async fn taking_back_says_whether_the_runtime_was_asked() -> Result<()> {
    let studio = Studio::start().await?;
    let core = &studio.core;
    let (node, client) = (studio.node(), core.node_identity().did());
    let message = studio.message("message", with_file(NOTE));
    saved(core.send_message(message.clone()).await);
    studio.online(Some(4)).await?;
    gents_session::operations::request::send(
        &core.session_queue_access(node)?,
        core.node_identity(),
        message,
    )
    .await?;
    let goal = AuthoredSubmission::Goal(Box::new(studio.goal("goal")));
    let goal = outbox::reserve(core.journal_store(), client, &goal).await?;
    let mut commands = gents_store::subscription_source::subscribe_collections(
        studio.runtime.node(),
        ["AgentSessionGoalControl"],
    )?;
    let written = async {
        while let Some(batch) = commands.recv().await {
            if batch.changes.iter().any(|change| !change.doc_id.is_empty()) {
                return Ok(());
            }
        }
        anyhow::bail!("the runtime's command stream closed")
    };
    nuclei::select! {
        answered = core.deliver_authored_record(&goal) => {
            anyhow::bail!("no Agent runs here to answer the Goal: {answered:?}")
        }
        written = written => written?,
    }

    let submissions = [("message-session", "message"), ("goal-session", "goal")];
    for (session, id) in submissions {
        assert_eq!(
            core.withdraw_submission(node, session, id).await?,
            SubmissionWithdrawal::Delivered
        );
    }
    assert_eq!(studio.pending().await?.len(), 2);
    studio.offline().await?;
    for (session, id) in submissions {
        assert_eq!(
            core.withdraw_submission(node, session, id).await?,
            SubmissionWithdrawal::WithdrawnUnasked
        );
    }
    assert!(studio.pending().await?.is_empty());
    let command = gents_store::client_journal::records::goal::lookup(
        core.journal_store(),
        client,
        node,
        "goal",
    );
    assert!(command.await?.is_none(), "its signed command goes with it");

    studio.online(Some(4)).await?;
    assert_eq!(
        core.withdraw_submission(node, "other-session", "never-written")
            .await?,
        SubmissionWithdrawal::Withdrawn
    );
    studio.shutdown().await
}

/// A runtime whose status cannot be read still gets the messages without files;
/// a file waits until the status answers.
#[nuclei::test(threads = 4)]
async fn an_unread_status_holds_back_only_files() -> Result<()> {
    let studio = Studio::start().await?;
    let core = &studio.core;
    saved(
        core.send_message(studio.message("file", with_file(NOTE)))
            .await,
    );
    saved(
        core.send_message(studio.message("plain", Default::default()))
            .await,
    );
    studio.online(Some(4)).await?;
    studio.front.fail_status(true);
    let asked = studio.front.asked();
    let _file_waits = core.deliver_authored_for(studio.node()).await;
    assert_eq!(studio.front.asked() - asked, 1);
    assert_eq!(studio.arrived().await?, ["plain".to_owned()].into());
    let waiting = studio.pending().await?;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].submission_id, "file");

    let live = core
        .send_message(studio.message("live", with_file(NOTE)))
        .await
        .expect_err("a file waits while the status cannot be read");
    assert!(live.downcast_ref::<FilesRefused>().is_none(), "{live:#}");
    studio.front.fail_status(false);
    core.deliver_authored_for(studio.node()).await?;
    assert_eq!(
        studio.arrived().await?,
        ["file".to_owned(), "live".to_owned(), "plain".to_owned()].into()
    );
    studio.shutdown().await
}

const TAKEN_BACK: &str = "This was taken back before it was sent.";

/// Taking a message back before this device saved it keeps it from going out.
#[nuclei::test(threads = 4)]
async fn a_message_taken_back_before_it_is_saved_never_goes_out() -> Result<()> {
    let studio = Studio::start().await?;
    let core = &studio.core;
    studio.online(Some(4)).await?;
    assert_eq!(
        core.withdraw_submission(studio.node(), "early-session", "early")
            .await?,
        SubmissionWithdrawal::Withdrawn
    );
    let sent = core
        .send_message(studio.message("early", Default::default()))
        .await
        .expect_err("a message taken back is not sent");
    assert!(format!("{sent:#}").contains(TAKEN_BACK), "{sent:#}");
    assert!(studio.arrived().await?.is_empty());
    assert!(studio.pending().await?.is_empty());
    studio.shutdown().await
}

/// A send whose signed create was handed on may land after the runtime said it
/// does not have it, so taking it back cannot promise it never arrives.
#[nuclei::test(threads = 4)]
async fn a_send_that_may_be_on_its_way_is_not_reported_taken_back() -> Result<()> {
    let studio = Studio::start().await?;
    let core = &studio.core;
    saved(
        core.send_message(studio.message("sent", Default::default()))
            .await,
    );
    let record = studio.pending().await?.remove(0);
    outbox::prepare(core.journal_store(), &record, "a signed create on its way").await?;
    studio.online(Some(4)).await?;
    assert_eq!(
        core.withdraw_submission(studio.node(), "sent-session", "sent")
            .await?,
        SubmissionWithdrawal::WithdrawnUnasked
    );
    assert!(studio.pending().await?.is_empty());
    core.deliver_authored_for(studio.node()).await?;
    assert!(studio.arrived().await?.is_empty());
    studio.shutdown().await
}
