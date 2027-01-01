use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::{anyhow, Result};
use futures::future::BoxFuture;
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

use crate::checks::{Check, CheckDescription, CheckVerdict};
use crate::optimization::driver::TEST_CLOCK_OFFSET;
use crate::optimization::proposer::{Proposal, ProposalInput, Proposer, ScriptedProposer};
use crate::runner::embedded::observe::ObservationHook;
use crate::runner::liveness::marker_poll;
use crate::runner::{
    read_progress, request_cancel, trial_id_for, Capture, DocumentRecorder, InFlight, Isolation,
    LiveSnapshot, Progress, Recorder, RunOptions, ScriptedExecutor, StageEvidence, TrialEvidence,
    TrialExecutor, TrialLocator, TrialSpec, CANCEL_MARKER,
};
use crate::{OutcomeKind, TrialCompletion, TrialIdentity, TrialRecord, VerdictDraft};
use gents_documents::EvalSplit;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::STALL_CEILING;

pub(crate) fn passed_evidence() -> TrialEvidence {
    ScriptedExecutor::passed_evidence("did:key:trial", "check", "findings", vec![json!({})])
}

fn default_trial_locator() -> TrialLocator {
    TrialLocator {
        trial_node_did: "did:key:trial".into(),
        peer_node_dids: Vec::new(),
        session_id: "session".into(),
        home_hint: None,
    }
}

pub(crate) async fn progress_when<T>(
    run_dir: &Path,
    what: &str,
    found: impl Fn(&Progress) -> Option<T>,
) -> T {
    let mut reread = nuclei::time::interval(marker_poll(&RunOptions::default()));
    let mut last = None;
    let mut changed = std::time::Instant::now();
    loop {
        reread.tick().await;
        let progress = read_progress(run_dir);
        if let Some(answer) = progress.as_ref().and_then(&found) {
            return answer;
        }
        if progress != last {
            last = progress;
            changed = std::time::Instant::now();
        } else if changed.elapsed() >= STALL_CEILING {
            panic!("{what}: the progress stayed {last:?} for {STALL_CEILING:?}");
        }
    }
}

pub(crate) struct FeedbackCheck {
    pub(crate) feedback: &'static str,
}

impl Check for FeedbackCheck {
    fn name(&self) -> &'static str {
        "feedback_check"
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn evaluate(&self, _params: &Value, _stage: &StageEvidence) -> CheckVerdict {
        CheckVerdict {
            kind: OutcomeKind::Passed,
            score_bp: Some(10_000),
            raw: json!({"reason_code": "ok"}),
            feedback: Some(self.feedback.into()),
        }
    }

    fn describe(&self) -> CheckDescription {
        CheckDescription {
            name: self.name().into(),
            version: self.version().into(),
            summary: "Always passes with feedback.".into(),
            params_schema: json!({"type": "object", "properties": {}}),
            reads: Vec::new(),
            reason_codes: vec![("ok".into(), "always".into())],
        }
    }
}

pub(crate) struct ErroringProposer;

#[async_trait::async_trait]
impl Proposer for ErroringProposer {
    async fn propose(&self, _input: ProposalInput) -> Result<Proposal> {
        Err(anyhow!("proposer unavailable"))
    }
}

pub(crate) struct CancellingProposer {
    pub(crate) inner: ScriptedProposer,
    pub(crate) at: u32,
    pub(crate) token: CancellationToken,
}

#[async_trait::async_trait]
impl Proposer for CancellingProposer {
    async fn propose(&self, input: ProposalInput) -> Result<Proposal> {
        if input.round == self.at {
            self.token.cancel();
        }
        self.inner.propose(input).await
    }
}

pub(crate) struct DeadlineProposer {
    pub(crate) inner: ScriptedProposer,
    pub(crate) deadline: u64,
}

#[async_trait::async_trait]
impl Proposer for DeadlineProposer {
    async fn propose(&self, input: ProposalInput) -> Result<Proposal> {
        if input.round == 1 {
            let behind = self
                .deadline
                .saturating_sub(crate::optimization::driver::now_unix_secs());
            TEST_CLOCK_OFFSET.with(|offset| offset.set(offset.get() + behind + 1));
            assert!(crate::optimization::driver::now_unix_secs() > self.deadline);
        }
        self.inner.propose(input).await
    }
}

