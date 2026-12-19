//! The boot preamble the CLI integration suites repeat: a fresh temporary
//! home, a scripted mock inference endpoint, `gents init`, a served runtime
//! and the runtime-readiness wait. One owner, so a suite states only what
//! its scenario varies.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, ScriptedBackendBuilder, Unscripted,
};

use super::process::{
    run_init_json, spawn_server, spawn_server_with_ready_json_recovering, wait_for_port,
    ServeProcess,
};
use super::waits::{wait_for_runtime_ready, wait_for_runtime_state_graphql};
use super::{allocate_port, graphql_url, node_did_from_init};

/// The readiness budget the repeated boot preambles waited on.
const READY_TIMEOUT: Duration = Duration::from_secs(30);

/// Configures one boot of the shared preamble. Names default to unique
/// values derived from the label; `scripted` reconfigures the mock
/// endpoint's builder; `init_arg` and `init_flag` append `gents init`
/// arguments after the standard node, model and inference-url ones.
pub struct CliServedMockHomeBuilder {
    label: String,
    model_name: Option<String>,
    node_name: Option<String>,
    script: Option<Box<dyn FnOnce(ScriptedBackendBuilder) -> ScriptedBackendBuilder>>,
    init_args: Vec<String>,
    recover_stolen_port: bool,
}

impl CliServedMockHomeBuilder {
    /// Reconfigures the mock endpoint's builder, which starts held against
    /// unscripted completions unless the closure replaces that.
    pub fn scripted(
        mut self,
        script: impl FnOnce(ScriptedBackendBuilder) -> ScriptedBackendBuilder + 'static,
    ) -> Self {
        self.script = Some(Box::new(script));
        self
    }

    pub fn model_name(mut self, model_name: &str) -> Self {
        self.model_name = Some(model_name.to_owned());
        self
    }

    pub fn node_name(mut self, node_name: &str) -> Self {
        self.node_name = Some(node_name.to_owned());
        self
    }

    pub fn init_arg(mut self, name: &str, value: &str) -> Self {
        self.init_args.extend([name.to_owned(), value.to_owned()]);
        self
    }

    pub fn init_flag(mut self, flag: &str) -> Self {
        self.init_args.push(flag.to_owned());
        self
    }

    /// Serves through the readiness-JSON spawn that releases a port this
    /// process reserved when a child's preflight bind finds it taken.
    pub fn recover_stolen_port(mut self) -> Self {
        self.recover_stolen_port = true;
        self
    }

    /// The preamble's first half: temporary home, mock endpoint and
    /// `gents init`, before any server runs.
    pub fn initialize(self) -> Result<CliInitializedMockHome> {
        let tempdir = tempfile::tempdir().context("creating tempdir")?;
        let home_dir = tempdir.path().join("home");
        fs::create_dir_all(&home_dir).context("creating the home directory")?;
        let model_name = self
            .model_name
            .unwrap_or_else(|| format!("mock-{}-{}", self.label, Uuid::new_v4().simple()));
        let node_name = self
            .node_name
            .unwrap_or_else(|| format!("{}-{}", self.label, Uuid::new_v4().simple()));
        let mut builder = ScriptedBackend::builder(&model_name).unscripted(Unscripted::Hold);
        if let Some(script) = self.script {
            builder = script(builder);
        }
        let mock = builder.start()?;
        let mut init_args = vec![
            "--node-name".to_owned(),
            node_name,
            "--model-name".to_owned(),
            model_name.clone(),
            "--inference-url".to_owned(),
            mock.endpoint().to_owned(),
        ];
        init_args.extend(self.init_args);
        let init = run_init_json(
            &home_dir,
            &init_args.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;
        let node_did = node_did_from_init(&init)?;
        Ok(CliInitializedMockHome {
            _tempdir: tempdir,
            home_dir,
            mock,
            init,
            node_did,
            model_name,
            init_args,
            recover_stolen_port: self.recover_stolen_port,
        })
    }

    /// The whole preamble: an initialized home, a served runtime and the
    /// runtime-readiness wait.
    pub async fn boot(self) -> Result<CliServedMockHome> {
        self.initialize()?.serve().await
    }
}

/// A fresh temporary home with a scripted mock inference endpoint and a
/// completed `gents init`, before any server runs.
pub struct CliInitializedMockHome {
    _tempdir: tempfile::TempDir,
    home_dir: PathBuf,
    mock: ScriptedBackend,
    init: Value,
    node_did: String,
    model_name: String,
    init_args: Vec<String>,
    recover_stolen_port: bool,
}

impl CliInitializedMockHome {
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn mock(&self) -> &ScriptedBackend {
        &self.mock
    }

