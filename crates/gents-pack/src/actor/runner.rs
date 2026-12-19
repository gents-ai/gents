//! Persistent background WASM actor runner built on `host_imports::run_with_imports`
//! and `host_bridge::Bridge`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use afterburner::afb_run::AfbRunRequest;
use afterburner::wasi::embedder_vm::NanMode;
use afterburner_core::manifold::Manifold;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use gents_protocol::graphql::escape_graphql_string;
use gents_store::config_client::ConfigAccess;
use gents_store::local::pack_kv::{PackKvError, PackKvStore, PackKvWriteOp};
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use nuclei::task::JoinSet;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tracing::{debug, info, warn};

use super::rpc::{InboundActorCall, PackActorCallRouter, MAX_ACTOR_CALL_PAYLOAD_BYTES};
use super::stream::{
    encode_frame, send_encoded_frame, PackStreamRouter, VerifiedPackFrame,
    PACK_STREAM_BULK_PROTOCOL, PACK_STREAM_PROTOCOL,
};
use crate::pack::{PluginActorDeclaration, MIN_ACTOR_TICK_MS};
use crate::plugin::host_bridge::{Bridge, Call, Stop, StopOnDrop};
use crate::plugin::host_imports::{run_with_imports, ImportSession};
use crate::plugin::http_calls;
use crate::plugin::store::InstalledPlugin;
use crate::plugin::PluginBudget;

