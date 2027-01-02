pub mod acp_policies;
pub mod blocking_steps;
pub mod bounded_process;
mod build_paths;
#[cfg(test)]
pub(crate) mod doubles;
pub mod embedded_conductor;
#[cfg(all(test, feature = "vera"))]
pub(crate) mod embedded_vera;
#[cfg(unix)]
mod executable_script;
mod filed_rows;
pub mod relationships;
pub mod snapshot_reader;
pub mod template_pool;
mod test_store;
#[cfg(feature = "p2p")]
pub mod transport;
pub mod wire_database;
pub mod writer_counter;

pub use build_paths::{manifest_dir, target_tmp_dir};
#[cfg(unix)]
pub use executable_script::{copy_executable, hold_sibling, write_executable_script, HeldSibling};
#[cfg(test)]
pub(crate) use filed_rows::session_collections;
pub use filed_rows::{
    filed_create_variables, filed_create_variables_as, filed_input_as, filed_input_in_txn,
    filed_rows, filed_rows_as, filed_rows_in_txn, filed_variables_in_txn,
};
pub use test_store::{NoToolSources, TestStore};

/// The backend collection of a home older than the ownership policy: no policy,
/// no parent, and the key beside the configuration.
pub const UNBOUND_LEGACY_BACKEND_SCHEMA: &str = r#"
type InferenceBackend @index(fields: ["node_did", "backend_id"], unique: true) {
    backend_id: String
    node_did: String @index
    name: String @index
    provider_kind: String
    endpoint: String
    auth: JSON
}
"#;

/// Registers `sdl`, one built-in collection, on `node` in one batch with every
/// collection it relates to that the node does not hold; a session comes with
/// the interrupt marker it is created with. Registers nothing twice.
pub async fn register_with_related(
    node: &defra_node::Node,
    sdl: &'static str,
) -> Result<(), defra_node::Error> {
    use gents_protocol::schemas::{
        HomePolicyIds, AGENT_SESSION, AGENT_SESSION_INTERRUPT, ALL, ALL_COLLECTION_NAMES,
    };
    let held = |sdl: &str| -> Result<bool, defra_node::Error> {
        match ALL_COLLECTION_NAMES
            .iter()
            .zip(ALL)
            .find(|(_, known)| **known == sdl)
        {
            Some((name, _)) => Ok(node.get_collection(name)?.is_some()),
            None => Ok(false),
        }
    };
    if held(sdl)? {
        return Ok(());
    }
    let mut batch = vec![sdl];
    let mut next = 0;
    while let Some(sdl) = batch.get(next).copied() {
        next += 1;
        for kind in sdl.lines().filter_map(|line| {
            let (_, kind) = line.split_once(": ")?;
            kind.split_whitespace().next()
        }) {
            let related = ALL_COLLECTION_NAMES
                .iter()
                .zip(ALL)
                .find(|(name, _)| **name == kind);
            if let Some((name, related)) = related {
                if !batch.contains(related) && node.get_collection(name)?.is_none() {
                    batch.push(*related);
                }
            }
        }
        if sdl == AGENT_SESSION && !batch.contains(&AGENT_SESSION_INTERRUPT) {
            batch.push(AGENT_SESSION_INTERRUPT);
        }
    }
    node.add_collection(&HomePolicyIds::node_store().render(&batch.join("\n")))
        .await?;
    Ok(())
}

/// Create variables that file `input` under the session `session_doc_id`.
pub fn filed_under(input: &serde_json::Value, session_doc_id: &str) -> serde_json::Value {
    let mut input = input.clone();
    input["_filed_underID"] = session_doc_id.into();
    serde_json::json!({ "input": input })
}

/// A session with nothing but its identity, for rows a store fixture files
/// directly. Returns its document.
pub async fn bare_session(node: &defra_node::Node, node_did: &str, session_id: &str) -> String {
    filed_rows::session(node, node_did, session_id).await
}

