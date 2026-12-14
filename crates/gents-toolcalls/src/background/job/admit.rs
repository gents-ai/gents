use std::collections::BTreeSet;

use crate::background::job::origin::call_origin;
use crate::background::status::ProcessControlScope;
use gents_protocol::job::keys::job_spawn_key;
use gents_protocol::job::{
    DynamicMode, JobCeiling, JobChildState, JobControlRequest, JobEffects, JobGuestPin,
    JobInterrupt, JobMessage, JobOrigin, JobPin, JobPolicy, JobResume, JobResumeEngine, JobSpawn,
    JobState, JobStepOutput,
};
use gents_protocol::request_lifecycle::next_request_hop;
use gents_protocol::request_lifecycle::request_hop_within_bound;
use gents_protocol::request_lifecycle::RequestHopCause;
use gents_tools::surface::EndpointScope;

/// Lean `CallArgs`; Lean types `args` as opaque text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepCall {
    pub argv: Vec<String>,
    pub args: Option<String>,
    pub script: Option<String>,
    pub agent_budget: Option<u32>,
}

/// Lean `RootCall`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootCall {
    pub argv: Vec<String>,
    pub args: Option<String>,
    pub agent_budget: Option<u32>,
}

/// Lean `Child`: the retry key, the `(node_did, agent_did)` target and the
/// slot attempt's message count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepChild {
    pub retry_key: String,
    pub slot: String,
    pub attempt: u32,
    pub target: (String, String),
    pub state: JobChildState,
    pub messages: u32,
}

/// Lean `PluginJob.Job`: the row admission reads and returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRow {
    pub root: String,
    pub row_doc_id: String,
    pub caller_session: String,
    pub caller_cwd: String,
    pub handle: String,
    pub caller_hop: u32,
    pub call: StepCall,
    pub root_call: Option<RootCall>,
    pub resume: Option<JobResume>,
    pub pin: Option<JobPin>,
    pub children: Vec<StepChild>,
    pub spent: u32,
    pub observed_terminal: u32,
    pub consecutive_failures: u32,
    pub state: JobState,
}

/// Lean `HostFacts`: every `JobPin` field outside `JobGuestPin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    pub engine_digest: String,
    pub plugin_ref: String,
    pub cwd: String,
    pub args_digest: String,
    pub chain_root: String,
    pub origin: JobOrigin,
    pub adopted_at: u64,
    pub resume_of: Option<String>,
    pub replayed_from: Option<String>,
    pub ceiling_at_pin: JobCeiling,
}

/// A resume target's owner scope, same-plugin flag, prior row and chain root.
pub type ResumeChain = (ProcessControlScope, bool, StepRow, StepRow);
/// A listed doc id, its chain-head flag and its target, if any.
pub type ResumeTarget = (String, bool, Option<ResumeChain>);

/// Lean `PluginJob.StepContext`: the facts re-read in the step transaction.
/// Lean's function-valued facts are finite tables over the values a step names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepContext {
    pub live: JobCeiling,
    pub available: bool,
    pub caller_targets: EndpointScope<(String, String), ()>,
    pub job_targets: EndpointScope<(String, String), ()>,
    pub policy: JobPolicy,
    pub engine_digest: String,
    pub engine_provenance_operator: bool,
    pub max_hop: Option<u32>,
    pub target_hops: Vec<((String, String), u32)>,
    /// The host's resolution of the AgentTarget ids the caller can see to
    /// Lean's `(target_node_did, agent_did)` targets; the protocol, ceilings and
    /// `dynamic_targets` name targets by these ids.
    pub target_ids: Vec<(String, (String, String))>,
    pub live_background: u32,
    /// Lean `backgroundLimit`: the caller Agent's resolved Tools
    /// `host.max_background_tool_calls`.
    pub background_limit: gents_protocol::job::BackgroundLimit,
    pub started_by_job: bool,
    pub cwd_allowed: Vec<String>,
    pub within: Vec<(String, String)>,
    /// Lean `scriptDigest`: the sha256 (hex) of the call's non-empty `script`,
    /// computed by the host; `None` when the call carries none. A step-0 pin
    /// of such a call must name it (`pin_mismatch`).
    pub script_digest: Option<String>,
    pub adoption_facts: HostFacts,
    pub caller_scope: ProcessControlScope,
    pub control_targets: Vec<(String, Option<(ProcessControlScope, bool)>)>,
    pub resume_targets: Vec<ResumeTarget>,
    pub resume_facts: HostFacts,
    /// Lean `localTarget`: the calling runtime's Node. A target on another
    /// Node is refused, since a job stages its children only on its own
    /// runtime; `None` admits every target's Node.
    pub caller_node_did: Option<String>,
}

/// Lean `Refusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Terminal,
    NotAvailable,
    EngineChanged,
    PolicyDenied,
    DynamicCodeDisabled,
    Stalled,
    DepthExceeded,
    TimedOut,
    StepFailed,
    BackgroundBudgetExceeded,
    ResumeUnknown,
    ResumeNotHead,
    /// A step-0 pin of a call carrying `script` did not name that script.
    PinMismatch,
}

