use std::sync::Arc;

use gents_documents::PluginToolRef;
use gents_loop::tool::ToolDyn;
use gents_pack::plugin::store;
use gents_pack::plugin::test_fixtures::{asking_plugin_wat, installed_echo, installed_plugin};
use gents_plugin_exec::executor::PluginExecutor;
use gents_plugin_exec::tool::PluginTool;

fn tool_ref(digest: Option<&str>) -> PluginToolRef {
    PluginToolRef {
        tool_calls: false,
        plugin: "team/plugin".into(),
        digest: digest.map(str::to_owned),
        input_fields: Vec::new(),
        job: None,
    }
}

mod tool_writes {
    use std::collections::BTreeMap;

    use gents_protocol::job::{PluginDataDeclaration, StampedField};
    use serde_json::{json, Value};

    use super::*;
    use crate::call::lifecycle::admission_fixture::{
        published_admission, PublishedAdmissionOptions,
    };
    use gents_store::config_client::ConfigAccess;

    const NODE: &str = "did:key:z6Mknode";

    fn grant(
        collections: &[&str],
        stamped: &[(&str, StampedField)],
        fields: &[(&str, &[&str])],
    ) -> (PluginDataDeclaration, BTreeMap<String, Vec<String>>) {
        (
            PluginDataDeclaration {
                collections: collections.iter().map(|c| (*c).to_owned()).collect(),
                ops: vec!["insert".to_owned()],
                stamped: stamped
                    .iter()
                    .map(|(field, stamp)| ((*field).to_owned(), *stamp))
                    .collect(),
            },
            fields
                .iter()
                .map(|(collection, names)| {
                    (
                        (*collection).to_owned(),
                        names.iter().map(|n| (*n).to_owned()).collect(),
                    )
                })
                .collect(),
        )
    }

    fn insert(collection: &str, body: &str) -> Value {
        json!({"op": "insert", "collection": collection, "fields": {"body": body}})
    }

    struct Finished {
        node: Arc<defra_node::Node>,
        path: std::path::PathBuf,
        tool_row: Value,
        result: Result<String, String>,
    }

    impl Finished {
        async fn bodies(&self, collection: &str) -> Vec<String> {
            let rows = ConfigAccess::local(self.node.clone())
                .execute(&format!("{{ {collection} {{ body }} }}"))
                .await
                .unwrap();
            rows["data"][collection]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["body"].as_str().unwrap().to_owned())
                .collect()
        }

