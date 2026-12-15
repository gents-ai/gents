use async_trait::async_trait;
use gents_protocol::message::Message;

use crate::live_output::LiveToolOutputWriter;
use crate::tool::ToolCallEnvelope;
use crate::tool_call_lifecycle::ToolOutcome;
use crate::{HookAction, ToolCallHookAction, ToolResultHookAction};

pub type NativeCleanupCheck = std::sync::Arc<dyn Fn(Option<&ToolOutcome>) -> bool + Send + Sync>;

/// One wait's worth of foreground work: a tool call, or whatever else the
/// request only sits through. Boxed so a hook can carry a worker owner the loop
/// and the tool layer do not name.
pub type WorkerlessForeground<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ForegroundResult> + Send + 'a>>;

/// One wait's worth of hook work: a call the hook answers itself, before the
/// loop decides whether to run it.
pub type WorkerlessControl<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ToolCallHookAction> + Send + 'a>>;

/// The worker permit of the request the hook serves. A request holds a worker
/// only while it does active work, and gives it back only for a wait the runtime
/// names one (Lean `WorkerCapacity.releasesWhileWaiting`). The runtime owns the
/// permit; the loop and the tool layer only hand futures through this.
pub trait RequestWorker: Send + Sync {
    /// Records that `internal_call_id`'s call works in the request's own
    /// process, so the request keeps its worker while it runs (Lean
    /// `WorkerCapacity.inProcessCallsKeepTheWorker`).
    fn keeps_the_worker(&self, internal_call_id: &str, tool_name: &str, arguments: &str);
    /// Ends that call's work, so it no longer holds the worker.
    fn releases_the_worker(&self, internal_call_id: &str);
    /// Runs `work` with the worker given back while `tool_name`'s call with
    /// `arguments` waits on another process and no call of the request works in
    /// its own process.
    fn released_while<'a>(
        self: std::sync::Arc<Self>,
        tool_name: &'a str,
        arguments: &'a str,
        work: WorkerlessForeground<'a>,
    ) -> WorkerlessForeground<'a>;
    /// The same, for a call the hook answers before the loop runs it: a
    /// `process wait` sits through its observation inside the hook and never
    /// reaches the loop's foreground path.
    fn released_while_answering<'a>(
        self: std::sync::Arc<Self>,
        tool_name: &'a str,
        arguments: &'a str,
        work: WorkerlessControl<'a>,
    ) -> WorkerlessControl<'a>;
}

/// Runs a foreground tool call under the envelope its hook gives it: the hook's
/// cancellation encloses the call, which re-enters its admitted request scope.
pub type ForegroundCall = Box<
    dyn FnOnce(
            ToolCallEnvelope,
            Option<NativeCleanupCheck>,
        ) -> crate::tool::BoxFuture<'static, ToolOutcome>
        + Send,
>;

pub enum ForegroundResult {
    Settled(ToolOutcome),
    /// The same execution continues under the durable background owner.
    Backgrounded(String),
}

/// Ephemeral provider state; no provider error text crosses this interface.
#[derive(Clone, Debug)]
pub enum ProviderObservation {
    Attempt {
        turn: usize,
        attempt: u32,
        activity: Option<std::sync::Arc<crate::provider_activity::ProviderActivity>>,
    },
    Retrying {
        turn: usize,
        attempt: u32,
        reason: Option<RetryReason>,
    },
}

/// What the provider's refusal of the retried attempt asks a person to do,
/// when it names something no retry can settle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetryReason {
    /// The account must buy usage credits before the provider serves
    /// `model`, the model the refused attempt asked for
    /// ([`crate::error::ProviderReport::credits_required`]).
    CreditsRequired { model: String },
}

impl RetryReason {
    pub fn of(report: &crate::error::ProviderReport, model: &str) -> Option<Self> {
        report.credits_required.then(|| Self::CreditsRequired {
            model: model.to_owned(),
        })
    }
}

#[async_trait]
pub trait CanonicalSessionHook<Accepted>: SessionHook
where
    Accepted: Send,
{
    async fn adopt_accepted_tool_calls(
        &self,
        calls: Vec<(String, Accepted)>,
    ) -> Result<(), Self::Error>;
}

#[async_trait]
pub trait SessionHook: Send + Sync {
    type Error: Into<Box<dyn std::error::Error + Send + Sync>> + Send + Sync + 'static;
    fn observe_provider(&self, _observation: ProviderObservation) {}

    async fn bind_tool_surface(&self, _tools: std::sync::Arc<Vec<Box<dyn crate::tool::ToolDyn>>>) {}