impl Refusal {
    /// The host terminal code; `Terminal` is a no-op and has none.
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Terminal => None,
            Self::NotAvailable => Some("plugin_job_not_available"),
            Self::EngineChanged => Some("plugin_job_engine_changed"),
            Self::PolicyDenied | Self::DynamicCodeDisabled => Some("plugin_job_policy_denied"),
            Self::Stalled => Some("plugin_job_stalled"),
            Self::DepthExceeded => Some("plugin_job_depth_exceeded"),
            Self::TimedOut => Some("plugin_job_timed_out"),
            Self::StepFailed => Some("plugin_job_step_failed"),
            Self::BackgroundBudgetExceeded => Some("background_tool_budget_exceeded"),
            Self::ResumeUnknown => Some("plugin_job_resume_unknown"),
            Self::ResumeNotHead => Some("plugin_job_resume_not_head"),
            Self::PinMismatch => Some("plugin_job_pin_mismatch"),
        }
    }
}

/// Lean `settleStep`'s refusal branch: the row a refusal leaves and the retry
/// keys of the live children its kill reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmitRefusal {
    pub refusal: Refusal,
    pub detail: Option<PolicyDenialDetail>,
    closed_row: Box<StepRow>,
    kills: Vec<String>,
}

/// Public configuration reasons determined at the admission decision point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDenialDetail {
    DynamicCheck,
    TargetUnavailable,
    PeerTarget,
}

impl PolicyDenialDetail {
    pub(super) fn guidance(self) -> (&'static str, &'static str) {
        match self {
            Self::DynamicCheck => (
                "job.policy.dynamic is check: scripts cannot start or message child agents.",
                "Next: use an installed job, or inspect job.policy.dynamic and dynamic_targets with config {\"argv\":[\"tools\",\"update\",\"--help\",\"integrations\"]}; change them only with the required Tools authority.",
            ),
            Self::TargetUnavailable => (
                "The requested job target is unavailable in this caller's configured target scope.",
                "Next: inspect this agent's Tools agents.target_ids and the job's agent_targets; select an available target or update an authorized Tools document. For the fields, call config with {\"argv\":[\"tools\",\"update\",\"--help\",\"integrations\"]}.",
            ),
            Self::PeerTarget => (
                "A job starts children only on this Node, and the requested target names an Agent hosted on a peer Node, so no child was started.",
                "Next: for work on that peer Agent call `agent` (`argv: [\"new\", \"<target>\"]`) with the same target and prompt; to run the job, choose one of its agent_targets hosted on this Node.",
            ),
        }
    }
}

struct AdmissionFailure {
    refusal: Refusal,
    detail: Option<PolicyDenialDetail>,
}

impl From<Refusal> for AdmissionFailure {
    fn from(refusal: Refusal) -> Self {
        Self {
            refusal,
            detail: None,
        }
    }
}

impl AdmitRefusal {
    pub fn code(&self) -> Option<&'static str> {
        self.refusal.code()
    }

    pub fn closed_row(&self) -> &StepRow {
        &self.closed_row
    }

    pub fn kills(&self) -> &[String] {
        &self.kills
    }
}

/// Lean `hostPin`: the guest supplies only the `JobGuestPin` fields.
pub fn host_pin(guest: &JobGuestPin, facts: &HostFacts) -> JobPin {
    JobPin {
        script_id: guest.script_id.clone(),
        source_digest: guest.source_digest.clone(),
        origin: facts.origin,
        engine_digest: facts.engine_digest.clone(),
        plugin_ref: facts.plugin_ref.clone(),
        agent_budget: guest.agent_budget,
        handle: guest.handle.clone(),
        cwd: facts.cwd.clone(),
        adopted_at: facts.adopted_at,
        args_digest: facts.args_digest.clone(),
        chain_root_doc_id: facts.chain_root.clone(),
        resume_of: facts.resume_of.clone(),
        replayed_from: facts.replayed_from.clone(),
        ceiling_at_pin: facts.ceiling_at_pin.clone(),
    }
}

/// Lean `freshSpawns` over the row admission runs against.
pub fn fresh_spawns<'a>(
    _ctx: &StepContext,
    job: &StepRow,
    out: &'a JobStepOutput,
) -> Vec<&'a JobSpawn> {
    match out {
        JobStepOutput::Effects { effects } => fresh_of(job, &effects.spawn),
        _ => Vec::new(),
    }
}

/// Lean `stalled`: nothing live, no terminal still unobserved, and the step
/// opened nothing. An interrupt is not new.
pub fn is_stalled(live: u32, observed_terminal: u32, terminal: u32, step_new: u32) -> bool {
    live == 0 && observed_terminal >= terminal && step_new == 0
}

/// Lean `fresh.length + msgs.length`. Interrupts are not counted.
pub fn step_new(ctx: &StepContext, job: &StepRow, out: &JobStepOutput) -> u32 {
    match out {
        JobStepOutput::Effects { effects } => {
            (fresh_spawns(ctx, job, out).len() + effects.message.len()) as u32
        }
        _ => 0,
    }
}