pub(crate) struct CancellingExecutor<'a> {
    pub(crate) inner: &'a ScriptedExecutor,
    pub(crate) run_id: String,
    pub(crate) token: CancellationToken,
}

impl TrialExecutor for CancellingExecutor<'_> {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn wants_script_key(&self) -> bool {
        self.inner.wants_script_key()
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        self.inner.provision(spec)
    }

    fn discard<'a>(&'a self, trial_id: &'a str) -> BoxFuture<'a, ()> {
        self.inner.discard(trial_id)
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let in_run = spec.script_key.as_ref().is_some_and(|key| {
                trial_id_for(
                    &self.run_id,
                    &key.cell_label,
                    &key.case_id,
                    key.trial_index,
                    key.attempt,
                ) == spec.trial_id
            });
            if in_run {
                self.token.cancel();
            }
            self.inner.execute(spec, cancel).await
        })
    }

    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        self.inner.recollect(at, captures)
    }
}

pub(crate) struct CancelsFirstValidationRun<'a> {
    pub(crate) inner: &'a ScriptedExecutor,
    pub(crate) marked: AtomicBool,
}

impl TrialExecutor for CancelsFirstValidationRun<'_> {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn wants_script_key(&self) -> bool {
        self.inner.wants_script_key()
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        self.inner.provision(spec)
    }

    fn discard<'a>(&'a self, trial_id: &'a str) -> BoxFuture<'a, ()> {
        self.inner.discard(trial_id)
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let candidate = spec
                .script_key
                .as_ref()
                .is_some_and(|key| key.cell_label == "candidate");
            if candidate && !self.marked.swap(true, Ordering::SeqCst) {
                let run_dir = spec
                    .trial_dir
                    .parent()
                    .and_then(Path::parent)
                    .expect("a trial home is <run dir>/trials/<trial_id>");
                std::fs::write(run_dir.join(CANCEL_MARKER), b"").unwrap();
            }
            self.inner.execute(spec, cancel).await
        })
    }

    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        self.inner.recollect(at, captures)
    }
}

pub(crate) struct RevokeOnObservation {
    pub(crate) owner: ConfigAccess,
    pub(crate) reader: identity::Did,
    pub(crate) doc: String,
    pub(crate) done: AtomicBool,
}

impl ObservationHook for RevokeOnObservation {
    fn on_state<'a>(&'a self, _state: &'a str, _session_id: Option<&'a str>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if self.done.swap(true, Ordering::SeqCst) {
                return;
            }
            self.owner
                .delete_actor_relationship("AgentRequest", &self.doc, "reader", &self.reader)
                .await
                .unwrap();
            self.owner
            .write(
                "eval.test.signal_after_revoke",
                &format!(
                    "mutation {{ update_AgentRequest(docID: \"{}\", input: {{lifecycle_state: \"processing\"}}) {{ _docID }} }}",
                    escape_graphql_string(&self.doc)
                ),
            )
            .await
            .unwrap();
        })
    }
}

pub(crate) struct DeadlineHook {
    pub(crate) states: AtomicUsize,
    pub(crate) interrupts: AtomicUsize,
}

impl ObservationHook for DeadlineHook {
    fn on_state<'a>(&'a self, _state: &'a str, _session_id: Option<&'a str>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.states.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn on_interrupt_requested<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.interrupts.fetch_add(1, Ordering::SeqCst);
        })
    }
}

pub(crate) struct BudgetExecutor {
    pub(crate) started:
        nuclei::sync::mpsc::UnboundedSender<(String, nuclei::sync::oneshot::Sender<()>)>,
    pub(crate) active: AtomicUsize,
    pub(crate) peak: AtomicUsize,
}

impl TrialExecutor for BudgetExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(active, Ordering::SeqCst);
            let (send, receive) = nuclei::sync::oneshot::channel();
            self.started.send((spec.trial_id.clone(), send)).unwrap();
            receive.await.unwrap();
            self.active.fetch_sub(1, Ordering::SeqCst);
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct CancelOnFirstExecute {
    pub(crate) run: CancellationToken,
}

