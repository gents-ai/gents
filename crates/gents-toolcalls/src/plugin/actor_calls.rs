//! `actor_calls`: the round service that forwards foreground plugin requests to
//! sibling background WASM actors in the same owning pack via [`PackActorCallRouter`].

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gents_pack::actor::{
    decode_actor_payload_b64, encode_actor_payload_b64, PackActorCallRouter, SiblingActorCall,
    DEFAULT_ACTOR_CALL_TIMEOUT,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

const MAX_REQUESTS_PER_ROUND: usize = 16;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActorCallRequest {
    pub id: String,
    pub actor: String,
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub payload_b64: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// The requests of one `actor_calls` round.
pub struct Batch {
    pub requests: Vec<ActorCallRequest>,
    pub state: Option<Value>,
}

/// The output's `actor_calls.requests` array and optional `actor_calls.state`;
/// an `actor_calls` that is not an object (such as the echoed `true`) is no request.
pub fn parse_batch(output: &Value) -> Result<Option<Batch>, String> {
    let Some(calls) = output.get("actor_calls").and_then(Value::as_object) else {
        return Ok(None);
    };
    let requests = calls
        .get("requests")
        .filter(|requests| requests.is_array())
        .ok_or("actor_calls.requests must be an array")?;
    let requests: Vec<ActorCallRequest> = serde_json::from_value(requests.clone()).map_err(
        |error| {
            format!(
                "actor_calls.requests needs {{id, actor, payload|payload_b64, timeout_ms?}} entries: {error}"
            )
        },
    )?;
    let mut ids = BTreeSet::new();
    if requests.is_empty()
        || requests.len() > MAX_REQUESTS_PER_ROUND
        || requests.iter().any(|request| {
            request.id.is_empty() || request.actor.is_empty() || !ids.insert(request.id.as_str())
        })
    {
        return Err(format!(
            "actor_calls.requests needs 1 to {MAX_REQUESTS_PER_ROUND} requests with distinct nonempty ids and nonempty actor names"
        ));
    }
    Ok(Some(Batch {
        requests,
        state: calls.get("state").filter(|state| !state.is_null()).cloned(),
    }))
}

pub struct Session {
    router: Arc<PackActorCallRouter>,
    namespace: String,
    owner_pack: Option<String>,
    allowed_targets: Vec<String>,
    caller_did: String,
}

impl Session {
    pub fn for_call(
        router: Option<Arc<PackActorCallRouter>>,
        namespace: &str,
        owner_pack: Option<&str>,
        allowed_targets: &[String],
        caller_did: Option<&str>,
    ) -> Option<Self> {
        if allowed_targets.is_empty() {
            return None;
        }
        let router = router?;
        Some(Self {
            router,
            namespace: namespace.to_owned(),
            owner_pack: owner_pack.map(str::to_owned),
            allowed_targets: allowed_targets.to_vec(),
            caller_did: caller_did.unwrap_or_default().to_owned(),
        })
    }

    pub async fn serve(
        &self,
        requests: Vec<ActorCallRequest>,
        serve_deadline: Instant,
    ) -> Map<String, Value> {
        let mut results = Map::new();
        for request in requests {
            let id = request.id;
            let payload = match (request.payload, request.payload_b64) {
                (Some(val), None) => match serde_json::to_vec(&val) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        results.insert(
                            id,
                            json!({ "ok": false, "error": format!("encode payload JSON: {err}") }),
                        );
                        continue;
                    }
                },
                (None, Some(b64)) => match decode_actor_payload_b64(&b64) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        results.insert(id, json!({ "ok": false, "error": err }));
                        continue;
                    }
                },
                (Some(_), Some(_)) => {
                    results.insert(
                        id,
                        json!({ "ok": false, "error": "specify exactly one of `payload` or `payload_b64`" }),
                    );
                    continue;
                }
                (None, None) => {
                    results.insert(
                        id,
                        json!({ "ok": false, "error": "actor call requires `payload` or `payload_b64`" }),
                    );
                    continue;
                }
            };
            let remaining = serve_deadline.saturating_duration_since(Instant::now());
            let requested = request
                .timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_ACTOR_CALL_TIMEOUT);
            let timeout = requested.min(remaining).max(Duration::from_millis(1));
            let target_coordinate = format!("{}/{}", self.namespace, request.actor);
            let outcome = self
                .router
                .call(SiblingActorCall {
                    target_name: &request.actor,
                    target_coordinate: &target_coordinate,
                    caller_allowed_targets: &self.allowed_targets,
                    caller_owner_pack: self.owner_pack.as_deref(),
                    caller_did: &self.caller_did,
                    payload,
                    timeout,
                })
                .await;
            let answer = match outcome {
                Ok(bytes) => {
                    let mut entry = Map::new();
                    entry.insert("ok".into(), Value::Bool(true));
                    entry.insert(
                        "payload_b64".into(),
                        Value::String(encode_actor_payload_b64(&bytes)),
                    );
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) {
                        entry.insert("payload".into(), parsed);
                    }
                    Value::Object(entry)
                }
                Err(err) => json!({ "ok": false, "error": err.to_string() }),
            };
            results.insert(id, answer);
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::rounds::{drive, HostCalls};
    use gents_pack::actor::run_actor;
    use gents_pack::pack::{HostImport, PackPlugin, PluginActorDeclaration};
    use gents_pack::plugin::store::InstalledPlugin;
    use gents_pack::plugin::test_fixtures::build_plugin_afb;
    use gents_pack::plugin::{PluginBudget, PluginOutcome, PluginVerdict};
    use gents_store::node_extension::Extensions;
    use gents_store::test_support::{TestStore, STALL_CEILING, UNREACHED_DEADLINE};
    use nuclei::sync::CancellationToken;

    #[nuclei::test]
    async fn foreground_round_calls_sibling_background_wasm_actor_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");
        let router = PackActorCallRouter::new();

        // Background WASM actor: reads one `ActorEvent::Call` and replies with JSON `{"committed":42}`.
        let next_req = format!(
            r#"{{"op":"next_event","timeout_ms":{}}}"#,
            UNREACHED_DEADLINE.as_millis()
        );
        let reply_payload = encode_actor_payload_b64(br#"{"committed":42}"#);
        let reply_req = format!(
            r#"{{"op":"call_reply","call_id":"call-1","ok":true,"payload_b64":"{reply_payload}"}}"#
        );
        let wat = format!(
            r#"(module
                (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
                (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
                (memory (export "memory") 2)
                (data (i32.const 1024) "{next_esc}")
                (data (i32.const 2048) "{reply_esc}")
                (func (export "_start")
                    (drop (call $host_call (i32.const 1024) (i32.const {next_len})))
                    (drop (call $read_result (i32.const 4096) (i32.const 4096)))
                    (drop (call $host_call (i32.const 2048) (i32.const {reply_len})))
                )
            )"#,
            next_esc = next_req.replace('"', "\\\""),
            next_len = next_req.len(),
            reply_esc = reply_req.replace('"', "\\\""),
            reply_len = reply_req.len(),
        );
        let actor_record = InstalledPlugin {
            namespace: "gents".into(),
            name: "raft_actor".into(),
            version: "0.1.0".into(),
            digest: "4".repeat(64),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "raft_actor".into(),
                description: "test background actor".into(),
                artifact: "plugins/raft_actor.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: false,
                    p2p_protocols: Vec::new(),
                    watch_collections: Vec::new(),
                    accept_calls: true,
                    tick_ms: None,
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/raft".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };

        let actor_handle = nuclei::spawn({
            let node = Arc::clone(&store.node);
            let router = Arc::clone(&router);
            let afb = build_plugin_afb(&wat);
            async move {
                run_actor(
                    node,
                    None,
                    Some(router),
                    actor_record,
                    afb,
                    CancellationToken::new(),
                )
                .await
            }
        });
        nuclei::time::timeout(STALL_CEILING, router.wait_for_actor("gents/raft_actor"))
            .await
            .expect("actor must register before STALL_CEILING");

        let session = Session::for_call(
            Some(Arc::clone(&router)),
            "gents",
            Some("gents/raft"),
            &["raft_actor".to_owned()],
            Some("did:key:agent-caller"),
        )
        .expect("session offered");

        let round = Arc::new(|input: Value, _budget: PluginBudget| {
            let output = if let Some(results) = input.get("actor_results") {
                json!({ "final": results["r1"].clone() })
            } else {
                assert_eq!(input.get("actor_calls"), Some(&Value::Bool(true)));
                json!({
                    "actor_calls": {
                        "requests": [
                            {
                                "id": "r1",
                                "actor": "raft_actor",
                                "payload": { "op": "kv_put", "key": "k", "value": "v" }
                            }
                        ]
                    }
                })
            };
            Ok(PluginOutcome {
                verdict: PluginVerdict::Success,
                output,
                diagnostics: String::new(),
                fuel_used: 1,
                wall_ms: 1,
            })
        });

        let calls = HostCalls {
            actors: Some(session),
            ..HostCalls::default()
        };
        let budget = PluginBudget {
            wall_clock: STALL_CEILING,
            ..PluginBudget::default()
        };
        let outcome = drive(calls, json!({"argv": ["kv", "put"]}), budget, round)
            .await
            .expect("round drive succeeded");
        assert_eq!(outcome.verdict, PluginVerdict::Success);
        assert_eq!(outcome.output["final"]["ok"], Value::Bool(true));
        assert_eq!(outcome.output["final"]["payload"]["committed"], json!(42));

        actor_handle
            .join()
            .await
            .expect("join")
            .expect("actor exited cleanly");
        store.node.shutdown().await.expect("shutdown");
    }
}