/// Minimal valid WASM identity lens (`next` -> pass through unchanged).
pub const IDENTITY_LENS_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0a, 0x02, 0x60, 0x00, 0x01, 0x7f, 0x60,
    0x01, 0x7f, 0x01, 0x7f, 0x02, 0x0d, 0x01, 0x04, b'l', b'e', b'n', b's', 0x04, b'n', b'e', b'x',
    b't', 0x00, 0x00, 0x03, 0x03, 0x02, 0x01, 0x00, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x1e, 0x03,
    0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'a', b'l', b'l', b'o', b'c', 0x00,
    0x01, 0x09, b't', b'r', b'a', b'n', b's', b'f', b'o', b'r', b'm', 0x00, 0x02, 0x0a, 0x0c, 0x02,
    0x05, 0x00, 0x41, 0x80, 0x08, 0x0b, 0x04, 0x00, 0x10, 0x00, 0x0b,
];

/// Hang detector for every wait without a deadline of its own: the longest a
/// wait may observe no progress (no change to the documents it watches, no
/// output from the process it waits on) before it fails with the state it
/// last saw. It is the one suite-wide ceiling, far above any host's scheduling
/// delay, never a per-test latency budget (TLA+ `WallClockBound`): the runtime
/// has no quiescence notification to fail on instead, and a fixture that holds
/// a provider response or a process is quiet by design.
pub const STALL_CEILING: std::time::Duration = std::time::Duration::from_secs(600);

/// A pending blocking task keeps the paused clock from auto-advancing during external I/O.
pub async fn with_manual_clock<F>(operation: F) -> F::Output
where
    F: std::future::Future,
{
    let (finish, hold) = std::sync::mpsc::channel();
    let clock = nuclei::task::spawn_blocking(move || hold.recv_timeout(STALL_CEILING));
    let result = operation.await;
    finish.send(()).expect("manual clock stalled");
    clock
        .join()
        .await
        .expect("clock task")
        .expect("clock release");
    result
}

/// A fixture deadline the scenario does not exercise: beyond any run the hang
/// ceiling lets finish, so the product's deadline cut is never enabled
/// (`WallClockBound` `DeadlineMode = "unreached"`).
pub const UNREACHED_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(4 * STALL_CEILING.as_secs());

/// [`UNREACHED_DEADLINE`] from now, as the wall-clock instant a fixture binds.
pub fn unreached_deadline_at() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::TimeDelta::from_std(UNREACHED_DEADLINE).expect("bounded")
}

/// Resolves with the first `Ok` that `read` returns, re-running it after each
/// change to `collection` that `reader` observes, and fails with `what` and
/// the last `Err` once that `Err` has stayed the same for [`STALL_CEILING`].
/// The ceiling measures the wait's own answer, not the collection: writes the
/// answer does not reflect (a lease renewal, a row the reader cannot see)
/// keep a collection changing while the wait makes no progress. The
/// subscription opens before the first read, so a change committed between
/// two reads is never missed; `read` must change its answer only together
/// with a change to `collection` that `reader` observes: a reader other than
/// the rows' owner sees a child row when its session link is published,
/// which is a later change to the child's own collection.
pub async fn read_when_changed<R, T, L, F>(reader: &R, collection: &str, what: &str, read: F) -> T
where
    R: snapshot_reader::SnapshotReader + ?Sized,
    F: AsyncFnMut() -> Result<T, L>,
    L: std::fmt::Display,
{
    read_when_any_changed(reader, &[collection], what, read).await
}

/// Resolves with the first `Ok` that `read` returns, re-running it after a
/// change to any collection in `collections` that `reader` observes, and fails
/// with `what` and the last `Err` once that `Err` has stayed the same for
/// [`STALL_CEILING`].
pub async fn read_when_any_changed<R, T, L, F>(
    reader: &R,
    collections: &[&str],
    what: &str,
    read: F,
) -> T
where
    R: snapshot_reader::SnapshotReader + ?Sized,
    F: AsyncFnMut() -> Result<T, L>,
    L: std::fmt::Display,
{
    assert!(
        !collections.is_empty(),
        "{what}: read_when_any_changed requires at least one collection"
    );
    let mut changes = Vec::with_capacity(collections.len());
    for collection in collections {
        changes.push(reader.subscribe_changes(collection).await);
    }
    let watched = collections.join(", ");
    observe_until(
        STALL_CEILING,
        async || {
            let _ =
                futures::future::select_all(changes.iter_mut().map(|c| Box::pin(c.recv()))).await;
        },
        read,
    )
    .await
    .unwrap_or_else(|last| {
        panic!("{what}: {watched} showed no new answer for {STALL_CEILING:?}; last: {last}")
    })
}

