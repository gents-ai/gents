use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

pub fn tool_policy(ceiling: &crate::surface::ToolCeiling) -> &crate::surface::ToolPolicySurface {
    ceiling.policy()
}

#[cfg(feature = "vera")]
pub mod vera_test_home;

pub struct MeasuredRead<'a> {
    access: &'a gents_store::config_client::ConfigAccess,
    pub queries: std::sync::atomic::AtomicUsize,
    pub max_bytes: std::sync::atomic::AtomicUsize,
    pub total_bytes: std::sync::atomic::AtomicUsize,
}

impl<'a> MeasuredRead<'a> {
    pub fn new(access: &'a gents_store::config_client::ConfigAccess) -> Self {
        Self {
            access,
            queries: std::sync::atomic::AtomicUsize::new(0),
            max_bytes: std::sync::atomic::AtomicUsize::new(0),
            total_bytes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn record_input(&self, bytes: usize) {
        self.queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.max_bytes
            .fetch_max(bytes, std::sync::atomic::Ordering::Relaxed);
        self.total_bytes
            .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "queries": self.queries.load(std::sync::atomic::Ordering::Relaxed),
            "max_query_bytes": self.max_bytes.load(std::sync::atomic::Ordering::Relaxed),
            "total_query_bytes": self.total_bytes.load(std::sync::atomic::Ordering::Relaxed),
        })
    }
}

#[async_trait::async_trait]
impl gents_store::config_client::ConfigRead for MeasuredRead<'_> {
    async fn execute_read(
        &self,
        document: &str,
    ) -> Result<serde_json::Value, gents_store::config_client::ConfigClientError> {
        self.record_input(document.len());
        self.access.execute(document).await
    }

    fn reader_did(&self) -> Option<String> {
        self.access.actor_did()
    }

    async fn execute_read_with_variables(
        &self,
        document: &str,
        variables: &serde_json::Value,
    ) -> Result<serde_json::Value, gents_store::config_client::ConfigClientError> {
        self.record_input(document.len() + variables.to_string().len());
        self.access
            .execute_with_variables(document, variables)
            .await
    }
}

/// A host that carries a home and delegates everything else, so a test sees the
/// runtime's home reach the guard exactly as `serve` gives it.
pub struct HomePluginHost(pub crate::plugin_host::NoPluginHost, pub std::path::PathBuf);

#[async_trait::async_trait]
impl crate::plugin_host::PluginHost for HomePluginHost {
    fn home(&self) -> Option<&std::path::Path> {
        Some(&self.1)
    }

    fn installed(&self) -> anyhow::Result<Vec<gents_pack::plugin::store::InstalledPlugin>> {
        crate::plugin_host::PluginHost::installed(&self.0)
    }

    fn installed_record(
        &self,
        coordinate: &str,
    ) -> anyhow::Result<gents_pack::plugin::store::InstalledPlugin> {
        crate::plugin_host::PluginHost::installed_record(&self.0, coordinate)
    }

    fn resolve(
        &self,
        coordinate: &str,
        pinned: Option<&str>,
    ) -> anyhow::Result<gents_pack::plugin::store::InstalledPlugin> {
        crate::plugin_host::PluginHost::resolve(&self.0, coordinate, pinned)
    }