impl TrialExecutor for CancelOnFirstExecute {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            self.run.cancel();
            cancel.cancelled().await;
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct MarkOnFirstExecute {
    pub(crate) inner: ScriptedExecutor,
    pub(crate) runs_dir: PathBuf,
    pub(crate) run_id: String,
    pub(crate) marked: AtomicBool,
}

impl TrialExecutor for MarkOnFirstExecute {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn wants_script_key(&self) -> bool {
        self.inner.wants_script_key()
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        self.inner.provision(spec)
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            if !self.marked.swap(true, Ordering::SeqCst) {
                request_cancel(&self.runs_dir, &self.run_id).unwrap();
            }
            self.inner.execute(spec, cancel).await
        })
    }

    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        self.inner.recollect(at, captures)
    }
}

pub(crate) struct MarkAfterComplete<'a> {
    pub(crate) inner: DocumentRecorder<'a>,
    pub(crate) runs_dir: PathBuf,
}

impl Recorder for MarkAfterComplete<'_> {
    fn create_trial<'a>(
        &'a self,
        owner: &'a str,
        identity: &'a TrialIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        self.inner.create_trial(owner, identity)
    }

    fn append_verdict<'a>(
        &'a self,
        owner: &'a str,
        split: EvalSplit,
        draft: &'a VerdictDraft,
    ) -> BoxFuture<'a, Result<()>> {
        self.inner.append_verdict(owner, split, draft)
    }

    fn complete_trial<'a>(
        &'a self,
        owner: &'a str,
        trial_id: &'a str,
        completion: &'a TrialCompletion,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.inner
                .complete_trial(owner, trial_id, completion)
                .await?;
            request_cancel(&self.runs_dir, "run-late").map(|_| ())
        })
    }

    fn load_trials<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TrialRecord>>> {
        self.inner.load_trials(owner, run_id)
    }
}

pub(crate) struct MarksThenWaits {
    pub(crate) runs_dir: PathBuf,
    pub(crate) run_id: String,
    pub(crate) interrupted: AtomicBool,
}

impl TrialExecutor for MarksThenWaits {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            request_cancel(&self.runs_dir, &self.run_id).unwrap();
            if nuclei::time::timeout(STALL_CEILING, cancel.cancelled())
                .await
                .is_ok()
            {
                self.interrupted.store(true, Ordering::SeqCst);
            }
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct DrainsSlowly {
    pub(crate) runs_dir: PathBuf,
    pub(crate) run_id: String,
    pub(crate) seen: Mutex<Vec<Option<String>>>,
}

impl TrialExecutor for DrainsSlowly {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            request_cancel(&self.runs_dir, &self.run_id).unwrap();
            let run_dir = self.runs_dir.join(&self.run_id);
            if nuclei::time::timeout(STALL_CEILING, cancel.cancelled())
                .await
                .is_err()
            {
                panic!(
                    "the loop did not see the marker for {STALL_CEILING:?}: {:?}",
                    read_progress(&run_dir)
                );
            }
            let first = read_progress(&run_dir)
                .and_then(|progress| progress.holder)
                .map(|holder| holder.written_at);
            let second = match &first {
                Some(first) => Some(
                    progress_when(&run_dir, "the heartbeat refreshes the holder", |progress| {
                        progress
                            .holder
                            .as_ref()
                            .map(|holder| holder.written_at.clone())
                            .filter(|written_at| written_at > first)
                    })
                    .await,
                ),
                None => None,
            };
            self.seen.lock().unwrap().extend([first, second]);
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct WatchesHeartbeat {
    pub(crate) run_dir: PathBuf,
    pub(crate) seen: Mutex<Vec<String>>,
}

impl TrialExecutor for WatchesHeartbeat {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let written_at = || {
                read_progress(&self.run_dir)
                    .and_then(|progress| progress.slots.values().next().cloned())
                    .map(|slot| slot.written_at)
                    .unwrap_or_default()
            };
            let first = written_at();
            let second = progress_when(
                &self.run_dir,
                "the heartbeat refreshes the slot",
                |progress| {
                    progress
                        .slots
                        .values()
                        .next()
                        .map(|slot| slot.written_at.clone())
                        .filter(|written_at| *written_at > first)
                },
            )
            .await;
            self.seen.lock().unwrap().extend([first, second]);
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct StageReporting {
    pub(crate) run_dir: PathBuf,
    pub(crate) seen: Mutex<Vec<Option<Progress>>>,
}

impl TrialExecutor for StageReporting {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            spec.progress.stage_started("check");
            let during = read_progress(&self.run_dir);
            spec.progress.stage_ended("check");
            self.seen.lock().unwrap().push(during);
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct ReportsLive {
    pub(crate) run_dir: PathBuf,
    pub(crate) seen: Mutex<Option<InFlight>>,
    pub(crate) first: LiveSnapshot,
    pub(crate) second: LiveSnapshot,
}

impl TrialExecutor for ReportsLive {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            assert!(spec.progress.attached(), "the loop watches every trial");
            spec.progress.live(self.first.clone());
            *self.seen.lock().unwrap() = read_progress(&self.run_dir)
                .and_then(|progress| progress.slots.values().next().cloned());
            spec.progress.live(self.second.clone());
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

#[derive(Default)]
pub(crate) struct SettlesOnCancel {
    pub(crate) settled: AtomicU32,
}

impl TrialExecutor for SettlesOnCancel {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            cancel.cancelled().await;
            self.settled.fetch_add(1, Ordering::SeqCst);
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct DiscardingExecutor {
    pub(crate) inner: ScriptedExecutor,
    pub(crate) discarded: Mutex<Vec<String>>,
}

impl TrialExecutor for DiscardingExecutor {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn wants_script_key(&self) -> bool {
        self.inner.wants_script_key()
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        self.inner.provision(spec)
    }