/// Resolves with the first `Some` that `look` returns, looking again after
/// each document update, merge or access-state height `node` reports, and
/// fails with `what` once none of them has brought an answer for
/// [`STALL_CEILING`]. The subscription opens before the first look, so an
/// event between two looks is never missed.
pub async fn found_on_node<T, F>(node: &defra_node::Node, what: &str, mut look: F) -> T
where
    F: AsyncFnMut() -> Option<T>,
{
    let mut events = node.subscribe(&[
        events::EventName::Update,
        events::EventName::MergeComplete,
        events::EventName::AcpHeightAdvanced,
    ]);
    observe_until(
        STALL_CEILING,
        async || {
            if events.recv().await.is_none() {
                std::future::pending::<()>().await;
            }
        },
        async || look().await.ok_or("not yet"),
    )
    .await
    .unwrap_or_else(|last| panic!("{what}: {last} after {STALL_CEILING:?} without progress"))
}

/// Re-runs `read` after each `changed` until it returns `Ok`, or returns the
/// last `Err`, rendered, once `read` has given that same answer for
/// `ceiling` however often `changed` fires.
pub(crate) async fn observe_until<T, L, F, C>(
    ceiling: std::time::Duration,
    mut changed: C,
    mut read: F,
) -> Result<T, String>
where
    F: AsyncFnMut() -> Result<T, L>,
    L: std::fmt::Display,
    C: AsyncFnMut(),
{
    let mut answer = String::new();
    let mut deadline = nuclei::time::Instant::now() + ceiling;
    loop {
        let last = match read().await {
            Ok(value) => return Ok(value),
            Err(last) => last.to_string(),
        };
        if last != answer {
            answer = last;
            deadline = nuclei::time::Instant::now() + ceiling;
        }
        if nuclei::time::timeout_at(deadline, changed()).await.is_err() {
            return Err(answer);
        }
    }
}

/// Resolves with the first read of `query` that satisfies `predicate`,
/// re-reading on each change to `collection`, through [`read_when_changed`].
pub async fn rows_when<R, F>(
    reader: &R,
    collection: &str,
    query: &str,
    predicate: F,
) -> serde_json::Value
where
    R: snapshot_reader::SnapshotReader + ?Sized,
    F: Fn(&serde_json::Value) -> bool,
{
    rows_when_any(reader, &[collection], query, predicate).await
}

/// Resolves with the first read of `query` that satisfies `predicate`,
/// re-reading on a change to any collection in `collections`, through
/// [`read_when_any_changed`].
pub async fn rows_when_any<R, F>(
    reader: &R,
    collections: &[&str],
    query: &str,
    predicate: F,
) -> serde_json::Value
where
    R: snapshot_reader::SnapshotReader + ?Sized,
    F: Fn(&serde_json::Value) -> bool,
{
    read_when_any_changed(reader, collections, "rows_when_any", async || {
        let rows = reader.read_data(query).await;
        if predicate(&rows) {
            Ok(rows)
        } else {
            Err(rows)
        }
    })
    .await
}

pub fn attach_node_extensions(
    node: &std::sync::Arc<defra_node::Node>,
    extensions: &crate::node_extension::Extensions,
) {
    crate::node_extension::attach_all(node, extensions).expect("fixture extensions attach once");
}

const PIN_FIXED_KEY_HEX: &str = "4cbf8c1186d2fcb70559342fd142650a5ec5938d26a187d87e2c061b530d7be46edb79d5f548207182f7911b55709c9e4b9961c709486e5ce920e306470fe6d6";
pub const PIN_FIXED_DID: &str = "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7";