    async fn call_outcome(
        &self,
        record: &gents_pack::plugin::store::InstalledPlugin,
        input: serde_json::Value,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> anyhow::Result<gents_pack::plugin::PluginOutcome> {
        crate::plugin_host::PluginHost::call_outcome(&self.0, record, input, context).await
    }

    async fn run_plugin_once(
        self: std::sync::Arc<Self>,
        coordinate: &str,
        selected: &[gents_documents::PluginToolRef],
        agent: crate::plugin_host::PluginRunAgent<'_>,
        input: serde_json::Value,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> anyhow::Result<(serde_json::Value, Option<String>, Option<String>)> {
        std::sync::Arc::new(crate::plugin_host::NoPluginHost)
            .run_plugin_once(coordinate, selected, agent, input, context)
            .await
    }

    fn application_write_tool(
        &self,
        access: gents_store::config_client::ConfigAccess,
        collections: std::collections::BTreeSet<String>,
        actor: Option<identity::Did>,
    ) -> anyhow::Result<Box<dyn gents_loop::tool::ToolDyn>> {
        crate::plugin_host::PluginHost::application_write_tool(&self.0, access, collections, actor)
    }

    fn plugin_tool(
        self: std::sync::Arc<Self>,
        plugin: &gents_documents::PluginToolRef,
        read_root: Option<std::path::PathBuf>,
        own_folder: Option<std::path::PathBuf>,
        node: std::sync::Arc<defra_node::Node>,
        node_did: &str,
        agent_did: Option<&str>,
    ) -> anyhow::Result<Box<dyn gents_loop::tool::ToolDyn>> {
        std::sync::Arc::new(crate::plugin_host::NoPluginHost)
            .plugin_tool(plugin, read_root, own_folder, node, node_did, agent_did)
    }
}

/// Wait until `read(path)` returns `Some(value)`, waking on filesystem events
/// in `path`'s parent directory, or panic after `timeout` with `what`.
pub async fn watch_path_until<T>(
    path: &std::path::Path,
    timeout: std::time::Duration,
    what: &str,
    mut read: impl FnMut(&std::path::Path) -> Option<T>,
) -> T {
    use notify::Watcher as _;
    let parent = path.parent().expect("watched path has a parent directory");
    std::fs::create_dir_all(parent).expect("create watched parent directory");
    let (tx, mut rx) = nuclei::sync::mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = tx.send(event);
    })
    .expect("create filesystem watcher");
    watcher
        .watch(parent, notify::RecursiveMode::NonRecursive)
        .expect("watch parent directory");
    nuclei::time::timeout(timeout, async {
        loop {
            if let Some(value) = read(path) {
                return value;
            }
            if rx.recv().await.is_none() {
                panic!("{what}: watcher closed before {path:?} was ready");
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}: timed out waiting for {path:?}"))
}

/// Wait until `path` exists, waking on filesystem events in its parent directory.
pub async fn wait_for_path(path: &std::path::Path, timeout: std::time::Duration, what: &str) {
    watch_path_until(path, timeout, what, |path| path.exists().then_some(())).await;
}

/// One store written by two Agents that sign their commits and, between
/// reopenings, without any signing identity. A Gents node always signs, so a
/// commit without a signature comes from a store opened without one.
pub struct MixedSigningStore {
    dir: tempfile::TempDir,
    runtime: gents_store::identity::KeyIdentity,
    agents: [std::sync::Arc<dyn gents_store::identity::NodeIdentity>; 2],
    node: Option<std::sync::Arc<defra_node::Node>>,
    signing: bool,
}

impl MixedSigningStore {
    pub async fn new(sdl: &str) -> Self {
        use gents_store::identity::NodeIdentity as _;
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("node.key"), None)
                .unwrap();
        let agents = [(), ()].map(|()| {
            let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
            gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap()
        });
        let node = Self::open(dir.path(), Some(runtime.did())).await;
        node.add_collection(sdl).await.unwrap();
        Self {
            dir,
            runtime,
            agents,
            node: Some(node),
            signing: true,
        }
    }

    async fn open(dir: &std::path::Path, did: Option<&str>) -> std::sync::Arc<defra_node::Node> {
        let builder = defra_node::Node::builder().data_path(dir.join("store"));
        let builder = match did {
            Some(did) => builder.with_node_identity_did(did),
            None => builder,
        };
        std::sync::Arc::new(builder.build().await.unwrap())
    }

    pub fn node(&self) -> &std::sync::Arc<defra_node::Node> {
        self.node.as_ref().expect("store is open")
    }

    pub fn agent_did(&self, index: usize) -> String {
        self.agents[index].did().to_owned()
    }

    /// Access that signs as Agent `index`; the store must be signing.
    pub fn agent_access(&self, index: usize) -> gents_store::config_client::ConfigAccess {
        assert!(self.signing, "an Agent signs only in a signing store");
        gents_store::config_client::ConfigAccess::local_managed_agent(
            self.node().clone(),
            identity::Did::new(self.agents[index].did()).unwrap(),
            self.agents[index].as_ref(),
        )
        .unwrap()
    }

    /// Access whose commits carry no signature; the store must not be signing.
    pub fn unsigned_access(&self) -> gents_store::config_client::ConfigAccess {
        assert!(
            !self.signing,
            "an unsigned write needs a store without a signer"
        );
        gents_store::config_client::ConfigAccess::local(self.node().clone())
    }

    pub async fn reopen(&mut self, signing: bool) {
        use gents_store::identity::NodeIdentity as _;
        if self.signing == signing {
            return;
        }
        let node = self.node.take().expect("store is open");
        node.shutdown().await.expect("shut down store");
        drop(node);
        self.node = Some(Self::open(self.dir.path(), signing.then(|| self.runtime.did())).await);
        self.signing = signing;
    }

    pub async fn shutdown(self) {
        self.node().shutdown().await.expect("shut down store");
    }
}

/// The standalone filesystem runner for runtime tests and portable test archives.
pub fn native_fs_runner() -> PathBuf {
    static RUNNER: OnceLock<PathBuf> = OnceLock::new();
    RUNNER
        .get_or_init(|| {
            if std::env::var_os("GENTS_TEST_BINARIES_PREBUILT").is_some() {
                let name = if cfg!(windows) {
                    "gents-fs-runner.exe"
                } else {
                    "gents-fs-runner"
                };
                let test = std::env::current_exe().expect("test executable path");
                // Cargo puts test binaries in deps/ or in build/<package>/<hash>/out/.
                return test
                    .ancestors()
                    .skip(1)
                    .take(5)
                    .map(|directory| directory.join(name))
                    .find(|path| path.is_file())
                    .expect("the test build did not include gents-fs-runner");
            }
            let manifest_dir = PathBuf::from(
                std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
            );
            let repo_root = manifest_dir
                .ancestors()
                .nth(2)
                .expect("the manifest should be under workspace crates/");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let output = Command::new(cargo)
                .args([
                    "build",
                    "--locked",
                    "--profile",
                    "fast-dev",
                    "-p",
                    "gents-fs-runner",
                    "--bin",
                    "gents-fs-runner",
                    "--features",
                    "test-fixtures",
                    "--message-format=json",
                ])
                .current_dir(repo_root)
                .output()
                .expect("build the native filesystem runner");
            assert!(
                output.status.success(),
                "gents-fs-runner build failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find_map(|message| {
                    if message["reason"] != "compiler-artifact"
                        || message["target"]["name"] != "gents-fs-runner"
                    {
                        return None;
                    }
                    message["executable"].as_str().map(PathBuf::from)
                })
                .expect("Cargo reported no native filesystem runner executable")
        })
        .clone()
}