/// Lean `resumeValid`: scope, plugin, a terminal prior, and a pin the guest
/// may continue (engine current, or the same script and engine, budget not lower).
pub fn resume_valid(
    caller: &ProcessControlScope,
    owner: &ProcessControlScope,
    same_plugin: bool,
    prior: &StepRow,
    guest: &JobGuestPin,
    facts: &HostFacts,
    resume: &JobResume,
) -> bool {
    same_plugin
        && prior.state != JobState::Running
        && caller.authorizes(
            &owner.session_id,
            &owner.node_did,
            owner.requester_did.as_deref(),
        )
        && resume.row_doc_id == prior.row_doc_id
        && facts.resume_of.as_deref() == Some(prior.row_doc_id.as_str())
        && prior.pin.as_ref().is_some_and(|pin| {
            (resume.engine == Some(JobResumeEngine::Current)
                || (guest.script_id == pin.script_id && facts.engine_digest == pin.engine_digest))
                && pin.agent_budget <= guest.agent_budget
        })
}

/// Lean `admitStep`, settled as `settleStep`: every refusal but `Terminal`
/// fails the row and kills its live chain children.
pub fn admit_step(
    ctx: &StepContext,
    job: &StepRow,
    out: &JobStepOutput,
) -> Result<StepRow, AdmitRefusal> {
    admit(ctx, job, out).map_err(|failure| match failure.refusal {
        Refusal::Terminal => AdmitRefusal {
            refusal: failure.refusal,
            detail: failure.detail,
            closed_row: Box::new(job.clone()),
            kills: Vec::new(),
        },
        _ => AdmitRefusal {
            refusal: failure.refusal,
            detail: failure.detail,
            closed_row: Box::new(StepRow {
                state: JobState::Failed,
                ..job.clone()
            }),
            kills: live_own_children(job)
                .map(|child| child.retry_key.clone())
                .collect(),
        },
    })
}

fn admit(
    ctx: &StepContext,
    job: &StepRow,
    out: &JobStepOutput,
) -> Result<StepRow, AdmissionFailure> {
    if job.state != JobState::Running {
        return Err(Refusal::Terminal.into());
    }
    if pin_mismatch(ctx, job, out) {
        return Err(Refusal::PinMismatch.into());
    }
    if !ctx.available || !ctx.engine_provenance_operator {
        return Err(Refusal::NotAvailable.into());
    }
    if engine_changed(ctx, job, out) {
        return Err(Refusal::EngineChanged.into());
    }
    if out_resume(out).is_some() && !resume_placed(job, out) {
        return Err(Refusal::PolicyDenied.into());
    }
    if !resume_admitted(ctx, out) {
        return Err(resume_refusal(ctx, out).into());
    }
    let Some(pin) = step_pin(ctx, job, out) else {
        if ctx.policy.dynamic == DynamicMode::Off
            && call_origin(job.call.script.as_deref()) == JobOrigin::Dynamic
        {
            return Err(Refusal::DynamicCodeDisabled.into());
        }
        return admit_non_job(ctx, job, out).map_err(Into::into);
    };
    let row = step_row(ctx, job, out);
    if dynamic_mode_refusal(&ctx.policy, pin.origin, &row, out).is_some() {
        return Err(AdmissionFailure {
            refusal: Refusal::PolicyDenied,
            detail: (ctx.policy.dynamic == DynamicMode::Check)
                .then_some(PolicyDenialDetail::DynamicCheck),
        });
    }
    if job.pin.is_none() {
        if ctx.live == empty_ceiling() {
            return Err(Refusal::NotAvailable.into());
        }
        if ctx.live_background as usize >= ctx.background_limit.get() {
            return Err(Refusal::BackgroundBudgetExceeded.into());
        }
        if ctx.started_by_job {
            return Err(Refusal::DepthExceeded.into());
        }
    }
    admit_job_output(
        ctx,
        &pin,
        &StepRow {
            pin: Some(pin.clone()),
            consecutive_failures: 0,
            ..row
        },
        out,
    )
}

/// Lean `pinMismatch` (`admitStepGuarded`): a step-0 pin of a call carrying
/// `script` must name that script, `script_id` its sha256 and `source_digest`
/// `"sha256:" + script_id`. A pinned row, a call without a script and an output
/// without a pin are not subject to the rule.
fn pin_mismatch(ctx: &StepContext, job: &StepRow, out: &JobStepOutput) -> bool {
    if job.pin.is_some() {
        return false;
    }
    match (&ctx.script_digest, out_pin(out)) {
        (Some(digest), Some(guest)) => {
            !(guest.script_id == *digest && guest.source_digest == format!("sha256:{digest}"))
        }
        _ => false,
    }
}

/// The host fact behind `StepContext::script_digest`: the sha256 (hex) of a
/// non-empty `script`, `None` otherwise. Whitespace is source.
pub fn script_digest_of(script: Option<&str>) -> Option<String> {
    script.filter(|script| !script.is_empty()).map(|script| {
        format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(script.as_bytes())
        )
    })
}

/// Lean `Ceiling.empty`: an absent job block.
fn empty_ceiling() -> JobCeiling {
    JobCeiling {
        targets: Vec::new(),
        max_live: 0,
        max_spawns: 0,
        max_messages_per_slot: 0,
        result_bytes: 0,
        max_wall_secs: 0,
    }
}