        async fn finish(self) {
            self.node.shutdown().await.expect("node shutdown");
            std::fs::remove_dir_all(self.path).unwrap();
        }
    }

    /// Runs the echo plugin, which returns `output` as its result, as the model
    /// tool of one admitted tool call, then terminalizes that call with the
    /// result the tool returned.
    async fn run(
        name: &str,
        data: Option<(PluginDataDeclaration, BTreeMap<String, Vec<String>>)>,
        output: Value,
    ) -> Finished {
        run_with_terminal(name, data, output, false).await
    }

    /// `transient_terminal` makes the first terminal transaction fail with a
    /// conflict the transaction owner replays.
    async fn run_with_terminal(
        name: &str,
        data: Option<(PluginDataDeclaration, BTreeMap<String, Vec<String>>)>,
        output: Value,
        transient_terminal: bool,
    ) -> Finished {
        let admission = published_admission(PublishedAdmissionOptions {
            name: name.to_owned(),
            ..Default::default()
        })
        .await
        .expect("publish canonical native tool admission");
        let (node, path, mut call) = (admission.node, admission.path, admission.tool);
        node.add_collection(
            "type Stamped { body: String job_row_doc_id: String } type Plain { body: String }",
        )
        .await
        .unwrap();
        let (home, mut record) = installed_echo();
        if let Some((declaration, fields)) = data {
            record.declaration.data = Some(declaration);
            record.data_collection_fields = fields;
        }
        store::write_record(home.path(), &record).unwrap();
        let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
        let node_did = node.node_identity_did().unwrap();
        // Plugin writes commit in the admitted call's own terminal transaction,
        // so the data actor must be that call's Agent, not a fresh binding.
        let agent_did = call.actor().as_str().to_owned();
        let tool = PluginTool::resolve(executor, &tool_ref(Some(&record.digest)), None)
            .unwrap()
            .with_agent_data(node.clone(), node_did, Some(agent_did.as_str()))
            .unwrap();
        let doc_id = call.doc_id().unwrap().to_owned();
        let registry = gents_loop::live_output::LiveToolOutputRegistry::default();
        let writer = registry.writer_for(doc_id.clone()).await;
        writer
            .record_deferred_writes(gents_loop::live_output::DeferredToolWrites::new(
                "independent host observation",
            ))
            .await
            .unwrap();
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: Some(
                gents_loop::tool_call_lifecycle::runtime::ToolRequestIdentity::new(
                    None,
                    Some(NODE.into()),
                    None,
                    None,
                ),
            ),
            live_output: Some(writer),
            session_id: Some(format!("session-{name}")),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();

        let dispatched = tool
            .call_with_receipt(output.to_string(), &scope_call)
            .await;
        if let Some(writes) = dispatched.deferred_writes {
            registry
                .writer_for(doc_id.clone())
                .await
                .record_deferred_writes(writes)
                .await
                .unwrap();
        }
        let result = dispatched.result.map_err(|error| error.to_string());
        let pending = registry.deferred_writes(&doc_id).await.unwrap();
        assert_eq!(
            pending.downcast_ref::<&'static str>(),
            Some(&"independent host observation"),
        );
        call.stage_deferred_writes(Some(pending));
        if transient_terminal {
            crate::call::lifecycle::delivery::fail_next_terminal_for_test(&doc_id);
        }
        match &result {
            Ok(text) => call.complete(text).await.unwrap(),
            Err(text) => call
                .fail(
                    text,
                    gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
                )
                .await
                .unwrap(),
        }
        assert!(
            !transient_terminal
                || !crate::call::lifecycle::delivery::terminal_failure_pending_for_test(&doc_id),
            "the first terminal transaction must have failed before the replay"
        );
        // AgentToolCall rows are owned by the Agent; the node identity cannot read them.
        let tool_row = call
            .access()
            .unwrap()
            .execute(&format!(
                r#"{{ AgentToolCall(docID: "{doc_id}") {{ lifecycle_state }} }}"#
            ))
            .await
            .unwrap()["data"]["AgentToolCall"][0]
            .clone();
        Finished {
            node,
            path,
            tool_row,
            result,
        }
    }

    #[nuclei::test]
    async fn data_plugin_tool_writes_commit_with_its_tool_row() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run(
            "tool-writes-commit",
            Some(data),
            json!({"response": "ok", "writes": [insert("Plain", "x")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert_eq!(done.bodies("Plain").await, ["x"]);
        let text = done.result.as_ref().unwrap();
        assert!(text.contains("\"response\":\"ok\""), "{text}");
        assert!(
            !text.contains("\"writes\""),
            "the model sees the output, not the writes: {text}"
        );
        done.finish().await;
    }

    #[nuclei::test]
    async fn replayed_terminal_commits_the_writes_that_travel_with_the_call_once() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run_with_terminal(
            "tool-writes-replay",
            Some(data),
            json!({"response": "ok", "writes": [insert("Plain", "x")]}),
            true,
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert_eq!(done.bodies("Plain").await, ["x"]);
        done.finish().await;
    }

    #[nuclei::test]
    async fn refused_plugin_tool_write_fails_the_tool_and_commits_no_document() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run(
            "tool-writes-refused",
            Some(data),
            json!({"writes": [insert("Plain", "x"), insert("Elsewhere", "y")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "failed");
        assert!(done.bodies("Plain").await.is_empty());
        done.finish().await;
    }

    #[nuclei::test]
    async fn non_job_stamp_context_refuses_job_only_stamps() {
        let data = grant(
            &["Stamped"],
            &[("job_row_doc_id", StampedField::JobRowDocId)],
            &[("Stamped", &["body", "job_row_doc_id"])],
        );
        let done = run(
            "tool-writes-job-stamp",
            Some(data),
            json!({"writes": [insert("Stamped", "x")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "failed");
        assert!(done.bodies("Stamped").await.is_empty());
        done.finish().await;
    }

    #[nuclei::test]
    async fn plugin_without_data_is_unaffected() {
        let output = json!({"writes": [insert("Plain", "x")]});
        let done = run("tool-writes-no-data", None, output.clone()).await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert!(done.bodies("Plain").await.is_empty());
        let text: Value = serde_json::from_str(done.result.as_ref().unwrap()).unwrap();
        assert_eq!(text["writes"], output["writes"]);
        done.finish().await;
    }

    #[nuclei::test]
    async fn stamp_scoped_to_written_collection() {
        let data = || {
            grant(
                &["Stamped", "Plain"],
                &[("job_row_doc_id", StampedField::JobRowDocId)],
                &[
                    ("Stamped", &["body", "job_row_doc_id"]),
                    ("Plain", &["body"]),
                ],
            )
        };
        let plain = run(
            "tool-writes-scope-plain",
            Some(data()),
            json!({"writes": [insert("Plain", "x")]}),
        )
        .await;
        assert_eq!(plain.tool_row["lifecycle_state"], "completed");
        assert_eq!(plain.bodies("Plain").await, ["x"]);
        plain.finish().await;
        let stamped = run(
            "tool-writes-scope-stamped",
            Some(data()),
            json!({"writes": [insert("Stamped", "x")]}),
        )
        .await;
        assert_eq!(stamped.tool_row["lifecycle_state"], "failed");
        stamped.finish().await;
    }

    async fn run_config_tool_call(name: &str, home: &tempfile::TempDir, args: Value) -> Finished {
        let admission = published_admission(PublishedAdmissionOptions {
            name: name.to_owned(),
            real_identity: true,
            ..Default::default()
        })
        .await
        .expect("publish canonical native tool admission");
        let (node, path, mut call) = (admission.node, admission.path, admission.tool);
        node.add_collection("type Plain { body: String }")
            .await
            .unwrap();
        let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
        let node_did = admission.node_did;
        let agent_did = call.actor().as_str().to_owned();
        let agent_query = {
            use gents_protocol::document_query::{
                fields::agent as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::new()
                    .field(fields::AGENT_DID)
                    .field(fields::CREATION_NONCE),
            )
            .filter(Filter::eq(fields::AGENT_DID, &agent_did))
            .limit(2)
            .render()
        };
        let agent_rows = admission.client.read(&agent_query).await.unwrap();
        let [agent_row] = agent_rows["data"]["Agent"].as_array().unwrap().as_slice() else {
            panic!("expected one held Agent binding");
        };
        let agent_identity = gents_store::identity::resolve_agent_identity(
            admission.runtime.as_ref(),
            &gents_protocol::agent_identity::AgentIdentityBinding {
                agent_did: agent_row["agent_did"].as_str().unwrap().to_owned(),
                creation_nonce: agent_row["creation_nonce"].as_str().unwrap().to_owned(),
            },
        )
        .unwrap();
        admission
            .client
            .transact_write("test.grant_selected_self_config", |txn| {
                let owner = node_did.clone();
                let agent = agent_did.clone();
                Box::pin(async move {
                    gents_documents::grant_selected_self_configuration(txn, &owner, &agent).await
                })
            })
            .await
            .unwrap();
        let config = gents_tools::surface::SelfConfigToolConfig {
            enabled: true,
            agent_did,
            categories: std::collections::BTreeSet::from([
                "tools".to_owned(),
                "profile".to_owned(),
            ]),
            ..Default::default()
        };
        let tool = gents_tools::builtin::self_config::build_runtime_self_config_tools(
            Arc::default(),
            node.clone(),
            agent_identity,
            admission.runtime,
            &config,
            executor,
            Arc::new(gents_session::task_run::NoTaskRunService),
        )
        .await
        .unwrap()
        .into_iter()
        .find(|tool| tool.name() == gents_protocol::tool_names::CONFIG_TOOL_NAME)
        .unwrap();
        let doc_id = call.doc_id().unwrap().to_owned();
        let registry = gents_loop::live_output::LiveToolOutputRegistry::default();
        let writer = registry.writer_for(doc_id.clone()).await;
        writer
            .record_deferred_writes(gents_loop::live_output::DeferredToolWrites::new(
                "independent host observation",
            ))
            .await
            .unwrap();
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: Some(
                gents_loop::tool_call_lifecycle::runtime::ToolRequestIdentity::new(
                    None,
                    Some(NODE.into()),
                    None,
                    None,
                ),
            ),
            live_output: Some(writer),
            session_id: Some(format!("session-{name}")),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        let outcome = gents_loop::tool_call_lifecycle::runtime::call_tool_managed(
            tool.as_ref(),
            args.to_string(),
            &scope_call,
        )
        .await;
        let pending = registry.deferred_writes(&doc_id).await.unwrap();
        assert_eq!(
            pending.downcast_ref::<&'static str>(),
            Some(&"independent host observation"),
        );
        call.stage_plugin_receipt(registry.plugin_receipt(&doc_id).await);
        call.stage_deferred_writes(Some(pending));
        let result = match outcome {
            gents_loop::tool_call_lifecycle::ToolOutcome::Completed(text) => {
                call.complete(&text).await.unwrap();
                Ok(text)
            }
            gents_loop::tool_call_lifecycle::ToolOutcome::Failed { text, class, .. } => {
                call.fail(&text, class).await.unwrap();
                Err(text)
            }
            other => panic!("unexpected tool outcome: {other:?}"),
        };
        let tool_query = {
            use gents_protocol::document_query::{
                fields::agent_tool_call as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::new()
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::PLUGIN_EXECUTION_RECEIPT),
            )
            .filter(Filter::eq(fields::DOC_ID, &doc_id))
            .limit(2)
            .render()
        };
        let tool_row = call.access().unwrap().read(&tool_query).await.unwrap()["data"]
            ["AgentToolCall"][0]
            .clone();
        Finished {
            node,
            path,
            tool_row,
            result,
        }
    }

    async fn run_via_config_plugin_run(
        name: &str,
        home: &tempfile::TempDir,
        record: &store::InstalledPlugin,
        input: Value,
    ) -> Finished {
        let coordinate = format!("{}/{}", record.namespace, record.name);
        run_config_tool_call(
            name,
            home,
            json!({"argv": ["plugin", "run", coordinate], "options": {"input": input}}),
        )
        .await
    }

    #[nuclei::test]
    async fn config_plugin_run_persists_receipt_and_deferred_writes() {
        let (home, mut record) = installed_echo();
        let (declaration, fields) = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        record.declaration.data = Some(declaration);
        record.data_collection_fields = fields;
        store::write_record(home.path(), &record).unwrap();

        let done = run_via_config_plugin_run(
            "config-plugin-run-receipt-success",
            &home,
            &record,
            json!({"response": "ok", "writes": [insert("Plain", "via-config-run")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert_eq!(done.bodies("Plain").await, ["via-config-run"]);
        let text = done.result.as_ref().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["output"]["response"], json!("ok"));
        assert!(payload["output"].get("writes").is_none());
        let receipt: gents_protocol::plugin::PluginExecutionReceipt =
            serde_json::from_value(done.tool_row["plugin_execution_receipt"].clone()).unwrap();
        assert_eq!(
            receipt.coordinate,
            format!("{}/{}", record.namespace, record.name)
        );
        assert_eq!(receipt.artifact_digest, record.digest);
        assert_eq!(
            receipt.verdict,
            gents_protocol::plugin::PluginExecutionVerdict::Success
        );
        assert!(receipt.input_digest.starts_with("sha256:"));
        assert!(receipt.output_digest.is_some());
        done.finish().await;
    }

    #[nuclei::test]
    async fn config_plugin_run_persists_receipt_on_plugin_failure_and_unserved_request() {
        let (trap_home, trap_record) = installed_plugin(
            r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
            None,
        );
        let trapped = run_via_config_plugin_run(
            "config-plugin-run-receipt-trap",
            &trap_home,
            &trap_record,
            json!({}),
        )
        .await;
        assert_eq!(trapped.tool_row["lifecycle_state"], "failed");
        assert!(trapped.result.is_err());
        let trap_receipt: gents_protocol::plugin::PluginExecutionReceipt =
            serde_json::from_value(trapped.tool_row["plugin_execution_receipt"].clone()).unwrap();
        assert_eq!(
            trap_receipt.coordinate,
            format!("{}/{}", trap_record.namespace, trap_record.name)
        );
        assert_eq!(trap_receipt.artifact_digest, trap_record.digest);
        assert_eq!(
            trap_receipt.verdict,
            gents_protocol::plugin::PluginExecutionVerdict::Failed
        );
        assert_eq!(trap_receipt.output_digest, None);
        trapped.finish().await;

        let (echo_home, echo_record) = installed_echo();
        let unserved = run_via_config_plugin_run(
            "config-plugin-run-receipt-unserved",
            &echo_home,
            &echo_record,
            json!({"job_calls": {"requests": [{"id": "a", "child_output": {"slots": ["s"], "offset": 0, "limit": 1}}]}}),
        )
        .await;
        assert_eq!(unserved.tool_row["lifecycle_state"], "failed");
        assert!(unserved.result.is_err());
        let unserved_receipt: gents_protocol::plugin::PluginExecutionReceipt =
            serde_json::from_value(unserved.tool_row["plugin_execution_receipt"].clone()).unwrap();
        assert_eq!(
            unserved_receipt.coordinate,
            format!("{}/{}", echo_record.namespace, echo_record.name)
        );
        assert_eq!(unserved_receipt.artifact_digest, echo_record.digest);
        assert_eq!(
            unserved_receipt.verdict,
            gents_protocol::plugin::PluginExecutionVerdict::ExecutionError
        );
        assert_eq!(unserved_receipt.output_digest, None);
        unserved.finish().await;
    }

    #[nuclei::test]
    async fn config_batch_rejects_plugin_run_before_any_operation_runs() {
        let (home, mut record) = installed_echo();
        let (declaration, fields) = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        record.declaration.data = Some(declaration);
        record.data_collection_fields = fields;
        store::write_record(home.path(), &record).unwrap();
        let coordinate = format!("{}/{}", record.namespace, record.name);

        let mixed = run_config_tool_call(
            "config-batch-rejects-plugin-run-mixed",
            &home,
            json!({
                "argv": ["batch"],
                "options": {
                    "operations": [
                        {
                            "argv": ["sampling", "create", "should-not-exist"],
                            "set": {"temperature": 1}
                        },
                        {
                            "argv": ["plugin", "run", coordinate],
                            "options": {"input": {"writes": [insert("Plain", "should-not-run")]}}
                        }
                    ]
                }
            }),
        )
        .await;
        assert_eq!(mixed.tool_row["lifecycle_state"], "failed");
        assert!(mixed.tool_row["plugin_execution_receipt"].is_null());
        assert!(mixed.bodies("Plain").await.is_empty());
        let sampling_query = {
            use gents_protocol::document_query::{
                fields::inference_sampling as fields, Filter, Query, Selection,
            };
            Query::select(Selection::new().field(fields::SAMPLING_ID))
                .filter(Filter::eq(fields::SAMPLING_ID, "should-not-exist"))
                .limit(2)
                .render()
        };
        let sampling_rows = ConfigAccess::local(mixed.node.clone())
            .read(&sampling_query)
            .await
            .unwrap();
        assert_eq!(
            sampling_rows["data"]["InferenceSampling"]
                .as_array()
                .unwrap()
                .len(),
            0,
            "{sampling_rows}"
        );
        let mixed_err: Value = serde_json::from_str(mixed.result.as_ref().unwrap_err()).unwrap();
        let mixed_message = mixed_err["error"].as_str().unwrap();
        assert!(
            mixed_message.contains("batch item 1")
                && mixed_message.contains("plugin run cannot be batched")
                && mixed_message.contains("no operations ran"),
            "{mixed_err}"
        );
        assert!(
            mixed_err.get("batch").is_none_or(Value::is_null),
            "{mixed_err}"
        );
        mixed.finish().await;

        let control = run_config_tool_call(
            "config-batch-control-sampling-create",
            &home,
            json!({
                "argv": ["batch"],
                "options": {
                    "operations": [
                        {
                            "argv": ["sampling", "create", "admitted-item"],
                            "set": {"temperature": 1}
                        }
                    ]
                }
            }),
        )
        .await;
        assert_eq!(control.tool_row["lifecycle_state"], "completed");
        assert!(control.result.is_ok(), "{:?}", control.result);
        let control_query = {
            use gents_protocol::document_query::{
                fields::inference_sampling as fields, Filter, Query, Selection,
            };
            Query::select(Selection::new().field(fields::SAMPLING_ID))
                .filter(Filter::eq(fields::SAMPLING_ID, "admitted-item"))
                .limit(2)
                .render()
        };
        let control_rows = ConfigAccess::local(control.node.clone())
            .read(&control_query)
            .await
            .unwrap();
        assert_eq!(
            control_rows["data"]["InferenceSampling"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "{control_rows}"
        );
        control.finish().await;

        let pair = run_config_tool_call(
            "config-batch-rejects-plugin-run-pair",
            &home,
            json!({
                "argv": ["batch"],
                "options": {
                    "operations": [
                        {
                            "argv": ["plugin", "run", coordinate],
                            "options": {"input": {"writes": [insert("Plain", "first")]}}
                        },
                        {
                            "argv": ["plugin", "run", coordinate],
                            "options": {"input": {"writes": [insert("Plain", "second")]}}
                        }
                    ]
                }
            }),
        )
        .await;
        assert_eq!(pair.tool_row["lifecycle_state"], "failed");
        assert!(pair.tool_row["plugin_execution_receipt"].is_null());
        assert!(pair.bodies("Plain").await.is_empty());
        let pair_err: Value = serde_json::from_str(pair.result.as_ref().unwrap_err()).unwrap();
        let pair_message = pair_err["error"].as_str().unwrap();
        assert!(
            pair_message.contains("batch item 0")
                && pair_message.contains("plugin run cannot be batched")
                && pair_message.contains("no operations ran"),
            "{pair_err}"
        );
        assert!(
            pair_err.get("batch").is_none_or(Value::is_null),
            "{pair_err}"
        );
        pair.finish().await;

        let help = run_config_tool_call(
            "config-batch-allows-plugin-run-help",
            &home,
            json!({
                "argv": ["batch"],
                "options": {
                    "operations": [
                        {"argv": ["plugin", "run", "--help"]}
                    ]
                }
            }),
        )
        .await;
        assert_eq!(help.tool_row["lifecycle_state"], "completed");
        assert!(help.tool_row["plugin_execution_receipt"].is_null());
        assert!(help.result.is_ok(), "{:?}", help.result);
        help.finish().await;
    }
}

mod job_calls {
    use std::collections::BTreeMap;

    use gents_protocol::job::{
        ChildOutputResponse, JobResultResponse, JobState, PluginJobDeclaration, RoundResult,
    };
    use serde_json::{json, Value};

    use super::*;
    use crate::background::job::driver::{settle_plugin_job, Settlement};
    use crate::background::job::input::tests::open;
    use crate::background::job::job_calls::JobCaller;
    use crate::call::lifecycle::admission_fixture::{
        fixture_job_pin, published_admission, PublishedAdmission, PublishedAdmissionOptions,
    };
    use gents_pack::plugin::PluginVerdict;
    use gents_plugin_exec::data::StampContext;
    use gents_plugin_exec::executor::PluginCall;
    use gents_protocol::job::keys::{job_session_id, job_spawn_key};
    use gents_protocol::tool_call::AwaitMode;
    use gents_session::tool_control::background_status::ProcessControlScope;

    fn tool_output() -> StampContext {
        StampContext::ToolOutput {
            caller_did: "did:test:test".into(),
            session_id: "session".into(),
            request_doc_id: "request".into(),
            tool_call_doc_id: "tool".into(),
        }
    }

    fn scope(session_id: &str) -> ProcessControlScope {
        ProcessControlScope {
            request_id: "caller".into(),
            session_id: session_id.into(),
            node_did: "did:test:test".into(),
            requester_did: None,
        }
    }

    /// Runs a plugin of `team/plugin` that asks for `requests` once and echoes
    /// the answers.
    async fn run(requests: Value, declared: bool, caller: JobCaller) -> PluginCall {
        let canned = json!({"job_calls": {"requests": requests}});
        let (home, mut record) = installed_plugin(
            &asking_plugin_wat("job_calls", "job_results", &canned, false),
            None,
        );
        record.declaration.job = PluginJobDeclaration(declared);
        // The call's wall-clock budget spans the host's database reads that
        // serve each round; these tests exercise the answers, not that cut,
        // so the declared budget is the host ceiling, past any run
        // (`WallClockBound` `"unreached"`).
        record.declaration.limits = Some(gents_pack::pack::PluginLimits {
            wall_clock_secs: Some(gents_protocol::plugin::MAX_DECLARED_WALL_CLOCK_SECS),
            ..Default::default()
        });
        record.granted =
            store::grant_on_install(home.path(), &record.namespace, &record.declaration, true)
                .unwrap();
        store::write_record(home.path(), &record).unwrap();
        PluginExecutor::new(Some(home.path().to_owned()))
            .call_with_jobs(
                &record,
                json!({}),
                caller.into_host(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap()
    }

    fn answers<T>(call: &PluginCall) -> BTreeMap<String, RoundResult<T>>
    where
        T: serde::de::DeserializeOwned,
    {
        assert_eq!(
            call.outcome.verdict,
            PluginVerdict::Success,
            "{}",
            call.outcome.diagnostics
        );
        serde_json::from_value(call.outcome.output["job_results"].clone()).unwrap()
    }

    fn child_output(id: &str, slots: &[&str], offset: u64, limit: u64) -> Value {
        json!({"id": id, "child_output": {"slots": slots, "offset": offset, "limit": limit}})
    }

    fn result_request(id: &str, row_doc_id: &str, offset: u64, limit: u64) -> Value {
        json!({"id": id, "result": {"row_doc_id": row_doc_id, "offset": offset, "limit": limit}})
    }

    async fn completed_child(admission: &PublishedAdmission, text: &str) -> String {
        use crate::call::lifecycle::admission_fixture::complete_child_managed_verified;
        use gents_protocol::request_lifecycle::{SessionMessageCause, SessionMessageTarget};

        let tool = &admission.tool;
        let access = tool.access().unwrap();
        let agent_did = tool.actor().as_str();
        let chain = tool.doc_id().unwrap().to_owned();
        let cause = SessionMessageCause {
            caller_node_did: admission.node_did.clone(),
            caller_agent_did: agent_did.to_owned(),
            caller_session_id: tool.session_id().to_owned(),
            caller_requester_did: tool.requester_did().map(str::to_owned),
            caller_request_id: tool.request_id().to_owned(),
            caller_request_doc_id: tool.request_doc_id().unwrap().to_owned(),
            caller_hop: 0,
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: chain.clone(),
            correlation: None,
        };
        let session = job_session_id(&chain, "slot-a", 0);
        let target = SessionMessageTarget {
            node_did: admission.node_did.clone(),
            agent_did: agent_did.to_owned(),
            session_id: session.clone(),
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let create = gents_session::request::lifecycle::materialize::build_session_message_request(
            &cause,
            &target,
            gents_session::request::lifecycle::materialize::SessionMessageRequest {
                content: "child work",
                title: Some("child"),
                request_id: &request_id,
                retry_key: Some(job_spawn_key(&chain, "slot-a", 0)),
                hop: 1,
                input: gents_protocol::request_input::RequestInput {
                    session_creation: Some(
                        gents_protocol::request_input::SessionCreationIntent::PluginJob,
                    ),
                    ..Default::default()
                },
            },
            &access.managed_agent_signer().unwrap(),
        )
        .await
        .unwrap();
        let mut wrong_pin = create.clone();
        wrong_pin.retry_key = Some(job_spawn_key("wrong-root", "slot-a", 0));
        let wrong_plan =
            gents_session::session::message::Plan::request(session.clone(), 1, wrong_pin);
        let rejected = access
            .transact_write("test.job_calls.wrong_pin", |txn| {
                let (cause, plan) = (&cause, &wrong_plan);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        let escaped = gents_store::graphql::escape_graphql_string(&session);
        let absent = access.execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} AgentRequest(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} }}"#
        )).await.unwrap();
        assert!(absent["data"]["AgentSession"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(absent["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty());

        let plan = gents_session::session::message::Plan::request(session.clone(), 1, create);
        let staged_before_abort = std::sync::atomic::AtomicBool::new(false);
        let rolled_back: anyhow::Result<()> = access
            .transact_write("test.job_calls.rollback", |txn| {
                let (cause, plan, staged) = (&cause, &plan, &staged_before_abort);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    staged.store(true, std::sync::atomic::Ordering::SeqCst);
                    anyhow::bail!("abort the opening transaction")
                })
            })
            .await;
        assert!(
            staged_before_abort.load(std::sync::atomic::Ordering::SeqCst),
            "{rolled_back:?}"
        );
        let absent = access.execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} AgentRequest(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} }}"#
        )).await.unwrap();
        assert!(absent["data"]["AgentSession"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(absent["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty());
        let committed = access
            .transact_write("test.job_calls.child", |txn| {
                let (cause, plan) = (&cause, &plan);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        for case in gents_lean_vocab::families::contracts_plugin_job_opening::cases::<String>() {
            let commits = match case.input.name.as_str() {
                "valid" => committed.is_ok(),
                "wrong_pin" => rejected.is_ok(),
                "failed_transaction" => rolled_back.is_ok(),
                other => panic!("unknown modeled plugin-job opening attempt {other}"),
            };
            case.check(
                gents_lean_vocab::families::contracts_plugin_job_opening::PluginJobOpeningOutput {
                    commits,
                },
            );
        }
        committed.unwrap();

        let origin = gents_session::session::origin::verified_creation_origin(
            &access,
            &gents_protocol::session::SessionScope {
                node_did: admission.node_did.clone(),
                session_id: session,
                requester_did: Some(agent_did.to_owned()),
            },
        )
        .await
        .unwrap()
        .expect("the child has a verified creation receipt");
        assert_eq!(
            origin.cause,
            gents_protocol::session::SessionCreationCause::PluginJob
        );
        let starter = origin
            .starter
            .expect("the receipt identifies the actual parent");
        assert_eq!(starter.scope.session_id, tool.session_id());
        assert_eq!(starter.cause_request_doc_id, tool.request_doc_id().unwrap());

        let response = admission.client.execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 2) {{ agent_did creation_nonce }} }}"#,
            gents_store::graphql::escape_graphql_string(agent_did)
        )).await.unwrap();
        let [row] = response["data"]["Agent"].as_array().unwrap().as_slice() else {
            panic!("expected one held Agent binding");
        };
        let binding = gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: row["agent_did"].as_str().unwrap().to_owned(),
            creation_nonce: row["creation_nonce"].as_str().unwrap().to_owned(),
        };
        let agent =
            gents_store::identity::resolve_agent_identity(admission.runtime.as_ref(), &binding)
                .unwrap();
        complete_child_managed_verified(
            &admission.node,
            &request_id,
            text,
            agent.as_ref(),
            admission.runtime.clone(),
        )
        .await;
        chain
    }

    /// A background job row pinned to `plugin_ref`.
    async fn job_row(name: &str, plugin_ref: &str) -> PublishedAdmission {
        let mut admission = published_admission(PublishedAdmissionOptions {
            name: name.to_owned(),
            real_identity: true,
            await_mode: AwaitMode::Background,
            job_pin: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(admission
            .tool
            .publish_background_receipt("started")
            .await
            .unwrap());
        let mutation = format!(
            r#"mutation($pin: JSON) {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ job_pin: $pin, has_job_pin: true }}) {{ _docID }} }}"#,
            admission.tool.doc_id().unwrap()
        );
        let pin = json!({"pin": gents_protocol::job::JobPin {
            plugin_ref: plugin_ref.to_owned(),
            chain_root_doc_id: admission.tool.doc_id().unwrap().to_owned(),
            ..fixture_job_pin()
        }});
        admission
            .tool
            .access()
            .unwrap()
            .transact_write("test.job_calls.pin", |txn| {
                let (mutation, pin) = (&mutation, &pin);
                Box::pin(async move { txn.execute_with_variables(mutation, pin).await })
            })
            .await
            .unwrap();
        admission
    }

    async fn settle(admission: &mut PublishedAdmission, text: &str) {
        settle_plugin_job(&mut admission.tool, Settlement::Result(json!(text)))
            .await
            .unwrap();
    }

    async fn finish(admission: PublishedAdmission) {
        admission.node.shutdown().await.expect("node shutdown");
        let _ = std::fs::remove_dir_all(admission.path);
    }

    fn tool_output_for(admission: &PublishedAdmission) -> StampContext {
        StampContext::ToolOutput {
            caller_did: admission.tool.actor().as_str().to_owned(),
            session_id: admission.tool.session_id().to_owned(),
            request_doc_id: admission.tool.request_doc_id().unwrap().to_owned(),
            tool_call_doc_id: admission.tool.doc_id().unwrap().to_owned(),
        }
    }

    fn row_scope(admission: &PublishedAdmission) -> ProcessControlScope {
        ProcessControlScope {
            request_id: "caller".into(),
            session_id: admission.tool.session_id().into(),
            node_did: admission.tool.node_did().into(),
            requester_did: admission.tool.requester_did().map(str::to_owned),
        }
    }

    fn page_of(call: &PluginCall) -> JobResultResponse {
        match answers::<JobResultResponse>(call).remove("r").unwrap() {
            RoundResult::Result { result } => result,
            RoundResult::Error { error } => panic!("refused: {error}"),
        }
    }

    fn refusal(call: &PluginCall) -> String {
        match answers::<JobResultResponse>(call).remove("r").unwrap() {
            RoundResult::Error { error } => error,
            RoundResult::Result { .. } => panic!("expected a refusal"),
        }
    }

    #[nuclei::test]
    async fn job_calls_child_output_pages_terminal_text_capped_at_result_bytes() {
        let admission = job_row("job-calls-child-pages", "team/plugin").await;
        let chain = completed_child(&admission, "twelve bytes").await;
        let access = admission.tool.access().unwrap();
        let child = access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ caused_by_parent_tool_call_doc_id: {{ _eq: "{chain}" }} }}) {{ request_id session_id }} }}"#
            ))
            .await
            .unwrap();
        let child = &child["data"]["AgentRequest"][0];
        for (session, state) in [
            ("foreign-twin", "failed"),
            ("foreign-undecodable", "no such state"),
        ] {
            gents_session::test_support::file_row(
                &admission.client,
                &admission.node_did,
                session,
                admission.tool.actor().as_str(),
                ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
                json!({
                    "request_id": child["request_id"], "session_id": child["session_id"],
                    "retry_key": job_spawn_key(&chain, "slot-a", 0), "purpose": "normal",
                    "node_did": admission.node_did, "content": "foreign",
                    "agent_did": admission.tool.actor().as_str(), "lifecycle_state": state,
                    "caused_by_parent_tool_call_doc_id": chain,
                    "created_at": "2026-01-01T00:00:00Z",
                }),
            )
            .await;
        }
        let sharer_key = gents_store::identity::KeyIdentity::load_or_create(
            admission.path.join("sharer.key"),
            None,
        )
        .unwrap();
        let sharer_access = admission.home.client_access(&sharer_key);
        let sharer = identity::Did::new(sharer_access.actor_did().unwrap()).unwrap();
        let runtime = gents_store::config_client::ConfigAccess::local_as(
            admission.node.clone(),
            identity::Did::new(&admission.node_did).unwrap(),
        );
        gents_store::identity::GrantSet::AgentBaseline
            .grant(&runtime, &sharer)
            .await
            .unwrap();
        let agents = admission
            .client
            .execute("{ Agent { _docID } }")
            .await
            .unwrap();
        admission
            .client
            .add_actor_relationship(
                "Agent",
                agents["data"]["Agent"][0]["_docID"].as_str().unwrap(),
                "session_writer",
                &sharer,
            )
            .await
            .unwrap();
        gents_session::test_support::file_row(
            &sharer_access,
            &admission.node_did,
            "sharers-session",
            admission.client.actor_did().unwrap().as_str(),
            ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
            json!({
                "request_id": child["request_id"], "session_id": "sharers-session",
                "retry_key": job_spawn_key(&chain, "slot-a", 0), "purpose": "normal",
                "node_did": admission.node_did, "content": "foreign",
                "requester_did": sharer.as_str(),
                "agent_did": admission.tool.actor().as_str(), "lifecycle_state": "failed",
                "caused_by_parent_tool_call_doc_id": chain,
                "created_at": "2026-01-01T00:00:00Z",
            }),
        )
        .await;
        for reader in [&access, &admission.client] {
            let children = crate::background::job::input::derive_children(
                reader,
                std::slice::from_ref(&chain),
                5,
            )
            .await
            .unwrap();
            assert_eq!(children.len(), 1);
        }
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(access)
        .with_children(vec![chain], 5);
        let call = run(
            json!([
                child_output("head", &["slot-a"], 0, 100),
                child_output("middle", &["slot-a"], 5, 100),
                child_output("tail", &["slot-a"], 10, 100),
                child_output("short", &["slot-a"], 0, 3),
                child_output("missing", &["nope"], 0, 100),
            ]),
            true,
            caller,
        )
        .await;
        let answers = answers::<ChildOutputResponse>(&call);
        let slot = |id: &str| match &answers[id] {
            RoundResult::Result { result } => result.slots["slot-a"].clone(),
            RoundResult::Error { error } => panic!("refused: {error}"),
        };
        assert_eq!(
            (slot("head").text, slot("head").truncated),
            ("twelv".into(), true)
        );
        assert_eq!(
            (slot("middle").text, slot("middle").truncated),
            ("e byt".into(), true)
        );
        assert_eq!(
            (slot("tail").text, slot("tail").truncated),
            ("es".into(), false)
        );
        assert_eq!(
            (slot("short").text, slot("short").truncated),
            ("twe".into(), true)
        );
        assert!(
            matches!(&answers["missing"], RoundResult::Error { error } if error.contains("nope"))
        );
        finish(admission).await;
    }

    #[nuclei::test]
    async fn job_calls_result_pages_a_result_over_4000_bytes_byte_identically() {
        let text = "0123456789abcdef".repeat(563);
        assert!(text.len() > 4000);
        let mut admission = job_row("job-calls-result-pages", "team/plugin").await;
        settle(&mut admission, &text).await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let mut paged = String::new();
        loop {
            let caller = JobCaller::new(
                admission.node.clone(),
                row_scope(&admission),
                tool_output_for(&admission),
            )
            .with_agent_access(admission.tool.access().unwrap());
            let offset = paged.len() as u64;
            let call = run(
                json!([result_request("r", &row, offset, 4000)]),
                true,
                caller,
            )
            .await;
            let page = page_of(&call);
            assert_eq!(page.row_doc_id, row);
            assert_eq!(page.state, JobState::Completed);
            assert_eq!((page.offset, page.total_bytes), (offset, text.len() as u64));
            assert!(page.result.len() <= 4000);
            paged.push_str(&page.result);
            if !page.truncated {
                break;
            }
        }
        assert_eq!(paged, text);
        finish(admission).await;
    }

    #[nuclei::test]
    async fn job_calls_result_refuses_a_row_outside_scope_or_of_another_plugin() {
        let mut ours = job_row("job-calls-result-ours", "team/plugin").await;
        settle(&mut ours, "done").await;
        let row = ours.tool.doc_id().unwrap().to_owned();
        let missing_access =
            JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours));
        let call = run(
            json!([result_request("r", &row, 0, 100)]),
            true,
            missing_access,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let missing_access =
            JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours));
        let call = run(
            json!([child_output("c", &["slot-a"], 0, 100)]),
            true,
            missing_access,
        )
        .await;
        assert!(matches!(
            &answers::<ChildOutputResponse>(&call)["c"],
            RoundResult::Error { error } if error.contains("scope")
        ));
        let mut outside_scope = row_scope(&ours);
        outside_scope.session_id = "another-session".into();
        let outsider = JobCaller::new(ours.node.clone(), outside_scope, tool_output_for(&ours))
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, outsider).await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let missing = JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours))
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(
            json!([result_request("r", "no-such-row", 0, 100)]),
            true,
            missing,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let mut node_stamp = tool_output_for(&ours);
        if let StampContext::ToolOutput { caller_did, .. } = &mut node_stamp {
            *caller_did = ours.node_did.clone();
        }
        let node_caller = JobCaller::new(ours.node.clone(), row_scope(&ours), node_stamp)
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(
            json!([result_request("r", &row, 0, 100)]),
            true,
            node_caller,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        finish(ours).await;

        let mut theirs = job_row("job-calls-result-theirs", "other/plugin").await;
        settle(&mut theirs, "done").await;
        let row = theirs.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            theirs.node.clone(),
            row_scope(&theirs),
            tool_output_for(&theirs),
        )
        .with_agent_access(theirs.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, caller).await;
        assert!(
            refusal(&call).contains("another plugin"),
            "{}",
            refusal(&call)
        );
        finish(theirs).await;
    }

    #[nuclei::test]
    async fn job_calls_result_on_a_running_row_is_not_terminal_with_the_next_call() {
        let admission = job_row("job-calls-result-running", "team/plugin").await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, caller).await;
        let error = refusal(&call);
        assert!(error.starts_with("not_terminal"), "{error}");
        assert!(error.contains("status"), "{error}");
        finish(admission).await;
    }

    #[nuclei::test]
    async fn callback_invocation_is_not_offered_job_calls_result() {
        let node = open().await;
        let callback = StampContext::Callback {
            caller_did: "did:test:test".into(),
        };
        let requests = json!([result_request("r", "row", 0, 100)]);
        let call = run(
            requests.clone(),
            true,
            JobCaller::new(node.clone(), scope("session"), callback),
        )
        .await;
        assert_eq!(call.outcome.verdict, PluginVerdict::Success);
        assert!(call.outcome.output.get("job_calls").is_none());
        assert!(call.outcome.output.get("job_results").is_none());

        let call = run(
            requests,
            false,
            JobCaller::new(node.clone(), scope("session"), tool_output()),
        )
        .await;
        assert!(call.outcome.output.get("job_calls").is_none());
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn job_calls_answers_are_keyed_by_id_in_job_results() {
        let mut admission = job_row("job-calls-keyed", "team/plugin").await;
        let chain = completed_child(&admission, "child text").await;
        settle(&mut admission, "stored").await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap())
        .with_children(vec![chain], 64);
        let call = run(
            json!([
                child_output("c", &["slot-a"], 0, 100),
                result_request("r", &row, 0, 100)
            ]),
            true,
            caller,
        )
        .await;
        assert_eq!(call.outcome.verdict, PluginVerdict::Success);
        let output = &call.outcome.output["job_results"];
        assert_eq!(
            output.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["c", "r"]
        );
        let RoundResult::Result { result } =
            serde_json::from_value::<RoundResult<ChildOutputResponse>>(output["c"].clone())
                .unwrap()
        else {
            panic!("child_output refused: {output}");
        };
        assert_eq!(result.slots.len(), 1);
        assert_eq!(result.slots["slot-a"].text, "child text");
        assert!(output["c"]["result"]["slots"]["slot-a"]
            .get("truncated")
            .is_none());
        let RoundResult::Result { result } =
            serde_json::from_value::<RoundResult<JobResultResponse>>(output["r"].clone()).unwrap()
        else {
            panic!("result refused: {output}");
        };
        assert_eq!(result.result, "stored");

        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap());
        let mut unknown = result_request("r", &row, 0, 1);
        unknown["extra"] = json!(true);
        let call = run(json!([unknown]), true, caller).await;
        assert_eq!(call.outcome.verdict, PluginVerdict::BadOutput);
        assert!(
            call.outcome.diagnostics.contains("JobCall"),
            "{}",
            call.outcome.diagnostics
        );
        finish(admission).await;
    }
}