    /// `context` is the envelope of the request the loop runs for, and `args`
    /// the call's arguments, whose verb decides whether it waits on a process
    /// of its own.
    async fn run_foreground_tool(
        &self,
        _name: &str,
        _internal_id: &str,
        _args: &str,
        call: ForegroundCall,
        context: &ToolCallEnvelope,
    ) -> ForegroundResult {
        ForegroundResult::Settled(call(context.clone(), None).await)
    }

    /// Bind canonical arguments and the physical parent before exposing the
    /// derived child's internal identity to dispatch hooks.
    async fn admit_tool_effect(
        &self,
        _parent_internal_id: &str,
        _ordinal: u32,
        _tool_name: &str,
        _arguments: &str,
        _context: &ToolCallEnvelope,
    ) -> Result<String, String> {
        Err("tool effects require a durable session owner".to_owned())
    }

    /// Settle the exact durable child if cancellation interrupts admission.
    async fn finish_tool_effect(
        &self,
        _internal_id: &str,
        _interruption: Option<&ToolOutcome>,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Terminalize every child `parent_internal_id` left pending or running in
    /// the foreground when it stopped with `stop`.
    async fn settle_tool_effects(
        &self,
        _parent_internal_id: &str,
        _stop: &ToolOutcome,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Only writer-acknowledged candidates may enter the provider projection.
    async fn pending_steering_inputs(
        &self,
    ) -> Result<Vec<crate::loop_stream::FoldedPrompt>, Self::Error> {
        Ok(Vec::new())
    }

    async fn finish_steering_snapshot(
        &self,
    ) -> Result<Option<crate::loop_stream::SteeringSnapshot>, Self::Error> {
        Ok(None)
    }

    /// Persist the prompt before dispatching the provider turn.
    async fn on_completion_call_with_context(
        &self,
        prompt: &Message,
        history: &[Message],
        context: Option<&Message>,
    ) -> HookAction;

    /// Persist and decide a tool call before dispatch. `context` is the
    /// envelope the call will run under.
    async fn on_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        context: &ToolCallEnvelope,
    ) -> ToolCallHookAction;

    /// Settle rejected calls from Pending with their pre-dispatch failure.
    async fn on_tool_admission_rejected(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        outcome: &ToolOutcome,
    ) -> HookAction;

    /// Persist a tool's outcome before continuing the loop.
    async fn on_tool_result(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        outcome: &ToolOutcome,
    ) -> ToolResultHookAction;

    async fn foreground_live_output_writer(&self, internal_call_id: &str) -> LiveToolOutputWriter;

    async fn session_id(&self) -> Option<String>;

    async fn register_stream_tool_call_identity(
        &self,
        internal_call_id: &str,
        result_id: &str,
        call_id: Option<&str>,
    );
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoopSessionHook;

#[async_trait]
impl SessionHook for NoopSessionHook {
    type Error = std::convert::Infallible;

    async fn on_completion_call_with_context(
        &self,
        _prompt: &Message,
        _history: &[Message],
        _context: Option<&Message>,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_call(
        &self,
        _tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        _context: &ToolCallEnvelope,
    ) -> ToolCallHookAction {
        ToolCallHookAction::Continue
    }

    async fn on_tool_admission_rejected(
        &self,
        _tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        _outcome: &ToolOutcome,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_result(
        &self,
        _tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        _outcome: &ToolOutcome,
    ) -> ToolResultHookAction {
        ToolResultHookAction::Continue
    }

    async fn foreground_live_output_writer(&self, internal_call_id: &str) -> LiveToolOutputWriter {
        crate::live_output::LiveToolOutputRegistry::default()
            .writer_for(internal_call_id.to_string())
            .await
    }

    async fn session_id(&self) -> Option<String> {
        None
    }

    async fn register_stream_tool_call_identity(
        &self,
        _internal_call_id: &str,
        _result_id: &str,
        _call_id: Option<&str>,
    ) {
    }
}

pub(crate) trait DynSessionHook: Send + Sync {
    fn observe_provider(&self, observation: ProviderObservation);

    fn bind_tool_surface<'a>(
        &'a self,
        tools: std::sync::Arc<Vec<Box<dyn crate::tool::ToolDyn>>>,
    ) -> crate::tool::BoxFuture<'a, ()>;

    fn run_foreground_tool<'a>(
        &'a self,
        name: &'a str,
        internal_id: &'a str,
        args: &'a str,
        call: ForegroundCall,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, ForegroundResult>;

    fn admit_tool_effect<'a>(
        &'a self,
        parent_internal_id: &'a str,
        ordinal: u32,
        tool_name: &'a str,
        arguments: &'a str,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, Result<String, String>>;

    fn finish_tool_effect<'a>(
        &'a self,
        internal_id: &'a str,
        interruption: Option<&'a ToolOutcome>,
    ) -> crate::tool::BoxFuture<'a, Result<(), String>>;

    fn settle_tool_effects<'a>(
        &'a self,
        parent_internal_id: &'a str,
        stop: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, Result<(), String>>;

    fn on_completion_call_with_context<'a>(
        &'a self,
        prompt: &'a Message,
        history: &'a [Message],
        context: Option<&'a Message>,
    ) -> crate::tool::BoxFuture<'a, HookAction>;

    fn on_tool_call<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, ToolCallHookAction>;

    fn on_tool_admission_rejected<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        outcome: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, HookAction>;

    fn on_tool_result<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        outcome: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, ToolResultHookAction>;

    fn foreground_live_output_writer<'a>(
        &'a self,
        internal_call_id: &'a str,
    ) -> crate::tool::BoxFuture<'a, LiveToolOutputWriter>;