/// Lean `Ceiling.meet`; a target list permits the AgentTarget ids it lists.
pub(super) fn meet(a: &JobCeiling, b: &JobCeiling) -> JobCeiling {
    JobCeiling {
        targets: a
            .targets
            .iter()
            .filter(|id| b.targets.contains(id))
            .cloned()
            .collect(),
        max_live: a.max_live.min(b.max_live),
        max_spawns: a.max_spawns.min(b.max_spawns),
        max_messages_per_slot: a.max_messages_per_slot.min(b.max_messages_per_slot),
        result_bytes: a.result_bytes.min(b.result_bytes),
        max_wall_secs: a.max_wall_secs.min(b.max_wall_secs),
    }
}

pub(super) fn out_pin(out: &JobStepOutput) -> Option<&JobGuestPin> {
    match out {
        JobStepOutput::Result { pin, .. } | JobStepOutput::Suspend { pin, .. } => pin.as_ref(),
        JobStepOutput::Effects { effects } => effects.pin.as_ref(),
        JobStepOutput::Fail { .. } => None,
    }
}

pub(super) fn out_resume(out: &JobStepOutput) -> Option<&JobResume> {
    match out {
        JobStepOutput::Result { resume, .. } | JobStepOutput::Suspend { resume, .. } => {
            resume.as_ref()
        }
        JobStepOutput::Effects { effects } => effects.resume.as_ref(),
        JobStepOutput::Fail { .. } => None,
    }
}

pub(super) fn resolve_target<'a>(
    ctx: &'a StepContext,
    target_id: &str,
) -> Option<&'a (String, String)> {
    ctx.target_ids
        .iter()
        .find(|(id, _)| id == target_id)
        .map(|(_, pair)| pair)
}

/// An id list permits a target when one of its ids resolves to it.
fn ids_permit(ctx: &StepContext, ids: &[String], pair: &(String, String)) -> bool {
    ctx.target_ids
        .iter()
        .any(|(id, resolved)| resolved == pair && ids.contains(id))
}

fn effective_targets_permit(ctx: &StepContext, pin: &JobPin, pair: &(String, String)) -> bool {
    ids_permit(ctx, &meet(&ctx.live, &pin.ceiling_at_pin).targets, pair)
        && ctx.job_targets.permits(pair)
        && ctx.caller_targets.permits(pair)
        && (pin.origin != JobOrigin::Dynamic || ids_permit(ctx, &ctx.policy.dynamic_targets, pair))
}

fn step_pin(ctx: &StepContext, job: &StepRow, out: &JobStepOutput) -> Option<JobPin> {
    job.pin
        .clone()
        .or_else(|| out_pin(out).map(|guest| adopted_pin(ctx, out, guest)))
}

/// Lean `resumePin`. The prior row is unused, as in Lean: its pin was checked
/// by `resume_valid`. This runs only after `resume_valid` admitted the resume
/// and the resume check `root.pin.is_some()` (`resume_admitted`) held, which is
/// why the `expect` on the root pin is allowed.
pub fn resume_pin(
    root: &StepRow,
    _prior: &StepRow,
    guest: &JobGuestPin,
    facts: &HostFacts,
) -> JobPin {
    let root = root.pin.as_ref().expect("resume root row has no pin");
    JobPin {
        script_id: guest.script_id.clone(),
        source_digest: guest.source_digest.clone(),
        origin: facts.origin,
        engine_digest: facts.engine_digest.clone(),
        plugin_ref: facts.plugin_ref.clone(),
        agent_budget: guest.agent_budget,
        handle: root.handle.clone(),
        cwd: facts.cwd.clone(),
        adopted_at: facts.adopted_at,
        args_digest: root.args_digest.clone(),
        chain_root_doc_id: root.chain_root_doc_id.clone(),
        resume_of: facts.resume_of.clone(),
        replayed_from: facts.replayed_from.clone(),
        ceiling_at_pin: facts.ceiling_at_pin.clone(),
    }
}

/// Lean `rootCallOf`.
pub fn root_call_of(root: &StepRow) -> RootCall {
    RootCall {
        argv: root.call.argv.clone(),
        args: root.call.args.clone(),
        agent_budget: root.call.agent_budget,
    }
}

/// Lean `resumeRow`.
fn resume_row(root: &StepRow, prior: &StepRow, row: &StepRow, resume: &JobResume) -> StepRow {
    StepRow {
        root: root.root.clone(),
        handle: root.handle.clone(),
        children: prior.children.clone(),
        spent: prior.spent,
        root_call: Some(root_call_of(root)),
        resume: Some(resume.clone()),
        ..row.clone()
    }
}

/// Lean `resumePlaced`: `resume` only on step 0, on effects or beside a pin.
fn resume_placed(job: &StepRow, out: &JobStepOutput) -> bool {
    match out {
        JobStepOutput::Effects { .. } => job.pin.is_none(),
        _ => job.pin.is_none() && out_pin(out).is_some(),
    }
}

/// A listed doc id. Absent means no target and not a chain head.
fn resume_listed<'a>(
    ctx: &'a StepContext,
    doc_id: &str,
) -> Option<(bool, Option<&'a ResumeChain>)> {
    ctx.resume_targets
        .iter()
        .find(|(id, _, _)| id == doc_id)
        .map(|(_, head, target)| (*head, target.as_ref()))
}

