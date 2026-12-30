use super::*;
use crate::test_support::{AdmitAllProfiles, SignedHome};
use crate::{apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::node_extension::Extensions;

fn step<'a>(explanation: &'a TriggerExplanation, name: &str) -> &'a Value {
    explanation.metadata["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|step| step["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing step {name} in {}", explanation.metadata))
}

async fn apply(
    access: &gents_store::config_client::ConfigAccess,
    docs: Vec<(Collection, Value)>,
) -> Result<()> {
    let plan = DesiredStateApplyPlan::new(
        docs.into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )?;
    access
        .transact_write("test.trigger_explain.apply", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(txn, plan, &AdmitAllProfiles).await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

#[nuclei::test]
async fn explain_surfaces_last_error_and_notes_no_rewind_without_contradiction() -> Result<()> {
    let home = SignedHome::start("trigger-explain-arrivals", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
    home.node_access()
        .add_collection("type WorkItem { status: String }")
        .await?;
    apply(
        &home.user_access,
        vec![
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": "work-task",
                    "agent_did": agent.agent_did,
                    "prompt_template": "handle {{ doc.status }}",
                }),
            ),
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "work-src",
                    "source_collection": "WorkItem",
                    "event_kind": "created",
                    "filter": "{status: {_eq: \"ready\"}}",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "work-trig",
                    "task_id": "work-task",
                    "source": {
                        "kind": "event",
                        "event_source_id": "work-src",
                    },
                }),
            ),
        ],
    )
    .await?;

    let created = home
        .node_access()
        .write(
            "test.trigger_explain.create_doc",
            "mutation { create_WorkItem(input: { status: \"draft\" }) { _docID } }",
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, "WorkItem")?;

    let agent_access = home.agent_access(&agent);
    agent_access
        .transact_write("test.trigger_explain.advance_cursor_1", |txn| {
            let owner = node_did.as_str();
            Box::pin(async move {
                crate::event_consumer::advance(
                    txn,
                    owner,
                    &EventConsumer::Trigger {
                        trigger_id: "work-trig".into(),
                    },
                    "WorkItem",
                    "1",
                )
                .await
            })
        })
        .await?;

    home.node_access()
        .write(
            "test.trigger_explain.update_doc",
            &format!(
                "mutation {{ update_WorkItem(docID: \"{}\", input: {{ status: \"ready\" }}) {{ _docID }} }}",
                escape_graphql_string(&doc_id)
            ),
        )
        .await?;

    let trigger_rows = home
        .node_access()
        .execute("{ Trigger(filter: {trigger_id: {_eq: \"work-trig\"}}) { _docID } }")
        .await?;
    let trigger_doc = trigger_rows["data"]["Trigger"][0]["_docID"]
        .as_str()
        .context("trigger doc id")?
        .to_owned();
    let set_observation = |status: &'static str,
                           error: &'static str,
                           last_doc: Option<&str>,
                           fire_count: i64| {
        let node_access = home.node_access();
        let trigger_doc = trigger_doc.clone();
        let last_doc = last_doc.map(str::to_owned);
        async move {
            let doc_field = match last_doc {
                Some(doc) => format!(
                    ", last_fired_source_doc_id: \"{}\"",
                    escape_graphql_string(&doc)
                ),
                None => ", last_fired_source_doc_id: null".to_owned(),
            };
            node_access
                    .write(
                        "test.trigger_explain.set_observation",
                        &format!(
                            "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"{}\", last_error: \"{}\", fire_count: {fire_count}{doc_field} }}) {{ _docID }} }}",
                            escape_graphql_string(&trigger_doc),
                            escape_graphql_string(status),
                            escape_graphql_string(error),
                        ),
                    )
                    .await
                    .map(|_| ())
        }
    };

    set_observation("failed", "target session missing", Some("bae-other-doc"), 0).await?;
    let edited_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.edited_past_cursor", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert_eq!(
        step(&edited_explanation, "filter")["status"],
        json!("passed")
    );
    assert_eq!(
        step(&edited_explanation, "cursor")["status"],
        json!("passed")
    );
    assert_eq!(step(&edited_explanation, "fire")["status"], json!("failed"));
    assert_eq!(edited_explanation.metadata["cursor"]["arrival"], json!("1"));
    assert!(edited_explanation.metadata["cursor"]
        .get("earliest_arrival")
        .is_none());
    assert!(edited_explanation.metadata["cursor"]
        .get("latest_arrival")
        .is_none());
    assert_eq!(edited_explanation.metadata["last_status"], json!("failed"));
    assert_eq!(
        edited_explanation.metadata["last_error"],
        json!("target session missing")
    );
    assert_eq!(
        edited_explanation.metadata["last_fired_source_doc_id"],
        json!("bae-other-doc")
    );
    assert!(
        edited_explanation
            .how_to_proceed
            .contains("does not rewind the arrival cursor"),
        "expected no-rewind note in how_to_proceed, got: {}",
        edited_explanation.how_to_proceed
    );
    assert!(
        !edited_explanation
            .how_to_proceed
            .contains("retried when configuration or the document changes"),
        "must not contradict no-rewind note: {}",
        edited_explanation.how_to_proceed
    );
    let fire_detail = step(&edited_explanation, "fire")["detail"]
        .as_str()
        .unwrap_or_default();
    assert!(
        fire_detail.starts_with("no receipt for this document (separate trigger last_error on bae-other-doc: target session missing)"),
        "expected non-leading separate error attribution, got: {fire_detail}"
    );

    set_observation("failed", "session missing on this doc", Some(&doc_id), 0).await?;
    let same_doc_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.same_doc_past_cursor", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert!(
        same_doc_explanation
            .how_to_proceed
            .contains("does not rewind the arrival cursor")
            && !same_doc_explanation
                .how_to_proceed
                .contains("retried when configuration or the document changes"),
        "expected non-contradictory no-rewind advice: {}",
        same_doc_explanation.how_to_proceed
    );

    set_observation("failed", "unscoped failure", None, 0).await?;
    let unrecorded_doc_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.unrecorded_doc", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert!(
        step(&unrecorded_doc_explanation, "fire")["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("on an unrecorded document"),
        "expected unrecorded document attribution: {}",
        step(&unrecorded_doc_explanation, "fire")
    );

    set_observation(
        "fired",
        "stale error from earlier",
        Some("bae-other-doc"),
        1,
    )
    .await?;
    let stale_error_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.stale_error", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert_eq!(
        stale_error_explanation.metadata["last_error"],
        json!("stale error from earlier")
    );
    assert_eq!(
        step(&stale_error_explanation, "fire")["detail"],
        json!("no receipt for this document")
    );

    set_observation("fired", "", Some(&doc_id), 0).await?;
    let zero_count_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.fired_zero_count", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert_eq!(
        step(&zero_count_explanation, "fire")["status"],
        json!("failed"),
        "fire_count == 0 must not trigger the recorded-fire branch: {}",
        zero_count_explanation.metadata
    );

    for status in ["fired", "duplicate"] {
        set_observation(status, "", Some(&doc_id), 1).await?;
        let receipt_unavailable = home
            .user_access
            .transact_readonly("test.trigger_explain.recorded_fire_no_receipt", |txn| {
                let owner = node_did.as_str();
                let doc_id = doc_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await
                })
            })
            .await?;
        assert_eq!(
            step(&receipt_unavailable, "fire")["status"],
            json!("not_checked"),
            "{status}: {}",
            receipt_unavailable.metadata
        );
        assert!(
            step(&receipt_unavailable, "fire")["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("likely unreadable under ACP"),
            "{status}: {}",
            receipt_unavailable.metadata
        );
        assert_eq!(
            step(&receipt_unavailable, "materialization")["status"],
            json!("not_checked"),
            "{status}: {}",
            receipt_unavailable.metadata
        );
        assert_eq!(
            step(&receipt_unavailable, "request")["status"],
            json!("not_checked"),
            "{status}: {}",
            receipt_unavailable.metadata
        );
        assert!(
            receipt_unavailable.answer.contains("recorded a fire")
                && receipt_unavailable
                    .answer
                    .contains("no readable TriggerFire receipt")
                && !receipt_unavailable
                    .answer
                    .contains("no receipt for this document"),
            "{status}: unexpected answer: {}",
            receipt_unavailable.answer
        );
        assert!(
            receipt_unavailable.how_to_proceed.contains("Agent#reader")
                && receipt_unavailable
                    .how_to_proceed
                    .contains("AgentSession#reader"),
            "{status}: expected ACP grant guidance, got: {}",
            receipt_unavailable.how_to_proceed
        );
    }

    set_observation(
        "fired",
        "stale error from earlier",
        Some("bae-other-doc"),
        1,
    )
    .await?;

    let created_second = home
        .node_access()
        .write(
            "test.trigger_explain.create_second_doc",
            "mutation { create_WorkItem(input: { status: \"ready\" }) { _docID } }",
        )
        .await?;
    let doc2_id = gents_store::graphql::created_doc_id(&created_second, "WorkItem")?;
    let ahead_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.ahead_of_cursor", |txn| {
            let owner = node_did.as_str();
            let doc2_id = doc2_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc2_id)).await },
            )
        })
        .await?;
    assert_eq!(
        step(&ahead_explanation, "filter")["status"],
        json!("passed")
    );
    assert_eq!(
        step(&ahead_explanation, "cursor")["status"],
        json!("failed"),
        "explanation metadata: {}",
        ahead_explanation.metadata
    );
    assert!(
        ahead_explanation.answer.starts_with("cursor:"),
        "expected cursor failure before fire, got: {}",
        ahead_explanation.answer
    );
    assert_eq!(ahead_explanation.metadata["cursor"]["arrival"], json!("2"));
    assert_eq!(
        ahead_explanation.metadata["cursor"]["journal_head"],
        json!("2")
    );

    set_observation("fired", "", Some(&doc2_id), 2).await?;
    let lagging_cursor_fired = home
        .user_access
        .transact_readonly("test.trigger_explain.lagging_cursor_recorded_fire", |txn| {
            let owner = node_did.as_str();
            let doc2_id = doc2_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc2_id)).await },
            )
        })
        .await?;
    assert_eq!(
        step(&lagging_cursor_fired, "cursor")["status"],
        json!("not_checked"),
        "{}",
        lagging_cursor_fired.metadata
    );
    assert!(
        step(&lagging_cursor_fired, "cursor")["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("checkpoint advancement is pending"),
        "{}",
        lagging_cursor_fired.metadata
    );
    assert!(
        lagging_cursor_fired.answer.contains("recorded a fire")
            && !lagging_cursor_fired.answer.starts_with("cursor:"),
        "recorded fire must not be masked by lagging checkpoint: {}",
        lagging_cursor_fired.answer
    );
    set_observation(
        "fired",
        "stale error from earlier",
        Some("bae-other-doc"),
        1,
    )
    .await?;

    agent_access
        .transact_write("test.trigger_explain.advance_cursor_2", |txn| {
            let owner = node_did.as_str();
            Box::pin(async move {
                crate::event_consumer::advance(
                    txn,
                    owner,
                    &EventConsumer::Trigger {
                        trigger_id: "work-trig".into(),
                    },
                    "WorkItem",
                    "2",
                )
                .await
            })
        })
        .await?;
    let past_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.at_arrival", |txn| {
            let owner = node_did.as_str();
            let doc2_id = doc2_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "work-trig", Some(doc2_id)).await },
            )
        })
        .await?;
    assert_eq!(step(&past_explanation, "filter")["status"], json!("passed"));
    assert_eq!(step(&past_explanation, "cursor")["status"], json!("passed"));
    assert_eq!(step(&past_explanation, "fire")["status"], json!("failed"));
    assert!(
        past_explanation
            .how_to_proceed
            .contains("does not rewind the arrival cursor"),
        "expected no-rewind note in how_to_proceed, got: {}",
        past_explanation.how_to_proceed
    );

    home.store.node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn explain_records_broken_filter_as_structured_failure() -> Result<()> {
    let home = SignedHome::start("trigger-explain-broken-filter", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
    home.node_access()
        .add_collection("type Ticket { title: String }")
        .await?;
    apply(
        &home.user_access,
        vec![
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": "ticket-task",
                    "agent_did": agent.agent_did,
                    "prompt_template": "handle {{ doc.title }}",
                }),
            ),
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "bad-field-src",
                    "source_collection": "Ticket",
                    "event_kind": "created",
                    "filter": "{title: {_eq: \"open\"}}",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "bad-field-trig",
                    "task_id": "ticket-task",
                    "source": {
                        "kind": "event",
                        "event_source_id": "bad-field-src",
                    },
                }),
            ),
        ],
    )
    .await?;
    let src_rows = home
        .user_access
        .execute("{ EventSource(filter: {event_source_id: {_eq: \"bad-field-src\"}}) { _docID } }")
        .await?;
    let src_doc = src_rows["data"]["EventSource"][0]["_docID"]
        .as_str()
        .context("source doc id")?
        .to_owned();
    let update_filter = |filter: &'static str| {
        let user_access = home.user_access.clone();
        let src_doc = src_doc.clone();
        async move {
            let escaped = escape_graphql_string(&src_doc);
            let mutation = format!(
                r#"mutation($input: EventSourceMutationInputArg!) {{ update_EventSource(filter: {{_docID: {{_eq: "{escaped}"}}}}, input: $input) {{ _docID }} }}"#
            );
            user_access
                .transact_write("test.trigger_explain.update_filter", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move {
                        txn.execute_client_signed_update(
                            mutation,
                            &json!({ "input": { "filter": filter } }),
                            gents_protocol::schemas::EVENT_SOURCE,
                        )
                        .await
                        .map(|_| ())
                    })
                })
                .await
        }
    };
    update_filter("{unknown_column: {_eq: \"open\"}}").await?;
    let created = home
        .node_access()
        .write(
            "test.trigger_explain.create_ticket",
            "mutation { create_Ticket(input: { title: \"hello\" }) { _docID } }",
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, "Ticket")?;

    let explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.broken_field_filter", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(async move {
                explain_trigger_in_txn(txn, owner, "bad-field-trig", Some(doc_id)).await
            })
        })
        .await?;
    assert_eq!(
        step(&explanation, "source_document")["status"],
        json!("passed")
    );
    assert_eq!(step(&explanation, "filter")["status"], json!("failed"));
    assert!(
        explanation.answer.starts_with("filter:"),
        "expected structured filter failure, got: {}",
        explanation.answer
    );
    assert!(
        explanation.how_to_proceed.contains("event-source update"),
        "expected repair advice in how_to_proceed, got: {}",
        explanation.how_to_proceed
    );

    update_filter("{broken syntax").await?;
    let syntax_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.broken_syntax_filter", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(async move {
                explain_trigger_in_txn(txn, owner, "bad-field-trig", Some(doc_id)).await
            })
        })
        .await?;
    assert_eq!(
        step(&syntax_explanation, "filter")["status"],
        json!("failed")
    );
    assert!(
        syntax_explanation.answer.starts_with("filter:"),
        "expected structured syntax filter failure, got: {}",
        syntax_explanation.answer
    );

    home.store.node.shutdown().await?;
    Ok(())
}

