use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use gents_pack::pack::core_packs::CorePack;
use gents_pack::pack::install_flow::{
    install_documents_pack_resolved_inner, DocumentsInstallNode, DocumentsInstallRequest,
    LocalPackAccess,
};
use gents_pack::pack::materialize;
use gents_protocol::schemas::{BROWSER_EVAL_OBSERVATION, BROWSER_EVAL_OBSERVATION_NAME};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::local::home::PLUGIN_SERVICES_DIR_NAME;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

use super::capture::restrict_document_filter;
use super::install::create_document;
use crate::runner::embedded::home::EmbeddedHome;
use crate::runner::executor::{Capture, StageSpec, TrialLocator, TrialSpec};

const FIXTURE_PORT: &str = "19472";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const ORACLE_TIMEOUT: Duration = Duration::from_secs(15);
const CRASH_TIMEOUT: Duration = Duration::from_secs(45);
static BROWSER_PORTS: Mutex<()> = Mutex::const_new(());

pub(super) fn observation_ready(completed: bool, successful: bool, cancelled: bool) -> bool {
    completed && successful && !cancelled
}

pub(super) async fn install(
    home: &EmbeddedHome,
    spec: &TrialSpec,
    archives: gents::core_packs::Archives<'_>,
) -> Result<()> {
    let source = gents::core_packs::resolve(home.path(), CorePack::Web, archives, None).await?;
    let local = LocalPackAccess {
        writer: home.local_client_access(&spec.evaluator_did)?,
        schema: ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did())?),
        runtime: home.node_identity.clone(),
    };
    install_documents_pack_resolved_inner(
        &DocumentsInstallNode {
            access: &local.writer,
            owner: home.did(),
            local: Some(&local),
        },
        source.resolved_pack(),
        &DocumentsInstallRequest {
            home: home.path().to_owned(),
            remote: false,
            inference_slots: Vec::new(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            force_rebind_concrete_did: false,
            edited: Default::default(),
            grant_authority: true,
            wire: Vec::new(),
            environment: Default::default(),
        },
        true,
        Vec::new(),
        &gents_tools::surface::PackRoots,
        true,
    )
    .await
    .context("installing the release's gents/web archive in the browser trial")?;
    Ok(())
}

pub(super) struct BrowserTrial {
    child: Child,
    paths: BrowserPaths,
    services: PathBuf,
    node_doc: String,
    case_id: String,
    _ports: MutexGuard<'static, ()>,
}

struct BrowserPaths {
    root: PathBuf,
    pack: PathBuf,
    state: PathBuf,
}

impl BrowserPaths {
    async fn materialize(home: &Path, trial: &Path) -> Result<Self> {
        let home = home.to_owned();
        let trial = trial.to_owned();
        tokio::task::spawn_blocking(move || {
            let installed = gents_pack::pack::read_home_install(&home, CorePack::Web.coordinate())?
                .context("gents/web is missing from the browser trial")?;
            let archive = gents_pack::pack::store::PackStore::new(&home).open(&installed.digest)?;
            let root = tempfile::Builder::new()
                .prefix("browser-evidence-")
                .tempdir_in(trial)?;
            let pack = root.path().join("pack");
            materialize::materialize(&archive, &pack)?;
            let root = root.keep();
            let state = root.join("fixture-state.json");
            Ok(Self { root, pack, state })
        })
        .await?
    }

    fn environment(&self) -> Command {
        let mut command = Command::new("python3");
        // The trusted pack's fixture can import its sibling modules. Python must
        // ignore user startup modules and PYTHONPATH while doing so.
        command
            .args(["-E", "-s", "-u"])
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    fn crash_observer(&self) -> Command {
        let mut command = Command::new("uv");
        command
            .args(["run", "--python", "3.13", "--locked", "--project"])
            .arg(self.pack.join("worker"))
            .args(["python", "-E", "-s", "-u"])
            .arg(self.pack.join("worker/tests/crash_tab.py"))
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }
}

pub(super) async fn trial_node_document(access: &ConfigAccess, node_did: &str) -> Result<String> {
    access
        .transact_readonly("eval.browser.observation_parent", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Node,
                    node_did,
                    node_did,
                )
                .await?
                .map(|(doc_id, _)| doc_id)
                .context("browser trial Node is unavailable")
            })
        })
        .await
}

fn scope_published_capture(capture: &mut Capture, published: Option<&str>) -> bool {
    if let Capture::Documents {
        collection, filter, ..
    } = capture
    {
        if collection == BROWSER_EVAL_OBSERVATION_NAME {
            let Some(published) = published else {
                return false;
            };
            *filter = restrict_document_filter(filter, "_docID", published);
        }
    }
    true
}