/// Lean `resumeRefusal`.
fn resume_refusal(ctx: &StepContext, out: &JobStepOutput) -> Refusal {
    let (Some(resume), Some(_)) = (out_resume(out), out_pin(out)) else {
        return Refusal::PolicyDenied;
    };
    match resume_listed(ctx, &resume.row_doc_id) {
        None | Some((_, None)) => Refusal::ResumeUnknown,
        Some((head, Some((owner, same_plugin, _, _)))) => {
            if *same_plugin
                && !head
                && ctx.caller_scope.authorizes(
                    &owner.session_id,
                    &owner.node_did,
                    owner.requester_did.as_deref(),
                )
            {
                Refusal::ResumeNotHead
            } else {
                Refusal::PolicyDenied
            }
        }
    }
}

/// Lean `resumeAdmitted`.
fn resume_admitted(ctx: &StepContext, out: &JobStepOutput) -> bool {
    let Some(resume) = out_resume(out) else {
        return true;
    };
    let Some(guest) = out_pin(out) else {
        return false;
    };
    let Some((head, Some((owner, same_plugin, prior, root)))) =
        resume_listed(ctx, &resume.row_doc_id)
    else {
        return false;
    };
    head && root.pin.is_some()
        && resume_valid(
            &ctx.caller_scope,
            owner,
            *same_plugin,
            prior,
            guest,
            &ctx.resume_facts,
            resume,
        )
}

/// Lean `stepRow`: a validated resume continues the chain head.
pub(super) fn step_row(ctx: &StepContext, job: &StepRow, out: &JobStepOutput) -> StepRow {
    match out_resume(out).and_then(|resume| {
        resume_listed(ctx, &resume.row_doc_id)
            .and_then(|(_, target)| target.map(|entry| (resume, entry)))
    }) {
        Some((resume, (_, _, prior, root))) => resume_row(root, prior, job, resume),
        None => job.clone(),
    }
}

/// Lean `adoptedPin`.
fn adopted_pin(ctx: &StepContext, out: &JobStepOutput, guest: &JobGuestPin) -> JobPin {
    let Some(resume) = out_resume(out) else {
        return host_pin(guest, &ctx.adoption_facts);
    };
    let Some((_, Some((_, _, prior, root)))) = resume_listed(ctx, &resume.row_doc_id) else {
        return host_pin(guest, &ctx.adoption_facts);
    };
    match (root.pin.as_ref(), prior.pin.as_ref()) {
        (Some(_), Some(_)) => resume_pin(root, prior, guest, &ctx.resume_facts),
        _ => host_pin(guest, &ctx.adoption_facts),
    }
}

fn engine_changed(ctx: &StepContext, job: &StepRow, out: &JobStepOutput) -> bool {
    job.pin.as_ref().is_some_and(|pin| {
        ctx.engine_digest != pin.engine_digest
            && !out_resume(out).is_some_and(|r| r.engine == Some(JobResumeEngine::Current))
    })
}

/// Lean `ch.key.root == job.root`, read by re-encoding, never by decoding.
fn in_chain(root: &str, child: &StepChild) -> bool {
    child.retry_key == job_spawn_key(root, &child.slot, child.attempt)
}

pub(super) fn terminal_for(root: &str, child: &StepChild) -> bool {
    child.state != JobChildState::Live && in_chain(root, child)
}

fn spawn_key(job: &StepRow, spawn: &JobSpawn) -> String {
    job_spawn_key(&job.root, &spawn.slot, spawn.attempt)
}

fn known(job: &StepRow, key: &str) -> bool {
    job.children.iter().any(|child| child.retry_key == key)
}

fn fresh_of<'a>(job: &StepRow, spawns: &'a [JobSpawn]) -> Vec<&'a JobSpawn> {
    let mut seen = BTreeSet::new();
    spawns
        .iter()
        .filter(|spawn| {
            let key = spawn_key(job, spawn);
            !known(job, &key) && seen.insert(key)
        })
        .collect()
}

fn live_own_children(job: &StepRow) -> impl Iterator<Item = &StepChild> {
    job.children
        .iter()
        .filter(|child| in_chain(&job.root, child) && child.state == JobChildState::Live)
}

pub fn live_count(job: &StepRow) -> usize {
    live_own_children(job).count()
}

pub fn terminal_count(job: &StepRow) -> usize {
    job.children
        .iter()
        .filter(|child| terminal_for(&job.root, child))
        .count()
}

fn latest_attempt<'a>(job: &'a StepRow, slot: &str) -> Option<&'a StepChild> {
    job.children
        .iter()
        .filter(|child| in_chain(&job.root, child) && child.slot == slot)
        .fold(None, |acc: Option<&StepChild>, child| match acc {
            Some(latest) if latest.attempt >= child.attempt => Some(latest),
            _ => Some(child),
        })
}

fn attempt_admitted(job: &StepRow, spawn: &JobSpawn) -> bool {
    match latest_attempt(job, &spawn.slot) {
        None => spawn.attempt == 0,
        Some(latest) => {
            latest.state == JobChildState::Interrupted && spawn.attempt == latest.attempt + 1
        }
    }
}