pub fn pin_fixed_signing_identity(dir: &std::path::Path) -> crate::identity::KeyIdentity {
    let key_bytes: Vec<u8> = (0..PIN_FIXED_KEY_HEX.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&PIN_FIXED_KEY_HEX[offset..offset + 2], 16).unwrap())
        .collect();
    let mut key_file = tempfile::NamedTempFile::new_in(dir).expect("create private fixed key");
    std::io::Write::write_all(&mut key_file, &key_bytes).expect("write fixed pinning key");
    let identity = crate::identity::KeyIdentity::load_existing(key_file.path(), None)
        .expect("load fixed identity");
    assert_eq!(
        crate::identity::NodeIdentity::did(&identity),
        PIN_FIXED_DID,
        "fixed pinning key derives a stable DID"
    );
    identity
}

pub fn fixture_root() -> crate::identity::KeyIdentity {
    let home = tempfile::tempdir().unwrap();
    pin_fixed_signing_identity(home.path())
}

pub const FIXTURE_AGENT_NONCE: &str =
    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

pub fn fixture_agent(creation_nonce: &str) -> std::sync::Arc<dyn crate::identity::NodeIdentity> {
    let root = fixture_root();
    let binding = gents_protocol::agent_identity::AgentIdentityBinding {
        agent_did: crate::identity::derive_agent_identity(&root, creation_nonce)
            .unwrap()
            .did()
            .to_owned(),
        creation_nonce: creation_nonce.to_owned(),
    };
    crate::identity::resolve_agent_identity(&root, &binding).unwrap()
}

pub fn fixture_agent_did(creation_nonce: &str) -> String {
    fixture_agent(creation_nonce).did().to_owned()
}

pub fn fixture_agent_access(
    node: &std::sync::Arc<defra_node::Node>,
    creation_nonce: &str,
) -> crate::config_client::ConfigAccess {
    let agent = fixture_agent(creation_nonce);
    crate::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap()
}

pub fn test_identity(_name: &str) -> crate::identity::KeyIdentity {
    crate::identity::KeyIdentity::generate().unwrap()
}

/// Provisions and resolves a managed Agent identity from `runtime` for
/// identity-only tests that do not publish Agent documents.
pub fn provision_test_agent(
    runtime: &crate::identity::KeyIdentity,
) -> std::sync::Arc<dyn crate::identity::NodeIdentity> {
    let binding = crate::identity::provision_agent_identity(runtime).unwrap();
    crate::identity::resolve_agent_identity(runtime, &binding).unwrap()
}

/// Grants the user the `OperatorUser` set as the runtime admin. Without it,
/// seeding the user's client-signed Node and Agent ends in an incomplete
/// signing conversation.
pub async fn grant_operator_user(
    node: &std::sync::Arc<defra_node::Node>,
    runtime: &dyn crate::identity::NodeIdentity,
    user: &crate::identity::KeyIdentity,
) {
    use crate::identity::NodeIdentity as _;
    let admin = crate::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(runtime.did()).unwrap(),
    );
    crate::identity::GrantSet::OperatorUser
        .grant(&admin, &identity::Did::new(user.did()).unwrap())
        .await
        .unwrap();
}

fn home_status_body(
    node_did: &str,
    reports: &gents_protocol::delegation_audience::ReportedDelegationAudience,
    provider_time: Option<u64>,
) -> serde_json::Value {
    use gents_protocol::client_authentication::ClientAuthentication;
    use gents_protocol::delegation_audience::ReportedDelegationAudience;
    let authentication = match reports {
        ReportedDelegationAudience::Named(audience) => ClientAuthentication::Vera {
            publisher_node: None,
            worker: audience.worker.clone(),
            deployment: audience.deployment,
        },
        ReportedDelegationAudience::Absent => ClientAuthentication::Local,
        ReportedDelegationAudience::Unavailable => ClientAuthentication::Unavailable,
    };
    let mut status = serde_json::json!({
        gents_protocol::delegation_audience::STATUS_NODE_DID_FIELD: node_did,
        gents_protocol::client_authentication::STATUS_FIELD: authentication,
        gents_protocol::request_input::STATUS_INPUT_CONTRACT_FIELD:
            gents_protocol::request_input::REQUEST_INPUT_CONTRACT_VERSION,
    });
    if let Some(reported) = reports.status_value() {
        status[gents_protocol::delegation_audience::STATUS_DELEGATION_AUDIENCE_FIELD] = reported;
    }
    if let Some(time) = provider_time {
        status[gents_protocol::delegation_audience::STATUS_PROVIDER_TIME_FIELD] = time.into();
    }
    status
}

