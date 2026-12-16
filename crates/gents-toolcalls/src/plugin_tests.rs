use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gents_pack::plugin::{PluginBudget, PluginOutcome, PluginVerdict};
use gents_plugin_exec::data::StampContext;
use gents_plugin_exec::job_calls;
use gents_plugin_exec::rounds::{drive, HostCalls, Round};
use gents_plugin_exec::tool_calls;
use serde_json::{json, Value};

use crate::background::job::job_calls::JobCaller;
use gents_session::tool_control::background_status::ProcessControlScope;

mod executor;

fn job_tool_ref(job: Option<serde_json::Value>) -> gents_documents::PluginToolRef {
    gents_documents::PluginToolRef {
        plugin: "team/plugin".into(),
        digest: None,
        tool_calls: false,
        input_fields: Vec::new(),
        job: job.map(|job| serde_json::from_value(job).unwrap()),
    }
}

fn job_resolutions() -> (
    tempfile::TempDir,
    Vec<(
        gents_documents::PluginToolRef,
        Option<gents_pack::plugin::store::InstalledPlugin>,
    )>,
) {
    let (home, plain) = gents_pack::plugin::test_fixtures::installed_echo();
    let mut job_capable = plain.clone();
    job_capable.declaration.job = gents_protocol::job::PluginJobDeclaration(true);
    let mut not_job = job_tool_ref(None);
    not_job.plugin = "team/plain".into();
    let mut not_installed = job_tool_ref(None);
    not_installed.plugin = "team/missing".into();
    let resolutions = vec![
        (job_tool_ref(None), Some(job_capable)),
        (not_job, Some(plain)),
        (not_installed, None),
    ];
    (home, resolutions)
}

#[test]
fn job_tools_are_bound_only_for_job_capable_plugins() {
    let (_home, resolutions) = job_resolutions();
    let job_tools = crate::background::job::JobBinding::bind_all(&resolutions);
    assert_eq!(
        job_tools.keys().collect::<Vec<_>>(),
        vec!["plugin"],
        "only the entry whose installed plugin declares job: true binds"
    );
    let binding = &job_tools["plugin"];
    assert_eq!(binding.tool_name, "plugin");
    assert_eq!(binding.plugin, job_tool_ref(None));
    assert_eq!(
        binding.settings, None,
        "an absent block binds as the empty ceiling"
    );
}

#[test]
fn plugin_child_call_naming_a_job_tool_uses_the_selected_surface() {
    let (_home, resolutions) = job_resolutions();
    let job_tools: BTreeSet<String> = crate::background::job::JobBinding::bind_all(&resolutions)
        .into_keys()
        .collect();
    assert!(tool_calls::supported("plugin", &job_tools));
    assert!(tool_calls::supported("plain", &job_tools));
}

#[test]
fn supported_routes_conform_to_lean() {
    gents_lean_vocab::families::plugin_resources_supported_routes::replay::<String>(|i| {
        let names: Vec<&str> = match i.route.as_str() {
            "hook_owned" => crate::call::hook::persistence::HookOwnedTool::ROUTES
                .iter()
                .map(|(name, _)| *name)
                .collect(),
            "ordinary" => vec!["bash", "query", "charts", "call_tool", "configure"],
            route => panic!("unknown route {route}"),
        };
        let observed: BTreeSet<bool> = names
            .into_iter()
            .map(|name| tool_calls::supported(name, &BTreeSet::new()))
            .collect();
        assert_eq!(observed.len(), 1, "route {} splits its tools", i.route);
        gents_lean_vocab::families::plugin_resources_supported_routes::SupportedOutput {
            supported: observed.into_iter().all(|value| value),
        }
    });
}

#[nuclei::test]
async fn a_job_step_keeps_its_stored_state_across_rounds() {
    let node_db = gents_store::test_support::TestStore::start(
        "a-job-step-keeps-its-stored-state-across",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let caller = JobCaller::new(
        node.clone(),
        ProcessControlScope {
            request_id: "r".into(),
            session_id: "s".into(),
            node_did: "did:n".into(),
            requester_did: None,
        },
        StampContext::JobStep {
            caller_did: "did:n".into(),
            session_id: "s".into(),
            request_doc_id: "r".into(),
            tool_call_doc_id: "t".into(),
            job_row_doc_id: "t".into(),
            chain_root_doc_id: "t".into(),
        },
    );
    let calls = HostCalls {
        jobs: job_calls::Session::for_call(true, "team/plugin", Some(caller.into_host())),
        ..HostCalls::default()
    };
    let ask = json!([{"id": "a", "child_output": {"slots": ["s"], "offset": 0, "limit": 1}}]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let round: Round = {
        let seen = seen.clone();
        Arc::new(move |input: Value, _| {
            let mut seen = seen.lock().unwrap();
            seen.push(input["state"].clone());
            let output = match seen.len() {
                1 => json!({"job_calls": {"requests": ask}}),
                2 => json!({"job_calls": {"requests": ask, "state": {"n": 2}}}),
                _ => json!({"result": "done"}),
            };
            Ok(PluginOutcome {
                verdict: PluginVerdict::Success,
                output,
                diagnostics: String::new(),
                fuel_used: 0,
                wall_ms: 0,
            })
        })
    };
    let budget = PluginBudget {
        fuel: None,
        memory_bytes: 1 << 20,
        wall_clock: Duration::from_secs(5),
        max_output_bytes: 1 << 20,
        max_rounds: gents_pack::plugin::DEFAULT_MAX_ROUNDS,
    };
    let outcome = drive(calls, json!({"state": {"n": 1}}), budget, round)
        .await
        .unwrap();
    assert_eq!(
        outcome.verdict,
        PluginVerdict::Success,
        "{}",
        outcome.diagnostics
    );
    assert_eq!(
        *seen.lock().unwrap(),
        [json!({"n": 1}), json!({"n": 1}), json!({"n": 2})]
    );
    node.shutdown().await.expect("node shutdown");
}
