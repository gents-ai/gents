//! Background WASM pack actor supervision, P2P stream demuxing, and Lean-conformed admission.

pub mod rpc;
pub mod runner;
pub mod stream;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gents_store::node_extension;
use nuclei::sync::CancellationToken;
use nuclei::Task as JoinHandle;
use rapidhash::{HashMapExt, RapidHashMap};
use tracing::{debug, info, warn};

use crate::plugin::store::{list_records, read_bytes, InstalledPlugin};

pub use rpc::{
    decode_actor_payload_b64, encode_actor_payload_b64, route_sibling_actor_call, ActorCallError,
    ActorCallRegistrationGuard, ActorCallRouteAction, InboundActorCall, PackActorCallRouter,
    SiblingActorCall, ACTOR_CALL_INBOX_CAPACITY, DEFAULT_ACTOR_CALL_TIMEOUT,
    MAX_ACTOR_CALL_PAYLOAD_BYTES,
};
pub use runner::{run_actor, ActorError};
pub use stream::{
    encode_frame, route_inbound_stream, send_frame, PackStreamError, PackStreamRouter,
    StreamRouteAction, VerifiedPackFrame, PACK_STREAM_BULK_PROTOCOL, PACK_STREAM_PROTOCOL,
};

const RECONCILE_INTERVAL: Duration = Duration::from_secs(2);

struct RunningActor {
    digest: String,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// Supervises all installed background WASM pack actors on a node, reconciling
/// on startup and whenever packs are installed, upgraded, or removed.
pub async fn run_pack_actor_supervisor(
    node: Arc<defra_node::Node>,
    plugin_home: PathBuf,
    cancel: CancellationToken,
) {
    let router = node_extension::attached::<PackStreamRouter>(&node);
    if let Some(ref router) = router {
        router.attach_node(&node);
    }
    let call_router = node_extension::attached::<PackActorCallRouter>(&node);

    let mut running: RapidHashMap<String, RunningActor> = RapidHashMap::new();
    let mut ticker = nuclei::time::interval(RECONCILE_INTERVAL);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);

    loop {
        reconcile_once(
            &node,
            router.as_ref(),
            call_router.as_ref(),
            &plugin_home,
            &cancel,
            &mut running,
        )
        .await;
        nuclei::select! {
            () = cancel.cancelled() => break,
            _ = ticker.tick() => {}
        }
    }

    info!(
        count = running.len(),
        "shutting down background WASM pack actors"
    );
    for actor in running.values() {
        actor.cancel.cancel();
    }
    for (pack_id, actor) in running {
        if let Err(err) = actor.handle.join().await {
            warn!(actor = %pack_id, %err, "background WASM pack actor join error on shutdown");
        }
    }
}

