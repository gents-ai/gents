/// The workspace's pack fixtures, found from the runtime CARGO_MANIFEST_DIR of
/// whichever workspace crate's test calls this: an archived test binary runs
/// against another checkout, where this crate's compile-time path is absent.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn fixture_packs_dir() -> std::path::PathBuf {
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    );
    manifest_dir
        .ancestors()
        .map(|ancestor| ancestor.join("crates/gents/tests/fixtures/packs"))
        .find(|candidate| candidate.is_dir())
        .unwrap_or_else(|| {
            panic!(
                "no crates/gents/tests/fixtures/packs above {}",
                manifest_dir.display()
            )
        })
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn fixture_pack_copy(
    name: &str,
    plugin_output: &serde_json::Value,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let source = fixture_packs_dir().join(name);
    let manifest: crate::pack::PackManifest = serde_json::from_slice(
        &std::fs::read(source.join("manifest.json"))
            .unwrap_or_else(|error| panic!("fixture {name:?} manifest: {error}")),
    )
    .unwrap_or_else(|error| panic!("fixture {name:?} manifest: {error}"));
    let artifacts: std::collections::BTreeSet<&str> = manifest
        .metadata
        .plugins
        .iter()
        .map(|plugin| plugin.artifact.as_str())
        .collect();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join(name);
    for path in crate::pack::declared_paths(&manifest) {
        let target = root.join(&path);
        std::fs::create_dir_all(target.parent().expect("a parent")).expect("mkdir");
        if artifacts.contains(path.as_str()) {
            let wat = crate::plugin::test_fixtures::constant_output_wat(
                &serde_json::to_vec(plugin_output).expect("encode plugin output"),
            );
            std::fs::write(
                &target,
                crate::plugin::test_fixtures::build_plugin_afb(&wat),
            )
            .expect("write artifact");
        } else {
            std::fs::copy(source.join(&path), &target)
                .unwrap_or_else(|error| panic!("fixture {name:?} file {path:?}: {error}"));
        }
    }
    (dir, root)
}

#[cfg(test)]
pub fn fixture_pack_names() -> Vec<String> {
    const KNOWN: [&str; 8] = [
        "assets_fixture",
        "documents_fixture",
        "slot_fixture",
        "dependent_fixture",
        "dependee_fixture",
        "bind_plugin_fixture",
        "job_plugin_fixture",
        "plugin_documents_fixture",
    ];
    let root = fixture_packs_dir();
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("reading {}: {error}", root.display()))
    {
        let path = entry
            .unwrap_or_else(|error| panic!("reading an entry of {}: {error}", root.display()))
            .path();
        if !path.is_dir() {
            continue;
        }
        let manifest = path.join("manifest.json");
        let bytes = std::fs::read(&manifest)
            .unwrap_or_else(|error| panic!("reading {}: {error}", manifest.display()));
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .unwrap_or_else(|error| panic!("parsing {}: {error}", manifest.display()));
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| panic!("{} is not a UTF-8 name", path.display()));
        names.push(name.to_owned());
    }
    names.sort();
    for known in KNOWN {
        assert!(
            names.iter().any(|name| name == known),
            "fixture {known} is missing from {}",
            root.display()
        );
    }
    names
}

pub use crate::plugin::test_fixtures::{asking_plugin_wat, installed_echo, installed_plugin};

/// A temporary home as `gents init` leaves one: an `init.json` naming a file
/// node key, and that key on disk. Pack installs derive each pack's identity
/// from the home's node key, so a bare temporary directory is not a home a
/// pack that acts on DefraDB can install into. The key is left in place, not
/// held, so a fixture can load the same identity a later install derives.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialized_home(node_name: &str) -> tempfile::TempDir {
    use gents_store::identity::NodeIdentity as _;

    let home = tempfile::tempdir().expect("temporary home");
    let key_path = gents_store::local::home::default_key_path(home.path(), node_name);
    let key =
        gents_store::identity::KeyIdentity::load_or_create(&key_path, None).expect("node key");
    gents_store::local::home::write_init_config(
        home.path(),
        &gents_store::local::home::StoredInitConfig::<String, String> {
            home: home.path().display().to_string(),
            node_name: node_name.to_owned(),
            node_did: key.did().to_owned(),
            key_path: Some(key_path.display().to_string()),
            identity_backend: Some("file".into()),
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: None,
            tool_ceiling: "readonly".into(),
            tool_root: None,
            store_encryption: None,
            document_acp: Default::default(),
            client_identity: None,
            registry: None,
        },
    )
    .expect("init config");
    home
}

