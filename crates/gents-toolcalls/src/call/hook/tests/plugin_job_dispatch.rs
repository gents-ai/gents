use super::*;
use crate::background::job::driver::{settle_plugin_job, JobDriver, JobRuntime, Settlement};
use crate::background::job::records::{read_pin, read_progress, read_step_state, write_pin_in_txn};
use crate::background::job::JobBinding;
use crate::call::lifecycle::admission_fixture::fixture_job_pin;
use crate::test_support::live_settings;
use defra_node::Node as EmbeddedNode;
use gents_pack::pack::{write_home_install, HomePackInstall, InstalledVia};
use gents_pack::plugin::store;
use gents_pack::plugin::test_fixtures::installed_plugin;
use gents_plugin_exec::executor::PluginExecutor;
use gents_protocol::job::keys::{job_session_id, job_spawn_key};
use gents_protocol::job::{
    DynamicMode, JobPin, JobPolicy, JobState, PluginDataDeclaration, PluginJobDeclaration,
    PluginJobSettings,
};
use gents_store::identity::NodeIdentity;
use serde_json::Value;

const TOOL: &str = "workflow";
const PIN: &str =
    r#""pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 2, "handle": "h"}"#;
const SPAWN: &str =
    r#"{"slot": "s", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}"#;

struct Options {
    settings: Option<PluginJobSettings>,
    via: InstalledVia,
    driver: bool,
    data: bool,
    /// The calling request's hop; a request is started by a job at hop 1 or more.
    hop: u32,
    /// Runs the driver's `tool_root` in a temporary working folder.
    cwd: bool,
    /// What every later step of an adopted job answers.
    later: Later,
    /// The adoption kicks its first later step; otherwise the driver admits
    /// no wake and a test runs that step itself.
    kicks: bool,
    /// The plugin declares the `run_script` host import and asks the host to
    /// run the call's `script` as its step.
    imports: bool,
    caller_targets: bool,
    node_owned_config: bool,
}

/// The job block of `team/plugin` in the caller's Tools: it may start `worker`.
fn worker_settings(policy: JobPolicy) -> PluginJobSettings {
    let mut settings = live_settings(policy);
    settings.agent_targets = vec!["t-worker".into()];
    settings
}

fn running_policy() -> JobPolicy {
    JobPolicy {
        dynamic: DynamicMode::Run,
        dynamic_targets: vec!["t-worker".into()],
        ..Default::default()
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            settings: Some(worker_settings(running_policy())),
            via: InstalledVia::Operator,
            driver: true,
            data: false,
            hop: 0,
            cwd: false,
            later: Later::RefusedScratch,
            kicks: true,
            imports: false,
            caller_targets: true,
            node_owned_config: false,
        }
    }
}

struct Step0 {
    db: gents_store::test_support::TestStore,
    user: gents_store::identity::KeyIdentity,
    owner: gents_store::config_client::ConfigAccess,
    caller: Arc<dyn NodeIdentity>,
    home: tempfile::TempDir,
    cwd: Option<tempfile::TempDir>,
    node: Arc<EmbeddedNode>,
    hook: DefraSessionHook,
    worker: Arc<dyn NodeIdentity>,
    request_id: String,
    session_id: String,
    data: bool,
    via: InstalledVia,
    later: Later,
}

/// The answer of every later step of an adopted job.
#[derive(Clone, Copy)]
enum Later {
    /// A scratch file whose name the driver refuses, so the step leaves the
    /// row untouched.
    RefusedScratch,
    /// No effect: the job keeps running.
    Idle,
    /// One spawn of `t-worker` in slot `later`.
    Spawn,
}

impl Later {
    fn output(self) -> Value {
        match self {
            Self::RefusedScratch => {
                json!({"result": "x", "scratch": [{"name": "a/b", "content": "c"}]})
            }
            Self::Idle => json!({"effects": {}}),
            Self::Spawn => json!({"effects": {"spawn": [
                {"slot": "later", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}
            ]}}),
        }
    }
}

/// A guest that answers step 0 with `first` and every later step (its input
/// carries a `"pin":{` key) with `later`.
fn branching_wat(first: &[u8], later: &[u8]) -> String {
    let escape = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("\\{byte:02x}"))
            .collect::<String>()
    };
    format!(
        r#"(module
  (import "wasi_snapshot_preview1" "fd_read" (func $fd_read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 2)
  (data (i32.const 0) "{first_bytes}")
  (data (i32.const 4096) "{later_bytes}")
  (func (export "_start")
    (local $i i32) (local $end i32) (local $later i32)
    (i32.store (i32.const 8208) (i32.const 16384))
    (i32.store (i32.const 8212) (i32.const 32768))
    (drop (call $fd_read (i32.const 0) (i32.const 8208) (i32.const 1) (i32.const 8216)))
    (local.set $i (i32.const 16384))
    (local.set $end (i32.add (i32.const 16384) (i32.load (i32.const 8216))))
    (block $done
      (loop $scan
        (br_if $done (i32.gt_u (i32.add (local.get $i) (i32.const 7)) (local.get $end)))
        (if (i32.and
              (i32.eq (i32.load (local.get $i)) (i32.const 0x6e697022))
              (i32.and
                (i32.eq (i32.load8_u offset=4 (local.get $i)) (i32.const 0x22))
                (i32.and
                  (i32.eq (i32.load8_u offset=5 (local.get $i)) (i32.const 0x3a))
                  (i32.eq (i32.load8_u offset=6 (local.get $i)) (i32.const 0x7b)))))
          (then (local.set $later (i32.const 1)) (br $done)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $scan)))
    (i32.store (i32.const 8192) (select (i32.const 4096) (i32.const 0) (local.get $later)))
    (i32.store (i32.const 8196) (select (i32.const {later_len}) (i32.const {first_len}) (local.get $later)))
    (drop (call $fd_write (i32.const 1) (i32.const 8192) (i32.const 1) (i32.const 8200)))))
"#,
        first_bytes = escape(first),
        later_bytes = escape(later),
        first_len = first.len(),
        later_len = later.len(),
    )
}