    fn discard<'a>(&'a self, trial_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.discarded
                .lock()
                .expect("the discard log")
                .push(trial_id.to_owned());
        })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        self.inner.execute(spec, cancel)
    }

    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        self.inner.recollect(at, captures)
    }
}

pub(crate) struct FaultingRecorder<'a> {
    inner: DocumentRecorder<'a>,
    fail_on: Option<(&'static str, u32)>,
    calls: Mutex<Vec<(&'static str, String)>>,
}

impl<'a> FaultingRecorder<'a> {
    pub(crate) fn new(access: &'a ConfigAccess) -> Self {
        Self {
            inner: DocumentRecorder::new(access),
            fail_on: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn failing(mut self, method: &'static str, nth: u32) -> Self {
        self.fail_on = Some((method, nth));
        self
    }

    fn enter(&self, method: &'static str, subject: &str) -> Result<()> {
        let mut calls = self.calls.lock().expect("the recorder call log");
        calls.push((method, subject.to_owned()));
        let nth = calls.iter().filter(|(name, _)| *name == method).count() as u32;
        match self.fail_on {
            Some((failing, at)) if failing == method && at == nth => Err(anyhow!("injected")),
            _ => Ok(()),
        }
    }

    pub(crate) fn log(&self) -> Vec<(&'static str, String)> {
        self.calls.lock().expect("the recorder call log").clone()
    }
}

impl Recorder for FaultingRecorder<'_> {
    fn create_trial<'a>(
        &'a self,
        owner: &'a str,
        identity: &'a TrialIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.enter("create_trial", &identity.trial_id)?;
            self.inner.create_trial(owner, identity).await
        })
    }

    fn append_verdict<'a>(
        &'a self,
        owner: &'a str,
        split: EvalSplit,
        draft: &'a VerdictDraft,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.enter("append_verdict", &draft.trial_id)?;
            self.inner.append_verdict(owner, split, draft).await
        })
    }

    fn complete_trial<'a>(
        &'a self,
        owner: &'a str,
        trial_id: &'a str,
        completion: &'a TrialCompletion,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.enter("complete_trial", trial_id)?;
            self.inner.complete_trial(owner, trial_id, completion).await
        })
    }

    fn load_trials<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TrialRecord>>> {
        Box::pin(async move {
            self.enter("load_trials", run_id)?;
            self.inner.load_trials(owner, run_id).await
        })
    }
}

pub(crate) struct BreakerExecutor {
    pub(crate) gate: CancellationToken,
}

impl TrialExecutor for BreakerExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn wants_script_key(&self) -> bool {
        true
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let index = spec.script_key.as_ref().map_or(0, |key| key.trial_index);
            if index == 0 {
                return ScriptedExecutor::not_evidence("did:key:x");
            }
            self.gate.cancelled().await;
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct GatingRecorder<'a> {
    pub(crate) inner: DocumentRecorder<'a>,
    pub(crate) completions: Mutex<u32>,
    pub(crate) open_after: u32,
    pub(crate) gate: CancellationToken,
}