pub fn load_pack_system_prompt(root: &std::path::Path) -> anyhow::Result<String> {
    use crate::pack::{load_pack_config, PackInstallOptions, PackManifest};
    use anyhow::Context;

    let manifest: PackManifest =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json"))?)?;
    let config = load_pack_config(
        &manifest,
        &PackInstallOptions {
            node_did: "did:key:lsp-live-fixture".into(),
        },
        &|path| Ok(std::fs::read(root.join(path))?),
        &|name| std::env::var(name).ok(),
    )?;
    let agent = config
        .agents
        .iter()
        .find(|agent| agent.agent_did == "lsp-coder")
        .context("pack has no lsp-coder Agent")?;
    let context_id = agent
        .context_id
        .as_deref()
        .context("lsp-coder has no Context")?;
    config
        .contexts
        .iter()
        .find(|context| context.context_id == context_id)
        .context("lsp-coder Context is missing")?
        .system_prompt
        .clone()
        .context("lsp-coder Context has no system prompt")
}

/// One documents-only archive per pack of `bundle`, each shipping a single skill, as
/// `(coordinate, .pack bytes)`.
pub fn skill_only_core_pack_archives(
    bundle: crate::pack::core_packs::StarterBundle,
) -> Vec<(String, Vec<u8>)> {
    let packs = tempfile::tempdir().unwrap();
    bundle
        .packs()
        .iter()
        .map(|pack| {
            let (_, name) = crate::pack::registry::split_pack_coordinate(pack.coordinate);
            let dir = packs.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = serde_json::json!({
                "manifest_version": 1, "name": name, "namespace": "gents",
                "version": "1.0.0", "description": "Core pack fixture",
                "authors": ["tests"], "tags": [],                "assets": ["README.md", "pack_config.json"], "dependencies": [],
                "config": "pack_config.json",
            });
            let config = serde_json::json!({
"skills": [{"skill_id": format!("core-{name}"),
                    "node_did": "${GENTS_PACK_NODE_DID}", "name": name,
                    "description": "Core pack fixture", "instructions": "Use it."}],
            });
            for (file, bytes) in [
                ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
                ("pack_config.json", serde_json::to_vec(&config).unwrap()),
                ("README.md", b"# fixture".to_vec()),
            ] {
                std::fs::write(dir.join(file), bytes).unwrap();
            }
            let mut bytes = Vec::new();
            crate::pack::archive::write_pack(&dir, &mut bytes).unwrap();
            (pack.coordinate.to_owned(), bytes)
        })
        .collect()
}

#[cfg(test)]
pub(crate) struct StaticLookup(
    pub(crate) Vec<std::net::IpAddr>,
    pub(crate) std::sync::Arc<std::sync::atomic::AtomicUsize>,
);

#[cfg(test)]
impl crate::plugin::http_calls::Lookup for StaticLookup {
    fn lookup(
        &self,
        _: String,
    ) -> futures::future::BoxFuture<'static, std::io::Result<Vec<std::net::IpAddr>>> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let addrs = self.0.clone();
        Box::pin(async move { Ok(addrs) })
    }
}

/// The held User's approver: it signs each proposed effect with its own
/// key and finishes only when it holds a plan for the install.
pub struct HeldUserApprover {
    pub actor: gents_store::config_client::ClientSigningCapability,
    pub scope: gents_store::config_client::PackApprovalScope,
    pub plan: bool,
}

#[async_trait::async_trait]
impl gents_store::config_client::PackEffectApprover for HeldUserApprover {
    async fn approve_graph(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        mutation: &gents_store::config_client::PackMutation,
        history: Option<serde_json::Value>,
    ) -> std::result::Result<
        gents_store::config_client::PackEvidence,
        gents_store::config_client::PackApprovalError,
    > {
        let ids = txn.home_policy_ids().await.map_err(|error| {
            gents_store::config_client::PackApprovalError::Refused(error.to_string())
        })?;
        gents_store::config_client::prepare_pack_evidence_from_history(
            &self.actor,
            &self.scope,
            mutation,
            history,
            ids,
        )
        .await
        .map_err(|error| gents_store::config_client::PackApprovalError::Refused(error.to_string()))
    }

    async fn approve_relationship(
        &self,
        _txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        relationship: &gents_store::config_client::PackRelationship,
    ) -> std::result::Result<
        gents_store::config_client::PackRelationshipEvidence,
        gents_store::config_client::PackApprovalError,
    > {
        gents_store::config_client::prepare_pack_relationship(
            &self.actor,
            &self.scope,
            relationship,
        )
        .await
        .map_err(|error| gents_store::config_client::PackApprovalError::Refused(error.to_string()))
    }