pub async fn signed_home_status(
    node: &dyn crate::identity::NodeIdentity,
    reports: &gents_protocol::delegation_audience::ReportedDelegationAudience,
    provider_time: Option<u64>,
    nonce: &gents_protocol::home_attestation::HomeNonce,
) -> serde_json::Value {
    let mut status = home_status_body(node.did(), reports, provider_time);
    crate::identity::home_status::attest(Some(node), nonce, &mut status).await;
    status
}

pub fn local_home_status_now(
    node_did: &str,
    sign: &dyn Fn(&[u8]) -> Vec<u8>,
    query: Option<&str>,
) -> serde_json::Value {
    use gents_protocol::home_attestation::{
        HomeAttestation, HomeNonce, HomeStatement, HOME_NONCE_QUERY, STATUS_HOME_ATTESTATION_FIELD,
    };
    let mut status = home_status_body(
        node_did,
        &gents_protocol::delegation_audience::ReportedDelegationAudience::Absent,
        None,
    );
    let nonce = query
        .into_iter()
        .flat_map(|query| query.split('&'))
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name == HOME_NONCE_QUERY).then(|| HomeNonce::parse(value).ok())?
        });
    if let Some(nonce) = nonce {
        let statement = HomeStatement::of_status(&status, &nonce);
        let signature = sign(&statement.signing_payload());
        status[STATUS_HOME_ATTESTATION_FIELD] =
            serde_json::json!(HomeAttestation::signed(statement, &signature));
    }
    status
}

pub async fn delete_configuration_document(
    txn: &crate::config_client::ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
) -> Result<(), crate::config_client::ConfigClientError> {
    txn.delete_configuration_document(collection, doc_id).await
}

/// The one shared [`edge::Edge`] for a test binary, configured with 4 worker
/// threads and 16 MiB stacks for deep DefraDB futures.
pub fn test_edge() -> edge::Edge {
    gents_protocol::graphql::process_edge().expect("shared test edge runtime")
}

/// Builder for `#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]`
/// tests that need 16 MiB worker stacks for deep DefraDB futures.
pub fn test_runtime_builder() -> nuclei::Builder {
    nuclei::Builder::new().thread_stack_size(crate::edge_runtime::GENTS_EDGE_STACK_SIZE)
}

/// Runs `test` on an isolated paused-clock [`edge::Edge`] runtime with 16 MiB
/// stacks.
#[allow(
    clippy::disallowed_methods,
    reason = "isolated paused-clock test driver owning its own EdgeRuntime"
)]
pub fn paused_edge<M, F>(test: M) -> F::Output
where
    M: FnOnce(edge::Edge) -> F,
    F: std::future::Future,
{
    let mut config = crate::edge_runtime::gents_edge_config(
        "gents-test-edge-paused",
        crate::edge_runtime::GENTS_EDGE_STACK_SIZE,
    );
    config.threads = std::num::NonZeroUsize::new(1);
    let runtime = edge::EdgeRuntime::start(config).expect("start paused test edge runtime");
    let edge = runtime.edge().clone();
    let output = edge
        .block_on(async {
            nuclei::time::pause();
            test(edge.clone()).await
        })
        .expect("paused edge test runs to completion");
    let _ = runtime.shutdown();
    output
}

/// Fixtures that reopen a store must retain its original signing identity.
pub fn node_builder() -> defra_node::NodeBuilder {
    keyed_node_builder().0
}

/// [`node_builder`] with the runtime key it names, for a fixture that builds
/// the host's own access (`ConfigAccess::local_runtime`).
pub fn keyed_node_builder() -> (
    defra_node::NodeBuilder,
    std::sync::Arc<crate::identity::KeyIdentity>,
) {
    use crate::identity::NodeIdentity as _;

    let identity = crate::identity::KeyIdentity::generate().unwrap();
    (
        defra_node::Node::builder()
            .with_edge(test_edge())
            .with_node_identity_did(identity.did()),
        std::sync::Arc::new(identity),
    )
}

static ENV_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<rapidhash::RapidHashMap<&'static str, &'static std::sync::Mutex<()>>>,
> = std::sync::OnceLock::new();