/// Installs `team/plugin` under `home`, answering step 0 with `output`,
/// replacing any earlier install of it.
fn install_plugin(
    home: &std::path::Path,
    output: &Value,
    data: bool,
    via: InstalledVia,
    later: Later,
    imports: bool,
) {
    let later = later.output();
    let wat = if imports {
        gents_pack::plugin::test_fixtures::IMPORTING_WAT.to_owned()
    } else {
        branching_wat(output.to_string().as_bytes(), later.to_string().as_bytes())
    };
    let (source, mut record) = installed_plugin(&wat, None);
    let hex = record.digest.strip_prefix("sha256:").unwrap().to_owned();
    store::store_bytes(home, &hex, &store::read_bytes(source.path(), &hex).unwrap()).unwrap();
    record.declaration.job = PluginJobDeclaration(true);
    record.owner_pack_coordinate = Some("team/plugin".into());
    if imports {
        record.declaration.host_imports = vec![gents_pack::pack::HostImport::RunScript];
    }
    if data {
        record.declaration.data = Some(PluginDataDeclaration {
            collections: vec!["Plain".into()],
            ops: vec!["insert".into()],
            stamped: Default::default(),
        });
        record.data_collection_fields = [("Plain".to_owned(), vec!["body".to_owned()])].into();
    }
    store::write_record(home, &record).unwrap();
    write_home_install(
        home,
        &HomePackInstall {
            coordinate: "team/plugin".into(),
            version: "1.0.0".into(),
            digest: record.digest.clone(),
            has_documents: false,
            assets: String::new(),
            dependency_assets: vec![],
            plugins: vec![],
            installed_at: "2026-01-01T00:00:00Z".into(),
            installed_via: Some(via),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();
}

/// A hook bound to the job tool `workflow`, whose installed plugin answers
/// every step 0 with `output`.
async fn step0(output: Value, options: Options) -> Step0 {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "plugin-job-dispatch",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node_doc_id = if options.node_owned_config {
        let node_did_str = signed_home.node_did().to_owned();
        let node_did: identity::Did = node_did_str.parse().unwrap();
        let user_did: identity::Did = signed_home.user.did().parse().unwrap();
        signed_home
            .node_access()
            .grant_node_permission(
                &user_did,
                gents_store::config_client::NodePermission::DacRelationDelete,
            )
            .await
            .unwrap();
        let node_rows = signed_home
            .user_access
            .execute("{ Node { _docID } }")
            .await
            .unwrap();
        let doc_id = node_rows["data"]["Node"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        signed_home
            .user_access
            .add_actor_relationship("Node", &doc_id, "administrator", &node_did)
            .await
            .unwrap();
        Some(doc_id)
    } else {
        None
    };
    let config_access = if options.node_owned_config {
        signed_home.node_access()
    } else {
        signed_home.user_access.clone()
    };
    let caller_binding = if options.node_owned_config {
        let binding = signed_home.provision_agent().await;
        gents_inference::test_support::install_test_agent_binding_with_access(
            signed_home.node_did(),
            "Default fixture agent",
            &binding,
            &config_access,
        )
        .await;
        let caller_did_escaped = gents_store::graphql::escape_graphql_string(&binding.agent_did);
        let agents = config_access
            .execute(&format!(
                r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{caller_did_escaped}" }} }}) {{ _docID }} }}"#,
            ))
            .await
            .unwrap();
        let agent_doc = agents["data"]["Agent"][0]["_docID"].as_str().unwrap();
        config_access
            .add_actor_relationship(
                "Agent",
                agent_doc,
                "administrator",
                &signed_home.user.did().parse().unwrap(),
            )
            .await
            .unwrap();
        binding
    } else {
        gents_inference::test_support::default_agent(&signed_home).await
    };
    let (lifecycle, _) = job_chain(&signed_home, &caller_binding, options.hop).await;
    let (db, user, owner) = signed_home.into_parts();
    let node = db.node.clone();
    let identity = db.node_identity.clone();
    let caller =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &caller_binding).unwrap();
    node.add_collection("type Plain { body: String }")
        .await
        .unwrap();
    let worker_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        identity.as_ref(),
        &user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        identity.did(),
        "worker",
        &worker_binding,
        &config_access,
    )
    .await;
    let worker =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &worker_binding).unwrap();
    let worker_did = gents_store::graphql::escape_graphql_string(worker.did());
    let workers = config_access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{worker_did}" }} }}) {{ _docID }} }}"#,
        ))
        .await
        .unwrap();
    let [worker_row] = workers["data"]["Agent"].as_array().unwrap().as_slice() else {
        panic!("held User must see the configured worker: {workers}");
    };
    config_access
        .add_actor_relationship(
            "Agent",
            worker_row["_docID"].as_str().unwrap(),
            "session_writer",
            &caller.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let target = json!({"target_id": "t-worker", "node_did": identity.did(),
        "target_node_did": identity.did(), "agent_did": worker.did(), "name": "worker"});
    let plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::AgentTarget,
            add: target.clone(),
            update: target,
        },
    ])
    .unwrap();
    config_access
        .transact_write("test.plugin_job_target", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    install_plugin(
        home.path(),
        &output,
        options.data,
        options.via,
        options.later,
        options.imports,
    );
    let cwd = options.cwd.then(|| tempfile::tempdir().unwrap());

    let binding = JobBinding {
        tool_name: TOOL.into(),
        plugin: serde_json::from_value(json!({"plugin": "team/plugin"})).unwrap(),
        settings: options.settings,
    };
    let request_id = lifecycle.request().request_id.clone();
    let session_id = lifecycle.request().session_id.clone();
    let mut hook = DefraSessionHook::resume_with_actor_policy(
        node.clone(),
        &session_id,
        identity.did(),
        lifecycle.request().requester_did.as_deref(),
        caller.did().parse().unwrap(),
        FailurePolicy::default(),
    )
    .await
    .unwrap()
    .with_managed_identity(caller.as_ref())
    .unwrap()
    .with_job_tools(RapidHashMap::from_iter([(TOOL.to_owned(), binding)]));
    let tools: gents_documents::Tools = serde_json::from_value(json!({
        "tools_id": format!("{}:tools", caller.did()),
        "node_did": identity.did(),
        "agents": {"enabled": true, "target_ids": ["t-worker"]},
        "integrations": {"plugins": [{"plugin": "team/plugin", "job": hook.tool_bindings().job_tools.get(TOOL).unwrap().settings}]},
    })).unwrap();
    let tools_doc = gents_documents::write_tools_document(
        &config_access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    if let Some(doc_id) = node_doc_id.as_deref() {
        owner
            .delete_actor_relationship(
                "Node",
                doc_id,
                "administrator",
                &identity.did().parse().unwrap(),
            )
            .await
            .unwrap();
    }
    if !options.caller_targets {
        config_access
            .transact_write("test.plugin_job_stored_unconfigured_caller", |txn| {
                let tools_doc = &tools_doc;
                Box::pin(async move {
                    txn.execute_desired_state_mutation(
                        "mutation($id: [ID!], $input: ToolsMutationInputArg!) { update_Tools(docID: $id, input: $input) { _docID } }",
                        &json!({
                            "id": [tools_doc],
                            "input": {"agents": {"enabled": true, "target_ids": null}},
                        }),
                        gents_store::collection::Collection::Tools,
                        false,
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await
            .unwrap();
    }
    if options.driver {
        let runtime = JobRuntime::new(
            node.clone(),
            Arc::new(PluginExecutor::new(Some(home.path().to_owned()))),
            home.path().to_owned(),
            cwd.as_ref().map(|cwd| cwd.path().to_owned()),
        );
        runtime
            .bind_snapshot(crate::test_support::FixedAgentIdentities::boxed(vec![
                caller.clone(),
                worker.clone(),
            ]))
            .unwrap();
        let admission = gents_store::service::RuntimeServiceAdmission::default();
        if !options.kicks {
            admission
                .retire(
                    gents_protocol::serve_lifecycle::replacement::RetirementAuthority {
                        operator_authenticated: true,
                        observed_build_matches: true,
                    },
                )
                .unwrap();
        }
        hook = hook.with_job_driver(JobDriver::with_service_admission(runtime, admission));
    }
    bind_claimed_hook_request(&hook, lifecycle).await;
    hook.on_completion_call(&user_text_message("run the workflow"), &[])
        .await;
    Step0 {
        db,
        user,
        owner,
        caller,
        home,
        cwd,
        node,
        hook,
        worker,
        request_id,
        session_id,
        data: options.data,
        via: options.via,
        later: options.later,
    }
}

async fn job_chain(
    home: &gents_documents::test_support::SignedHome,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    depth: u32,
) -> (
    gents_session::request::lifecycle::RequestLifecycle,
    Option<(gents_session::request::lifecycle::RequestLifecycle, String)>,
) {
    use crate::call::lifecycle::admission_fixture::{
        materialize_session_message, publish_accepted_on_claimed_request, AcceptedFixtureCall,
    };
    let request_id = format!("step0-{}", uuid::Uuid::new_v4());
    let session_id = format!("session-{}", uuid::Uuid::new_v4());
    let mut current = gents_session::test_support::ClaimedRequest::client_signed(home, binding)
        .ids(&request_id, &session_id)
        .content("run")
        .drive(gents_session::test_support::Stage::Claimed)
        .await
        .lifecycle;
    let mut parent = None;
    for level in 0..depth {
        let mut tool = publish_accepted_on_claimed_request(
            home.node.clone(),
            &mut current,
            home.node_did(),
            AcceptedFixtureCall {
                turn: 0,
                tool_name: gents_protocol::tool_names::AGENT_TOOL_NAME,
                tool_call_id: &format!("ancestor-{level}"),
                arguments: json!({"argv": ["new", "general"], "options": {"prompt": "run"}}),
                await_mode: gents_protocol::tool_call::AwaitMode::Background,
                start_running: false,
            },
        )
        .await
        .unwrap();
        if level == 0 {
            write_pin_for_tool(&tool, &fixture_job_pin()).await;
        }
        let tool_doc = tool.doc_id().unwrap().to_owned();
        let receipt =
            materialize_session_message(&home.node, &current, &mut tool, home.node_did(), "run")
                .await
                .unwrap();
        let child = gents_session::test_support::ClaimedRequest::existing(
            home,
            binding,
            &receipt.request_doc_id,
        )
        .drive(gents_session::test_support::Stage::Claimed)
        .await
        .lifecycle;
        parent = Some((current, tool_doc));
        current = child;
    }
    (current, parent)
}

async fn write_pin_for_tool(tool: &crate::call::lifecycle::ToolCallLifecycle, pin: &JobPin) {
    let access = tool.access().unwrap();
    let doc = tool.doc_id().unwrap();
    access
        .transact_write("test.fixture_job_pin", |txn| {
            Box::pin(async move { write_pin_in_txn(txn, doc, pin).await })
        })
        .await
        .unwrap();
}

impl Step0 {
    /// Calls the job tool and returns the result the model reads.
    async fn call(&self, args: &str) -> Value {
        self.call_as("call-1", args).await
    }

    async fn call_as(&self, call_id: &str, args: &str) -> Value {
        accept_hook_tool_call(&self.hook, call_id, TOOL, args, None).await;
        let action = self
            .hook
            .on_tool_call(
                TOOL,
                None,
                call_id,
                args,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
        let ToolCallHookAction::Skip { reason } = action else {
            panic!("a job tool call is answered by its hook: {action:?}");
        };
        serde_json::from_str(&reason).unwrap_or(Value::String(reason))
    }

    async fn row(&self) -> Value {
        self.row_of("call-1").await
    }

    async fn row_of(&self, call_id: &str) -> Value {
        let request = gents_store::graphql::escape_graphql_string(&self.request_id);
        let call = gents_store::graphql::escape_graphql_string(call_id);
        let response = self.access().execute(&format!(
            r#"{{ AgentToolCall(filter: {{ request_id: {{ _eq: "{request}" }}, tool_name: {{ _eq: "{TOOL}" }}, tool_call_id: {{ _eq: "{call}" }} }}) {{ _docID requester_did lifecycle_state tool_failure_class await_mode job_pin job_progress plugin_execution_receipt }} }}"#,
        )).await.unwrap();
        let rows = response["data"]["AgentToolCall"].clone();
        assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
        rows[0].clone()
    }

    fn access(&self) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_managed_agent(
            self.node.clone(),
            self.caller.did().parse().unwrap(),
            self.caller.as_ref(),
        )
        .unwrap()
    }

    async fn pin_of(&self, row: &Value) -> JobPin {
        read_pin(&self.access(), row["_docID"].as_str().unwrap())
            .await
            .unwrap()
            .expect("an adopted row holds its job_pin")
    }

    /// The invocation reply stored for the row, as the model reads it.
    async fn stored_reply(&self, row: &Value) -> Value {
        let message = gents_session::tool_call::query::result::load_tool_call_result(
            &self.hook.actor_access().unwrap(),
            row["_docID"].as_str().unwrap(),
            &self.hook.node_did,
            &self.session_id,
            row["requester_did"].as_str(),
        )
        .await
        .unwrap();
        serde_json::from_str(
            &gents_session::tool_call::query::result::render_tool_result(&message).unwrap(),
        )
        .unwrap()
    }

    /// Replaces the installed plugin, as an operator reinstall does.
    fn reinstall(&self, output: &Value) {
        install_plugin(
            self.home.path(),
            output,
            self.data,
            self.via,
            self.later,
            false,
        );
    }

    /// The requests whose retry key names a spawn of the job rooted at `root`.
    async fn child_request(&self, root: &str, slot: &str) -> Value {
        let key = gents_store::graphql::escape_graphql_string(&job_spawn_key(root, slot, 0));
        let response = self.access().execute(&format!(
            r#"{{ AgentRequest(filter: {{ retry_key: {{ _eq: "{key}" }} }}) {{ _docID request_id session_id agent_did }} }}"#,
        )).await.unwrap();
        let rows = response["data"]["AgentRequest"].clone();
        assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
        rows[0].clone()
    }

    async fn bodies(&self) -> Vec<String> {
        let response = self.access().execute("{ Plain { body } }").await.unwrap();
        response["data"]["Plain"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["body"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn finish(self) {
        self.node.shutdown().await.expect("shut down test node");
    }
}

fn failed(row: &Value, class: &str) {
    assert_eq!(row["lifecycle_state"], "failed", "{row}");
    assert_eq!(row["tool_failure_class"], class, "{row}");
    assert!(row["job_pin"].is_null(), "{row}");
}

#[nuclei::test]
async fn named_run_source_boundaries_follow_the_model_and_preserve_accepted_arguments() {
    gents_lean_vocab::snapshot().await;
    let step = step0(
        json!({"result": {"answer": 42}}),
        Options {
            settings: Some(worker_settings(JobPolicy {
                dynamic: DynamicMode::Off,
                ..running_policy()
            })),
            ..Default::default()
        },
    )
    .await;
    for (index, case) in gents_lean_vocab::families::plugin_job_source_boundary_dispatch::cases()
        .into_iter()
        .enumerate()
    {
        let name = case.input.name.clone();
        let arguments = json!({
            "argv": case.input.argv,
            "script": case.input.script,
        });
        let call = format!("source-boundary-{index}");
        let answer = step.call_as(&call, &arguments.to_string()).await;
        let row = step.row_of(&call).await;
        let admitted = answer == json!({"answer": 42});
        if admitted {
            assert_eq!(row["lifecycle_state"], "completed", "{name}: {row}");
        } else {
            failed(&row, "policyDenied");
        }
        let dynamic_code_disabled = !admitted
            && answer["message"]
                .as_str()
                .is_some_and(|message| message.contains("job.policy.dynamic"))
            && answer["next"]
                .as_str()
                .is_some_and(|next| next.contains("without a `script`"));
        case.check(
            gents_lean_vocab::families::plugin_job_source_boundary_dispatch::DispatchVerdict {
                admitted,
                dynamic_code_disabled,
                code: answer["code"].as_str().map(str::to_owned),
            },
        );
        let accepted = gents_session::tool_call::query::result::load_tool_call_arguments(
            &step.access(),
            row["_docID"].as_str().unwrap(),
            &step.hook.node_did,
            &step.session_id,
            row["requester_did"].as_str(),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&accepted).unwrap(),
            arguments,
            "{name}"
        );
    }
    step.finish().await;
}

#[nuclei::test]
async fn pinless_effects_are_refused_with_policy_denied() {
    let step = step0(json!({"effects": {}}), Options::default()).await;
    let answer = step.call(r#"{"argv": ["run"]}"#).await;
    assert_eq!(answer["code"], "plugin_job_policy_denied", "{answer}");
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("step 0 effects require a pin"),
        "{answer}"
    );
    failed(&step.row().await, "policyDenied");
    step.finish().await;
}

#[nuclei::test]
async fn pinless_scratch_is_refused() {
    let step = step0(
        json!({"result": "done", "scratch": [{"name": "a.txt", "content": "x"}]}),
        Options::default(),
    )
    .await;
    let answer = step.call(r#"{"argv": ["run"]}"#).await;
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("step 0 scratch requires a pin"),
        "{answer}"
    );
    failed(&step.row().await, "policyDenied");
    step.finish().await;
}

#[nuclei::test]
async fn nested_job_is_refused_at_depth_1_and_2() {
    for depth in [1, 2] {
        let step = step0(
            pinned_result(),
            Options {
                hop: depth,
                ..Default::default()
            },
        )
        .await;
        let answer = step.call(r#"{"argv": ["run"]}"#).await;
        assert_eq!(
            answer["code"], "plugin_job_depth_exceeded",
            "depth {depth}: {answer}"
        );
        failed(&step.row().await, "policyDenied");
        step.finish().await;
    }
}

#[nuclei::test]
async fn pin_under_the_empty_ceiling_is_not_available_with_the_next_call() {
    let step = step0(
        pinned_result(),
        Options {
            settings: None,
            ..Default::default()
        },
    )
    .await;
    let answer = step.call(r#"{"argv": ["run"]}"#).await;
    assert_eq!(answer["code"], "plugin_job_not_available", "{answer}");
    assert_eq!(
        answer["next"],
        "Next: wire it with config [\"pack\",\"wire\",\"<the pack that ships team/plugin>\"] for its `job` block and call it next turn (needs the pack grant; else ask the operator to run `gents config pack wire team/plugin --agent <you>`, then retry next request)"
    );
    failed(&step.row().await, "serviceUnavailable");
    step.finish().await;
}

#[nuclei::test]
async fn engine_guard_refusal_completes_the_call_foreground_failed() {
    let step = step0(
        json!({"result": "done"}),
        Options {
            via: InstalledVia::SelfConfig,
            ..Default::default()
        },
    )
    .await;
    let answer = step.call(r#"{"argv": ["status"]}"#).await;
    assert_eq!(answer["code"], "plugin_job_not_available", "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("team/plugin"),
        "{answer}"
    );
    let row = step.row().await;
    failed(&row, "serviceUnavailable");
    assert_eq!(row["await_mode"], "foreground", "{row}");
    step.finish().await;
}

#[nuclei::test]
async fn job_tool_without_the_runtime_job_driver_fails_before_any_write() {
    let step = step0(
        json!({
            "result": "done",
            "writes": [{"op": "insert", "collection": "Plain", "fields": {"body": "x"}}],
        }),
        Options {
            driver: false,
            data: true,
            ..Default::default()
        },
    )
    .await;
    let answer = step.call(r#"{"argv": ["status"]}"#).await;
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("job tools are bound without the runtime's job driver"),
        "{answer}"
    );
    let row = step.row().await;
    failed(&row, "serviceUnavailable");
    assert!(row["plugin_execution_receipt"].is_null(), "{row}");
    assert!(step.bodies().await.is_empty());
    step.finish().await;
}

fn pinned_result() -> Value {
    serde_json::from_str(&format!(r#"{{"result": "done", {PIN}}}"#)).unwrap()
}

const ARGS: &str = r#"{"argv": ["run"]}"#;

/// A step 0 that adopts a job and starts one child.
fn adopting() -> Value {
    serde_json::from_str(&format!(r#"{{"effects": {{{PIN}, "spawn": [{SPAWN}]}}}}"#)).unwrap()
}

async fn finish_job(step: &Step0, row: &str) {
    let mut lifecycle = crate::call::lifecycle::ToolCallLifecycle::load_by_doc_id_as(
        step.node.clone(),
        step.caller.did().parse().unwrap(),
        row,
        &step.hook.node_did,
        &step.session_id,
        step.hook.active_requester_did().await.as_deref(),
    )
    .await
    .unwrap()
    .unwrap();
    lifecycle
        .bind_agent_signer(step.access().managed_agent_signer())
        .unwrap();
    settle_plugin_job(&mut lifecycle, Settlement::Result(json!("done")))
        .await
        .unwrap();
}

#[nuclei::test]
async fn adoption_commits_flip_pin_progress_effects_and_receipt_in_one_transaction() {
    let step = step0(adopting(), Options::default()).await;
    let answer = step.call(ARGS).await;
    let row = step.row().await;
    let doc = row["_docID"].as_str().unwrap();
    assert_eq!(row["lifecycle_state"], "running", "{row}");
    assert_eq!(row["await_mode"], "background", "{row}");
    assert_eq!(step.pin_of(&row).await.chain_root_doc_id, doc);
    let progress = read_progress(&step.access(), doc).await.unwrap().unwrap();
    assert_eq!(progress.revision, 1);
    assert_eq!(progress.title, "s");
    assert_eq!(progress.state, JobState::Running);
    assert_eq!(progress.spawned, 1);
    assert_eq!(
        (
            progress.budget.total,
            progress.budget.spent,
            progress.budget.remaining
        ),
        (2, 1, 1)
    );
    let child = step.child_request(doc, "s").await;
    assert_eq!(child["session_id"], job_session_id(doc, "s", 0));
    assert_eq!(child["agent_did"], step.worker.did());
    assert_eq!(answer["status"], "running", "{answer}");
    assert_eq!(step.stored_reply(&row).await, answer);
    step.finish().await;
}

#[nuclei::test]
async fn resume_row_copies_the_chain_root_args_digest_handle_and_chain_root() {
    let step = step0(
        adopting(),
        Options {
            later: Later::Idle,
            ..Default::default()
        },
    )
    .await;
    step.call_as("call-1", r#"{"argv": ["run"], "args": {"k": "root"}}"#)
        .await;
    let root = step.row_of("call-1").await;
    let root_id = root["_docID"].as_str().unwrap().to_owned();
    let root_pin = step.pin_of(&root).await;
    let child = step.child_request(&root_id, "s").await;
    crate::call::lifecycle::admission_fixture::complete_child_managed_verified(
        &step.node,
        child["request_id"].as_str().unwrap(),
        "done",
        step.worker.as_ref(),
        step.db.node_identity.clone(),
    )
    .await;
    finish_job(&step, &root_id).await;
    assert_eq!(step.row_of("call-1").await["lifecycle_state"], "completed");
    // The prior row's guest state, which the resume row continues from.
    let evidence = read_step_state(&step.access(), &root_id)
        .await
        .unwrap()
        .and_then(|state| state.evidence)
        .expect("the finished root row keeps its last step's evidence");
    let guest = json!({"phase": "verify", "groups": 2});
    step.access()
        .transact_write("test.guest", |txn| {
            let (root_id, evidence, guest) = (root_id.clone(), evidence.clone(), guest.clone());
            Box::pin(async move {
                crate::background::job::records::write_step_state_in_txn(
                    txn,
                    &root_id,
                    &evidence,
                    None,
                    Some(&guest),
                )
                .await
            })
        })
        .await
        .unwrap();

    let resume = json!({"row_doc_id": root_id, "engine": "current"});
    step.reinstall(&json!({"effects": {
        "pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 2, "handle": "ignored"},
        "resume": resume,
        "spawn": [{"slot": "s2", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}],
    }}));
    let answer = step
        .call_as("call-2", r#"{"argv": ["resume", "root"]}"#)
        .await;
    assert_eq!(answer["status"], "running", "{answer}");
    assert_eq!(
        answer["next"],
        format!(
            "Next: `gents automation job show {}:call-2`",
            step.session_id
        ),
        "{answer}"
    );
    let next = step.row_of("call-2").await;
    let pin = step.pin_of(&next).await;
    assert_eq!(pin.handle, root_pin.handle);
    assert_eq!(pin.chain_root_doc_id, root_id);
    assert_eq!(pin.args_digest, root_pin.args_digest);
    assert_eq!(pin.resume_of.as_deref(), Some(root_id.as_str()));
    let state = read_step_state(&step.access(), next["_docID"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.resume, Some(serde_json::from_value(resume).unwrap()));
    assert_eq!(
        state.guest,
        Some(guest),
        "a resume row continues from the prior row's state"
    );

    let again = step
        .call_as("call-3", r#"{"argv": ["resume", "root"]}"#)
        .await;
    assert_eq!(again["code"], "plugin_job_resume_not_head", "{again}");
    let address = format!("{}:call-2", step.session_id);
    assert_eq!(
        again["message"],
        format!("{root_id} was already resumed by {address}; only a run's newest row resumes"),
        "{again}"
    );
    assert_eq!(
        again["next"],
        format!("Next: `gents automation job show {address}`; the `{TOOL}` help says how a run is resumed"),
        "{again}"
    );
    failed(&step.row_of("call-3").await, "policyDenied");
    step.finish().await;
}

/// A step function that pins what the call's `args.pin` names, so a test can
/// precompute the digest of this fixed text and pass the matching pin (the
/// text itself never contains its own digest).
const PASS_PIN: &str = "module.exports = (i) => i.pin ? {effects: {}} : {effects: {pin: i.args.pin, spawn: [{slot: \"s\", attempt: 0, target: \"t-worker\", prompt: \"go\", title: \"t\"}]}};";

fn digest_of(script: &str) -> String {
    gents_protocol::digest::sha256_hex(script.as_bytes())
}

/// `args` carrying the pin that names `script`.
fn pin_args(script: &str, budget: u32, handle: &str) -> Value {
    let digest = digest_of(script);
    json!({"pin": {"script_id": digest, "source_digest": format!("sha256:{digest}"), "agent_budget": budget, "handle": handle}})
}

/// A declaring plugin runs the call's `script` through the host import: a
/// step-0 spawn adopts with the pin the script returns (here the digest the
/// test computed), the run is `dynamic`, and the job policy applies to it like
/// any dynamic origin.
#[nuclei::test]
async fn a_script_step_through_the_import_adopts_its_pin_as_a_dynamic_run() {
    let step = step0(
        adopting(),
        Options {
            imports: true,
            ..Default::default()
        },
    )
    .await;
    let call =
        json!({"script": PASS_PIN, "agent_budget": 2, "args": pin_args(PASS_PIN, 2, "js-run")});
    let answer = step.call_as("call-1", &call.to_string()).await;
    assert_eq!(answer["status"], "running", "{answer}");
    let row = step.row_of("call-1").await;
    let pin = step.pin_of(&row).await;
    let digest = digest_of(PASS_PIN);
    assert_eq!(pin.script_id, digest);
    assert_eq!(pin.source_digest, format!("sha256:{digest}"));
    assert_eq!(pin.origin, gents_protocol::job::JobOrigin::Dynamic);
    assert_eq!(pin.agent_budget, 2);
    assert_eq!(pin.handle, "js-run");
    let child = step
        .child_request(row["_docID"].as_str().unwrap(), "s")
        .await;
    assert!(
        child["request_id"].is_string(),
        "the spawn became a child request: {child}"
    );
    step.finish().await;
}

/// A script that throws on a later step is one failed invocation: the row
/// stays running under the three-strikes rule (the adoption kicks that later
/// step at once) instead of ending, exactly as before the import.
#[nuclei::test]
async fn a_script_that_throws_on_a_later_step_counts_one_failure_and_keeps_the_run() {
    const THROWS_LATER: &str = "module.exports = (i) => { if (i.pin) { throw new Error(\"boom\") } return {effects: {pin: i.args.pin, spawn: [{slot: \"s\", attempt: 0, target: \"t-worker\", prompt: \"go\", title: \"t\"}]}} };";
    let step = step0(
        adopting(),
        Options {
            imports: true,
            ..Default::default()
        },
    )
    .await;
    let call =
        json!({"script": THROWS_LATER, "agent_budget": 2, "args": pin_args(THROWS_LATER, 2, "h")});
    let answer = step.call_as("call-1", &call.to_string()).await;
    assert_eq!(answer["status"], "running", "{answer}");
    let row = step.row_of("call-1").await;
    assert_eq!(row["lifecycle_state"], "running", "{row}");
    let child = step
        .child_request(row["_docID"].as_str().unwrap(), "s")
        .await;
    assert!(child["request_id"].is_string(), "{child}");
    step.finish().await;
}

#[nuclei::test]
async fn a_script_that_throws_on_step_0_answers_with_the_engines_message() {
    let step = step0(
        adopting(),
        Options {
            imports: true,
            ..Default::default()
        },
    )
    .await;
    let call = json!({"script": "module.exports = () => { throw new Error(\"boom\") }", "agent_budget": 2});
    let answer = step.call_as("call-1", &call.to_string()).await;
    let text = answer.to_string();
    assert!(
        text.contains("plugin team/plugin failed: the script failed: "),
        "{text}"
    );
    assert!(text.contains("boom"), "{text}");
    assert!(!text.contains("did not return a result"), "{text}");
    assert!(!text.contains("plugin exited with code"), "{text}");
    step.finish().await;
}

/// Under `policy.dynamic: check` the script's first spawn is refused like any
/// dynamic run, and a job target outside the caller's configured scope names
/// that scope and the next help call.
#[nuclei::test]
async fn refused_dispatches_name_their_policy_and_next_help() {
    for case in gents_lean_vocab::families::plugin_job_dispatch_refusal::cases() {
        let name = case.input.name.as_str();
        let (step, answer, message) = match name {
            "dynamic_check_spawn_refused" => {
                let step = step0(
                    adopting(),
                    Options {
                        imports: true,
                        settings: Some(worker_settings(JobPolicy {
                            dynamic: DynamicMode::Check,
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                )
                .await;
                let call = json!({"script": PASS_PIN, "agent_budget": 2, "args": pin_args(PASS_PIN, 2, "h")});
                let answer = step.call_as("call-1", &call.to_string()).await;
                (step, answer, "job.policy.dynamic is check")
            }
            "caller_target_unconfigured_refused" => {
                let step = step0(
                    adopting(),
                    Options {
                        caller_targets: false,
                        ..Default::default()
                    },
                )
                .await;
                let args = r#"{"args":{},"agent_budget":2}"#;
                accept_hook_tool_call(&step.hook, "call-1", TOOL, args, None).await;
                let row = step.row_of("call-1").await;
                let bindings = step.hook.tool_bindings();
                let (input, _) = crate::background::job::input::build_step_input(
                    &step.hook.actor_access().unwrap(),
                    step.hook.job_driver.as_ref().unwrap().runtime(),
                    row["_docID"].as_str().unwrap(),
                    crate::background::job::input::StepKind::Step0 {
                        binding: bindings.job_tools.get(TOOL).unwrap(),
                    },
                )
                .await
                .unwrap();
                assert!(input.ceiling.targets.is_empty());
                let action = step
                    .hook
                    .on_tool_call(
                        TOOL,
                        None,
                        "call-1",
                        args,
                        &gents_loop::tool::ToolCallEnvelope::default(),
                    )
                    .await;
                let ToolCallHookAction::Skip { reason } = action else {
                    panic!("job call must return its admission result: {action:?}");
                };
                let answer: Value = serde_json::from_str(&reason).unwrap();
                assert!(
                    answer["next"]
                        .as_str()
                        .unwrap()
                        .contains("agents.target_ids"),
                    "{answer}"
                );
                (step, answer, "caller\u{27}s configured target scope")
            }
            other => panic!("the dispatch fixture cannot build {other}"),
        };
        assert!(
            answer["message"].as_str().unwrap().contains(message),
            "{name}: {answer}"
        );
        assert!(
            answer["next"]
                .as_str()
                .unwrap()
                .contains("tools\",\"update\",\"--help"),
            "{name}: {answer}"
        );
        let row = step.row_of("call-1").await;
        let admitted = row["lifecycle_state"] != "failed";
        if !admitted {
            failed(&row, "policyDenied");
            assert_eq!(step.stored_reply(&row).await, answer);
        }
        let dynamic_code_disabled = answer["next"]
            .as_str()
            .is_some_and(|next| next.contains("without a `script`"));
        case.check(
            gents_lean_vocab::families::plugin_job_dispatch_refusal::DispatchVerdict {
                admitted,
                dynamic_code_disabled,
                code: answer["code"].as_str().map(str::to_owned),
            },
        );
        step.finish().await;
    }
}

/// A call without a `script` is `installed` (Lean `callOrigin`), so the `check`
/// policy, which refuses a dynamic run's first spawn, admits it.
#[nuclei::test]
async fn a_scriptless_call_adopts_as_installed_under_check() {
    let step = step0(
        adopting(),
        Options {
            settings: Some(worker_settings(JobPolicy {
                dynamic: DynamicMode::Check,
                ..Default::default()
            })),
            ..Default::default()
        },
    )
    .await;
    let answer = step
        .call_as("call-1", r#"{"args": {"base": "main"}, "agent_budget": 2}"#)
        .await;
    assert_eq!(answer["status"], "running", "{answer}");
    assert_eq!(
        step.pin_of(&step.row_of("call-1").await).await.origin,
        gents_protocol::job::JobOrigin::Installed
    );
    step.finish().await;
}

/// A step 0 that adopts a job and asks to resume `row`.
fn resuming(row: &str) -> Value {
    json!({"effects": {
        "pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 2, "handle": "h"},
        "resume": {"row_doc_id": row, "engine": "current"},
        "spawn": [{"slot": "s2", "attempt": 0, "target": "worker", "prompt": "go", "title": "t"}],
    }})
}

#[nuclei::test]
async fn resume_of_a_missing_row_names_the_cause_and_the_next_call() {
    let step = step0(resuming("no-such-row"), idle()).await;
    let refused = step
        .call_as("call-1", r#"{"argv": ["resume", "gone"]}"#)
        .await;
    assert_eq!(refused["code"], "plugin_job_resume_unknown", "{refused}");
    assert_eq!(
        refused["message"], "no job row no-such-row exists to resume",
        "{refused}"
    );
    assert_eq!(
        refused["next"],
        format!(
            "Next: `gents automation job show <address>` with the address the run's receipt printed; the `{TOOL}` help says how a run is resumed"
        ),
        "{refused}"
    );
    failed(&step.row_of("call-1").await, "policyDenied");
    step.finish().await;
}

#[nuclei::test]
async fn adoption_writes_no_execution_receipt() {
    let step = step0(adopting(), Options::default()).await;
    step.call(ARGS).await;
    let row = step.row().await;
    assert!(row["plugin_execution_receipt"].is_null(), "{row}");
    let state = read_step_state(&step.access(), row["_docID"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let evidence = state.evidence.expect("step 0's evidence is stored");
    assert_eq!(evidence.coordinate, "team/plugin");
    assert!(evidence.output_digest.is_some());
    assert_eq!(state.resume, None);
    step.finish().await;
}

#[nuclei::test]
async fn background_receipt_shows_address_handle_script_id_and_tier_line() {
    let output = json!({"effects": {
        "pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 2, "handle": "h"},
        "spawn": [{"slot": "s", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}],
        "progress": {
            "title": "flow", "state": "running", "phases": [], "active": [], "spawned": 0,
            "budget": {"total": 2, "spent": 0, "remaining": 2},
            "last_event": "dynamic script, run mode", "observed_terminal_children": 0,
        },
    }});
    let step = step0(output, Options::default()).await;
    let answer = step.call(ARGS).await;
    assert_eq!(answer["address"], format!("{}:call-1", step.session_id));
    assert_eq!(answer["handle"], "h");
    assert_eq!(answer["script_id"], "s");
    assert_eq!(answer["tier"], "dynamic script, run mode");
    let row = step.row().await;
    let progress = read_progress(&step.access(), row["_docID"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(progress.title, "flow");
    assert_eq!(progress.last_event, "dynamic script, run mode");
    step.finish().await;
}

/// A pin that does not name the call's script is refused: a script cannot
/// claim another source's digest as its own, so the run cannot pass as that
/// source.
#[nuclei::test]
async fn a_pin_that_does_not_name_the_calls_script_is_refused() {
    let step = step0(
        adopting(),
        Options {
            imports: true,
            ..Default::default()
        },
    )
    .await;
    let forged = json!({"pin": {"script_id": "s", "source_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000", "agent_budget": 2, "handle": "h"}});
    let call = json!({"script": PASS_PIN, "agent_budget": 2, "args": forged});
    let answer = step.call_as("call-1", &call.to_string()).await;
    assert_eq!(answer["code"], "plugin_job_pin_mismatch", "{answer}");
    step.finish().await;
}

/// Under `policy.dynamic: off` a call that carries a `script` runs dynamic
/// code whatever its `argv`, so a pinless script answer is refused.
#[nuclei::test]
async fn a_script_without_argv_is_refused_under_off() {
    let step = step0(
        adopting(),
        Options {
            imports: true,
            settings: Some(worker_settings(JobPolicy {
                dynamic: DynamicMode::Off,
                ..Default::default()
            })),
            ..Default::default()
        },
    )
    .await;
    let call = json!({"script": "module.exports = () => ({result: {answer: 42}})"});
    let answer = step.call_as("call-1", &call.to_string()).await;
    assert_eq!(answer["code"], "plugin_job_policy_denied", "{answer}");
    step.finish().await;
}

/// A step 0 answer `body` (the object's members) with the guest pin beside it.
fn pinned(body: &str) -> Value {
    serde_json::from_str(&format!("{{{body}, {PIN}}}")).unwrap()
}

impl Step0 {
    /// The Continuation completions appended for the tool call row.
    async fn continuation_notices(&self, row: &Value) -> usize {
        let key =
            gents_protocol::background_completion::background_completion_notification_message_key(
                row["_docID"].as_str().unwrap(),
                "tool",
            );
        let notices = self
            .access()
            .execute(&format!(
                r#"{{ AgentMessage(filter: {{ message_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&key),
            ))
            .await
            .unwrap();
        notices["data"]["AgentMessage"].as_array().unwrap().len()
    }
}

#[nuclei::test]
async fn step0_budget_pause_with_a_pin_settles_paused_inline_and_is_resumable() {
    let step = step0(
        pinned(r#""suspend": {"kind": "pause", "reason": "budget_exceeded", "message": "out of budget"}"#),
        Options::default(),
    )
    .await;
    let answer = step.call(ARGS).await;
    assert_eq!(
        answer,
        json!({"status": "paused", "reason": "budget_exceeded", "message": "out of budget"})
    );
    let row = step.row().await;
    let doc = row["_docID"].as_str().unwrap().to_owned();
    assert_eq!(row["lifecycle_state"], "completed", "{row}");
    assert_eq!(row["await_mode"], "background", "{row}");
    let progress = read_progress(&step.access(), &doc).await.unwrap().unwrap();
    assert_eq!(progress.state, JobState::Paused);
    assert_eq!(
        progress.pause_reason,
        Some(gents_protocol::job::JobPauseReason::BudgetExceeded)
    );
    assert_eq!(step.stored_reply(&row).await, answer);
    assert_eq!(step.continuation_notices(&row).await, 0);

    step.reinstall(&json!({"effects": {
        "pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 3, "handle": "h"},
        "resume": {"row_doc_id": doc, "engine": "current", "budget": 3},
        "spawn": [{"slot": "s2", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}],
    }}));
    let resumed = step.call_as("call-2", r#"{"argv": ["resume", "h"]}"#).await;
    assert_eq!(resumed["status"], "running", "{resumed}");
    let next = step.pin_of(&step.row_of("call-2").await).await;
    assert_eq!((next.agent_budget, next.chain_root_doc_id), (3, doc));
    step.finish().await;
}

#[nuclei::test]
async fn step0_result_with_scratch_and_a_pin_completes_with_the_file_present() {
    let step = step0(
        pinned(r#""result": "done", "scratch": [{"name": "a.txt", "content": "x"}]"#),
        Options {
            cwd: true,
            ..Default::default()
        },
    )
    .await;
    let answer = step.call(ARGS).await;
    assert_eq!(answer, json!("done"));
    let row = step.row().await;
    assert_eq!(row["lifecycle_state"], "completed", "{row}");
    assert_eq!(
        std::fs::read_to_string(
            step.cwd
                .as_ref()
                .unwrap()
                .path()
                .join(".gents/workflows/runs/call-1/a.txt")
        )
        .unwrap(),
        "x"
    );
    step.finish().await;
}

#[nuclei::test]
async fn pinned_step0_terminal_adopts_and_settles_in_one_transaction() {
    let step = step0(pinned(r#""result": "done""#), Options::default()).await;
    accept_hook_tool_call(&step.hook, "call-1", TOOL, ARGS, None).await;
    let row = step.row().await;
    let doc = row["_docID"].as_str().unwrap().to_owned();
    crate::call::lifecycle::delivery::fail_next_terminal_for_test(&doc);
    let action = step
        .hook
        .on_tool_call(
            TOOL,
            None,
            "call-1",
            ARGS,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    let ToolCallHookAction::Skip { reason } = action else {
        panic!("a job tool call is answered by its hook: {action:?}");
    };
    assert_eq!(reason, "done");
    assert!(!crate::call::lifecycle::delivery::terminal_failure_pending_for_test(&doc));
    let row = step.row().await;
    assert_eq!(row["lifecycle_state"], "completed", "{row}");
    assert_eq!(row["await_mode"], "background", "{row}");
    assert_eq!(step.pin_of(&row).await.chain_root_doc_id, doc);
    let progress = read_progress(&step.access(), &doc).await.unwrap().unwrap();
    assert_eq!(progress.revision, 1);
    let state = read_step_state(&step.access(), &doc)
        .await
        .unwrap()
        .unwrap();
    let stored: gents_protocol::plugin::PluginExecutionReceipt =
        serde_json::from_value(row["plugin_execution_receipt"].clone()).unwrap();
    assert_eq!(Some(stored), state.evidence);
    assert_eq!(step.continuation_notices(&row).await, 0);
    step.finish().await;
}

#[nuclei::test]
async fn pinned_step0_with_a_write_outside_the_grant_completes_foreground_failed() {
    const WRITE: &str = r#"{"op": "insert", "collection": "Other", "fields": {"body": "x"}}"#;
    let outputs = [
        pinned(&format!(r#""result": "done", "writes": [{WRITE}]"#)),
        serde_json::from_str(&format!(
            r#"{{"effects": {{{PIN}, "spawn": [{SPAWN}], "writes": [{WRITE}]}}}}"#
        ))
        .unwrap(),
    ];
    for output in outputs {
        let step = step0(
            output,
            Options {
                data: true,
                ..Default::default()
            },
        )
        .await;
        let answer = step.call(ARGS).await;
        assert_eq!(answer["status"], "failed", "{answer}");
        assert!(
            answer["message"]
                .as_str()
                .unwrap()
                .contains("writes were refused and nothing was committed"),
            "{answer}"
        );
        failed(&step.row().await, "policyDenied");
        assert!(step.bodies().await.is_empty());
        step.finish().await;
    }
}

fn idle() -> Options {
    Options {
        later: Later::Idle,
        ..Default::default()
    }
}

/// A non-job answer whose `control` names each `(row, kind)`.
fn controlling(entries: &[(&str, &str)]) -> Value {
    let control: Vec<Value> = entries
        .iter()
        .map(|(row, kind)| json!({"row_doc_id": row, "kind": kind}))
        .collect();
    json!({"result": "controlled", "control": control})
}

impl Step0 {
    async fn interrupted(&self, doc_id: &str) -> bool {
        gents_session::request::interrupt::request_interrupted_at_by_doc_id_with_access(
            &self.access(),
            doc_id,
        )
        .await
        .unwrap()
        .is_some()
    }

    /// Adopts a running job with one live child; returns the job row and
    /// the child request's document ids.
    async fn running_job(&self) -> (String, String) {
        let answer = self.call(ARGS).await;
        assert_eq!(answer["status"], "running", "{answer}");
        let job = self.row().await["_docID"].as_str().unwrap().to_owned();
        // The step the adoption kicked ends with a second progress revision;
        // a reinstall before then would make it fail the job closed.
        gents_store::test_support::read_when_changed(
            &self.access(),
            "AgentToolCall",
            "adopted job progress revision >= 2",
            async || {
                let revision = read_progress(&self.access(), &job)
                    .await
                    .unwrap()
                    .unwrap()
                    .revision;
                if revision >= 2 {
                    Ok(())
                } else {
                    Err(revision)
                }
            },
        )
        .await;
        let child = self.child_request(&job, "s").await["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        (job, child)
    }

    /// Ends the non-job call `call_id` and gives its row a job pin of
    /// another plugin in the calling session.
    async fn other_plugin_job(&self, call_id: &str) -> String {
        self.reinstall(&json!({"result": "x"}));
        self.call_as(call_id, ARGS).await;
        let doc = self.row_of(call_id).await["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let pin = fixture_job_pin();
        self.access()
            .transact_write("test.other_plugin_pin", |txn| {
                let (doc, pin) = (&doc, &pin);
                Box::pin(async move { write_pin_in_txn(txn, doc, pin).await })
            })
            .await
            .unwrap();
        doc
    }

    async fn state_of(&self, call_id: &str) -> String {
        self.row_of(call_id).await["lifecycle_state"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[nuclei::test]
async fn non_job_pause_ends_an_own_running_job_completed_paused() {
    let step = step0(adopting(), idle()).await;
    let (job, child) = step.running_job().await;
    step.reinstall(&controlling(&[(&job, "pause")]));
    step.call_as("call-2", ARGS).await;
    let row = step.row_of("call-1").await;
    assert_eq!(row["lifecycle_state"], "completed", "{row}");
    let progress = read_progress(&step.access(), &job).await.unwrap().unwrap();
    assert_eq!(progress.state, JobState::Paused);
    assert!(step.interrupted(&child).await);
    step.finish().await;
}

/// How the runtime Node shows its hop cap to a later step whose Agent cannot
/// see that Node: a cap the runtime may use, or a Node whose `runtime_reader`
/// is revoked, which the hosting runtime still reads but may not use
/// (`Identity.Household.runtimeMayUse`).
#[derive(Clone, Copy, Debug)]
enum NodeHopCap {
    Hidden(Option<u32>),
    Unusable,
}

impl Step0 {
    async fn observe_node_hop_cap(&self, cap: NodeHopCap) {
        let node_did = self.db.node_identity.did();
        let visible = self.access().execute("{ Node { _docID } }").await.unwrap();
        assert_eq!(visible["data"]["Node"], json!([]), "{visible}");
        match cap {
            NodeHopCap::Hidden(None) => {}
            NodeHopCap::Hidden(Some(cap)) => {
                self.owner
                    .transact_write("test.plugin_job_hop_cap", |txn| {
                        Box::pin(async move {
                            let (_, mut node) = gents_documents::read_desired_state_record_in_txn(
                                txn,
                                gents_store::collection::Collection::Node,
                                node_did,
                                node_did,
                            )
                            .await?
                            .ok_or_else(|| anyhow::anyhow!("owned Node is unavailable"))?;
                            node["max_request_hop"] = json!(cap);
                            let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                                gents_documents::DesiredStateApplyDocument {
                                    collection: gents_store::collection::Collection::Node,
                                    add: node.clone(),
                                    update: node,
                                },
                            ])?;
                            gents_documents::apply_desired_state_plan(
                                txn,
                                &plan,
                                &gents_inference::resolved::ProviderProfilePolicy,
                            )
                            .await
                        })
                    })
                    .await
                    .unwrap();
            }
            NodeHopCap::Unusable => {
                gents_store::config_client::ConfigAccess::local_as(
                    self.node.clone(),
                    node_did.parse().unwrap(),
                )
                .grant_node_permission(
                    &self.user.did().parse().unwrap(),
                    gents_store::config_client::NodePermission::DacRelationDelete,
                )
                .await
                .unwrap();
                let node = self.owner.execute("{ Node { _docID } }").await.unwrap();
                self.owner
                    .delete_actor_relationship(
                        "Node",
                        node["data"]["Node"][0]["_docID"].as_str().unwrap(),
                        "runtime_reader",
                        &node_did.parse().unwrap(),
                    )
                    .await
                    .unwrap();
            }
        }
    }

    async fn run_later_step(&self, row: &str) -> crate::background::job::driver::StepOutcome {
        let driver = self.hook.job_driver.as_ref().unwrap();
        crate::background::job::driver::run_step(
            driver.runtime(),
            row,
            &self.caller.did().parse().unwrap(),
        )
        .await
        .unwrap()
    }

    async fn closed_output(&self, row: &str) -> Value {
        let tool = crate::call::lifecycle::ToolCallLifecycle::load_by_doc_id_as(
            self.node.clone(),
            self.caller.did().parse().unwrap(),
            row,
            &self.hook.node_did,
            &self.session_id,
            self.hook.active_requester_did().await.as_deref(),
        )
        .await
        .unwrap()
        .unwrap();
        match gents_session::session::tool_output_rows::observe_canonical_tool_output_with_access(
            &self.access(),
            row,
            tool.request_doc_id().unwrap(),
            tool.session_id(),
            tool.node_did(),
            tool.requester_did(),
        )
        .await
        .unwrap()
        {
            gents_session::session::tool_output_rows::CanonicalToolOutputObservation::Closed(
                output,
            ) => serde_json::from_str(&output).unwrap(),
            gents_session::session::tool_output_rows::CanonicalToolOutputObservation::Open(
                output,
            ) => {
                panic!("job row output is still open: {output}")
            }
        }
    }
}

impl Step0 {
    async fn child_requests(&self, root: &str, slot: &str) -> usize {
        let key = gents_store::graphql::escape_graphql_string(&job_spawn_key(root, slot, 0));
        let response = self
            .access()
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ retry_key: {{ _eq: "{key}" }} }}) {{ _docID }} }}"#,
            ))
            .await
            .unwrap();
        response["data"]["AgentRequest"].as_array().unwrap().len()
    }
}

#[nuclei::test]
async fn non_job_step0_answers_settle_the_calling_row_as_the_lean_model_says() {
    use gents_lean_vocab::families::plugin_job_dispatch_non_job::Step0Observed;

    for case in gents_lean_vocab::families::plugin_job_dispatch_non_job::cases() {
        let input = &case.input;
        let result = json!({"answer": 42});
        let first = if input.control.is_empty() {
            let mut answer = json!({"result": result});
            if input.writes > 0 {
                answer["writes"] = (0..input.writes)
                    .map(|index| {
                        json!({"op": "insert", "collection": "Plain", "fields": {"body": format!("x-{index}")}})
                    })
                    .collect();
            }
            answer
        } else {
            adopting()
        };
        let step = step0(
            first,
            Options {
                data: input.writes > 0,
                later: Later::Idle,
                ..Default::default()
            },
        )
        .await;
        let mut own = None;
        let mut call = "call-1";
        let mut guest_result = result;
        if !input.control.is_empty() {
            let (job, child) = step.running_job().await;
            let mut entries = Vec::new();
            call = "call-2";
            for entry in &input.control {
                let row = match entry.target.as_str() {
                    "own" => job.clone(),
                    "foreign" => {
                        call = "call-3";
                        step.other_plugin_job("call-2").await
                    }
                    other => panic!("unknown control target {other}"),
                };
                entries.push((row, entry.kind.clone()));
            }
            let entries = entries
                .iter()
                .map(|(row, kind)| (row.as_str(), kind.as_str()))
                .collect::<Vec<_>>();
            let answer = controlling(&entries);
            guest_result = answer["result"].clone();
            step.reinstall(&answer);
            own = Some(child);
        }
        let answer = step.call_as(call, ARGS).await;
        let row = step.row_of(call).await;
        let code = answer
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let answered = if answer == guest_result {
            "result"
        } else if code.is_some() {
            "refusal"
        } else {
            panic!("step 0 answered neither its result nor a refusal: {answer}")
        };
        let (own_job_state, own_child_interrupted) = match &own {
            Some(child) => (
                Some(step.state_of("call-1").await),
                Some(step.interrupted(child).await),
            ),
            None => (None, None),
        };
        case.check(Step0Observed {
            answered: answered.to_owned(),
            code,
            failure_class: row["tool_failure_class"].as_str().map(str::to_owned),
            state: row["lifecycle_state"].as_str().unwrap().to_owned(),
            await_mode: row["await_mode"].as_str().unwrap().to_owned(),
            pinned: !row["job_pin"].is_null(),
            receipt: !row["plugin_execution_receipt"].is_null(),
            committed_writes: u64::try_from(step.bodies().await.len()).unwrap(),
            own_job_state,
            own_child_interrupted,
        });
        step.finish().await;
    }
}

#[nuclei::test]
async fn step0_adoptions_suffix_handles_and_keep_scratch_by_call_as_the_lean_model_says() {
    use gents_lean_vocab::families::plugin_job_dispatch_adoptions::Adopted;
    use gents_lean_vocab::families::plugin_job_dispatch_adoptions::ScratchFile;

    for case in gents_lean_vocab::families::plugin_job_dispatch_adoptions::cases() {
        let input = &case.input;
        let output = json!({"effects": {
            "pin": {"script_id": "s", "source_digest": "sha256:s", "agent_budget": 2, "handle": input.handle},
            "spawn": [{"slot": "s", "attempt": 0, "target": "t-worker", "prompt": "go", "title": "t"}],
            "scratch": [{"name": input.scratch_name, "content": input.scratch_content}],
        }});
        let step = step0(
            output,
            Options {
                cwd: true,
                ..Default::default()
            },
        )
        .await;
        for call in &input.call_ids {
            step.call_as(call, ARGS).await;
        }
        let mut handles = Vec::new();
        for call in &input.call_ids {
            handles.push(step.pin_of(&step.row_of(call).await).await.handle);
        }
        let runs = step
            .cwd
            .as_ref()
            .unwrap()
            .path()
            .join(".gents/workflows/runs");
        let mut scratch_files = Vec::new();
        let mut dirs = std::fs::read_dir(&runs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        dirs.sort();
        for dir in dirs {
            let mut files = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            files.sort();
            for file in files {
                let relative = file
                    .strip_prefix(step.cwd.as_ref().unwrap().path())
                    .unwrap();
                scratch_files.push(ScratchFile {
                    path: format!("./{}", relative.to_str().unwrap()),
                    content: std::fs::read_to_string(&file).unwrap(),
                });
            }
        }
        let handle_dirs = handles
            .iter()
            .filter(|handle| runs.join(handle).exists())
            .cloned()
            .collect();
        case.check(Adopted {
            handles,
            scratch_files,
            handle_dirs,
        });
        step.finish().await;
    }
}

/// A later step uses the runtime Node's hop cap as the runtime: the Agent's
/// own Node visibility is not an unset cap, and a Node the runtime may not use
/// bounds every spawn at hop 0.
#[nuclei::test]
async fn later_steps_read_the_runtime_hop_cap_as_the_lean_model_says() {
    use crate::background::job::driver::StepOutcome;
    use gents_lean_vocab::families::plugin_job_dispatch_later_step::LaterObserved;

    for case in gents_lean_vocab::families::plugin_job_dispatch_later_step::cases() {
        let input = &case.input;
        let cap = if input.node_usable {
            NodeHopCap::Hidden(input.cap.map(|cap| u32::try_from(cap).unwrap()))
        } else {
            NodeHopCap::Unusable
        };
        let step = step0(
            adopting(),
            Options {
                later: if input.spawn {
                    Later::Spawn
                } else {
                    Later::Idle
                },
                kicks: false,
                node_owned_config: !input.node_usable,
                ..Default::default()
            },
        )
        .await;
        let answer = step.call(ARGS).await;
        assert_eq!(answer["status"], "running", "{cap:?}: {answer}");
        let doc = step.row().await["_docID"].as_str().unwrap().to_owned();
        step.observe_node_hop_cap(cap).await;
        let code = match step.run_later_step(&doc).await {
            StepOutcome::Refused(refusal) => {
                let code = refusal.code().map(str::to_owned);
                assert_eq!(
                    step.closed_output(&doc).await["code"].as_str(),
                    code.as_deref(),
                    "{cap:?}"
                );
                code
            }
            _ => None,
        };
        let row = step.row().await;
        let spawned_later = step.child_requests(&doc, "later").await == 1;
        if spawned_later {
            assert_eq!(
                step.child_request(&doc, "later").await["agent_did"],
                step.worker.did(),
                "{cap:?}"
            );
        }
        case.check(LaterObserved {
            code,
            row_state: row["lifecycle_state"].as_str().unwrap().to_owned(),
            spawned_later,
        });
        step.finish().await;
    }
}