impl Recorder for GatingRecorder<'_> {
    fn create_trial<'a>(
        &'a self,
        owner: &'a str,
        identity: &'a TrialIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        self.inner.create_trial(owner, identity)
    }

    fn append_verdict<'a>(
        &'a self,
        owner: &'a str,
        split: EvalSplit,
        draft: &'a VerdictDraft,
    ) -> BoxFuture<'a, Result<()>> {
        self.inner.append_verdict(owner, split, draft)
    }

    fn complete_trial<'a>(
        &'a self,
        owner: &'a str,
        trial_id: &'a str,
        completion: &'a TrialCompletion,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.inner
                .complete_trial(owner, trial_id, completion)
                .await?;
            let mut completions = self.completions.lock().expect("the completion count");
            *completions += 1;
            if *completions >= self.open_after {
                self.gate.cancel();
            }
            Ok(())
        })
    }

    fn load_trials<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TrialRecord>>> {
        self.inner.load_trials(owner, run_id)
    }
}

pub(crate) use super::pooled_double::PooledScriptedExecutor;

/// Deterministic barrier-based pooled executor double for proving:
/// - pooled + dedicated mixed batches enforce `trial_budget` without exceeding `concurrency`
/// - per-run cancellation markers stop only the marked run while sibling runs finish cleanly.
pub(crate) struct GatedPooledExecutor {
    pub(crate) waves_started: Mutex<Vec<crate::runner::PooledWaveSpec>>,
    pub(crate) dedicated_trials: Mutex<Vec<String>>,
    pub(crate) active: AtomicUsize,
    pub(crate) peak: AtomicUsize,
    pub(crate) peak_provisioned_tenants: AtomicUsize,
    pub(crate) active_wave_by_trial:
        Mutex<rapidhash::RapidHashMap<String, (String, crate::runner::PooledWaveSpec)>>,
    pub(crate) started:
        nuclei::sync::mpsc::UnboundedSender<(String, nuclei::sync::oneshot::Sender<()>)>,
}

impl GatedPooledExecutor {
    pub(crate) fn new(
        started: nuclei::sync::mpsc::UnboundedSender<(String, nuclei::sync::oneshot::Sender<()>)>,
    ) -> Self {
        Self {
            waves_started: Mutex::new(Vec::new()),
            dedicated_trials: Mutex::new(Vec::new()),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            peak_provisioned_tenants: AtomicUsize::new(0),
            active_wave_by_trial: Mutex::new(rapidhash::HashMapExt::new()),
            started,
        }
    }
}