async fn reconcile_once(
    node: &Arc<defra_node::Node>,
    router: Option<&Arc<PackStreamRouter>>,
    call_router: Option<&Arc<PackActorCallRouter>>,
    plugin_home: &Path,
    parent_cancel: &CancellationToken,
    running: &mut RapidHashMap<String, RunningActor>,
) {
    let home = plugin_home.to_path_buf();
    let records: Vec<InstalledPlugin> =
        match nuclei::task::spawn_blocking(move || list_records(&home))
            .join()
            .await
        {
            Ok(Ok(records)) => records
                .into_iter()
                .filter(|r| r.declaration.is_actor())
                .collect(),
            Ok(Err(err)) => {
                debug!(%err, "pack actor supervisor could not list installed plugins yet");
                return;
            }
            Err(err) => {
                warn!(%err, "pack actor supervisor list_records task failed");
                return;
            }
        };

    let mut desired: RapidHashMap<String, InstalledPlugin> = RapidHashMap::new();
    for rec in records {
        let pack_id = format!("{}/{}", rec.namespace, rec.name);
        desired.insert(pack_id, rec);
    }

    // Stop removed, upgraded, or exited actors.
    let to_stop: Vec<String> = running
        .iter()
        .filter(|(id, actor)| {
            actor.handle.is_finished()
                || desired
                    .get(*id)
                    .is_none_or(|rec| rec.digest != actor.digest)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in to_stop {
        if let Some(actor) = running.remove(&id) {
            actor.cancel.cancel();
            let _ = actor.handle.await;
        }
    }

    // Start newly installed or restarted actors.
    for (pack_id, rec) in desired {
        if running.contains_key(&pack_id) {
            continue;
        }
        let home = plugin_home.to_path_buf();
        let digest = rec
            .digest
            .strip_prefix("sha256:")
            .unwrap_or(&rec.digest)
            .to_owned();
        let bytes = match nuclei::task::spawn_blocking(move || read_bytes(&home, &digest))
            .join()
            .await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(err)) => {
                warn!(actor = %pack_id, %err, "failed reading actor .afb bytes");
                continue;
            }
            Err(err) => {
                warn!(actor = %pack_id, %err, "actor .afb read task failed");
                continue;
            }
        };
        let digest_saved = rec.digest.clone();
        let actor_cancel = parent_cancel.child_token();
        let handle = nuclei::spawn({
            let node = Arc::clone(node);
            let router = router.cloned();
            let call_router = call_router.cloned();
            let cancel = actor_cancel.clone();
            let digest_id = pack_id.clone();
            async move {
                if let Err(err) = run_actor(node, router, call_router, rec, bytes, cancel).await {
                    warn!(actor = %digest_id, %err, "background WASM pack actor returned error");
                }
            }
        });
        running.insert(
            pack_id,
            RunningActor {
                digest: digest_saved,
                cancel: actor_cancel,
                handle,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{
        admit_actor_declaration, ActorAdmissionInput, HostImport, PackPlugin,
        PluginActorDeclaration,
    };
    use crate::plugin::test_fixtures::build_plugin_afb;
    use gents_store::local::pack_kv::PackKvStore;
    use gents_store::node_extension::Extensions;
    use gents_store::test_support::TestStore;
    use serde_json::json;

    #[test]
    fn admit_actor_declaration_conforms_to_lean() {
        gents_lean_vocab::families::pack_plugin_actor_admit_declaration::replay(|i| {
            admit_actor_declaration(ActorAdmissionInput {
                imports_host_call: i.imports_host_call,
                other_host_imports: i.other_host_imports,
                is_job: i.is_job,
                has_service: i.has_service,
                has_model_slot: i.has_model_slot,
                protocols_valid: i.protocols_valid,
                tick_interval_valid: i.tick_interval_valid,
                has_any_capability: i.has_any_capability,
            })
        });
    }

    #[test]
    fn route_inbound_stream_conforms_to_lean() {
        gents_lean_vocab::families::pack_plugin_actor_route_inbound_stream::replay::<
            StreamRouteAction,
        >(|i| {
            route_inbound_stream(
                i.actor_registered,
                i.protocol_declared,
                i.peer_did_verified,
                i.inbox_has_capacity,
            )
        });
    }

    #[test]
    fn route_sibling_actor_call_conforms_to_lean() {
        gents_lean_vocab::families::pack_plugin_actor_route_sibling_actor_call::replay::<
            ActorCallRouteAction,
        >(|i| {
            route_sibling_actor_call(
                i.target_declared,
                i.same_owner_pack,
                i.actor_running,
                i.inbox_has_capacity,
            )
        });
    }

    #[nuclei::test]
    async fn wasm_actor_persists_kv_and_shuts_down_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");

        // Inline WAT guest: calls `kv_batch` (Put "k1" -> "v1") via `gents::host_call`,
        // then awaits `next_event` until the host signals shutdown.
        let put_req =
            r#"{"op":"kv_batch","ops":[{"op":"put","key_b64":"azE=","value_b64":"djE="}]}"#;
        let next_req = r#"{"op":"next_event","timeout_ms":50}"#;
        let put_len = put_req.len();
        let next_off = 256usize;
        let next_len = next_req.len();
        let wat = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "{put_esc}")
  (data (i32.const {next_off}) "{next_esc}")
  (func (export "_start")
    (drop (call $host_call (i32.const 0) (i32.const {put_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
    (drop (call $host_call (i32.const {next_off}) (i32.const {next_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
  )
)"#,
            put_esc = put_req.replace('"', "\\\""),
            next_esc = next_req.replace('"', "\\\""),
        );
        let afb_bytes = build_plugin_afb(&wat);

        let record = InstalledPlugin {
            namespace: "gents".into(),
            name: "test_actor".into(),
            version: "0.1.0".into(),
            digest: "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .into(),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "test_actor".into(),
                description: "test background wasm actor".into(),
                artifact: "plugins/test_actor.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: true,
                    p2p_protocols: Vec::new(),
                    watch_collections: Vec::new(),
                    accept_calls: false,
                    tick_ms: Some(25),
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/test_actor".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };
        record.declaration.validate().expect("valid actor manifest");

        let cancel = CancellationToken::new();
        run_actor(
            Arc::clone(&store.node),
            None,
            None,
            record,
            afb_bytes,
            cancel,
        )
        .await
        .expect("actor ran cleanly");

        let kv = PackKvStore::for_pack(&store.node, "gents", "test_actor").expect("kv");
        assert_eq!(kv.get(b"k1").await.expect("get"), Some(b"v1".to_vec()));
        drop(kv);
        store.node.shutdown().await.expect("shutdown");
    }

    #[nuclei::test(threads = 4)]
    async fn two_node_p2p_wasm_actors_exchange_verified_frames_and_persist_kv() {
        use gents_p2p::test_support::transport::{
            test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
        };
        use gents_store::local::home::NodeConfigure;

        let dir_a = tempfile::tempdir().expect("dir_a");
        let dir_b = tempfile::tempdir().expect("dir_b");

        let router_a = PackStreamRouter::new();
        let router_b = PackStreamRouter::new();

        let configure_a: NodeConfigure = {
            let router = Arc::clone(&router_a);
            Arc::new(move |path, builder| {
                let builder =
                    builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), path));
                router.register_on(builder)
            })
        };
        let configure_b: NodeConfigure = {
            let router = Arc::clone(&router_b);
            Arc::new(move |path, builder| {
                let builder =
                    builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), path));
                router.register_on(builder)
            })
        };

        let store_a = TestStore::open_at(
            dir_a.path(),
            Some(configure_a),
            Extensions::of(Arc::clone(&router_a)),
        )
        .await
        .expect("open store_a");
        let mut store_b = TestStore::open_at(
            dir_b.path(),
            Some(configure_b),
            Extensions::of(Arc::clone(&router_b)),
        )
        .await
        .expect("open store_b");

        router_a.attach_node(&store_a.node);
        router_b.attach_node(&store_b.node);

        let did_a = store_a.did().to_owned();
        let addr_b = wait_for_listen_addr(&store_b.node).await;

        // Node B actor WAT: loops calling `next_event` until the JSON response contains
        // both `did_a` (cryptographically verified via `resolve_peer_identity`) and
        // `"aGVsbG8="` (base64("hello")), then persists `"verified_sender" -> "matched"`
        // via atomic `kv_batch` and exits.
        let next_req = r#"{"op":"next_event","timeout_ms":5000}"#;
        let put_req = r#"{"op":"kv_batch","ops":[{"op":"put","key_b64":"dmVyaWZpZWRfc2VuZGVy","value_b64":"bWF0Y2hlZA=="}]}"#;
        let needle_did = format!(r#""from_did":"{did_a}""#);
        let needle_payload = r#""payload_b64":"aGVsbG8=""#;

        let next_off = 0usize;
        let next_len = next_req.len();
        let put_off = 128usize;
        let put_len = put_req.len();
        let did_off = 384usize;
        let did_len = needle_did.len();
        let pay_off = 640usize;
        let pay_len = needle_payload.len();
        let buf_off = 1024usize;

        let wat_b = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const {next_off}) "{next_esc}")
  (data (i32.const {put_off}) "{put_esc}")
  (data (i32.const {did_off}) "{did_esc}")
  (data (i32.const {pay_off}) "{pay_esc}")
  (func $contains (param $hay i32) (param $hlen i32) (param $ndl i32) (param $nlen i32) (result i32)
    (local $i i32) (local $j i32) (local $max i32)
    (if (i32.gt_u (local.get $nlen) (local.get $hlen)) (then (return (i32.const 0))))
    (local.set $max (i32.sub (local.get $hlen) (local.get $nlen)))
    (local.set $i (i32.const 0))
    (block $done
      (loop $outer
        (local.set $j (i32.const 0))
        (block $mismatch
          (loop $inner
            (if (i32.ge_u (local.get $j) (local.get $nlen)) (then (return (i32.const 1))))
            (if (i32.ne
                  (i32.load8_u (i32.add (local.get $hay) (i32.add (local.get $i) (local.get $j))))
                  (i32.load8_u (i32.add (local.get $ndl) (local.get $j))))
              (then (br $mismatch)))
            (local.set $j (i32.add (local.get $j) (i32.const 1)))
            (br $inner)))
        (if (i32.ge_u (local.get $i) (local.get $max)) (then (br $done)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $outer)))
    (i32.const 0))
  (func (export "_start")
    (local $len i32)
    (block $exit
      (loop $wait
        (drop (call $host_call (i32.const {next_off}) (i32.const {next_len})))
        (local.set $len (call $read_result (i32.const {buf_off}) (i32.const 2048)))
        (if (i32.and
              (call $contains (i32.const {buf_off}) (local.get $len) (i32.const {did_off}) (i32.const {did_len}))
              (call $contains (i32.const {buf_off}) (local.get $len) (i32.const {pay_off}) (i32.const {pay_len})))
          (then
            (drop (call $host_call (i32.const {put_off}) (i32.const {put_len})))
            (drop (call $read_result (i32.const {buf_off}) (i32.const 2048)))
            (br $exit)))
        (br $wait)))
  )
)"#,
            next_esc = next_req.replace('"', "\\\""),
            put_esc = put_req.replace('"', "\\\""),
            did_esc = needle_did.replace('"', "\\\""),
            pay_esc = needle_payload.replace('"', "\\\""),
        );

        // Node A actor WAT: sends one `"raft/v1"` frame (`"hello"`) to `addr_b` and exits.
        let send_req = serde_json::to_string(&json!({
            "op": "p2p_send",
            "peer_addr": addr_b,
            "protocol": "raft/v1",
            "payload_b64": "aGVsbG8=",
        }))
        .expect("send_req json");
        let send_len = send_req.len();
        let wat_a = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "{send_esc}")
  (func (export "_start")
    (drop (call $host_call (i32.const 0) (i32.const {send_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
  )
)"#,
            send_esc = send_req.replace('"', "\\\""),
        );

        let make_record = || InstalledPlugin {
            namespace: "gents".into(),
            name: "raft_peer".into(),
            version: "0.1.0".into(),
            digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                .into(),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "raft_peer".into(),
                description: "p2p wasm actor test".into(),
                artifact: "plugins/raft_peer.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: true,
                    p2p_protocols: vec!["raft/v1".into()],
                    watch_collections: Vec::new(),
                    accept_calls: false,
                    tick_ms: Some(50),
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/raft_peer".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };

        let afb_a = build_plugin_afb(&wat_a);
        let afb_b = build_plugin_afb(&wat_b);

        let cancel_b = CancellationToken::new();
        let node_b_arc = Arc::clone(&store_b.node);
        let router_b_arc = Arc::clone(&router_b);
        let rec_b = make_record();
        let cancel_b_child = cancel_b.clone();
        let handle_b = nuclei::spawn(async move {
            run_actor(
                node_b_arc,
                Some(router_b_arc),
                None,
                rec_b,
                afb_b,
                cancel_b_child,
            )
            .await
        });

        // Wait deterministically for Node B's actor to bind its inbox on router_b (no sleep!).
        while !router_b.has_actor("gents/raft_peer") {
            nuclei::task::yield_now().await;
        }

        // Run Node A's actor to send the frame over live QUIC/defra-pinc.
        run_actor(
            Arc::clone(&store_a.node),
            Some(Arc::clone(&router_a)),
            None,
            make_record(),
            afb_a,
            CancellationToken::new(),
        )
        .await
        .expect("node A actor ran");

        // Node B's actor exits cleanly as soon as it receives the verified frame and persists KV.
        handle_b
            .join()
            .await
            .expect("node B actor join")
            .expect("node B actor ran");

        let kv_b = PackKvStore::for_pack(&store_b.node, "gents", "raft_peer").expect("kv_b");
        assert_eq!(
            kv_b.get(b"verified_sender").await.expect("get"),
            Some(b"matched".to_vec())
        );
        drop(kv_b);

        // Simulate a process crash on Node B and confirm the actor's KV survived durably.
        store_b
            .simulate_process_crash()
            .await
            .expect("simulate crash");
        let kv_b_after = PackKvStore::for_pack(&store_b.node, "gents", "raft_peer").expect("kv_b");
        assert_eq!(
            kv_b_after
                .get(b"verified_sender")
                .await
                .expect("get after crash"),
            Some(b"matched".to_vec())
        );
        drop(kv_b_after);

        store_a.node.shutdown().await.expect("shutdown A");
        store_b.node.shutdown().await.expect("shutdown B");
    }

    #[nuclei::test(threads = 4)]
    async fn unreachable_peer_does_not_head_of_line_block_live_peer_p2p_send() {
        use gents_p2p::test_support::transport::{
            test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
        };
        use gents_store::local::home::NodeConfigure;
        use gents_store::test_support::STALL_CEILING;

        let dir_a = tempfile::tempdir().expect("tempdir a");
        let dir_b = tempfile::tempdir().expect("tempdir b");
        let dir_dead = tempfile::tempdir().expect("tempdir dead");
        let router_a = PackStreamRouter::new();
        let router_b = PackStreamRouter::new();
        let router_dead = PackStreamRouter::new();

        let make_configure = |router: &Arc<PackStreamRouter>| -> NodeConfigure {
            let r = Arc::clone(router);
            Arc::new(move |path, builder| {
                let builder =
                    builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), path));
                r.register_on(builder)
            })
        };

        let store_a = TestStore::open_at(
            dir_a.path(),
            Some(make_configure(&router_a)),
            Extensions::of(Arc::clone(&router_a)),
        )
        .await
        .expect("open store A");
        let store_b = TestStore::open_at(
            dir_b.path(),
            Some(make_configure(&router_b)),
            Extensions::of(Arc::clone(&router_b)),
        )
        .await
        .expect("open store B");
        let store_dead = TestStore::open_at(
            dir_dead.path(),
            Some(make_configure(&router_dead)),
            Extensions::of(Arc::clone(&router_dead)),
        )
        .await
        .expect("open store dead");

        router_a.attach_node(&store_a.node);
        router_b.attach_node(&store_b.node);
        let addr_b = wait_for_listen_addr(&store_b.node).await;
        let addr_dead = wait_for_listen_addr(&store_dead.node).await;
        store_dead
            .node
            .shutdown()
            .await
            .expect("shutdown dead peer");

        let mut inbox_b = router_b.bind_actor("gents/raft_hol", ["raft/v1".to_owned()], 8);

        let send_dead = serde_json::to_string(&json!({
            "op": "p2p_send",
            "peer_addr": addr_dead,
            "protocol": "raft/v1",
            "payload_b64": "ZGVhZA==",
        }))
        .expect("send_dead json");
        let send_live = serde_json::to_string(&json!({
            "op": "p2p_send",
            "peer_addr": addr_b,
            "protocol": "raft/v1",
            "payload_b64": "bGl2ZQ==",
        }))
        .expect("send_live json");
        let dead_off = 0usize;
        let dead_len = send_dead.len();
        let live_off = 512usize;
        let live_len = send_live.len();
        assert!(dead_len <= live_off);
        let wat_a = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const {dead_off}) "{dead_esc}")
  (data (i32.const {live_off}) "{live_esc}")
  (func (export "_start")
    (drop (call $host_call (i32.const {dead_off}) (i32.const {dead_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
    (drop (call $host_call (i32.const {live_off}) (i32.const {live_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
  )
)"#,
            dead_esc = send_dead.replace('"', "\\\""),
            live_esc = send_live.replace('"', "\\\""),
        );

        let record_a = InstalledPlugin {
            namespace: "gents".into(),
            name: "raft_hol".into(),
            version: "0.1.0".into(),
            digest: "sha256:3333333333333333333333333333333333333333333333333333333333333333"
                .into(),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "raft_hol".into(),
                description: "non-blocking p2p outbox test".into(),
                artifact: "plugins/raft_hol.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: false,
                    p2p_protocols: vec!["raft/v1".into()],
                    watch_collections: Vec::new(),
                    accept_calls: false,
                    tick_ms: Some(50),
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/raft_hol".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };

        let afb_a = build_plugin_afb(&wat_a);
        let cancel_a = CancellationToken::new();
        nuclei::time::timeout(
            STALL_CEILING,
            run_actor(
                Arc::clone(&store_a.node),
                Some(Arc::clone(&router_a)),
                None,
                record_a,
                afb_a,
                cancel_a.clone(),
            ),
        )
        .await
        .expect("actor A must not stall on dead peer send")
        .expect("actor A ran");

        let frame = nuclei::time::timeout(STALL_CEILING, inbox_b.recv())
            .await
            .expect("live peer B must receive frame without waiting on dead peer")
            .expect("verified frame");
        assert_eq!(frame.protocol, "raft/v1");
        assert_eq!(frame.verified_did, store_a.did());
        assert_eq!(frame.payload, b"live");

        cancel_a.cancel();
        store_a.node.shutdown().await.expect("shutdown A");
        store_b.node.shutdown().await.expect("shutdown B");
    }

    #[nuclei::test(threads = 2)]
    async fn background_actor_replenishes_fuel_across_host_calls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");

        let info_req = serde_json::to_string(&json!({ "op": "node_info" })).expect("info_req");
        let put_req = serde_json::to_string(&json!({
            "op": "kv_batch",
            "ops": [{
                "op": "put",
                "key_b64": "ZnVlbF9vaw==",
                "value_b64": "eWVz",
            }]
        }))
        .expect("put_req");
        let info_off = 0usize;
        let info_len = info_req.len();
        let put_off = 256usize;
        let put_len = put_req.len();

        // Execute 3 slices of 12_000_000 loop iterations (~60M fuel each -> ~180M total > 100M
        // Afterburner DEFAULT_FUEL) separated by `host_call(node_info)`, then persist `fuel_ok=yes`.
        let wat = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const {info_off}) "{info_esc}")
  (data (i32.const {put_off}) "{put_esc}")
  (func (export "_start")
    (local $outer i32)
    (local $inner i32)
    (local.set $outer (i32.const 3))
    (loop $slices
      (local.set $inner (i32.const 12000000))
      (loop $burn
        (local.set $inner (i32.sub (local.get $inner) (i32.const 1)))
        (br_if $burn (local.get $inner)))
      (drop (call $host_call (i32.const {info_off}) (i32.const {info_len})))
      (drop (call $read_result (i32.const 1024) (i32.const 1024)))
      (local.set $outer (i32.sub (local.get $outer) (i32.const 1)))
      (br_if $slices (local.get $outer)))
    (drop (call $host_call (i32.const {put_off}) (i32.const {put_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
  )
)"#,
            info_esc = info_req.replace('"', "\\\""),
            put_esc = put_req.replace('"', "\\\""),
        );

        let record = InstalledPlugin {
            namespace: "gents".into(),
            name: "fuel_actor".into(),
            version: "0.1.0".into(),
            digest: "sha256:4444444444444444444444444444444444444444444444444444444444444444"
                .into(),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "fuel_actor".into(),
                description: "fuel replenishment actor test".into(),
                artifact: "plugins/fuel_actor.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: true,
                    p2p_protocols: Vec::new(),
                    watch_collections: Vec::new(),
                    accept_calls: false,
                    tick_ms: Some(50),
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/fuel_actor".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };

        run_actor(
            Arc::clone(&store.node),
            None,
            None,
            record,
            build_plugin_afb(&wat),
            CancellationToken::new(),
        )
        .await
        .expect("actor ran");

        let kv = PackKvStore::for_pack(&store.node, "gents", "fuel_actor").expect("kv");
        assert_eq!(
            kv.get(b"fuel_ok").await.expect("get"),
            Some(b"yes".to_vec()),
            "long-lived actor must replenish fuel across host calls instead of trapping OutOfFuel"
        );
        drop(kv);
        store.node.shutdown().await.expect("shutdown");
    }

    #[nuclei::test]
    async fn wasm_actor_handles_sibling_call_and_enforces_pack_isolation() {
        use gents_store::test_support::{STALL_CEILING, UNREACHED_DEADLINE};

        let dir = tempfile::tempdir().expect("tempdir");
        let store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");
        let call_router = PackActorCallRouter::new();

        // WAT guest: waits for one `ActorEvent::Call` via `next_event`, replies with
        // `"pong"` (`cG9uZw==`) for `call-1`, and exits cleanly.
        let next_req = format!(
            r#"{{"op":"next_event","timeout_ms":{}}}"#,
            UNREACHED_DEADLINE.as_millis()
        );
        let reply_req =
            r#"{"op":"call_reply","call_id":"call-1","ok":true,"payload_b64":"cG9uZw=="}"#;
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

        let record = InstalledPlugin {
            namespace: "gents".into(),
            name: "echo_actor".into(),
            version: "0.1.0".into(),
            digest: "3".repeat(64),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "echo_actor".into(),
                description: "accept_calls test actor".into(),
                artifact: "plugins/echo_actor.afb".into(),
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
        record
            .declaration
            .validate()
            .expect("valid accept_calls-only actor");

        let handle = nuclei::spawn({
            let node = Arc::clone(&store.node);
            let router = Arc::clone(&call_router);
            let afb = build_plugin_afb(&wat);
            async move {
                run_actor(
                    node,
                    None,
                    Some(router),
                    record,
                    afb,
                    CancellationToken::new(),
                )
                .await
            }
        });

        nuclei::time::timeout(
            STALL_CEILING,
            call_router.wait_for_actor("gents/echo_actor"),
        )
        .await
        .expect("actor must register before STALL_CEILING");

        // Cross-pack caller is rejected fail-closed.
        let cross_pack = call_router
            .call(SiblingActorCall {
                target_name: "echo_actor",
                target_coordinate: "gents/echo_actor",
                caller_allowed_targets: &["echo_actor".to_owned()],
                caller_owner_pack: Some("gents/other_pack"),
                caller_did: "did:key:caller",
                payload: b"ping".to_vec(),
                timeout: STALL_CEILING,
            })
            .await;
        assert!(matches!(
            cross_pack,
            Err(ActorCallError::DifferentOwnerPack { .. })
        ));

        // Undeclared target is rejected fail-closed.
        let undeclared = call_router
            .call(SiblingActorCall {
                target_name: "echo_actor",
                target_coordinate: "gents/echo_actor",
                caller_allowed_targets: &[],
                caller_owner_pack: Some("gents/raft"),
                caller_did: "did:key:caller",
                payload: b"ping".to_vec(),
                timeout: STALL_CEILING,
            })
            .await;
        assert!(matches!(
            undeclared,
            Err(ActorCallError::UndeclaredTarget { .. })
        ));

        // Authorized same-pack sibling call succeeds and receives `"pong"`.
        let reply = call_router
            .call(SiblingActorCall {
                target_name: "echo_actor",
                target_coordinate: "gents/echo_actor",
                caller_allowed_targets: &["echo_actor".to_owned()],
                caller_owner_pack: Some("gents/raft"),
                caller_did: "did:key:caller",
                payload: b"ping".to_vec(),
                timeout: STALL_CEILING,
            })
            .await
            .expect("same-pack sibling actor call must succeed");
        assert_eq!(reply, b"pong");

        handle.join().await.expect("actor join").expect("actor ran");

        let after_exit = call_router
            .call(SiblingActorCall {
                target_name: "echo_actor",
                target_coordinate: "gents/echo_actor",
                caller_allowed_targets: &["echo_actor".to_owned()],
                caller_owner_pack: Some("gents/raft"),
                caller_did: "did:key:caller",
                payload: b"ping".to_vec(),
                timeout: STALL_CEILING,
            })
            .await;
        assert!(matches!(
            after_exit,
            Err(ActorCallError::ActorNotRunning { .. })
        ));
        store.node.shutdown().await.expect("shutdown");
    }

    #[nuclei::test]
    async fn reconcile_once_loads_actor_with_sha256_prefixed_digest() {
        use crate::plugin::store::{content_digest_hex, store_bytes, write_record};

        let dir = tempfile::tempdir().expect("tempdir");
        let plugin_home = tempfile::tempdir().expect("plugin_home");
        let store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");

        let put_req =
            r#"{"op":"kv_batch","ops":[{"op":"put","key_b64":"c3Vw","value_b64":"b2s="}]}"#;
        let put_len = put_req.len();
        let wat = format!(
            r#"(module
  (import "gents" "host_call" (func $host_call (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "{put_esc}")
  (func (export "_start")
    (drop (call $host_call (i32.const 0) (i32.const {put_len})))
    (drop (call $read_result (i32.const 1024) (i32.const 1024)))
  )
)"#,
            put_esc = put_req.replace('"', "\\\""),
        );
        let afb_bytes = build_plugin_afb(&wat);
        let digest_hex = content_digest_hex(&afb_bytes);
        store_bytes(plugin_home.path(), &digest_hex, &afb_bytes).expect("store_bytes");

        let record = InstalledPlugin {
            namespace: "gents".into(),
            name: "supervised_actor".into(),
            version: "0.1.0".into(),
            digest: format!("sha256:{digest_hex}"),
            language: "rust".into(),
            declaration: PackPlugin {
                name: "supervised_actor".into(),
                description: "regression test for sha256:-prefixed actor digest".into(),
                artifact: "plugins/supervised_actor.afb".into(),
                language: "rust".into(),
                input_schema: json!({"type": "object"}),
                host_imports: vec![HostImport::HostCall],
                actor: Some(PluginActorDeclaration {
                    local_kv: true,
                    p2p_protocols: Vec::new(),
                    watch_collections: Vec::new(),
                    accept_calls: false,
                    tick_ms: Some(25),
                }),
                ..PackPlugin::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: Some("gents/supervised_actor".into()),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        };
        write_record(plugin_home.path(), &record).expect("write_record");

        let cancel = CancellationToken::new();
        let mut running = RapidHashMap::new();
        reconcile_once(
            &store.node,
            None,
            None,
            plugin_home.path(),
            &cancel,
            &mut running,
        )
        .await;

        let actor = running
            .remove("gents/supervised_actor")
            .expect("supervisor must spawn actor with sha256:-prefixed digest");
        actor
            .handle
            .join()
            .await
            .expect("actor task completed cleanly");

        let kv = PackKvStore::for_pack(&store.node, "gents", "supervised_actor").expect("kv");
        assert_eq!(kv.get(b"sup").await.expect("get"), Some(b"ok".to_vec()));
        drop(kv);
        store.node.shutdown().await.expect("shutdown");
    }
}