/// The request a receipt names is the one filed in the receipt's session.
#[nuclei::test]
async fn explain_follows_the_request_filed_in_the_receipts_session() -> Result<()> {
    let home = SignedHome::start("trigger-explain-request", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
    home.node_access()
        .add_collection("type Parcel { title: String }")
        .await?;
    apply(
        &home.user_access,
        vec![
            (
                Collection::Task,
                json!({
                    "node_did": node_did, "task_id": "parcel-task",
                    "agent_did": agent.agent_did, "prompt_template": "handle {{ doc.title }}",
                }),
            ),
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did, "event_source_id": "parcel-src",
                    "source_collection": "Parcel", "event_kind": "created",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did, "trigger_id": "parcel-trig", "task_id": "parcel-task",
                    "source": { "kind": "event", "event_source_id": "parcel-src" },
                }),
            ),
        ],
    )
    .await?;
    let created = home
        .node_access()
        .write(
            "test.trigger_explain.create_parcel",
            "mutation { create_Parcel(input: { title: \"hello\" }) { _docID } }",
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, "Parcel")?;
    let identity = FireIdentity {
        owner_did: node_did.clone(),
        trigger_id: "parcel-trig".into(),
        source_collection: "Parcel".into(),
        source_doc_id: doc_id.clone(),
    };
    let access = &home.user_access;
    let (worker, node) = (agent.agent_did.as_str(), node_did.as_str());
    let file = |collection: &'static str, schema: &'static str, filed: &'static str, row: Value| async move {
        let mut parent = row.clone();
        parent["session_id"] = filed.into();
        parent["node_did"] = node.into();
        parent["agent_did"] = worker.into();
        let parent = gents_store::test_support::filed_input_as(access, collection, parent).await;
        let mut row = row;
        row["_filed_underID"] = parent["_filed_underID"].clone();
        access
            .transact_write("test.trigger_explain.file", |txn| {
                let input = json!({ "input": &row });
                Box::pin(async move {
                    txn.execute_client_signed_create(
                        &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                        &input,
                        schema,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
    };
    let request = |state: &str| {
        json!({
            "purpose": "normal", "node_did": node_did, "agent_did": agent.agent_did,
            "session_id": "fired", "request_id": "fired-request", "content": "hello",
            "retry_key": state, "lifecycle_state": state, "created_at": "2026-01-01T00:00:00Z",
        })
    };
    file(
        "TriggerFire",
        gents_protocol::schemas::TRIGGER_FIRE,
        "fired",
        json!({
            "fire_key": identity.fire_key(), "owner_did": node_did,
            "trigger_id": identity.trigger_id, "source_collection": "Parcel",
            "source_doc_id": doc_id, "task_id": "parcel-task", "request_id": "fired-request",
            "session_id": "fired", "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await?;
    let explain = || async {
        access
            .transact_readonly("test.trigger_explain.request", |txn| {
                let (owner, doc_id) = (node_did.as_str(), doc_id.as_str());
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "parcel-trig", Some(doc_id)).await
                })
            })
            .await
    };

    let schema = gents_protocol::schemas::AGENT_REQUEST;
    let mut names_another_node = request("interrupted");
    names_another_node["node_did"] = "did:key:elsewhere".into();
    for (session, row) in [
        ("elsewhere", request("failed")),
        ("fired", names_another_node),
    ] {
        file("AgentRequest", schema, session, row).await?;
        let missing = explain().await?;
        assert_eq!(
            step(&missing, "request")["detail"],
            "request fired-request is missing"
        );
    }
    file("AgentRequest", schema, "fired", request("completed")).await?;
    let found = explain().await?;
    assert_eq!(step(&found, "request")["status"], json!("passed"));
    assert_eq!(
        step(&found, "request")["detail"],
        "request fired-request is completed"
    );
    home.store.node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn explain_reports_command_task_fire_without_blaming_acp() -> Result<()> {
    let home = SignedHome::start("trigger-explain-command-task", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
    home.node_access()
        .add_collection("type JobInput { label: String }")
        .await?;
    apply(
        &home.user_access,
        vec![
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": "cmd-task",
                    "agent_did": "",
                    "command": {
                        "argv": ["echo", "ok"]
                    }
                }),
            ),
            (
                Collection::Schedule,
                json!({
                    "node_did": node_did,
                    "schedule_id": "cmd-sched",
                    "cadence": {
                        "kind": "interval",
                        "interval_secs": 60
                    }
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "cmd-sched-trig",
                    "task_id": "cmd-task",
                    "source": {
                        "kind": "schedule",
                        "schedule_id": "cmd-sched",
                    },
                }),
            ),
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": "cmd-event-task",
                    "agent_did": agent.agent_did,
                    "prompt_template": "handle {{ doc.label }}",
                }),
            ),
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "cmd-src",
                    "source_collection": "JobInput",
                    "event_kind": "created",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "cmd-trig",
                    "task_id": "cmd-event-task",
                    "source": {
                        "kind": "event",
                        "event_source_id": "cmd-src",
                    },
                }),
            ),
        ],
    )
    .await?;
    let sched_trigger_rows = home
        .node_access()
        .execute("{ Trigger(filter: {trigger_id: {_eq: \"cmd-sched-trig\"}}) { _docID } }")
        .await?;
    let sched_trigger_doc = sched_trigger_rows["data"]["Trigger"][0]["_docID"]
        .as_str()
        .context("schedule trigger doc id")?;
    home.node_access()
        .write(
            "test.trigger_explain.cmd_sched_empty_status",
            &format!(
                "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"\", fire_count: 0 }}) {{ _docID }} }}",
                escape_graphql_string(sched_trigger_doc),
            ),
        )
        .await?;
    let never_fired_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.cmd_sched_never_fired", |txn| {
            let owner = node_did.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "cmd-sched-trig", None).await },
            )
        })
        .await?;
    assert_eq!(
        step(&never_fired_explanation, "materialization")["status"],
        json!("not_checked"),
        "{}",
        never_fired_explanation.metadata
    );
    assert!(
        never_fired_explanation
            .answer
            .contains("is healthy (command task); last status none"),
        "{}",
        never_fired_explanation.answer
    );
    home.node_access()
        .write(
            "test.trigger_explain.cmd_sched_observation",
            &format!(
                "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"fired\", fire_count: 1 }}) {{ _docID }} }}",
                escape_graphql_string(sched_trigger_doc),
            ),
        )
        .await?;
    let sched_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.cmd_sched_explain", |txn| {
            let owner = node_did.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "cmd-sched-trig", None).await },
            )
        })
        .await?;
    assert_eq!(step(&sched_explanation, "task")["status"], json!("passed"));
    assert_eq!(
        step(&sched_explanation, "request")["status"],
        json!("not_checked")
    );
    assert!(
        step(&sched_explanation, "request")["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("command tasks"),
        "{}",
        sched_explanation.metadata
    );
    assert!(
        sched_explanation.answer.contains("command task")
            && sched_explanation.answer.contains("fired")
            && !sched_explanation.answer.contains("ACP")
            && !sched_explanation.answer.contains("Pass a source document"),
        "{}",
        sched_explanation.answer
    );
    assert!(
        sched_explanation.how_to_proceed.contains("last_run")
            && !sched_explanation.how_to_proceed.contains("CommandTaskRun")
            && !sched_explanation
                .how_to_proceed
                .contains("request and session IDs")
            && !sched_explanation
                .how_to_proceed
                .contains("AgentSession#reader"),
        "{}",
        sched_explanation.how_to_proceed
    );

    home.node_access()
        .write(
            "test.trigger_explain.cmd_sched_error",
            &format!(
                "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"error\", last_error: \"host bash write access required\", fire_count: 1 }}) {{ _docID }} }}",
                escape_graphql_string(sched_trigger_doc),
            ),
        )
        .await?;
    let sched_error_explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.cmd_sched_error_explain", |txn| {
            let owner = node_did.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "cmd-sched-trig", None).await },
            )
        })
        .await?;
    assert_eq!(
        step(&sched_error_explanation, "materialization")["status"],
        json!("failed"),
        "{}",
        sched_error_explanation.metadata
    );
    assert!(
        sched_error_explanation
            .answer
            .contains("host bash write access required")
            && !sched_error_explanation.answer.contains("is healthy"),
        "rejected scheduled command trigger must report error, got: {}",
        sched_error_explanation.answer
    );
    assert!(
        sched_error_explanation
            .how_to_proceed
            .contains("Resolve the reported error"),
        "{}",
        sched_error_explanation.how_to_proceed
    );

    let event_task_rows = home
        .user_access
        .execute("{ Task(filter: {task_id: {_eq: \"cmd-event-task\"}}) { _docID } }")
        .await?;
    let event_task_doc = event_task_rows["data"]["Task"][0]["_docID"]
        .as_str()
        .context("event task doc id")?
        .to_owned();
    home.user_access
        .transact_write("test.trigger_explain.convert_task_to_command", |txn| {
            let mutation = format!(
                r#"mutation($input: TaskMutationInputArg!) {{ update_Task(filter: {{_docID: {{_eq: "{}"}}}}, input: $input) {{ _docID }} }}"#,
                escape_graphql_string(&event_task_doc),
            );
            Box::pin(async move {
                txn.execute_client_signed_update(
                    &mutation,
                    &json!({ "input": { "command": { "argv": ["echo", "ok"] } } }),
                    gents_protocol::schemas::TASK,
                )
                .await
                .map(|_| ())
            })
        })
        .await?;

    let created = home
        .node_access()
        .write(
            "test.trigger_explain.create_job_input",
            "mutation { create_JobInput(input: { label: \"run\" }) { _docID } }",
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, "JobInput")?;
    let agent_access = home.agent_access(&agent);
    agent_access
        .transact_write("test.trigger_explain.cmd_cursor", |txn| {
            let owner = node_did.as_str();
            Box::pin(async move {
                crate::event_consumer::advance(
                    txn,
                    owner,
                    &EventConsumer::Trigger {
                        trigger_id: "cmd-trig".into(),
                    },
                    "JobInput",
                    "1",
                )
                .await
            })
        })
        .await?;
    let event_trigger_rows = home
        .node_access()
        .execute("{ Trigger(filter: {trigger_id: {_eq: \"cmd-trig\"}}) { _docID } }")
        .await?;
    let event_trigger_doc = event_trigger_rows["data"]["Trigger"][0]["_docID"]
        .as_str()
        .context("event trigger doc id")?;
    home.node_access()
        .write(
            "test.trigger_explain.cmd_event_observation",
            &format!(
                "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"fired\", fire_count: 1, last_fired_source_doc_id: \"{}\" }}) {{ _docID }} }}",
                escape_graphql_string(event_trigger_doc),
                escape_graphql_string(&doc_id),
            ),
        )
        .await?;

    let explanation = home
        .user_access
        .transact_readonly("test.trigger_explain.cmd_explain", |txn| {
            let owner = node_did.as_str();
            let doc_id = doc_id.as_str();
            Box::pin(
                async move { explain_trigger_in_txn(txn, owner, "cmd-trig", Some(doc_id)).await },
            )
        })
        .await?;
    assert_eq!(step(&explanation, "task")["status"], json!("failed"));
    assert_eq!(step(&explanation, "fire")["status"], json!("failed"));
    assert_eq!(
        step(&explanation, "materialization")["status"],
        json!("not_checked")
    );
    assert_eq!(
        step(&explanation, "request")["status"],
        json!("not_checked")
    );
    assert!(
        explanation.answer.starts_with("task:")
            && explanation.answer.contains("not an event Trigger")
            && !explanation.answer.contains("ACP")
            && !explanation.how_to_proceed.contains("AgentSession#reader"),
        "event-triggered command task must be rejected, got: {} | {}",
        explanation.answer,
        explanation.how_to_proceed
    );

    home.store.node.shutdown().await?;
    Ok(())
}