impl TrialExecutor for GatedPooledExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Process
    }

    fn supports_pooled(&self) -> bool {
        true
    }

    fn begin_pooled_wave<'a>(
        &'a self,
        spec: &'a crate::runner::PooledWaveSpec,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let server_id = format!("srv-{}", spec.wave_id);
            self.waves_started.lock().unwrap().push(spec.clone());
            let mut active = self.active_wave_by_trial.lock().unwrap();
            for trial_id in &spec.co_tenants {
                active.insert(trial_id.clone(), (server_id.clone(), spec.clone()));
            }
            self.peak_provisioned_tenants
                .fetch_max(active.len(), Ordering::SeqCst);
            Ok(server_id)
        })
    }

    fn finish_pooled_wave<'a>(
        &'a self,
        wave_id: &'a str,
        _run_oracle: bool,
    ) -> BoxFuture<'a, Result<crate::runner::WaveOracleReport>> {
        Box::pin(async move {
            self.active_wave_by_trial
                .lock()
                .unwrap()
                .retain(|_, (_, spec)| spec.wave_id != wave_id);
            Ok(crate::runner::WaveOracleReport {
                server_id: format!("srv-{wave_id}"),
                wave_id: wave_id.to_owned(),
                probes_run: 2,
                leaks: Vec::new(),
            })
        })
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(active, Ordering::SeqCst);
            let (tx, rx) = nuclei::sync::oneshot::channel();
            let _ = self.started.send((spec.trial_id.clone(), tx));
            nuclei::select! {
                _ = rx => {}
                _ = cancel.cancelled() => {}
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            let mut evidence = passed_evidence();
            let pooled = self
                .active_wave_by_trial
                .lock()
                .unwrap()
                .get(&spec.trial_id)
                .cloned();
            if let Some((server_id, wave)) = pooled {
                let workload = wave
                    .workloads
                    .get(&spec.trial_id)
                    .copied()
                    .unwrap_or(crate::runner::PooledWorkload::StrictAcp);
                evidence.pooled = Some(crate::runner::PooledProvenance {
                    server_id,
                    wave_id: wave.wave_id,
                    co_tenants: wave.co_tenants,
                    pooled_workload: workload,
                });
            } else {
                self.dedicated_trials
                    .lock()
                    .unwrap()
                    .push(spec.trial_id.clone());
            }
            evidence
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Static [`crate::runner::cluster::NodeControl`] double: a live `TestStore`
/// HTTP GraphQL endpoint for after-wave oracle unit tests, or a node that
/// only reports its identity and PINC addresses.
#[derive(Default)]
pub(crate) struct StaticNodeControl {
    pub(crate) graphql_url: String,
    pub(crate) node_did: String,
    pub(crate) p2p_peer_id: Option<String>,
    pub(crate) p2p_listen_addresses: Vec<String>,
    pub(crate) stopped: bool,
}

impl crate::runner::cluster::NodeControl for StaticNodeControl {
    fn graphql_url(&self) -> String {
        self.graphql_url.clone()
    }

    fn node_did(&self) -> &str {
        &self.node_did
    }

    fn p2p_peer_id(&self) -> Option<String> {
        self.p2p_peer_id.clone()
    }

    fn p2p_listen_addresses(&self) -> Vec<String> {
        self.p2p_listen_addresses.clone()
    }

    fn is_running(&self) -> bool {
        !self.stopped
    }

    fn wait_exited<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            std::future::pending::<()>().await;
        })
    }

    fn wait_event_sources_ready<'a>(
        &'a self,
        _: std::time::Duration,
    ) -> BoxFuture<'a, Result<(), crate::runner::cluster::ClusterError>> {
        Box::pin(async move { Ok(()) })
    }

    fn kill<'a>(&'a self) -> BoxFuture<'a, Result<(), crate::runner::cluster::ClusterError>> {
        Box::pin(async move { Ok(()) })
    }

    fn restart<'a>(
        &'a self,
    ) -> BoxFuture<'a, Result<String, crate::runner::cluster::ClusterError>> {
        Box::pin(async move { Ok(self.graphql_url.clone()) })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, Result<(), crate::runner::cluster::ClusterError>> {
        Box::pin(async move { Ok(()) })
    }
}

/// Test double whose `execute` observes `cancel` then hangs until dropped,
/// verifying that `execute_with_timeout` drops its future (triggering `Drop`
/// cleanup guards) when teardown grace expires.
pub(crate) struct PendingUntilDropped {
    pub(crate) cancelled: std::sync::Arc<AtomicBool>,
    pub(crate) dropped: std::sync::Arc<AtomicBool>,
}