fn target_hop(ctx: &StepContext, pair: &(String, String)) -> u32 {
    ctx.target_hops
        .iter()
        .find(|(listed, _)| listed == pair)
        .map(|(_, hop)| *hop)
        .unwrap_or(0)
}

/// Lean `cwdAdmitted`. `None` is the pinned caller cwd.
fn cwd_admitted(ctx: &StepContext, pin: &JobPin, cwd: &Option<String>) -> bool {
    match cwd {
        None => true,
        Some(cwd) => {
            ctx.within
                .iter()
                .any(|(base, dir)| base == &pin.cwd && dir == cwd)
                && ctx.cwd_allowed.iter().any(|allowed| allowed == cwd)
        }
    }
}

fn spawn_refusal(
    ctx: &StepContext,
    pin: &JobPin,
    job: &StepRow,
    spawn: &JobSpawn,
    target: &(String, String),
) -> Option<AdmissionFailure> {
    if !effective_targets_permit(ctx, pin, target) {
        return Some(AdmissionFailure {
            refusal: Refusal::PolicyDenied,
            detail: Some(PolicyDenialDetail::TargetUnavailable),
        });
    }
    let hop = next_request_hop(
        RequestHopCause::CrossSession {
            cause_hop: job.caller_hop,
        },
        target_hop(ctx, target),
    );
    if !request_hop_within_bound(ctx.max_hop, hop) {
        return Some(Refusal::DepthExceeded.into());
    }
    if !cwd_admitted(ctx, pin, &spawn.cwd)
        || spawn.slot.len() > 128
        || !attempt_admitted(job, spawn)
    {
        return Some(Refusal::PolicyDenied.into());
    }
    if !local_target(ctx, target) {
        return Some(AdmissionFailure {
            refusal: Refusal::PolicyDenied,
            detail: Some(PolicyDenialDetail::PeerTarget),
        });
    }
    None
}

fn local_target(ctx: &StepContext, target: &(String, String)) -> bool {
    ctx.caller_node_did
        .as_deref()
        .is_none_or(|node| node == target.0)
}

fn panel_admitted(pin: &JobPin, eff: &JobCeiling, job: &StepRow, n: usize) -> bool {
    job.spent as usize + n <= pin.agent_budget.min(eff.max_spawns) as usize
        && live_count(job) + n <= eff.max_live as usize
}

fn add_spawns(job: StepRow, fresh: &[(&JobSpawn, &(String, String))]) -> StepRow {
    let mut children = job.children;
    children.extend(fresh.iter().map(|(spawn, target)| StepChild {
        retry_key: job_spawn_key(&job.root, &spawn.slot, spawn.attempt),
        slot: spawn.slot.clone(),
        attempt: spawn.attempt,
        target: (*target).clone(),
        state: JobChildState::Live,
        messages: 0,
    }));
    StepRow {
        children,
        spent: job.spent + fresh.len() as u32,
        ..job
    }
}

fn messages_admitted(
    ctx: &StepContext,
    pin: &JobPin,
    cap: u32,
    job: &StepRow,
    messages: &[JobMessage],
) -> bool {
    messages
        .iter()
        .all(|message| match latest_attempt(job, &message.slot) {
            Some(latest) => {
                let count = messages.iter().filter(|m| m.slot == message.slot).count();
                effective_targets_permit(ctx, pin, &latest.target)
                    && latest.messages as usize + count <= cap as usize
            }
            None => false,
        })
}

fn add_messages(job: &StepRow, messages: &[JobMessage]) -> StepRow {
    let latest: Vec<Option<&StepChild>> = messages
        .iter()
        .map(|message| latest_attempt(job, &message.slot))
        .collect();
    let children = job
        .children
        .iter()
        .map(|child| {
            let n = latest
                .iter()
                .flatten()
                .filter(|l| {
                    l.retry_key == child.retry_key
                        && l.slot == child.slot
                        && l.attempt == child.attempt
                })
                .count();
            StepChild {
                messages: child.messages + n as u32,
                state: if n == 0 {
                    child.state
                } else {
                    JobChildState::Live
                },
                ..child.clone()
            }
        })
        .collect();
    StepRow {
        children,
        ..job.clone()
    }
}