fn env_key_lock(key: &'static str) -> &'static std::sync::Mutex<()> {
    let table = ENV_LOCKS.get_or_init(|| std::sync::Mutex::new(rapidhash::RapidHashMap::default()));
    let mut map = table
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(key)
        .or_insert_with(|| Box::leak(Box::new(std::sync::Mutex::new(()))))
}

pub struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
    _guard: Option<std::sync::MutexGuard<'static, ()>>,
}

impl EnvVarGuard {
    pub fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let guard = env_key_lock(key)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self {
            key,
            previous,
            _guard: Some(guard),
        }
    }

    pub fn unset(key: &'static str) -> Self {
        let guard = env_key_lock(key)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self {
            key,
            previous,
            _guard: Some(guard),
        }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(previous) => std::env::set_var(self.key, previous),
            None => std::env::remove_var(self.key),
        }
        self._guard.take();
    }
}

/// Writes the private key this process holds for `node_did` to `path`.
pub fn write_held_identity_key(node_did: &str, path: &std::path::Path) {
    let config = defra_core::signing::get_identity(node_did)
        .unwrap_or_else(|| panic!("fixture node identity {node_did} is not held in this process"));
    assert!(
        config.has_local_private_key(),
        "fixture node identity {node_did} has no local private key"
    );
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).expect("create held identity key");
    file.write_all(&config.private_key_bytes)
        .expect("write held identity key");
}

/// Recovers the runtime root held by this process for `node_did`. Loading a
/// `KeyIdentity` registers its signing key with DefraDB; Agent derivation
/// needs the held key, which `RegisteredIdentity` never carries.
pub fn held_runtime_identity(node_did: &str) -> crate::identity::KeyIdentity {
    use crate::identity::NodeIdentity as _;
    let dir = tempfile::tempdir().expect("held identity directory");
    let path = dir.path().join("runtime.key");
    write_held_identity_key(node_did, &path);
    let identity = crate::identity::KeyIdentity::load_existing(path.clone(), None)
        .expect("reload held runtime identity");
    assert_eq!(identity.did(), node_did);
    identity
}

pub fn first_content<T>(items: &[T]) -> &T {
    items.first().expect("non-empty content")
}

pub const CORRUPT_TOOL_ARGS_589: &str = "{\"raw_schema\": false, \
     \"service_id\": \"observability-mcp\", \"tool房\n</think\": \"\n<tool_call>\n\
     <function=describe_tool>\", \"raw_schema\": false, \
     \"service_id\": \"observability-mcp\", \"tool_name\": \"list_hosts\"}";

/// The verified signer of `cid`, read under document ACP as `reader`: a
/// private row's block is visible only to an actor its policy admits, so an
/// anonymous node read of it fails closed.
pub async fn verified_block_signer_as(node: &defra_node::Node, reader: &str, cid: &str) -> String {
    use crate::node_scope::ContextCalls as _;
    let (block, signature) = node
        .authorized_signed_block_bytes_by(cid, reader)
        .await
        .unwrap_or_else(|error| panic!("read {cid} as {reader}: {error:#}"));
    let block = defra_core::block::Block::from_dag_cbor(&block).expect("decode signed block");
    let signature =
        defra_core::block::Signature::from_dag_cbor(&signature).expect("decode block signature");
    db::block::verify::verified_signature_signer_did(&block, &signature)
        .unwrap_or_else(|error| panic!("verify {cid}: {error}"))
}

/// Makes write-attempt events visible to a scoped subscriber. tracing caches
/// one interest per callsite for the whole process, and while a single
/// dispatcher is registered it computes that interest from the default of
/// whichever thread reaches the callsite first; a thread with no default
/// caches `never`, which then hides the event from a scoped subscriber on
/// another thread. A global default that enables the target is every such
/// thread's default.
#[cfg(test)]
pub(crate) fn enable_scoped_event_capture() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(CapturedTargetSubscriber)
            .expect("no other global tracing default in this test binary");
    });
}

#[cfg(test)]
struct CapturedTargetSubscriber;