#[test]
fn a_busy_store_resolves_to_its_typed_cause_never_to_not_installed() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    let guard = store::try_lock_store(home.path()).unwrap();
    let busy = executor.resolve("team/plugin", None).unwrap_err();
    assert!(busy.is_busy());
    let erased = anyhow::Error::new(busy).context("building plugin tool");
    assert!(store::PublishedPluginReadError::error_chain_is_busy(
        erased.as_ref()
    ));
    assert_eq!(
        format!("{erased:#}"),
        "building plugin tool: resolving plugin team/plugin: plugin store is busy; retry this pack operation"
    );
    drop(guard);
    assert!(executor.resolve("team/plugin", None).is_ok());
    let missing = executor.resolve("team/missing", None).unwrap_err();
    assert!(!missing.is_busy());
    assert!(!store::PublishedPluginReadError::error_chain_is_busy(
        &missing
    ));
    assert!(
        gents_protocol::error_chain::ErrorChain(&missing)
            .to_string()
            .starts_with("plugin team/missing is not installed: "),
        "{}",
        gents_protocol::error_chain::ErrorChain(&missing)
    );
}

#[nuclei::test]
async fn a_plugin_tool_refused_by_a_busy_store_names_the_cause_once() {
    let (home, _) = installed_echo();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool = PluginTool::resolve(executor, &tool_ref(None), None).unwrap();
    let _guard = store::try_lock_store(home.path()).unwrap();
    let dispatched = tool
        .call_with_receipt("{}".into(), &gents_loop::tool::ToolCallEnvelope::default())
        .await;
    let error = dispatched.result.unwrap_err();
    let gents_loop::tool::ToolError::ToolCallError(message) = &error else {
        panic!("expected a plugin tool error: {error}");
    };
    assert_eq!(
        message.to_string(),
        "resolving plugin team/plugin: plugin store is busy; retry this pack operation"
    );
    assert!(dispatched.plugin_receipt.is_some());
}