fn admit_effects(
    ctx: &StepContext,
    pin: &JobPin,
    job: &StepRow,
    effects: &JobEffects,
) -> Result<StepRow, AdmissionFailure> {
    let mut fresh = Vec::new();
    for spawn in fresh_of(job, &effects.spawn) {
        let target = resolve_target(ctx, &spawn.target).ok_or(AdmissionFailure {
            refusal: Refusal::PolicyDenied,
            detail: Some(PolicyDenialDetail::TargetUnavailable),
        })?;
        if let Some(failure) = spawn_refusal(ctx, pin, job, spawn, target) {
            return Err(failure);
        }
        fresh.push((spawn, target));
    }
    let eff = meet(&ctx.live, &pin.ceiling_at_pin);
    if !fresh.is_empty() && !panel_admitted(pin, &eff, job, fresh.len()) {
        return Err(Refusal::PolicyDenied.into());
    }
    if !messages_admitted(ctx, pin, eff.max_messages_per_slot, job, &effects.message) {
        return Err(Refusal::PolicyDenied.into());
    }
    if !interrupts_admitted(&add_spawns(job.clone(), &fresh), &effects.interrupt) {
        return Err(Refusal::PolicyDenied.into());
    }
    let admitted = add_spawns(add_messages(job, &effects.message), &fresh);
    if !effects.message.is_empty() && live_count(&admitted) > eff.max_live as usize {
        return Err(Refusal::PolicyDenied.into());
    }
    if is_stalled(
        live_count(job) as u32,
        job.observed_terminal,
        terminal_count(job) as u32,
        step_new(
            ctx,
            job,
            &JobStepOutput::Effects {
                effects: effects.clone(),
            },
        ),
    ) {
        return Err(Refusal::Stalled.into());
    }
    Ok(StepRow {
        observed_terminal: terminal_count(&admitted) as u32,
        ..admitted
    })
}

fn interrupts_admitted(job: &StepRow, interrupts: &[JobInterrupt]) -> bool {
    interrupts
        .iter()
        .all(|interrupt| latest_attempt(job, &interrupt.slot).is_some())
}

fn end_row(
    job: &StepRow,
    state: JobState,
    control: &[JobControlRequest],
) -> Result<StepRow, Refusal> {
    (live_count(job) == 0 && control.is_empty())
        .then(|| StepRow {
            state,
            ..job.clone()
        })
        .ok_or(Refusal::PolicyDenied)
}

fn admit_job_output(
    ctx: &StepContext,
    pin: &JobPin,
    job: &StepRow,
    out: &JobStepOutput,
) -> Result<StepRow, AdmissionFailure> {
    match out {
        JobStepOutput::Effects { effects } => admit_effects(ctx, pin, job, effects),
        JobStepOutput::Result { control, .. } => {
            end_row(job, JobState::Completed, control).map_err(Into::into)
        }
        JobStepOutput::Fail { .. } => end_row(job, JobState::Failed, &[]).map_err(Into::into),
        JobStepOutput::Suspend { .. } => end_row(job, JobState::Completed, &[]).map_err(Into::into),
    }
}

fn control_authorized(ctx: &StepContext, row: &str) -> bool {
    ctx.control_targets
        .iter()
        .find(|(doc_id, _)| doc_id == row)
        .and_then(|(_, target)| target.as_ref())
        .is_some_and(|(owner, same_plugin)| {
            *same_plugin
                && ctx.caller_scope.authorizes(
                    &owner.session_id,
                    &owner.node_did,
                    owner.requester_did.as_deref(),
                )
        })
}

fn admit_non_job(
    ctx: &StepContext,
    job: &StepRow,
    out: &JobStepOutput,
) -> Result<StepRow, Refusal> {
    match out {
        JobStepOutput::Result { control, .. } => control
            .iter()
            .all(|request| control_authorized(ctx, &request.row_doc_id))
            .then(|| job.clone())
            .ok_or(Refusal::PolicyDenied),
        JobStepOutput::Fail { .. } | JobStepOutput::Suspend { .. } => Ok(job.clone()),
        JobStepOutput::Effects { .. } => Err(Refusal::PolicyDenied),
    }
}