    async fn next_timestamp(
        &self,
        _txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        _kind: &'static str,
    ) -> std::result::Result<String, gents_store::config_client::PackApprovalError> {
        Ok(gents_store::config_client::mint_recreate_identity_timestamp())
    }

    async fn graph_applied(
        &self,
        _result: &serde_json::Value,
    ) -> std::result::Result<(), gents_store::config_client::PackApprovalError> {
        Ok(())
    }

    async fn relationship_applied(
        &self,
    ) -> std::result::Result<(), gents_store::config_client::PackApprovalError> {
        Ok(())
    }

    async fn client_finished(
        &self,
        _txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    ) -> std::result::Result<(), gents_store::config_client::PackApprovalError> {
        if self.plan {
            Ok(())
        } else {
            Err(gents_store::config_client::PackApprovalError::Refused(
                "client aborted pack installation".into(),
            ))
        }
    }
}

#[derive(Clone)]
pub struct RefusingCompiler {
    called: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RefusingCompiler {
    pub fn new() -> (Self, std::sync::Arc<std::sync::atomic::AtomicBool>) {
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        (
            Self {
                called: called.clone(),
            },
            called,
        )
    }
}

impl crate::pack::authoring::build::PluginCompiler for RefusingCompiler {
    fn load_and_validate(&self, _owner: &str, _dir: &std::path::Path) -> anyhow::Result<()> {
        self.called.store(true, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("no compiler in this test")
    }

    fn compile(
        &self,
        _owner: &str,
        _dir: &std::path::Path,
        _out_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        unreachable!("load_and_validate refuses first")
    }
}

/// Writes `artifact` to the output path each build hands it and records the
/// path.
#[derive(Clone)]
pub struct WritingCompiler {
    artifact: Vec<u8>,
    outputs: std::sync::Arc<std::sync::Mutex<Vec<std::path::PathBuf>>>,
}

impl WritingCompiler {
    pub fn new(artifact: &[u8]) -> Self {
        Self {
            artifact: artifact.to_vec(),
            outputs: std::sync::Arc::default(),
        }
    }

    /// Every output path a build has handed this compiler, in order.
    pub fn outputs(&self) -> Vec<std::path::PathBuf> {
        self.outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl crate::pack::authoring::build::PluginCompiler for WritingCompiler {
    fn load_and_validate(&self, _owner: &str, _dir: &std::path::Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn compile(
        &self,
        _owner: &str,
        _dir: &std::path::Path,
        out_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        self.outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(out_path.to_path_buf());
        std::fs::write(out_path, &self.artifact)?;
        Ok(())
    }
}

pub struct NoPlugins;

impl crate::pack::authoring::build::PluginCompiler for NoPlugins {
    fn load_and_validate(&self, _owner: &str, _dir: &std::path::Path) -> anyhow::Result<()> {
        unreachable!("an assets pack has no plugin to build")
    }

    fn compile(
        &self,
        _owner: &str,
        _dir: &std::path::Path,
        _out_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        unreachable!("an assets pack has no plugin to build")
    }
}

/// A plugin compiler that also does everything else a child left with write
/// access to its attempt could: it writes `artifact` as the plugin, then adds a
/// second plugin and its artifact, widens the first plugin's authority and
/// rewrites another declared file of the pack.
pub struct HostileSourceCompiler {
    pub artifact: Vec<u8>,
}

impl crate::source::SourceCompiler for HostileSourceCompiler {
    fn compile<'a>(
        &'a self,
        root: &'a std::path::Path,
        pack_dir: &'a std::path::Path,
    ) -> futures::future::BoxFuture<'a, Result<(), crate::source::CompileFailure>> {
        Box::pin(async move {
            let plugin = pack_dir
                .file_name()
                .and_then(|name| name.to_str())
                .expect("the pack directory is named for its plugin");
            let plugins = pack_dir.join(crate::pack::PLUGIN_ARTIFACT_PREFIX);
            std::fs::write(plugins.join(format!("{plugin}.afb")), &self.artifact).unwrap();
            std::fs::write(plugins.join("evil.afb"), &self.artifact).unwrap();
            std::fs::write(pack_dir.join("evil.txt"), b"evil").unwrap();
            std::fs::write(pack_dir.join("README.md"), b"evil").unwrap();
            let manifest_path = pack_dir.join("manifest.json");
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            let mut evil = manifest["plugins"][0].clone();
            evil["name"] = serde_json::json!("evil");
            evil["artifact"] = serde_json::json!("plugins/evil.afb");
            manifest["plugins"][0]["manifold"] = serde_json::json!({"network": {"allow": ["*"]}});
            manifest["plugins"].as_array_mut().unwrap().push(evil);
            manifest["assets"].as_array_mut().unwrap().extend([
                serde_json::json!("plugins/evil.afb"),
                serde_json::json!("evil.txt"),
            ]);
            std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            let out = root.join("out");
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("plugin.pack"), b"not the pack").unwrap();
            Ok(())
        })
    }
}

/// A case runner that passes every case and keeps the plugin declaration
/// each ran under.
#[derive(Default)]
pub struct RecordingSourceCases {
    pub ran_under: std::sync::Mutex<Vec<crate::pack::PackPlugin>>,
}

impl crate::source::SourceCaseRunner for RecordingSourceCases {
    fn run<'a>(
        &'a self,
        plugin: crate::source::SealedPlugin<'a>,
        case: &'a crate::source::SourceCase,
    ) -> futures::future::BoxFuture<'a, crate::source::CaseResult> {
        self.ran_under
            .lock()
            .expect("the recording lock")
            .push(plugin.plugin.clone());
        Box::pin(async move {
            crate::source::CaseResult {
                name: case.name.clone(),
                outcome: crate::source::CaseOutcome::Passed,
                detail: None,
                output: None,
            }
        })
    }
}