    fn session_id<'a>(&'a self) -> crate::tool::BoxFuture<'a, Option<String>>;
}

impl<H> DynSessionHook for H
where
    H: SessionHook + 'static,
{
    fn observe_provider(&self, observation: ProviderObservation) {
        SessionHook::observe_provider(self, observation);
    }

    fn bind_tool_surface<'a>(
        &'a self,
        tools: std::sync::Arc<Vec<Box<dyn crate::tool::ToolDyn>>>,
    ) -> crate::tool::BoxFuture<'a, ()> {
        SessionHook::bind_tool_surface(self, tools)
    }

    fn run_foreground_tool<'a>(
        &'a self,
        name: &'a str,
        internal_id: &'a str,
        args: &'a str,
        call: ForegroundCall,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, ForegroundResult> {
        SessionHook::run_foreground_tool(self, name, internal_id, args, call, context)
    }

    fn admit_tool_effect<'a>(
        &'a self,
        parent_internal_id: &'a str,
        ordinal: u32,
        tool_name: &'a str,
        arguments: &'a str,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, Result<String, String>> {
        SessionHook::admit_tool_effect(
            self,
            parent_internal_id,
            ordinal,
            tool_name,
            arguments,
            context,
        )
    }

    fn finish_tool_effect<'a>(
        &'a self,
        internal_id: &'a str,
        interruption: Option<&'a ToolOutcome>,
    ) -> crate::tool::BoxFuture<'a, Result<(), String>> {
        SessionHook::finish_tool_effect(self, internal_id, interruption)
    }

    fn settle_tool_effects<'a>(
        &'a self,
        parent_internal_id: &'a str,
        stop: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, Result<(), String>> {
        SessionHook::settle_tool_effects(self, parent_internal_id, stop)
    }

    fn on_completion_call_with_context<'a>(
        &'a self,
        prompt: &'a Message,
        history: &'a [Message],
        context: Option<&'a Message>,
    ) -> crate::tool::BoxFuture<'a, HookAction> {
        SessionHook::on_completion_call_with_context(self, prompt, history, context)
    }

    fn on_tool_call<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        context: &'a ToolCallEnvelope,
    ) -> crate::tool::BoxFuture<'a, ToolCallHookAction> {
        SessionHook::on_tool_call(
            self,
            tool_name,
            tool_call_id,
            internal_call_id,
            args,
            context,
        )
    }

    fn on_tool_admission_rejected<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        outcome: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, HookAction> {
        SessionHook::on_tool_admission_rejected(
            self,
            tool_name,
            tool_call_id,
            internal_call_id,
            args,
            outcome,
        )
    }

    fn on_tool_result<'a>(
        &'a self,
        tool_name: &'a str,
        tool_call_id: Option<String>,
        internal_call_id: &'a str,
        args: &'a str,
        outcome: &'a ToolOutcome,
    ) -> crate::tool::BoxFuture<'a, ToolResultHookAction> {
        SessionHook::on_tool_result(
            self,
            tool_name,
            tool_call_id,
            internal_call_id,
            args,
            outcome,
        )
    }

    fn foreground_live_output_writer<'a>(
        &'a self,
        internal_call_id: &'a str,
    ) -> crate::tool::BoxFuture<'a, LiveToolOutputWriter> {
        SessionHook::foreground_live_output_writer(self, internal_call_id)
    }

    fn session_id<'a>(&'a self) -> crate::tool::BoxFuture<'a, Option<String>> {
        SessionHook::session_id(self)
    }
}