const ACTOR_SLICE_DURATION: Duration = Duration::from_secs(30);
const ACTOR_SLICE_FUEL: u64 = 10_000_000_000;
const ACTOR_INBOX_CAPACITY: usize = 256;
const MAX_NEXT_EVENT_MS: u64 = 60_000;
const DEFAULT_DOC_QUERY_LIMIT: u32 = 256;
const PEER_OUTBOX_CAPACITY: usize = 64;
const MAX_PEER_SENDERS: usize = 256;
const PEER_OUTBOX_MAX_BYTES: usize = 16 * 1024 * 1024;
const P2P_SEND_TIMEOUT: Duration = Duration::from_secs(2);
const PEER_SENDER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PENDING_ACTOR_CALLS: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum ActorError {
    #[error("plugin `{plugin}` has no actor declaration")]
    NotAnActor { plugin: String },
    #[error("failed decoding actor .afb artifact: {0}")]
    Artifact(String),
    #[error("pack local KV error: {0}")]
    Kv(#[from] PackKvError),
    #[error("invalid node identity DID: {0}")]
    NodeIdentity(String),
    #[error("network edge unavailable for background pack actor")]
    EdgeUnavailable,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ActorRequest {
    NodeInfo,
    NextEvent {
        timeout_ms: Option<u64>,
    },
    KvGet {
        key_b64: String,
    },
    KvScan {
        prefix_b64: String,
        limit: Option<usize>,
    },
    KvBatch {
        ops: Vec<KvBatchOpWire>,
    },
    P2pSend {
        peer_addr: String,
        protocol: String,
        payload_b64: String,
        #[serde(default)]
        bulk: bool,
    },
    DocQuery {
        collection: String,
        fields: Vec<String>,
        #[serde(default)]
        filter: Option<Value>,
        limit: Option<u32>,
    },
    DocMutate {
        action: DocMutateAction,
        collection: String,
        doc_id: Option<String>,
        #[serde(default)]
        fields: Map<String, Value>,
    },
    Http {
        requests: Value,
    },
    CallReply {
        call_id: String,
        #[serde(default = "default_true")]
        ok: bool,
        #[serde(default)]
        payload_b64: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum KvBatchOpWire {
    Put {
        key_b64: String,
        value_b64: String,
    },
    Delete {
        key_b64: String,
    },
    DeletePrefix {
        prefix_b64: String,
    },
    DeleteRange {
        prefix_b64: String,
        start_b64: Option<String>,
        end_b64: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DocMutateAction {
    Create,
    Update,
    Delete,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ActorEvent {
    Tick {
        now_ms: u64,
    },
    P2p {
        protocol: String,
        peer_id: String,
        from_did: String,
        payload_b64: String,
    },
    CollectionChanged {
        collection: String,
    },
    Call {
        call_id: String,
        caller_did: String,
        payload_b64: String,
    },
    Shutdown,
}

struct OutboundPeerFrame {
    encoded: Vec<u8>,
    bulk: bool,
    _budget: OwnedSemaphorePermit,
}

struct ActorContext {
    pack_id: String,
    node: Arc<defra_node::Node>,
    access: Option<ConfigAccess>,
    actor: PluginActorDeclaration,
    manifold: Manifold,
    allowed_protocols: RapidHashSet<String>,
    allowed_fields: RapidHashMap<String, RapidHashSet<String>>,
    kv: Option<PackKvStore>,
    stream_rx: Option<mpsc::Receiver<VerifiedPackFrame>>,
    collection_rx: Option<mpsc::Receiver<String>>,
    call_rx: Option<mpsc::Receiver<InboundActorCall>>,
    pending_calls: RapidHashMap<String, oneshot::Sender<Result<Vec<u8>, String>>>,
    peer_senders: RapidHashMap<(String, bool), mpsc::Sender<OutboundPeerFrame>>,
    peer_sender_tasks: JoinSet<()>,
    peer_outbox_bytes: Arc<Semaphore>,
    cancel: CancellationToken,
    stop: Arc<Stop>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ok_json(val: Value) -> Vec<u8> {
    serde_json::to_vec(&val).unwrap_or_else(|_| br#"{"ok":false,"error":"encode error"}"#.to_vec())
}

fn err_json(msg: impl AsRef<str>) -> Vec<u8> {
    ok_json(json!({ "ok": false, "error": msg.as_ref() }))
}

fn decode_b64(s: &str, field: &str) -> Result<Vec<u8>, String> {
    B64.decode(s)
        .map_err(|err| format!("invalid base64 in `{field}`: {err}"))
}

fn render_gql_value(val: &Value) -> Result<String, String> {
    match val {
        Value::Null => Ok("null".to_owned()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(format!(r#""{}""#, escape_graphql_string(s))),
        Value::Object(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (k, v) in map {
                validate_ident(k)?;
                parts.push(format!("{k}: {}", render_gql_value(v)?));
            }
            Ok(format!("{{ {} }}", parts.join(", ")))
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Ok("null".to_owned());
            }
            let mut parts = Vec::with_capacity(arr.len());
            for item in arr {
                parts.push(render_gql_value(item)?);
            }
            Ok(format!("[{}]", parts.join(", ")))
        }
    }
}

fn validate_ident(ident: &str) -> Result<(), String> {
    if !ident.is_empty()
        && ident
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Ok(())
    } else {
        Err(format!("invalid GraphQL identifier `{ident}`"))
    }
}

impl ActorContext {
    fn check_collection_fields(&self, collection: &str, fields: &[&str]) -> Result<(), String> {
        let Some(allowed) = self.allowed_fields.get(collection) else {
            return Err(format!(
                "collection `{collection}` is not in this actor's declared data collections"
            ));
        };
        for &field in fields {
            if field == "_docID" {
                continue;
            }
            if !allowed.contains(field) {
                return Err(format!(
                    "field `{field}` is not declared on collection `{collection}`"
                ));
            }
        }
        Ok(())
    }

    async fn handle_call(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        let req: ActorRequest = match serde_json::from_slice(&bytes) {
            Ok(req) => req,
            Err(err) => return err_json(format!("invalid actor host_call JSON: {err}")),
        };
        match req {
            ActorRequest::NodeInfo => self.handle_node_info().await,
            ActorRequest::NextEvent { timeout_ms } => self.handle_next_event(timeout_ms).await,
            ActorRequest::KvGet { key_b64 } => self.handle_kv_get(&key_b64).await,
            ActorRequest::KvScan { prefix_b64, limit } => {
                self.handle_kv_scan(&prefix_b64, limit).await
            }
            ActorRequest::KvBatch { ops } => self.handle_kv_batch(ops).await,
            ActorRequest::P2pSend {
                peer_addr,
                protocol,
                payload_b64,
                bulk,
            } => self.handle_p2p_send(&peer_addr, &protocol, &payload_b64, bulk),
            ActorRequest::DocQuery {
                collection,
                fields,
                filter,
                limit,
            } => {
                self.handle_doc_query(&collection, &fields, filter, limit)
                    .await
            }
            ActorRequest::DocMutate {
                action,
                collection,
                doc_id,
                fields,
            } => {
                self.handle_doc_mutate(action, &collection, doc_id.as_deref(), &fields)
                    .await
            }
            ActorRequest::Http { requests } => {
                if self.cancel.is_cancelled() {
                    self.stop.stopped.store(true, Ordering::Release);
                    return err_json("actor cancelled");
                }
                nuclei::select! {
                    () = self.cancel.cancelled() => {
                        self.stop.stopped.store(true, Ordering::Release);
                        err_json("actor cancelled")
                    }
                    response = serve_http(&self.pack_id, &self.manifold, requests) => response,
                }
            }
            ActorRequest::CallReply {
                call_id,
                ok,
                payload_b64,
                error,
            } => self.handle_call_reply(&call_id, ok, payload_b64.as_deref(), error),
        }
    }

    async fn handle_node_info(&self) -> Vec<u8> {
        use sha2::{Digest as _, Sha256};

        let self_did = self.node.node_identity_did().unwrap_or("").to_owned();
        let listen_addrs = match gents_store::node_access::operations(&self.node) {
            Some(p2p) => p2p.listen_addresses().await.unwrap_or_default(),
            None => Vec::new(),
        };
        let mut hasher = Sha256::new();
        for _ in 0..3 {
            hasher.update(uuid::Uuid::new_v4().as_bytes());
        }
        let entropy_hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ok_json(json!({
            "ok": true,
            "pack_id": self.pack_id,
            "self_did": self_did,
            "listen_addrs": listen_addrs,
            "entropy_hex": entropy_hex,
        }))
    }

    async fn handle_next_event(&mut self, timeout_ms: Option<u64>) -> Vec<u8> {
        if self.cancel.is_cancelled() {
            self.stop.stopped.store(true, Ordering::Release);
            return ok_json(json!({ "ok": true, "event": ActorEvent::Shutdown }));
        }
        let wait_ms = timeout_ms
            .or(self.actor.tick_ms)
            .unwrap_or(1_000)
            .clamp(MIN_ACTOR_TICK_MS, MAX_NEXT_EVENT_MS);
        let sleep = nuclei::time::sleep(Duration::from_millis(wait_ms));
        let mut sleep = std::pin::pin!(sleep);

        self.pending_calls.retain(|_, tx| !tx.is_closed());
        let accept_calls_now = self.pending_calls.len() < MAX_PENDING_ACTOR_CALLS;

        let event = nuclei::select! {
            () = self.cancel.cancelled() => {
                self.stop.stopped.store(true, Ordering::Release);
                ActorEvent::Shutdown
            }
            Some(frame) = async {
                match self.stream_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => ActorEvent::P2p {
                protocol: frame.protocol,
                peer_id: frame.peer_id,
                from_did: frame.verified_did,
                payload_b64: B64.encode(&frame.payload),
            },
            Some(collection) = async {
                match self.collection_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => ActorEvent::CollectionChanged { collection },
            inbound = recv_live_actor_call(&mut self.call_rx), if accept_calls_now => {
                let call_id = inbound.call_id;
                self.pending_calls.insert(call_id.clone(), inbound.reply);
                ActorEvent::Call {
                    call_id,
                    caller_did: inbound.caller_did,
                    payload_b64: B64.encode(&inbound.payload),
                }
            }
            () = &mut sleep => ActorEvent::Tick { now_ms: now_ms() },
        };
        ok_json(json!({ "ok": true, "event": event }))
    }

    fn handle_call_reply(
        &mut self,
        call_id: &str,
        ok: bool,
        payload_b64: Option<&str>,
        error: Option<String>,
    ) -> Vec<u8> {
        let Some(reply_tx) = self.pending_calls.remove(call_id) else {
            return err_json(format!("unknown or already replied call_id `{call_id}`"));
        };
        if ok {
            let payload = match payload_b64 {
                Some(b64) => match decode_b64(b64, "payload_b64") {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        let _ = reply_tx.send(Err(e.clone()));
                        return err_json(e);
                    }
                },
                None => Vec::new(),
            };
            if payload.len() > MAX_ACTOR_CALL_PAYLOAD_BYTES {
                let msg = format!(
                    "actor call reply exceeds max size ({} bytes > {} bytes)",
                    payload.len(),
                    MAX_ACTOR_CALL_PAYLOAD_BYTES
                );
                let _ = reply_tx.send(Err(msg.clone()));
                return err_json(msg);
            }
            let _ = reply_tx.send(Ok(payload));
        } else {
            let _ = reply_tx.send(Err(
                error.unwrap_or_else(|| "actor rejected call".to_owned())
            ));
        }
        ok_json(json!({ "ok": true }))
    }

    async fn handle_kv_get(&self, key_b64: &str) -> Vec<u8> {
        let Some(kv) = &self.kv else {
            return err_json("actor does not declare `local_kv: true`");
        };
        let key = match decode_b64(key_b64, "key_b64") {
            Ok(k) => k,
            Err(e) => return err_json(e),
        };
        match kv.get(&key).await {
            Ok(val) => ok_json(json!({
                "ok": true,
                "value_b64": val.map(|v| B64.encode(v)),
            })),
            Err(err) => err_json(err.to_string()),
        }
    }

    async fn handle_kv_scan(&self, prefix_b64: &str, limit: Option<usize>) -> Vec<u8> {
        let Some(kv) = &self.kv else {
            return err_json("actor does not declare `local_kv: true`");
        };
        let prefix = match decode_b64(prefix_b64, "prefix_b64") {
            Ok(p) => p,
            Err(e) => return err_json(e),
        };
        match kv.scan_prefix(&prefix, limit).await {
            Ok(pairs) => {
                let entries: Vec<[String; 2]> = pairs
                    .into_iter()
                    .map(|(k, v)| [B64.encode(k), B64.encode(v)])
                    .collect();
                ok_json(json!({ "ok": true, "entries": entries }))
            }
            Err(err) => err_json(err.to_string()),
        }
    }

    async fn handle_kv_batch(&self, ops: Vec<KvBatchOpWire>) -> Vec<u8> {
        let Some(kv) = &self.kv else {
            return err_json("actor does not declare `local_kv: true`");
        };
        let mut decoded = Vec::with_capacity(ops.len());
        for op in ops {
            let item = match op {
                KvBatchOpWire::Put { key_b64, value_b64 } => {
                    match (
                        decode_b64(&key_b64, "key_b64"),
                        decode_b64(&value_b64, "value_b64"),
                    ) {
                        (Ok(key), Ok(value)) => PackKvWriteOp::Put { key, value },
                        (Err(e), _) | (_, Err(e)) => return err_json(e),
                    }
                }
                KvBatchOpWire::Delete { key_b64 } => match decode_b64(&key_b64, "key_b64") {
                    Ok(key) => PackKvWriteOp::Delete { key },
                    Err(e) => return err_json(e),
                },
                KvBatchOpWire::DeletePrefix { prefix_b64 } => {
                    match decode_b64(&prefix_b64, "prefix_b64") {
                        Ok(prefix) => PackKvWriteOp::DeletePrefix { prefix },
                        Err(e) => return err_json(e),
                    }
                }
                KvBatchOpWire::DeleteRange {
                    prefix_b64,
                    start_b64,
                    end_b64,
                } => {
                    let prefix = match decode_b64(&prefix_b64, "prefix_b64") {
                        Ok(p) => p,
                        Err(e) => return err_json(e),
                    };
                    let start = match start_b64
                        .as_deref()
                        .map(|s| decode_b64(s, "start_b64"))
                        .transpose()
                    {
                        Ok(s) => s,
                        Err(e) => return err_json(e),
                    };
                    let end = match end_b64
                        .as_deref()
                        .map(|s| decode_b64(s, "end_b64"))
                        .transpose()
                    {
                        Ok(e) => e,
                        Err(e) => return err_json(e),
                    };
                    PackKvWriteOp::DeleteRange { prefix, start, end }
                }
            };
            decoded.push(item);
        }
        match kv.write_batch(decoded).await {
            Ok(()) => ok_json(json!({ "ok": true })),
            Err(err) => err_json(err.to_string()),
        }
    }

    fn ensure_peer_sender(
        &mut self,
        peer_addr: &str,
        use_bulk: bool,
    ) -> Result<mpsc::Sender<OutboundPeerFrame>, &'static str> {
        let key = (peer_addr.to_owned(), use_bulk);
        if let Some(tx) = self.peer_senders.get(&key) {
            if !tx.is_closed() {
                return Ok(tx.clone());
            }
        }
        self.peer_senders.retain(|_, tx| !tx.is_closed());
        while self.peer_sender_tasks.try_join_next().is_some() {}
        if self.peer_senders.len() >= MAX_PEER_SENDERS {
            return Err("peer outbound sender limit reached");
        }
        let tx = spawn_peer_sender(
            &mut self.peer_sender_tasks,
            Arc::clone(&self.node),
            peer_addr.to_owned(),
            self.pack_id.clone(),
            self.cancel.child_token(),
        );
        self.peer_senders.insert(key, tx.clone());
        Ok(tx)
    }

    /// Enqueues a frame on the peer's bounded async outbox (separate control
    /// and bulk lanes per peer so bulk transfers cannot delay control frames).
    /// `{"ok": true}` confirms enqueue, not remote delivery; transport failures
    /// are logged by the background sender task.
    fn handle_p2p_send(
        &mut self,
        peer_addr: &str,
        protocol: &str,
        payload_b64: &str,
        bulk: bool,
    ) -> Vec<u8> {
        if peer_addr.trim().is_empty() {
            return err_json("`peer_addr` must be non-empty");
        }
        if self.cancel.is_cancelled() {
            return err_json("actor is stopping");
        }
        if !self.allowed_protocols.contains(protocol) {
            return err_json(format!(
                "protocol `{protocol}` is not declared in actor.p2p_protocols"
            ));
        }
        let payload = match decode_b64(payload_b64, "payload_b64") {
            Ok(p) => p,
            Err(e) => return err_json(e),
        };
        let encoded = match encode_frame(&self.pack_id, protocol, &payload) {
            Ok(frame) => frame,
            Err(err) => return err_json(err.to_string()),
        };
        let use_bulk = bulk || encoded.len() > PACK_STREAM_PROTOCOL.max_message;
        let permits = u32::try_from(encoded.len().max(1)).unwrap_or(u32::MAX);
        let Ok(budget) = Arc::clone(&self.peer_outbox_bytes).try_acquire_many_owned(permits) else {
            return err_json("peer outbound queue full");
        };
        let mut frame = OutboundPeerFrame {
            encoded,
            bulk: use_bulk,
            _budget: budget,
        };
        for _ in 0..2 {
            let tx = match self.ensure_peer_sender(peer_addr, use_bulk) {
                Ok(tx) => tx,
                Err(msg) => return err_json(msg),
            };
            match tx.try_send(frame) {
                Ok(()) => return ok_json(json!({ "ok": true })),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    return err_json("peer outbound queue full");
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => {
                    if self.cancel.is_cancelled() {
                        return err_json("actor is stopping");
                    }
                    self.peer_senders.remove(&(peer_addr.to_owned(), use_bulk));
                    frame = returned;
                }
            }
        }
        err_json("peer outbound queue unavailable")
    }

    async fn handle_doc_query(
        &self,
        collection: &str,
        fields: &[String],
        filter: Option<Value>,
        limit: Option<u32>,
    ) -> Vec<u8> {
        let Some(access) = &self.access else {
            return err_json("node has no signing DID for document access");
        };
        if fields.is_empty() {
            return err_json("doc_query requires at least one field");
        }
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        if let Err(e) = self.check_collection_fields(collection, &field_refs) {
            return err_json(e);
        }
        let mut args = vec![format!(
            "limit: {}",
            limit
                .unwrap_or(DEFAULT_DOC_QUERY_LIMIT)
                .clamp(1, DEFAULT_DOC_QUERY_LIMIT)
        )];
        if let Some(filt) = filter.filter(|v| !v.is_null()) {
            match render_gql_value(&filt) {
                Ok(rendered) => args.push(format!("filter: {rendered}")),
                Err(e) => return err_json(e),
            }
        }
        let query = format!(
            "query {{ {collection}({}) {{ {} }} }}",
            args.join(", "),
            field_refs.join(" ")
        );
        match access.execute(&query).await {
            Ok(resp) => {
                let rows = resp
                    .get("data")
                    .and_then(|d| d.get(collection))
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                ok_json(json!({ "ok": true, "rows": rows }))
            }
            Err(err) => err_json(err.to_string()),
        }
    }

    async fn handle_doc_mutate(
        &self,
        action: DocMutateAction,
        collection: &str,
        doc_id: Option<&str>,
        fields: &Map<String, Value>,
    ) -> Vec<u8> {
        let Some(access) = &self.access else {
            return err_json("node has no signing DID for document access");
        };
        if gents_store::schema::catalog::is_runtime_collection(collection) {
            return err_json(format!(
                "pack actor cannot mutate runtime collection `{collection}`"
            ));
        }
        let field_refs: Vec<&str> = fields.keys().map(String::as_str).collect();
        if let Err(e) = self.check_collection_fields(collection, &field_refs) {
            return err_json(e);
        }
        let mutation = match action {
            DocMutateAction::Create => {
                let input = match render_gql_value(&Value::Object(fields.clone())) {
                    Ok(rendered) => rendered,
                    Err(e) => return err_json(e),
                };
                format!("mutation {{ create_{collection}(input: {input}) {{ _docID }} }}")
            }
            DocMutateAction::Update => {
                let Some(id) = doc_id.filter(|s| !s.is_empty()) else {
                    return err_json("doc_mutate update requires non-empty `doc_id`");
                };
                let input = match render_gql_value(&Value::Object(fields.clone())) {
                    Ok(rendered) => rendered,
                    Err(e) => return err_json(e),
                };
                format!(
                    r#"mutation {{ update_{collection}(docID: "{}", input: {input}) {{ _docID }} }}"#,
                    escape_graphql_string(id)
                )
            }
            DocMutateAction::Delete => {
                let Some(id) = doc_id.filter(|s| !s.is_empty()) else {
                    return err_json("doc_mutate delete requires non-empty `doc_id`");
                };
                format!(
                    r#"mutation {{ delete_{collection}(docID: "{}") {{ _docID }} }}"#,
                    escape_graphql_string(id)
                )
            }
        };
        match access.write("pack.actor.doc_mutate", &mutation).await {
            Ok(data) => ok_json(json!({ "ok": true, "data": data })),
            Err(err) => err_json(err.to_string()),
        }
    }
}

async fn deliver_peer_frame(
    node: &defra_node::Node,
    peer_addr: &str,
    pack_id: &str,
    cancel: &CancellationToken,
    frame: OutboundPeerFrame,
) -> bool {
    let use_bulk = frame.bulk || frame.encoded.len() > PACK_STREAM_PROTOCOL.max_message;
    let timeout = if use_bulk {
        PACK_STREAM_BULK_PROTOCOL.deadline
    } else {
        P2P_SEND_TIMEOUT
    };
    nuclei::select! {
        biased;
        () = cancel.cancelled() => false,
        res = nuclei::time::timeout(
            timeout,
            send_encoded_frame(node, peer_addr, frame.encoded, frame.bulk),
        ) => {
            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    warn!(actor = %pack_id, peer_addr = %peer_addr, %err, "pack actor outbound p2p send failed");
                }
                Err(_) => {
                    warn!(actor = %pack_id, peer_addr = %peer_addr, "pack actor outbound p2p send timed out");
                }
            }
            true
        }
    }
}

fn spawn_peer_sender(
    tasks: &mut JoinSet<()>,
    node: Arc<defra_node::Node>,
    peer_addr: String,
    pack_id: String,
    cancel: CancellationToken,
) -> mpsc::Sender<OutboundPeerFrame> {
    let (tx, mut rx) = mpsc::channel::<OutboundPeerFrame>(PEER_OUTBOX_CAPACITY);
    tasks.spawn(async move {
        loop {
            let next = nuclei::select! {
                biased;
                () = cancel.cancelled() => None,
                item = nuclei::time::timeout(PEER_SENDER_IDLE_TIMEOUT, rx.recv()) => {
                    match item {
                        Ok(frame) => frame,
                        Err(_) => {
                            rx.close();
                            while let Ok(frame) = rx.try_recv() {
                                if !deliver_peer_frame(&node, &peer_addr, &pack_id, &cancel, frame).await {
                                    break;
                                }
                            }
                            None
                        }
                    }
                }
            };
            let Some(frame) = next else { break };
            if !deliver_peer_frame(&node, &peer_addr, &pack_id, &cancel, frame).await {
                break;
            }
        }
    });
    tx
}

fn spawn_collection_bridge(
    node: &Arc<defra_node::Node>,
    watched: &[String],
    cancel: CancellationToken,
) -> Option<mpsc::Receiver<String>> {
    if watched.is_empty() {
        return None;
    }
    let mut id_to_name = RapidHashMap::new();
    let mut ids = Vec::new();
    for name in watched {
        if let Ok(Some(col)) = node.get_collection(name) {
            ids.push(col.collection_id.clone());
            id_to_name.insert(col.collection_id, name.clone());
        }
    }
    if ids.is_empty() {
        return None;
    }
    let mut sub = gents_store::subscription_source::subscribe(node, ids);
    let (tx, rx) = mpsc::channel(64);
    nuclei::spawn(async move {
        loop {
            nuclei::select! {
                () = cancel.cancelled() => break,
                maybe_batch = sub.recv() => {
                    let Some(batch) = maybe_batch else { break };
                    if batch.resync_required {
                        for name in id_to_name.values() {
                            let _ = tx.try_send(name.clone());
                        }
                    } else {
                        for change in batch.changes {
                            if let Some(name) = id_to_name.get(&change.collection_id) {
                                let _ = tx.try_send(name.clone());
                            }
                        }
                    }
                }
            }
        }
    })
    .detach();
    Some(rx)
}

/// Runs one installed background WASM actor until `cancel` triggers or the guest exits.
pub async fn run_actor(
    node: Arc<defra_node::Node>,
    router: Option<Arc<PackStreamRouter>>,
    call_router: Option<Arc<PackActorCallRouter>>,
    record: InstalledPlugin,
    afb_bytes: Vec<u8>,
    cancel: CancellationToken,
) -> Result<(), ActorError> {
    let pack_id = format!("{}/{}", record.namespace, record.name);
    let actor = record
        .declaration
        .actor
        .clone()
        .ok_or_else(|| ActorError::NotAnActor {
            plugin: pack_id.clone(),
        })?;
    let afb = afterburner_afb::Afb::from_bytes(&afb_bytes)
        .map_err(|err| ActorError::Artifact(err.to_string()))?;
    if crate::plugin::script_engine::is_embedded_js(&afb) {
        return Err(ActorError::Artifact(format!(
            "pack actor `{pack_id}` uses embedded JS target `{}`; pack actors require a wasm32-wasip1 module",
            crate::plugin::script_engine::EMBEDDED_JS_RUNTIME_TARGET
        )));
    }

    let kv = if actor.local_kv {
        Some(PackKvStore::for_pack(
            &node,
            &record.namespace,
            &record.name,
        )?)
    } else {
        None
    };
    let stream_rx = if !actor.p2p_protocols.is_empty() {
        router.as_ref().map(|r| {
            r.bind_actor(
                &pack_id,
                actor.p2p_protocols.iter().cloned(),
                ACTOR_INBOX_CAPACITY,
            )
        })
    } else {
        None
    };
    let collection_rx =
        spawn_collection_bridge(&node, &actor.watch_collections, cancel.child_token());
    let (call_rx, call_guard) = if actor.accept_calls {
        match call_router.as_ref() {
            Some(call_router) => {
                let (rx, guard) =
                    call_router.register(pack_id.clone(), record.owner_pack_coordinate.clone());
                (Some(rx), Some(guard))
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };

    let access = match node.node_identity_did() {
        Some(raw) => Some(ConfigAccess::local_as(
            Arc::clone(&node),
            raw.parse::<identity::Did>()
                .map_err(|err| ActorError::NodeIdentity(err.to_string()))?,
        )),
        None => None,
    };

    let mut allowed_protocols = RapidHashSet::new();
    allowed_protocols.extend(actor.p2p_protocols.iter().cloned());
    let mut allowed_fields = RapidHashMap::new();
    for (col, cols_fields) in &record.data_collection_fields {
        let mut set = RapidHashSet::new();
        set.extend(cols_fields.iter().cloned());
        allowed_fields.insert(col.clone(), set);
    }

    let (calls_tx, mut calls_rx) = mpsc::channel::<Call>(16);
    let stop = Arc::new(Stop {
        stopped: AtomicBool::new(false),
        revoked: AtomicBool::new(false),
        deadline: Instant::now() + Duration::from_secs(365 * 86_400),
        slice: ACTOR_SLICE_DURATION,
    });
    let _stop_on_drop = StopOnDrop(Arc::clone(&stop));

    let budget = PluginBudget::for_plugin(&afb, &record.declaration);
    let session = Arc::new(Mutex::new(ImportSession {
        script: None,
        plugin: pack_id.clone(),
        budget,
        started: Instant::now(),
        stored: Vec::new(),
        failure: None,
        host: Some(Bridge {
            calls: calls_tx,
            stop: Arc::clone(&stop),
        }),
        refill_fuel: Some(ACTOR_SLICE_FUEL),
    }));
    let manifold = record.granted.clone().unwrap_or_else(Manifold::sealed);
    let request = AfbRunRequest {
        stdin: Vec::new(),
        args: Vec::new(),
        manifold: manifold.clone(),
        fuel: Some(ACTOR_SLICE_FUEL),
        memory_bytes: Some(budget.memory_bytes),
        timeout: Some(ACTOR_SLICE_DURATION),
        nan_mode: NanMode::Native,
    };

    let mut ctx = ActorContext {
        pack_id: pack_id.clone(),
        node: Arc::clone(&node),
        access,
        actor,
        manifold,
        allowed_protocols,
        allowed_fields,
        kv,
        stream_rx,
        collection_rx,
        call_rx,
        pending_calls: RapidHashMap::new(),
        peer_senders: RapidHashMap::new(),
        peer_sender_tasks: JoinSet::new(),
        peer_outbox_bytes: Arc::new(Semaphore::new(PEER_OUTBOX_MAX_BYTES)),
        cancel: cancel.clone(),
        stop: Arc::clone(&stop),
    };

    info!(actor = %pack_id, digest = %record.digest, "starting background WASM pack actor");
    let worker_edge = gents_store::edge_runtime::node_edge(&node)
        .or_else(|| gents_protocol::graphql::process_edge().ok())
        .ok_or(ActorError::EdgeUnavailable)?;
    let worker = worker_edge
        .spawn_pinned(move || async move { run_with_imports(&afb, request, session, false, true) })
        .within(Duration::MAX);

    loop {
        let call = nuclei::select! {
            () = cancel.cancelled() => {
                ctx.stop.stopped.store(true, Ordering::Release);
                break;
            }
            next = calls_rx.recv() => match next {
                Some(call) => call,
                None => break,
            }
        };
        let answer = ctx.handle_call(call.bytes).await;
        let _ = call.reply.send(answer);
        if ctx.stop.stopped.load(Ordering::Acquire) || cancel.is_cancelled() {
            ctx.stop.stopped.store(true, Ordering::Release);
            break;
        }
    }
    drop(calls_rx);
    drop(call_guard);
    ctx.call_rx = None;
    ctx.pending_calls.clear();
    ctx.peer_senders.clear();
    if cancel.is_cancelled() {
        while ctx.peer_sender_tasks.join_next().await.is_some() {}
    } else {
        ctx.peer_sender_tasks.detach_all();
    }

    if let Some(router) = router {
        router.unbind_actor(&pack_id);
    }

    let worker_result: Result<anyhow::Result<afterburner::afb_run::AfbRunOutput>, String> =
        worker.await.map_err(|error| error.to_string());
    match worker_result {
        Ok(Ok(output)) => {
            if cancel.is_cancelled()
                || matches!(
                    output.outcome,
                    afterburner::afb_run::AfbRunOutcome::Exited(0)
                )
            {
                debug!(actor = %pack_id, outcome = ?output.outcome, "background WASM pack actor exited");
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                warn!(
                    actor = %pack_id,
                    outcome = ?output.outcome,
                    stderr = %stderr.trim(),
                    "background WASM pack actor exited abnormally"
                );
            }
        }
        Ok(Err(err)) => {
            warn!(actor = %pack_id, %err, "background WASM pack actor failed");
        }
        Err(err) => {
            warn!(actor = %pack_id, %err, "background WASM pack actor worker panicked");
        }
    }
    Ok(())
}

/// An actor's HTTP goes through the same host-mediated session as a plugin
/// call's `http_calls`: the granted allow-list, address checks and timeouts
/// apply, and each host call is one call's request and response budget.
async fn serve_http(coordinate: &str, manifold: &Manifold, requests: Value) -> Vec<u8> {
    let batch = match http_calls::parse_batch(&json!({ "http_calls": { "requests": requests } })) {
        Ok(Some(batch)) => batch,
        Ok(None) => return err_json("http_calls.requests must be an array"),
        Err(why) => return err_json(why),
    };
    let mut session = match http_calls::Session::for_grant(coordinate, manifold) {
        Ok(Some(session)) => session,
        Ok(None) => {
            return err_json(format!(
                "plugin {coordinate} has no granted network allow-list; add hosts to the plugin's \
                 manifold net OutboundHttp allow-list and reinstall with --grant-authority"
            ))
        }
        Err(error) => return err_json(format!("{error:#}")),
    };
    let deadline = Instant::now() + Duration::from_millis(session.request_timeout_ms());
    let results = session.serve(batch.requests, deadline).await;
    ok_json(json!({ "ok": true, "results": results }))
}

async fn recv_live_actor_call(
    call_rx: &mut Option<mpsc::Receiver<InboundActorCall>>,
) -> InboundActorCall {
    let Some(rx) = call_rx.as_mut() else {
        return std::future::pending().await;
    };
    while let Some(inbound) = rx.recv().await {
        if !inbound.reply.is_closed() {
            return inbound;
        }
    }
    *call_rx = None;
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::super::rpc::{ActorCallError, SiblingActorCall};
    use super::*;
    use gents_store::test_support::STALL_CEILING;

    #[nuclei::test]
    async fn timed_out_router_calls_are_skipped_before_reaching_guest() {
        let router = PackActorCallRouter::new();
        let (rx, _guard) = router.register("gents/echo_actor".into(), Some("gents/raft".into()));
        let mut call_rx = Some(rx);

        // Two callers time out while their calls are queued in the router inbox.
        for payload in [b"stale-1".as_slice(), b"stale-2".as_slice()] {
            let timed_out = router
                .call(SiblingActorCall {
                    target_name: "echo_actor",
                    target_coordinate: "gents/echo_actor",
                    caller_allowed_targets: &["echo_actor".to_owned()],
                    caller_owner_pack: Some("gents/raft"),
                    caller_did: "did:key:caller",
                    payload: payload.to_vec(),
                    timeout: Duration::ZERO,
                })
                .await;
            assert!(matches!(timed_out, Err(ActorCallError::Timeout { .. })));
        }

        // A live caller arrives behind the timed-out calls.
        let live_caller = nuclei::spawn({
            let router = Arc::clone(&router);
            async move {
                router
                    .call(SiblingActorCall {
                        target_name: "echo_actor",
                        target_coordinate: "gents/echo_actor",
                        caller_allowed_targets: &["echo_actor".to_owned()],
                        caller_owner_pack: Some("gents/raft"),
                        caller_did: "did:key:caller",
                        payload: b"fresh".to_vec(),
                        timeout: STALL_CEILING,
                    })
                    .await
            }
        });

        // The actor event loop skips both timed-out calls and delivers only the live call.
        let delivered = nuclei::time::timeout(STALL_CEILING, recv_live_actor_call(&mut call_rx))
            .await
            .expect("live call must be delivered before STALL_CEILING");
        assert_eq!(delivered.payload, b"fresh");
        delivered
            .reply
            .send(Ok(b"ok".to_vec()))
            .expect("reply reaches live caller");
        let reply = live_caller
            .join()
            .await
            .expect("caller join")
            .expect("live call succeeds");
        assert_eq!(reply, b"ok");
    }

    fn granted(hosts: Vec<String>) -> Manifold {
        Manifold {
            net: afterburner_core::manifold::NetAccess::OutboundHttp(Some(hosts)),
            ..Manifold::sealed()
        }
    }

    async fn http(manifold: &Manifold, requests: Value) -> Value {
        serde_json::from_slice(&serve_http("team/actor", manifold, requests).await).unwrap()
    }

    #[nuclei::test]
    async fn actor_http_reaches_only_granted_hosts() {
        let server = crate::plugin::http_test_server::Server::start().await;
        let answer = http(
            &granted(vec![server.literal()]),
            json!([{"id": "a", "url": server.url("hello")}]),
        )
        .await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["results"]["a"]["status"], 200, "{answer}");

        let answer = http(
            &granted(vec!["api.example.com".into()]),
            json!([{"id": "a", "url": server.url("hello")}]),
        )
        .await;
        let error = answer["results"]["a"]["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("is not in plugin team/actor's granted network allow-list"),
            "{answer}"
        );

        let answer = http(
            &Manifold::sealed(),
            json!([{"id": "a", "url": server.url("hello")}]),
        )
        .await;
        assert_eq!(answer["ok"], false, "{answer}");
        assert!(
            answer["error"]
                .as_str()
                .is_some_and(|error| error.contains("no granted network allow-list")),
            "{answer}"
        );
        assert_eq!(server.hits(), ["hello"]);
    }

    #[nuclei::test]
    async fn actor_http_refuses_malformed_and_oversized_rounds() {
        let manifold = granted(vec!["api.example.com".into()]);
        let answer = http(&manifold, json!({"id": "a"})).await;
        assert_eq!(answer["ok"], false, "{answer}");
        let too_many: Vec<Value> = (0..=http_calls::MAX_REQUESTS_PER_ROUND)
            .map(|n| json!({"id": n.to_string(), "url": "https://api.example.com/"}))
            .collect();
        let answer = http(&manifold, Value::Array(too_many)).await;
        assert!(
            answer["error"]
                .as_str()
                .is_some_and(|error| error.contains("at most")),
            "{answer}"
        );
    }
}