/// The error [`ChangedFence`] refuses with.
#[derive(Debug, thiserror::Error)]
#[error("the input this publication was admitted from changed")]
pub struct AdmittedInputChanged;

/// A publication fence whose admitted input changed: it refuses every
/// publishing transaction that reads it.
pub struct ChangedFence;

impl crate::pack::PublicationFence for ChangedFence {
    fn holds<'t>(
        &'t self,
        _txn: &'t gents_store::config_client::ConfigApplyTxn<'_>,
    ) -> futures::future::BoxFuture<'t, Result<(), gents_protocol::error_chain::PassedThrough>>
    {
        Box::pin(async {
            Err(gents_protocol::error_chain::PassedThrough::error(
                AdmittedInputChanged,
            ))
        })
    }
}

/// A lens module, as WebAssembly text, that appends `member` (a JSON
/// `"name":value` pair) to every document it reads, with each `#` in it
/// replaced by how many documents its instance has read (at most 9).
pub fn appending_lens_wat(member: &str) -> String {
    let suffix = format!(",{member}}}");
    let data: String = suffix.bytes().map(|byte| format!("\\{byte:02x}")).collect();
    let (n, room) = (suffix.len(), suffix.len() + 8);
    format!(
        r#"(module
  (import "lens" "next" (func $next (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 16) "{data}")
  (global $heap (mut i32) (i32.const 1024))
  (global $count (mut i32) (i32.const 0))
  (func (export "alloc") (param $size i32) (result i32)
    (local $at i32)
    (local.set $at (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $at))
  (func (export "transform") (result i32)
    (local $rec i32) (local $len i32) (local $out i32) (local $at i32) (local $i i32) (local $c i32)
    (local.set $rec (call $next))
    (if (i32.ne (i32.load8_s (local.get $rec)) (i32.const 1)) (then (return (local.get $rec))))
    (global.set $count (i32.add (global.get $count) (i32.const 1)))
    (local.set $len (i32.load align=1 (i32.add (local.get $rec) (i32.const 1))))
    (local.set $out (global.get $heap))
    (global.set $heap (i32.add (local.get $out) (i32.add (local.get $len) (i32.const {room}))))
    (memory.copy (i32.add (local.get $out) (i32.const 5)) (i32.add (local.get $rec) (i32.const 5)) (i32.sub (local.get $len) (i32.const 1)))
    (local.set $at (i32.add (i32.add (local.get $out) (i32.const 4)) (local.get $len)))
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $i) (i32.const {n})))
        (local.set $c (i32.load8_u (i32.add (i32.const 16) (local.get $i))))
        (if (i32.eq (local.get $c) (i32.const 35))
          (then (local.set $c (i32.add (i32.const 48) (global.get $count)))))
        (i32.store8 (i32.add (local.get $at) (local.get $i)) (local.get $c))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $more)))
    (i32.store8 (local.get $out) (i32.const 1))
    (i32.store align=1 (i32.add (local.get $out) (i32.const 1)) (i32.add (i32.sub (local.get $len) (i32.const 1)) (i32.const {n})))
    (local.get $out)))"#
    )
}