#[nuclei::test]
async fn a_failed_plugin_attempt_names_its_cause_once() {
    let (home, mut record) = installed_echo();
    record.granted = None;
    record.declaration.limits = Some(gents_pack::pack::PluginLimits {
        max_output_mib: Some(2),
        ..Default::default()
    });
    store::write_record(home.path(), &record).unwrap();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool = PluginTool::resolve(executor, &tool_ref(None), None).unwrap();
    let dispatched = tool
        .call_with_receipt("{}".into(), &gents_loop::tool::ToolCallEnvelope::default())
        .await;
    let error = dispatched.result.unwrap_err();
    let gents_loop::tool::ToolError::ToolCallError(message) = &error else {
        panic!("expected a plugin tool error: {error}");
    };
    assert_eq!(
        message.to_string(),
        "executing plugin team/plugin: plugin resource limits have no recorded consent; reinstall with --grant-authority"
    );
    let receipt = dispatched.plugin_receipt.unwrap();
    assert_eq!(receipt.coordinate, "team/plugin");
    assert_eq!(
        receipt.verdict,
        gents_protocol::plugin::PluginExecutionVerdict::AdmissionRefused
    );
}

#[test]
fn an_executor_never_reads_or_recreates_a_home_replaced_after_it_was_built() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    assert!(executor.resolve("team/plugin", None).is_ok());
    let retired = tempfile::tempdir().unwrap();
    std::fs::rename(home.path(), retired.path().join("home")).unwrap();
    std::fs::create_dir(home.path()).unwrap();
    store::bootstrap_store(home.path()).unwrap();
    let error = executor.resolve("team/plugin", None).unwrap_err();
    assert_eq!(error.store_absent(), Some(store::StoreAbsent::Replaced));
    std::fs::remove_dir_all(home.path()).unwrap();
    let error = executor.resolve("team/plugin", None).unwrap_err();
    assert!(error.store_absent().is_some(), "{error:?}");
    assert!(!home.path().exists());
    std::fs::create_dir(home.path()).unwrap();
}