fn dynamic_mode_refusal(
    policy: &JobPolicy,
    origin: JobOrigin,
    job: &StepRow,
    out: &JobStepOutput,
) -> Option<Refusal> {
    match (origin, policy.dynamic, out) {
        (JobOrigin::Installed, _, _) => None,
        (JobOrigin::Dynamic, DynamicMode::Off, _) => Some(Refusal::PolicyDenied),
        (JobOrigin::Dynamic, DynamicMode::Check, JobStepOutput::Effects { effects }) => {
            (!fresh_of(job, &effects.spawn).is_empty() || !effects.message.is_empty())
                .then_some(Refusal::PolicyDenied)
        }
        (JobOrigin::Dynamic, _, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::job::JobEffects;

    fn ceiling(targets: &[&str]) -> JobCeiling {
        JobCeiling {
            targets: targets.iter().map(|t| (*t).to_owned()).collect(),
            max_live: 4,
            max_spawns: 10,
            max_messages_per_slot: 2,
            result_bytes: 1024,
            max_wall_secs: 60,
        }
    }

    fn pair(agent: &str) -> (String, String) {
        ("node".to_owned(), agent.to_owned())
    }

    fn scope(session: &str) -> ProcessControlScope {
        ProcessControlScope {
            request_id: "request".to_owned(),
            session_id: session.to_owned(),
            node_did: "node".to_owned(),
            requester_did: None,
        }
    }

    fn facts() -> HostFacts {
        HostFacts {
            engine_digest: "engine".to_owned(),
            plugin_ref: "ns/plugin".to_owned(),
            cwd: "/work".to_owned(),
            args_digest: "args".to_owned(),
            chain_root: "row".to_owned(),
            origin: JobOrigin::Installed,
            adopted_at: 1,
            resume_of: None,
            replayed_from: None,
            ceiling_at_pin: ceiling(&["a", "b"]),
        }
    }

    fn base_context() -> StepContext {
        StepContext {
            live: ceiling(&["a", "b"]),
            available: true,
            caller_targets: EndpointScope::All,
            job_targets: EndpointScope::All,
            policy: JobPolicy {
                dynamic: DynamicMode::Run,
                dynamic_targets: vec!["a".to_owned(), "b".to_owned()],
                trusted_packs: Vec::new(),
            },
            engine_digest: "engine".to_owned(),
            engine_provenance_operator: true,
            max_hop: Some(8),
            target_hops: vec![(pair("a"), 0), (pair("b"), 0)],
            target_ids: vec![("a".to_owned(), pair("a")), ("b".to_owned(), pair("b"))],
            live_background: 0,
            background_limit: Default::default(),
            started_by_job: false,
            cwd_allowed: Vec::new(),
            within: Vec::new(),
            script_digest: None,
            adoption_facts: facts(),
            caller_scope: scope("session"),
            control_targets: Vec::new(),
            resume_targets: Vec::new(),
            resume_facts: facts(),
            caller_node_did: None,
        }
    }

    #[test]
    fn generated_wire_targets_preserve_endpoint_and_permission_identity() {
        gents_lean_vocab::families::native_refinement_target_resolution::replay(|case| {
            let available: Vec<_> = case
                .bindings
                .iter()
                .map(|binding| binding.wire.clone())
                .collect();
            let mut context = base_context();
            context.target_ids = case
                .bindings
                .iter()
                .map(|binding| {
                    (
                        binding.wire.clone(),
                        (binding.node.clone(), binding.agent.clone()),
                    )
                })
                .collect();
            let target = (case.target.node.clone(), case.target.agent.clone());
            gents_lean_vocab::families::native_refinement_target_resolution::TargetOutput {
                guest_targets: super::super::input::guest_target_ids(&case.ids, &available),
                resolved: resolve_target(&context, &case.wire)
                    .cloned()
                    .map(|(node, agent)| {
                        gents_lean_vocab::families::native_refinement_target_resolution::Endpoint {
                            node,
                            agent,
                        }
                    }),
                permitted: ids_permit(&context, &case.ids, &target),
            }
        });
    }

    fn pin() -> JobPin {
        JobPin {
            script_id: "script".to_owned(),
            source_digest: "source".to_owned(),
            origin: JobOrigin::Installed,
            engine_digest: "engine".to_owned(),
            plugin_ref: "ns/plugin".to_owned(),
            agent_budget: 10,
            handle: "handle".to_owned(),
            cwd: "/work".to_owned(),
            adopted_at: 1,
            args_digest: "args".to_owned(),
            chain_root_doc_id: "row".to_owned(),
            resume_of: None,
            replayed_from: None,
            ceiling_at_pin: ceiling(&["a", "b"]),
        }
    }

    fn running_row(children: Vec<StepChild>) -> StepRow {
        StepRow {
            root: "row".to_owned(),
            row_doc_id: "row".to_owned(),
            caller_session: "session".to_owned(),
            caller_cwd: "/work".to_owned(),
            handle: "handle".to_owned(),
            caller_hop: 0,
            call: StepCall {
                argv: vec!["run".to_owned()],
                args: None,
                script: None,
                agent_budget: None,
            },
            root_call: None,
            resume: None,
            pin: Some(pin()),
            spent: children.len() as u32,
            children,
            observed_terminal: 0,
            consecutive_failures: 0,
            state: JobState::Running,
        }
    }

    fn spawn(slot: &str, attempt: u32, target: &str) -> JobSpawn {
        JobSpawn {
            slot: slot.to_owned(),
            attempt,
            target: target.to_owned(),
            prompt: String::new(),
            title: String::new(),
            cwd: None,
        }
    }

    fn effects(spawn: Vec<JobSpawn>) -> JobStepOutput {
        JobStepOutput::Effects {
            effects: JobEffects {
                state: None,
                pin: None,
                resume: None,
                spawn,
                message: Vec::new(),
                interrupt: Vec::new(),
                progress: None,
                writes: Vec::new(),
                scratch: Vec::new(),
            },
        }
    }

    #[test]
    fn pin_mismatch_has_its_code() {
        assert_eq!(Refusal::PinMismatch.code(), Some("plugin_job_pin_mismatch"));
    }

    /// Lean `peer_target_spawn_refused`: a target on another Node is refused
    /// at admission with the peer guidance, before any child is staged.
    #[test]
    fn spawn_target_on_a_peer_node_is_refused_with_peer_guidance() {
        let job = running_row(Vec::new());
        let out = effects(vec![spawn("s1", 0, "a")]);
        let ctx = StepContext {
            caller_node_did: Some("other-node".to_owned()),
            ..base_context()
        };
        let refusal = admit_step(&ctx, &job, &out).unwrap_err();
        assert_eq!(refusal.code(), Some("plugin_job_policy_denied"));
        assert_eq!(refusal.detail, Some(PolicyDenialDetail::PeerTarget));
        assert!(refusal.closed_row().children.is_empty());
        let local = StepContext {
            caller_node_did: Some("node".to_owned()),
            ..base_context()
        };
        assert!(admit_step(&local, &job, &out).is_ok());
    }
}