#[cfg(test)]
impl tracing::Subscriber for CapturedTargetSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == crate::config_client::write_telemetry::WRITE_ATTEMPT_EVENT_TARGET
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}

    fn event(&self, _event: &tracing::Event<'_>) {}

    fn enter(&self, _span: &tracing::Id) {}

    fn exit(&self, _span: &tracing::Id) {}
}

pub fn local_authentication_route(
    node: std::sync::Arc<dyn crate::identity::NodeIdentity>,
) -> axum::Router {
    axum::Router::new().route(
        "/status",
        axum::routing::get(
            move |query: axum::extract::Query<rapidhash::RapidHashMap<String, String>>| {
                let node = node.clone();
                async move {
                    let nonce = query
                        .get(gents_protocol::home_attestation::HOME_NONCE_QUERY)
                        .and_then(|nonce| {
                            gents_protocol::home_attestation::HomeNonce::parse(nonce).ok()
                        });
                    axum::Json(match nonce {
                        Some(nonce) => {
                            signed_home_status(
                                node.as_ref(),
                                &gents_protocol::delegation_audience::ReportedDelegationAudience::Absent,
                                None,
                                &nonce,
                            )
                            .await
                        }
                        None => home_status_body(
                            node.did(),
                            &gents_protocol::delegation_audience::ReportedDelegationAudience::Absent,
                            None,
                        ),
                    })
                }
            },
        ),
    )
}

pub async fn unrelated_document_reader(
    node: &std::sync::Arc<defra_node::Node>,
) -> crate::config_client::ConfigAccess {
    use crate::identity::NodeIdentity as _;
    let identity = nuclei::task::spawn_blocking(|| {
        let directory = tempfile::tempdir().unwrap();
        crate::identity::KeyIdentity::load_or_create(directory.path().join("reader.key"), None)
            .unwrap()
    })
    .await;
    let actor = identity.did().parse().unwrap();
    let admin = crate::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did().unwrap().parse().unwrap(),
    );
    for permission in [
        crate::config_client::NodePermission::CollectionGet,
        crate::config_client::NodePermission::DocumentRead,
    ] {
        admin
            .grant_node_permission(&actor, permission)
            .await
            .unwrap();
    }
    crate::config_client::ConfigAccess::local_as(node.clone(), actor)
}

#[cfg(test)]
pub(crate) fn config_signer() -> crate::config_client::ClientSigningCapability {
    let key = identity::RawIdentity::from_private_key(crypto::generate_ed25519().unwrap()).unwrap();
    crate::config_client::ClientSigningCapability::from_ed25519_key(&key.private_key_bytes())
        .unwrap()
}

#[cfg(test)]
mod tests;

pub mod paused_transaction;

/// Binds a loopback listener and spawns `router` on `gents_store::http_server`.
pub async fn spawn_test_router(router: axum::Router) -> (std::net::SocketAddr, nuclei::Task<()>) {
    let (listener, addr) = crate::http_server::bind_loopback()
        .await
        .expect("bind loopback test router");
    let handle = spawn_test_router_on(listener, router);
    (addr, handle)
}

/// Spawns `router` on an already-bound `nuclei` listener.
pub fn spawn_test_router_on(
    listener: nuclei::net::TcpListener,
    router: axum::Router,
) -> nuclei::Task<()> {
    let edge = test_edge();
    nuclei::spawn(async move {
        let _ = crate::http_server::serve_router_on(listener, router, edge).await;
    })
}

struct NoEnrollmentAuthority;

#[async_trait::async_trait]
impl crate::identity::EnrollmentAuthorizationLookup for NoEnrollmentAuthority {
    async fn fresh_member_authorization(
        &self,
        _member_did: &str,
    ) -> Result<
        Option<gents_protocol::enrollment::EnrollmentAuthorizationFence>,
        crate::identity::EnrollmentAuthorityLookupError,
    > {
        Err(
            crate::identity::EnrollmentAuthorityLookupError::Unavailable(
                "enrollment authority owner stopped".to_owned(),
            ),
        )
    }
}

pub fn no_enrollment_authority(
) -> std::sync::Arc<dyn crate::identity::EnrollmentAuthorizationLookup> {
    std::sync::Arc::new(NoEnrollmentAuthority)
}
