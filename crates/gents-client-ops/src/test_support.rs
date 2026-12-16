use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

/// Serializes external compiler calls because their toolchains share scratch files.
pub fn compile_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn pack_fixtures_root() -> PathBuf {
    let candidates = ["NEXTEST_WORKSPACE_ROOT", "CARGO_MANIFEST_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(std::env::current_dir().ok())
        .chain(
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        );
    for root in candidates {
        for ancestor in root.ancestors() {
            let candidate = ancestor.join("crates/gents/tests/fixtures/packs");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    panic!("could not locate workspace root containing crates/gents/tests/fixtures/packs");
}

pub fn fixture_dir(name: &str) -> PathBuf {
    pack_fixtures_root().join(name)
}

pub fn every_fixture_dir() -> Vec<PathBuf> {
    let root = pack_fixtures_root();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("reading {}: {error:#}", root.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("manifest.json").is_file())
        .collect();
    dirs.sort();
    dirs
}

pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn build_unbuilt_plugins(dir: &Path, manifest: &gents_pack::pack::PackManifest) {
    for plugin in &manifest.metadata.plugins {
        if plugin.source.is_some() && !dir.join(&plugin.artifact).is_file() {
            crate::pack::build::build_plugin(dir, manifest, plugin)
                .unwrap_or_else(|error| panic!("building plugin {}: {error:#}", plugin.name));
        }
    }
}

pub fn local_pack_source(dir: &Path, home: &Path) -> gents_pack::pack::resolved_pack::ResolvedPack {
    let archive =
        gents_pack::pack::local::open(&gents_pack::pack::local::LocalName::Path(dir), home)
            .unwrap_or_else(|error| panic!("opening {}: {error:#}", dir.display()));
    gents_pack::pack::resolved_pack::ResolvedPack::received(
        archive,
        gents_protocol::operations::pack::PackSource::Local { file_name: None },
    )
    .unwrap_or_else(|error| panic!("receiving {}: {error:#}", dir.display()))
}

pub fn fixture_pack_source(
    name: &str,
    home: &Path,
) -> gents_pack::pack::resolved_pack::ResolvedPack {
    local_pack_source(&fixture_dir(name), home)
}

pub fn assets_pack_dir(namespace: &str, name: &str, version: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_tree(&fixture_dir("assets_fixture"), dir.path()).unwrap();
    let path = dir.path().join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["namespace"] = Value::String(namespace.to_owned());
    manifest["name"] = Value::String(name.to_owned());
    manifest["version"] = Value::String(version.to_owned());
    std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    dir
}

pub const FAKE_USERNAME: &str = "demo";
pub const FAKE_PASSWORD: &str = "demo-pass";
pub const FAKE_TOKEN: &str = "demo-token";

pub type YankRequest = (String, String, String, bool, String);
pub type OwnerTransferRequest = (String, String, String, String);

pub struct FakeRegistryState {
    name: String,
    latest: String,
    bytes: Vec<u8>,
    digest: String,
    gents_version: Option<String>,
    pub downloads: AtomicUsize,
    pub last_yank: Mutex<Option<YankRequest>>,
    pub last_owner_transfer: Mutex<Option<OwnerTransferRequest>>,
}

async fn fake_package(
    State(state): State<Arc<FakeRegistryState>>,
    AxumPath((_ns, name)): AxumPath<(String, String)>,
) -> Response {
    if name == state.name {
        Json(json!({
            "latest": state.latest,
            "description": "A pack the fake registry serves",
            "owner": "fixture",
        }))
        .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn fake_version(State(state): State<Arc<FakeRegistryState>>) -> Json<Value> {
    let mut version = json!({ "digest": state.digest });
    if let Some(release) = &state.gents_version {
        version["gents_version"] = json!(release);
    }
    Json(version)
}

async fn fake_download(
    State(state): State<Arc<FakeRegistryState>>,
    AxumPath(_): AxumPath<(String, String, String)>,
) -> impl IntoResponse {
    state.downloads.fetch_add(1, Ordering::SeqCst);
    state.bytes.clone()
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::to_owned)
}

async fn fake_login(Json(body): Json<Value>) -> Response {
    if body["username"].as_str() == Some(FAKE_USERNAME)
        && body["password"].as_str() == Some(FAKE_PASSWORD)
    {
        Json(json!({ "token": FAKE_TOKEN })).into_response()
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn fake_me(headers: HeaderMap) -> Response {
    if bearer_token(&headers).as_deref() == Some(FAKE_TOKEN) {
        Json(json!({ "username": FAKE_USERNAME })).into_response()
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn fake_yank(
    State(state): State<Arc<FakeRegistryState>>,
    AxumPath((ns, name, version)): AxumPath<(String, String, String)>,
    Query(params): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        != Some("0")
    {
        return (
            StatusCode::LENGTH_REQUIRED,
            "POST requests require a Content-length header.",
        )
            .into_response();
    }
    let Some(token) = bearer_token(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let undo = params.get("undo").map(String::as_str) == Some("true");
    *state.last_yank.lock().unwrap() = Some((ns, name, version.clone(), undo, token));
    Json(json!({ "version": version, "yanked": !undo })).into_response()
}

async fn fake_owner(
    State(state): State<Arc<FakeRegistryState>>,
    AxumPath((ns, name)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let new_owner = body["username"].as_str().unwrap_or_default().to_owned();
    *state.last_owner_transfer.lock().unwrap() = Some((ns, name, new_owner.clone(), token));
    Json(json!({ "owner": new_owner })).into_response()
}

pub async fn serve_fake_pack(
    name: &str,
    latest: &str,
    bytes: Vec<u8>,
    advertised_digest: String,
) -> (String, Arc<FakeRegistryState>) {
    serve_fake_pack_built_for(name, latest, bytes, advertised_digest, None).await
}

/// [`serve_fake_pack`] whose version entry advertises `gents_version`,
/// the Gents release the pack was built for, when it is `Some`.
pub async fn serve_fake_pack_built_for(
    name: &str,
    latest: &str,
    bytes: Vec<u8>,
    advertised_digest: String,
    gents_version: Option<String>,
) -> (String, Arc<FakeRegistryState>) {
    let state = Arc::new(FakeRegistryState {
        name: name.to_owned(),
        latest: latest.to_owned(),
        bytes,
        digest: advertised_digest,
        gents_version,
        downloads: AtomicUsize::new(0),
        last_yank: Mutex::new(None),
        last_owner_transfer: Mutex::new(None),
    });
    let app = Router::new()
        .route("/api/v1/packs/{ns}/{name}", get(fake_package))
        .route("/api/v1/packs/{ns}/{name}/{version}", get(fake_version))
        .route(
            "/api/v1/packs/{ns}/{name}/{version}/download",
            get(fake_download),
        )
        .route("/api/v1/packs/{ns}/{name}/{version}/yank", post(fake_yank))
        .route("/api/v1/packages/{ns}/{name}/owner", post(fake_owner))
        .route("/api/v1/login", post(fake_login))
        .route("/api/v1/me", get(fake_me))
        .with_state(state.clone());
    let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
    server.detach();
    (format!("http://{addr}"), state)
}

pub fn plugin_manifest(
    namespace: &str,
    pack_name: &str,
    plugin_name: &str,
    version: &str,
) -> gents_pack::pack::PackManifest {
    serde_json::from_value(json!({
        "manifest_version": 1,
        "name": pack_name,
        "namespace": namespace,
        "version": version,
        "description": "test plugin pack",
        "authors": [namespace],
        "tags": [],
        "assets": ["README.md", format!("plugins/{plugin_name}.afb")],
        "plugins": [{
            "name": plugin_name,
            "description": "test",
            "artifact": format!("plugins/{plugin_name}.afb"),
            "language": "rust",
            "input_schema": {"type": "object"},
        }],
    }))
    .unwrap()
}

pub async fn initialized_home() -> tempfile::TempDir {
    use clap::Parser;
    let home = tempfile::tempdir().unwrap();
    let cli = crate::runtime_cli::RuntimeCli::try_parse_from([
        "gents",
        "init",
        "--store-key-custody",
        "file",
        "--node-name",
        "installer",
        "--home",
        home.path().to_str().unwrap(),
    ])
    .unwrap();
    let crate::runtime_cli::RuntimeCommand::Init(init_args) = cli.command else {
        panic!("expected init")
    };
    crate::init::init(*init_args, &crate::init::NoopInitHooks)
        .await
        .unwrap();
    home
}

pub async fn persistent_node_builder(
    home_dir: &Path,
    data_dir: &Path,
) -> anyhow::Result<gents::defra_node::NodeBuilder> {
    gents_store::local::storage_backend::reject_legacy_store(data_dir)?;
    let key = gents_store::local::store_key::open_home_store_key(home_dir, data_dir).await?;
    Ok(gents_store::local::store_key::persistent_builder(
        data_dir,
        &key,
        gents_store::local::storage_backend::StoreMemory::SERVER,
    )?
    .with_edge(gents_store::test_support::test_edge()))
}