    /// The `gents init` output this home was initialized with.
    pub fn init(&self) -> &Value {
        &self.init
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    /// The preamble's second half: serve this home and wait for runtime
    /// readiness.
    pub async fn serve(self) -> Result<CliServedMockHome> {
        let CliInitializedMockHome {
            _tempdir,
            home_dir,
            mock,
            init,
            node_did,
            model_name,
            init_args,
            recover_stolen_port,
        } = self;
        let (serve, port) = if recover_stolen_port {
            let (serve, port, _readiness) =
                spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
            (serve, port)
        } else {
            let port = allocate_port()?;
            let mut serve = spawn_server(&home_dir, port)?;
            wait_for_port(port, &mut serve)?;
            (serve, port)
        };
        let graphql = graphql_url(port);
        serve
            .capturing(wait_for_runtime_ready(&graphql, &node_did, READY_TIMEOUT))
            .await
            .context("runtime readiness")?;
        wait_for_runtime_state_graphql(
            &home_dir,
            &graphql,
            gents_store::test_support::STALL_CEILING,
        )
        .await
        .context("published runtime endpoint")?;
        Ok(CliServedMockHome {
            _tempdir,
            home_dir,
            mock,
            init,
            node_did,
            model_name,
            init_args,
            port,
            graphql,
            serve,
        })
    }
}

/// A fresh temporary home whose runtime is served and has reported
/// readiness, with the mock inference endpoint and the `gents init` output
/// kept alive beside it.
pub struct CliServedMockHome {
    _tempdir: tempfile::TempDir,
    home_dir: PathBuf,
    mock: ScriptedBackend,
    init: Value,
    node_did: String,
    model_name: String,
    init_args: Vec<String>,
    port: u16,
    graphql: String,
    serve: ServeProcess,
}

impl CliServedMockHome {
    /// A builder for the whole boot preamble over a fresh temporary home.
    pub fn builder(label: impl Into<String>) -> CliServedMockHomeBuilder {
        CliServedMockHomeBuilder {
            label: label.into(),
            model_name: None,
            node_name: None,
            script: None,
            init_args: Vec::new(),
            recover_stolen_port: false,
        }
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn graphql(&self) -> &str {
        &self.graphql
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    /// The `gents init` output this home was initialized with.
    pub fn init(&self) -> &Value {
        &self.init
    }

    pub fn mock(&self) -> &ScriptedBackend {
        &self.mock
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    /// Stops the served runtime, runs `gents init` again with the home's own
    /// arguments and serves once more on the same port, waiting for
    /// readiness.
    pub async fn restart(self) -> Result<Self> {
        let CliServedMockHome {
            _tempdir,
            home_dir,
            mock,
            init,
            node_did,
            model_name,
            init_args,
            port,
            graphql,
            serve,
        } = self;
        drop(serve);
        run_init_json(
            &home_dir,
            &init_args.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;
        let mut serve = spawn_server(&home_dir, port)?;
        wait_for_port(port, &mut serve)?;
        serve
            .capturing(wait_for_runtime_ready(&graphql, &node_did, READY_TIMEOUT))
            .await
            .context("runtime readiness")?;
        Ok(Self {
            _tempdir,
            home_dir,
            mock,
            init,
            node_did,
            model_name,
            init_args,
            port,
            graphql,
            serve,
        })
    }
}

/// An already-initialized home served on a fresh port with its runtime
/// reported ready.
pub struct CliServedHome {
    _serve: ServeProcess,
    graphql: String,
}

impl CliServedHome {
    pub async fn boot(home_dir: &Path, node_did: &str) -> Result<Self> {
        let port = allocate_port()?;
        let graphql = graphql_url(port);
        let mut serve = spawn_server(home_dir, port)?;
        wait_for_port(port, &mut serve)?;
        serve
            .capturing(wait_for_runtime_ready(&graphql, node_did, READY_TIMEOUT))
            .await
            .context("runtime readiness")?;
        Ok(Self {
            _serve: serve,
            graphql,
        })
    }

    pub fn graphql(&self) -> &str {
        &self.graphql
    }
}