impl BrowserTrial {
    pub(super) async fn start(
        spec: &TrialSpec,
        home: &EmbeddedHome,
        cancel: &CancellationToken,
    ) -> Result<Option<Self>> {
        let Some(case_id) = &spec.browser_case_id else {
            return Ok(None);
        };
        anyhow::ensure!(
            std::env::var_os("GENTS_BROWSER_CDP").is_none_or(|value| value.is_empty()),
            "unset GENTS_BROWSER_CDP before a native browser eval so the worker starts a trial browser"
        );
        let ports = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            ports = BROWSER_PORTS.lock() => ports,
        };
        let access = home.client_access(&spec.evaluator_did)?;
        let node_doc = trial_node_document(&access, home.did()).await?;
        let paths = BrowserPaths::materialize(home.path(), &spec.trial_dir).await?;
        let log = tokio::fs::File::create(paths.root.join("fixture.stderr.log"))
            .await?
            .into_std()
            .await;
        let mut child = paths
            .environment()
            .arg(paths.pack.join("worker/tests/model_fixture.py"))
            .args(["--port", FIXTURE_PORT, "--output"])
            .arg(&paths.state)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .context("starting the browser fixture with python3")?;
        let mut stdout =
            BufReader::new(child.stdout.take().context("fixture readiness pipe")?).lines();
        let ready = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                child.kill().await?;
                return Ok(None);
            }
            result = tokio::time::timeout(STARTUP_TIMEOUT, stdout.next_line()) => result??,
        };
        anyhow::ensure!(
            ready.as_deref() == Some("ready"),
            "the browser fixture did not become ready at port {FIXTURE_PORT}; see {}",
            paths.root.join("fixture.stderr.log").display()
        );
        Ok(Some(Self {
            child,
            paths,
            services: home.path().join(PLUGIN_SERVICES_DIR_NAME),
            node_doc,
            case_id: case_id.clone(),
            _ports: ports,
        }))
    }

    pub(super) async fn stop(mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill().await?;
        }
        Ok(())
    }

    pub(super) async fn stage_captures(
        &self,
        access: &ConfigAccess,
        locator: &TrialLocator,
        stage: &StageSpec,
        ready: bool,
    ) -> Vec<Capture> {
        let published = if ready {
            match self.publish_stage(access, locator, stage).await {
                Ok(published) => published,
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), stage_id = %stage.stage_id,
                        "browser fixture observation is missing");
                    None
                }
            }
        } else {
            None
        };
        let mut captures = stage.captures.clone();
        captures.retain_mut(|capture| scope_published_capture(capture, published.as_deref()));
        captures
    }

    async fn observe_crash(&self, session: &str, snapshot: &Path) -> Result<()> {
        let mut runs = tokio::fs::read_dir(&self.services).await?;
        let mut profile = None;
        while let Some(entry) = runs.next_entry().await? {
            let candidate = entry
                .path()
                .join("worker/sessions")
                .join(session)
                .join("profile");
            if tokio::fs::try_exists(candidate.join("DevToolsActivePort")).await? {
                anyhow::ensure!(
                    profile.is_none(),
                    "multiple browser profiles for this trial"
                );
                profile = Some(candidate);
            }
        }
        let profile = profile.context("the managed browser for this trial did not start")?;
        let output = tokio::time::timeout(
            CRASH_TIMEOUT,
            self.paths
                .crash_observer()
                .arg("--profile")
                .arg(profile)
                .arg("--state")
                .arg(snapshot)
                .arg("--output")
                .arg(self.paths.root.join("crash.json"))
                .output(),
        )
        .await??;
        tokio::fs::write(self.paths.root.join("crash.stderr.log"), output.stderr).await?;
        anyhow::ensure!(output.status.success(), "the browser crash observer failed");
        Ok(())
    }

    async fn publish_stage(
        &self,
        access: &ConfigAccess,
        locator: &TrialLocator,
        stage: &StageSpec,
    ) -> Result<Option<String>> {
        if !stage.captures.iter().any(|capture| matches!(capture, Capture::Documents { collection, .. } if collection == BROWSER_EVAL_OBSERVATION_NAME)) {
            return Ok(None);
        }
        let evidence = self
            .paths
            .root
            .join(format!("stage-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&evidence).await?;
        let snapshot = evidence.join("fixture-state.json");
        tokio::fs::copy(&self.paths.state, &snapshot)
            .await
            .context("retaining the browser fixture snapshot")?;
        let mut oracle = self.paths.environment();
        oracle
            .arg(self.paths.pack.join("evals/oracle.py"))
            .arg("--state")
            .arg(&snapshot)
            .args([
                "--trial-id",
                &locator.trial_node_did,
                "--case",
                &self.case_id,
                "--stage",
                &stage.stage_id,
            ]);
        if self.case_id == "crash_recovery" && stage.stage_id == "recover" {
            oracle
                .arg("--crash-proof")
                .arg(self.paths.root.join("crash.json"));
        }
        let output = tokio::time::timeout(ORACLE_TIMEOUT, oracle.output()).await??;
        tokio::fs::write(evidence.join("oracle.stderr.log"), &output.stderr).await?;
        anyhow::ensure!(
            output.status.success(),
            "browser fixture oracle exited with {}",
            output.status
        );
        let observation: Observation = serde_json::from_slice(&output.stdout)
            .context("decoding the browser oracle's observation")?;
        let row = observation.document;
        anyhow::ensure!(
            observation.collection == BROWSER_EVAL_OBSERVATION_NAME
                && row.trial_id == locator.trial_node_did
                && row.case_id == self.case_id
                && row.stage_id == stage.stage_id,
            "the browser fixture oracle returned the wrong trial, case or stage"
        );
        tokio::fs::write(evidence.join("observation.json"), &output.stdout).await?;
        if self.case_id == "crash_recovery" && stage.stage_id == "checkpoint" && row.passed {
            self.observe_crash(&locator.session_id, &snapshot).await?;
        }
        create_document(
            access,
            "eval.browser.publish_observation",
            BROWSER_EVAL_OBSERVATION_NAME,
            &json!({
                "_nodeID": self.node_doc,
                "trial_id": row.trial_id,
                "case_id": row.case_id,
                "stage_id": row.stage_id,
                "passed": row.passed,
                "details": row.details,
            }),
            Some(BROWSER_EVAL_OBSERVATION),
        )
        .await
        .map(Some)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    collection: String,
    document: ObservationRow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationRow {
    trial_id: String,
    case_id: String,
    stage_id: String,
    passed: bool,
    details: String,
}

#[cfg(test)]
mod tests;