struct DropFlag(std::sync::Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl TrialExecutor for PendingUntilDropped {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let _guard = DropFlag(self.dropped.clone());
            cancel.cancelled().await;
            self.cancelled.store(true, Ordering::SeqCst);
            std::future::pending::<TrialEvidence>().await
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Test double whose first `timeout_count` trials block until their per-trial
/// `cancel` token fires (returning a cancelled `Runtime` stage, mirroring
/// `stage.rs` cancellation), while all subsequent trials complete immediately
/// with `passed_evidence()`.
pub(crate) struct TimeoutFirstThenPass {
    pub(crate) timeout_count: usize,
    pub(crate) cancelled_count: AtomicUsize,
    pub(crate) calls: AtomicUsize,
}

impl TrialExecutor for TimeoutFirstThenPass {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let index = self.calls.fetch_add(1, Ordering::SeqCst);
            if index < self.timeout_count {
                cancel.cancelled().await;
                self.cancelled_count.fetch_add(1, Ordering::SeqCst);
                let mut evidence = ScriptedExecutor::failed_evidence(
                    "did:key:trial",
                    "check",
                    OutcomeKind::Runtime,
                    None,
                );
                evidence.stages[0].cancelled = true;
                return evidence;
            }
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Test double whose `execute` waits for timeout cancellation and returns a
/// stage with an already-decided subject failure (`cancelled: false`), proving
/// teardown timeout never erases an established subject failure.
pub(crate) struct TimeoutAfterDecidedFailure;

impl TrialExecutor for TimeoutAfterDecidedFailure {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            cancel.cancelled().await;
            ScriptedExecutor::failed_evidence(
                "did:key:trial",
                "check",
                OutcomeKind::ModelAcceptance,
                None,
            )
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Test double whose `execute` waits for timeout cancellation and writes the
/// run cancel marker right before returning, verifying cancel-marker precedence
/// over per-trial timeout at finalization.
pub(crate) struct MarksDuringTimeoutTeardown {
    pub(crate) runs_dir: PathBuf,
    pub(crate) run_id: String,
}

impl TrialExecutor for MarksDuringTimeoutTeardown {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            cancel.cancelled().await;
            request_cancel(&self.runs_dir, &self.run_id).unwrap();
            let mut evidence = ScriptedExecutor::failed_evidence(
                "did:key:trial",
                "check",
                OutcomeKind::Runtime,
                None,
            );
            evidence.stages[0].cancelled = true;
            evidence
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Test double that records completed stage evidence into `spec.partial_evidence`
/// and then hangs past teardown grace, verifying forced drop still preserves
/// completed evidence and pooled provenance.
pub(crate) struct PendingAfterStoringPartial {
    pub(crate) evidence: TrialEvidence,
    pub(crate) dropped: std::sync::Arc<AtomicBool>,
}

impl TrialExecutor for PendingAfterStoringPartial {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let _guard = DropFlag(self.dropped.clone());
            spec.partial_evidence.store(self.evidence.clone());
            cancel.cancelled().await;
            std::future::pending::<TrialEvidence>().await
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

/// Test double whose stage finishes normally (`failure_kind: None`,
/// `cancelled: false`) with zero captured rows (failing the registered
/// `captured_rows_count` acceptance check), and then hits timeout during
/// teardown.
pub(crate) struct TimeoutAfterCompletedCheckFailure;

impl TrialExecutor for TimeoutAfterCompletedCheckFailure {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        _spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            cancel.cancelled().await;
            ScriptedExecutor::passed_evidence("did:key:trial", "check", "findings", Vec::new())
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

pub(crate) struct DelayedWaveStarvationExecutor {
    boot_gate: nuclei::sync::Mutex<Option<nuclei::sync::oneshot::Receiver<()>>>,
    wave_booted: Mutex<Option<nuclei::sync::oneshot::Sender<()>>>,
    started: nuclei::sync::mpsc::UnboundedSender<(String, bool, nuclei::sync::oneshot::Sender<()>)>,
    wave_trials: Mutex<std::collections::BTreeSet<String>>,
}

impl DelayedWaveStarvationExecutor {
    pub(crate) fn new(
        boot_gate: nuclei::sync::oneshot::Receiver<()>,
        wave_booted: nuclei::sync::oneshot::Sender<()>,
        started: nuclei::sync::mpsc::UnboundedSender<(
            String,
            bool,
            nuclei::sync::oneshot::Sender<()>,
        )>,
    ) -> Self {
        Self {
            boot_gate: nuclei::sync::Mutex::new(Some(boot_gate)),
            wave_booted: Mutex::new(Some(wave_booted)),
            started,
            wave_trials: Mutex::new(std::collections::BTreeSet::new()),
        }
    }
}

impl TrialExecutor for DelayedWaveStarvationExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Process
    }

    fn supports_pooled(&self) -> bool {
        true
    }

    fn begin_pooled_wave<'a>(
        &'a self,
        spec: &'a crate::runner::PooledWaveSpec,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let gate = self.boot_gate.lock().await.take();
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            {
                let mut pooled = self.wave_trials.lock().unwrap();
                for trial_id in &spec.co_tenants {
                    pooled.insert(trial_id.clone());
                }
            }
            if let Some(tx) = self.wave_booted.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok(format!("srv-{}", spec.wave_id))
        })
    }

    fn finish_pooled_wave<'a>(
        &'a self,
        wave_id: &'a str,
        _run_oracle: bool,
    ) -> BoxFuture<'a, Result<crate::runner::WaveOracleReport>> {
        Box::pin(async move {
            Ok(crate::runner::WaveOracleReport {
                server_id: format!("srv-{wave_id}"),
                wave_id: wave_id.to_owned(),
                probes_run: 0,
                leaks: Vec::new(),
            })
        })
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_trial_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let is_pooled = self.wave_trials.lock().unwrap().contains(&spec.trial_id);
            let (tx, rx) = nuclei::sync::oneshot::channel();
            let _ = self.started.send((spec.trial_id.clone(), is_pooled, tx));
            let _ = rx.await;
            passed_evidence()
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}
