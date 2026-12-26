use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use gents_protocol::message::Message;
use gents_protocol::plugin::{PluginExecutionReceipt, PluginExecutionVerdict};
use gents_protocol::request_input::{AttachmentFile, AttachmentKey};
use nuclei::sync::CancellationToken;
use nuclei::sync::{Mutex as AsyncMutex, Notify, Semaphore};
use serde_json::{json, Value};

use crate::live_output::{CanonicalOutputAppender, DeferredToolWrites, LiveOutputError};
use crate::loop_stream::{ReboundTools, ToolRebinding};
use crate::provider::completion::{CompletionRequest, StreamEnd};
use crate::provider::error::CompletionError;
use crate::provider::http::{self as http_client, Request, Response, StreamingResponse, Transport};
use crate::provider::streaming::{ModelStream, RawStreamingChoice, RawStreamingToolCall};
use crate::provider::ProviderModel;
use crate::provider_call::ProviderCall;
use crate::rendered_request::scope::{
    claim_pending, current_attempt_activity, test_scope, RequestCaptureScope,
};
use crate::rendered_request::transport::RenderedRequestCapturingHttpClient;
use crate::rendered_request::{
    AssemblyBuildPath, AssemblyTrace, RenderedRequestCaptureSink, RenderedRequestContext,
};
use crate::request_files::{AttachmentReadError, AttachmentSource};
use crate::session_hook::{ForegroundCall, ForegroundResult, SessionHook};
use crate::test_support::fixed_tool::FixedTool;
use crate::tool::{
    BoxFuture, Tool, ToolCallEnvelope, ToolDefinition, ToolDispatchResult, ToolDyn, ToolError,
    ToolFootprint, ToolRequestContext,
};
use crate::tool_call_lifecycle::{FailureClass, ToolOutcome};
use crate::{HookAction, ToolCallHookAction};

pub(crate) struct DropFlag(pub(crate) Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn test_capture_context() -> RenderedRequestContext {
    RenderedRequestContext {
        request_doc_id: "doc-1".to_string(),
        request_commit_cid: "bafy-request-commit".to_string(),
        request_id: "req-1".to_string(),
        node_did: "did:key:agent".to_string(),
        requester_did: "did:key:requester".to_string(),
        agent_did: "behavior".to_string(),
        session_id: "session".to_string(),
        model_name: "test-model".to_string(),
        provider_family: None,
    }
}

pub(crate) fn noop_capture_sink() -> RenderedRequestCaptureSink {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

pub(crate) fn test_capture_scope() -> Arc<RequestCaptureScope> {
    test_scope(test_capture_context(), noop_capture_sink())
}

/// The files a session stores. It counts the reads, and a file it does not
/// hold fails the test.
pub(crate) struct StoredFiles {
    pub(crate) files: Vec<AttachmentFile>,
    pub(crate) reads: AtomicUsize,
}

impl StoredFiles {
    pub(crate) fn new(files: Vec<AttachmentFile>) -> Arc<Self> {
        Arc::new(Self {
            files,
            reads: AtomicUsize::new(0),
        })
    }
}

impl AttachmentSource for StoredFiles {
    fn read<'a>(
        &'a self,
        key: &'a AttachmentKey,
        _name: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<String, AttachmentReadError>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let file = self
            .files
            .iter()
            .find(|file| file.reference().key() == *key)
            .expect("the request read a file this session does not store");
        Box::pin(std::future::ready(Ok(file.data().to_owned())))
    }
}

pub(crate) fn empty_trace() -> AssemblyTrace {
    AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, Vec::new())
}

fn simple_tool_def(
    name: &'static str,
    description: &'static str,
) -> BoxFuture<'static, ToolDefinition> {
    Box::pin(async move {
        ToolDefinition {
            name: name.to_string(),
            description: description.to_string(),
            parameters: json!({"type": "object"}),
        }
    })
}

pub(crate) struct GatedChunk {
    pub(crate) open: Arc<AtomicBool>,
    pub(crate) emitted: Arc<AtomicBool>,
}

impl futures::Stream for GatedChunk {
    type Item = Result<RawStreamingChoice<StreamEnd>, CompletionError>;

    fn poll_next(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if !self.open.load(Ordering::SeqCst) || self.emitted.swap(true, Ordering::SeqCst) {
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(Some(Ok(RawStreamingChoice::Message(
            "received partial".into(),
        ))))
    }
}

#[derive(Clone)]
pub(crate) struct GatedModel {
    pub(crate) open: Arc<AtomicBool>,
    pub(crate) emitted: Arc<AtomicBool>,
}

impl ProviderModel for GatedModel {
    async fn stream(
        &self,
        _: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let _ = crate::rendered_request::scope::claim_pending(call.capture.as_ref());
        Ok(Box::pin(GatedChunk {
            open: self.open.clone(),
            emitted: self.emitted.clone(),
        }))
    }
}

#[derive(Clone)]
pub(crate) struct OutputLimitModel {
    pub(crate) calls: Arc<AtomicUsize>,
    pub(crate) requests: Arc<Mutex<Vec<CompletionRequest>>>,
}

impl ProviderModel for OutputLimitModel {
    fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> impl Future<Output = Result<ModelStream, CompletionError>> + Send {
        let request = request.clone();
        let calls = self.calls.clone();
        let requests = self.requests.clone();
        let capture = call.capture.clone();
        async move {
            requests.lock().unwrap().push(request);
            let call = calls.fetch_add(1, Ordering::SeqCst);
            let _ = claim_pending(capture.as_ref());
            let items = if call == 0 {
                current_attempt_activity(capture.as_ref())
                    .expect("attempt activity")
                    .observe_token_limit();
                vec![
                    Ok(RawStreamingChoice::ReasoningDelta {
                        id: None,
                        reasoning: "cut off while reasoning".into(),
                    }),
                    Ok(RawStreamingChoice::FinalResponse(StreamEnd::default())),
                ]
            } else {
                vec![
                    Ok(RawStreamingChoice::Message("guided".into())),
                    Ok(RawStreamingChoice::FinalResponse(StreamEnd::default())),
                ]
            };
            Ok(futures::stream::iter(items).boxed())
        }
    }
}

pub(crate) struct PendingTool {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) dropped: Option<Arc<AtomicBool>>,
    pub(crate) observed: Option<Arc<Mutex<Option<String>>>>,
}

impl PendingTool {
    pub(crate) fn pending() -> Self {
        Self {
            name: "pending",
            description: "test tool",
            dropped: None,
            observed: None,
        }
    }
}

impl ToolDyn for PendingTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        self.name.to_string()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def(self.name, self.description)
    }

    fn call<'a>(
        &'a self,
        _: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        let marker = self.dropped.clone().map(DropFlag);
        let observed = self.observed.clone();
        Box::pin(async move {
            let _marker = marker;
            if let Some(observed) = observed {
                *observed.lock().unwrap() = context.runtime().unwrap().request_id;
            }
            std::future::pending().await
        })
    }
}

pub(crate) struct ReadEchoTool(pub(crate) Arc<AtomicUsize>);

impl ToolDyn for ReadEchoTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "echo".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("echo", "")
    }

    fn call<'a>(
        &'a self,
        _: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("done".into())
        })
    }

    fn footprint(&self, _: &str, _: &ToolCallEnvelope) -> ToolFootprint {
        ToolFootprint::Read
    }
}

#[derive(Debug, Default)]
pub(crate) struct MemoryAppender(pub(crate) Mutex<String>);

impl CanonicalOutputAppender for MemoryAppender {
    fn append<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<std::ops::Range<u64>, LiveOutputError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut source = self.0.lock().unwrap();
            let start = source.len() as u64;
            source.push_str(text);
            Ok(start..source.len() as u64)
        })
    }
}

pub(crate) struct RebindingEchoTool {
    pub(crate) rebind_at: Option<u64>,
    pub(crate) calls: Arc<AtomicU64>,
    pub(crate) staged: Arc<Mutex<Option<ReboundTools>>>,
}

impl RebindingEchoTool {
    pub(crate) fn new(rebind_at: Option<u64>) -> Self {
        Self {
            rebind_at,
            calls: Default::default(),
            staged: Default::default(),
        }
    }

    pub(crate) fn rebinding(&self) -> ToolRebinding {
        let staged = self.staged.clone();
        Arc::new(move || {
            let staged = staged.lock().unwrap().take();
            Box::pin(async move { staged })
        })
    }
}

impl ToolDyn for RebindingEchoTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "echo".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("echo", "echo")
    }

    fn call<'a>(
        &'a self,
        _: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        let turn = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.rebind_at == Some(turn) {
            *self.staged.lock().unwrap() = Some(ReboundTools {
                tools: Arc::new(vec![
                    Box::new(RebindingEchoTool {
                        rebind_at: None,
                        calls: self.calls.clone(),
                        staged: self.staged.clone(),
                    }) as Box<dyn ToolDyn>,
                    Box::new(FixedTool::new("rebound", "REBOUND")),
                ]),
                preamble: None,
                configuration_guard: None,
            });
        }
        Box::pin(async { Ok("ECHOED".into()) })
    }
}

pub(crate) struct ParallelProbeTool {
    pub(crate) calls: Arc<AtomicUsize>,
    pub(crate) pending_second: bool,
}

impl ToolDyn for ParallelProbeTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "probe".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("probe", "")
    }

    fn call<'a>(
        &'a self,
        args: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.pending_second && args.contains('1') {
                std::future::pending().await
            } else {
                Ok(args)
            }
        })
    }
}

pub(crate) struct ParallelHook {
    pub(crate) actions: Vec<&'static str>,
    pub(crate) settled: AsyncMutex<Vec<(usize, bool)>>,
    pub(crate) terminate_id: Option<usize>,
    pub(crate) cancelled_terminates: bool,
    pub(crate) cancel_token: bool,
    pub(crate) request_tokens: AsyncMutex<Vec<CancellationToken>>,
}

#[async_trait]
impl SessionHook for ParallelHook {
    type Error = std::convert::Infallible;

    async fn run_foreground_tool(
        &self,
        _: &str,
        _: &str,
        _: &str,
        call: ForegroundCall,
        context: &ToolCallEnvelope,
    ) -> ForegroundResult {
        let token = CancellationToken::new();
        if self.cancel_token {
            token.cancel();
        }
        self.request_tokens.lock().await.push(token.clone());
        let runtime = context.runtime().map(|mut runtime| {
            runtime.cancellation_token = token.clone();
            runtime
        });
        let hook = context
            .clone()
            .with_runtime(Some(runtime.unwrap_or_else(|| {
                crate::tool_call_lifecycle::runtime::CurrentToolRuntimeContext::entered(
                    None,
                    crate::tool_call_lifecycle::runtime::ToolScopeEntry {
                        identity: None,
                        deadline_at: None,
                        cancellation_token: token,
                        workspace_cwd: None,
                        live_output: None,
                        session_id: None,
                        correlation: None,
                        source_fields: Default::default(),
                        background: false,
                    },
                )
            })));
        ForegroundResult::Settled(call(hook, None).await)
    }

    async fn on_completion_call_with_context(
        &self,
        _: &Message,
        _: &[Message],
        _: Option<&Message>,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_call(
        &self,
        _: &str,
        _: Option<String>,
        id: &str,
        _: &str,
        _: &ToolCallEnvelope,
    ) -> ToolCallHookAction {
        match self.actions[id.parse::<usize>().unwrap()] {
            "skip" => ToolCallHookAction::Skip {
                reason: "skipped".into(),
            },
            "terminate" => ToolCallHookAction::Terminate {
                reason: "stopped".into(),
            },
            _ => ToolCallHookAction::Continue,
        }
    }

    async fn on_tool_admission_rejected(
        &self,
        _: &str,
        _: Option<String>,
        _: &str,
        _: &str,
        _: &ToolOutcome,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_result(
        &self,
        _: &str,
        _: Option<String>,
        id: &str,
        _: &str,
        outcome: &ToolOutcome,
    ) -> crate::ToolResultHookAction {
        let id = id.parse::<usize>().unwrap();
        self.settled
            .lock()
            .await
            .push((id, matches!(outcome, ToolOutcome::Cancelled)));
        if self.cancelled_terminates && matches!(outcome, ToolOutcome::Cancelled) {
            crate::ToolResultHookAction::Terminate {
                reason: "cancelled".into(),
            }
        } else if self.terminate_id == Some(id) {
            crate::ToolResultHookAction::Terminate {
                reason: "stopped".into(),
            }
        } else {
            crate::ToolResultHookAction::Continue
        }
    }

    async fn foreground_live_output_writer(
        &self,
        id: &str,
    ) -> crate::live_output::LiveToolOutputWriter {
        crate::live_output::LiveToolOutputRegistry::default()
            .writer_for(id.to_string())
            .await
    }

    async fn session_id(&self) -> Option<String> {
        None
    }

    async fn register_stream_tool_call_identity(&self, _: &str, _: &str, _: Option<&str>) {}
}

pub(crate) struct HeldFirstTool {
    pub(crate) entered: Arc<Notify>,
}

impl ToolDyn for HeldFirstTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "probe".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("probe", "")
    }

    fn call<'a>(
        &'a self,
        args: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            if args.contains('0') {
                self.entered.notify_one();
                std::future::pending().await
            } else {
                self.entered.notified().await;
                Ok(args)
            }
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct WireAttempt {
    pub(crate) hold_headers: bool,
    pub(crate) events: Vec<(Duration, String)>,
    pub(crate) hang: bool,
    pub(crate) finalize_delay: Duration,
}

impl std::fmt::Debug for WireAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WireAttempt")
    }
}

impl WireAttempt {
    pub(crate) fn event(mut self, after: Duration, data: Value) -> Self {
        self.events.push((after, data.to_string()));
        self
    }

    pub(crate) fn text(self, after: Duration, text: &str) -> Self {
        self.event(after, json!({"type": "text_delta", "text": text}))
    }

    pub(crate) fn stop(self, after: Duration) -> Self {
        self.event(after, json!({"type": "message_stop"}))
    }

    pub(crate) fn completes(text: &str) -> Self {
        Self::default()
            .text(Duration::ZERO, text)
            .stop(Duration::ZERO)
    }

    pub(crate) fn hangs(mut self) -> Self {
        self.hang = true;
        self
    }
}

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ScriptedWire {
    pub(crate) attempts: Arc<Mutex<VecDeque<WireAttempt>>>,
    pub(crate) sends: Arc<AtomicUsize>,
    pub(crate) dropped_bodies: Arc<AtomicUsize>,
}

impl ScriptedWire {
    pub(crate) fn new(attempts: Vec<WireAttempt>) -> Self {
        Self {
            attempts: Arc::new(Mutex::new(attempts.into())),
            ..Self::default()
        }
    }
}

impl Transport for ScriptedWire {
    fn send_streaming(
        &self,
        _call: &ProviderCall,
        _req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        self.sends.fetch_add(1, Ordering::SeqCst);
        let attempt = self
            .attempts
            .lock()
            .unwrap()
            .pop_front()
            .expect("provider called more times than scripted");
        let dropped = DropCounter(self.dropped_bodies.clone());
        async move {
            if attempt.hold_headers {
                let _dropped = dropped;
                std::future::pending::<()>().await;
                unreachable!("held headers never arrive");
            }
            let hang = attempt.hang;
            let body = async_stream::stream! {
                let _dropped = dropped;
                for (after, data) in attempt.events {
                    nuclei::time::sleep(after).await;
                    yield Ok::<Bytes, http_client::Error>(Bytes::from(format!("data: {data}\n\n")));
                }
                if hang {
                    std::future::pending::<()>().await;
                }
            };
            let body: crate::provider::http::BoxedStream = Box::pin(body);
            Ok(Response::builder().status(200).body(body)?)
        }
    }
}

#[derive(Clone)]
pub(crate) struct WireModel {
    client: RenderedRequestCapturingHttpClient<ScriptedWire>,
    finalize_delays: Arc<Mutex<VecDeque<Duration>>>,
}

impl WireModel {
    pub(crate) fn new(wire: &ScriptedWire, attempts: &[WireAttempt]) -> Self {
        Self {
            client: RenderedRequestCapturingHttpClient::new(wire.clone()),
            finalize_delays: Arc::new(Mutex::new(
                attempts
                    .iter()
                    .map(|attempt| attempt.finalize_delay)
                    .collect(),
            )),
        }
    }
}

impl ProviderModel for WireModel {
    async fn stream(
        &self,
        _request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let finalize_delay = self
            .finalize_delays
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        let body = json!({
            "model": "wire-model",
            "stream": true,
            "messages": [{"role": "user", "content": "hello"}],
        });
        let request = Request::builder()
            .method("POST")
            .uri("https://provider.test/v1/messages")
            .body(Bytes::from(body.to_string()))
            .expect("request");
        let response = Transport::send_streaming(&self.client, call, request).await?;
        let mut body = response.into_body();
        let items = async_stream::stream! {
            let mut buffer = Vec::new();
            while let Some(chunk) = body.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        yield Err(CompletionError::HttpError(error));
                        return;
                    }
                };
                buffer.extend_from_slice(&chunk);
                while let Some(end) = buffer.windows(2).position(|window| window == b"\n\n") {
                    let event: Vec<u8> = buffer.drain(..end + 2).collect();
                    let data = std::str::from_utf8(&event).unwrap().trim();
                    let value: Value =
                        serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
                    match value["type"].as_str() {
                        Some("text_delta") => yield Ok(RawStreamingChoice::Message(
                            value["text"].as_str().unwrap().to_string(),
                        )),
                        Some("tool_use") => yield Ok(RawStreamingChoice::ToolCall(
                            RawStreamingToolCall::new(
                                "call_1".into(),
                                "echo".into(),
                                json!({"text": "hi"}),
                            )
                            .with_internal_call_id("call_1".into())
                            .with_call_id("call_1".into()),
                        )),
                        Some("message_stop") => {
                            nuclei::time::sleep(finalize_delay).await;
                            yield Ok(RawStreamingChoice::FinalResponse(StreamEnd::default()));
                        }
                        _ => {}
                    }
                }
            }
        };
        Ok(Box::pin(items))
    }
}

pub(crate) type EffectBatchEvents = Arc<Mutex<Vec<String>>>;

pub(crate) struct EffectBatchProbe(pub(crate) EffectBatchEvents);

impl ToolDyn for EffectBatchProbe {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "probe".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("probe", "")
    }

    fn footprint(&self, args: &str, _: &ToolCallEnvelope) -> ToolFootprint {
        if serde_json::from_str::<Value>(args).unwrap()["write"] == true {
            ToolFootprint::Barrier
        } else {
            ToolFootprint::Read
        }
    }

    fn call<'a>(
        &'a self,
        args: String,
        _: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let args: Value = serde_json::from_str(&args).unwrap();
            let id = args["id"].as_u64().unwrap();
            self.0.lock().unwrap().push(format!("start:{id}"));
            nuclei::time::sleep(Duration::from_millis(args["ms"].as_u64().unwrap_or(1000))).await;
            self.0.lock().unwrap().push(format!("end:{id}"));
            Ok(id.to_string())
        })
    }
}

pub(crate) struct NestedEffectProbe(pub(crate) EffectBatchEvents);

impl ToolDyn for NestedEffectProbe {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "nest".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("nest", "")
    }

    fn call<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let args: Value = serde_json::from_str(&args).unwrap();
            let depth = args["depth"].as_u64().unwrap() as u32;
            let swallow = args["swallow_fatal"].as_bool().unwrap_or(false);
            let Some(dispatcher) = context.effects() else {
                self.0.lock().unwrap().push(format!("leaf:{depth}"));
                return Ok(format!("leaf:{depth}"));
            };
            self.0.lock().unwrap().push(format!("enter:{depth}"));
            let next = json!({"depth": depth + 1, "swallow_fatal": swallow}).to_string();
            match dispatcher.call(context, depth + 1, "nest", &next).await {
                Ok(outcome) => Ok(format!("node:{depth}->{}", outcome.model_facing_text())),
                Err(error) if swallow => {
                    self.0.lock().unwrap().push(format!("swallowed:{depth}"));
                    Ok(format!("swallowed:{depth}:{error:?}"))
                }
                Err(error) => Err(ToolError::ReportedFailure {
                    class: FailureClass::ToolReturnedError,
                    text: format!("{error:?}"),
                }),
            }
        })
    }
}

pub(crate) struct EffectBatchHook {
    pub(crate) events: EffectBatchEvents,
    pub(crate) approval: Semaphore,
    pub(crate) block: bool,
    pub(crate) terminate: Option<u32>,
    pub(crate) terminate_result: Option<u32>,
    pub(crate) replace_result: Option<(u32, ToolOutcome)>,
    pub(crate) skip: Option<u32>,
    pub(crate) fail_reservation: Option<u32>,
    pub(crate) fail_finish: Option<u32>,
}

impl Default for EffectBatchHook {
    fn default() -> Self {
        Self {
            events: Default::default(),
            approval: Semaphore::new(0),
            block: false,
            terminate: None,
            terminate_result: None,
            replace_result: None,
            skip: None,
            fail_reservation: None,
            fail_finish: None,
        }
    }
}

#[async_trait]
impl SessionHook for EffectBatchHook {
    type Error = std::convert::Infallible;

    async fn admit_tool_effect(
        &self,
        _: &str,
        ordinal: u32,
        _: &str,
        _: &str,
        _: &ToolCallEnvelope,
    ) -> Result<String, String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("reserve:{ordinal}"));
        if self.fail_reservation == Some(ordinal) {
            return Err(format!("reservation {ordinal} unavailable"));
        }
        Ok(ordinal.to_string())
    }

    async fn on_completion_call_with_context(
        &self,
        _: &Message,
        _: &[Message],
        _: Option<&Message>,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_call(
        &self,
        _: &str,
        _: Option<String>,
        id: &str,
        _: &str,
        _: &ToolCallEnvelope,
    ) -> ToolCallHookAction {
        self.events.lock().unwrap().push(format!("ask:{id}"));
        if self.block {
            self.approval.acquire().await.unwrap().forget();
        }
        self.events.lock().unwrap().push(format!("approved:{id}"));
        let id: u32 = id.parse().unwrap();
        if self.terminate == Some(id) {
            ToolCallHookAction::Terminate {
                reason: "approval terminated".into(),
            }
        } else if self.skip == Some(id) {
            ToolCallHookAction::Skip {
                reason: "denied".into(),
            }
        } else {
            ToolCallHookAction::Continue
        }
    }

    async fn on_tool_admission_rejected(
        &self,
        _: &str,
        _: Option<String>,
        _: &str,
        _: &str,
        _: &ToolOutcome,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_result(
        &self,
        _: &str,
        _: Option<String>,
        id: &str,
        _: &str,
        _: &ToolOutcome,
    ) -> crate::ToolResultHookAction {
        self.events.lock().unwrap().push(format!("result:{id}"));
        if self.terminate_result == id.parse().ok() {
            crate::ToolResultHookAction::Terminate {
                reason: "settlement failed".into(),
            }
        } else if let Some((target, replacement)) = &self.replace_result {
            if id.parse().ok() == Some(*target) {
                crate::ToolResultHookAction::replace_outcome(replacement.clone())
            } else {
                crate::ToolResultHookAction::Continue
            }
        } else {
            crate::ToolResultHookAction::Continue
        }
    }

    async fn settle_tool_effects(
        &self,
        parent_internal_id: &str,
        _: &ToolOutcome,
    ) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("settle:{parent_internal_id}"));
        Ok(())
    }

    async fn finish_tool_effect(
        &self,
        id: &str,
        interruption: Option<&ToolOutcome>,
    ) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("finish:{id}:{}", interruption.is_some()));
        if id.parse().ok() == self.fail_finish {
            return Err("finish failed".into());
        }
        Ok(())
    }

    async fn foreground_live_output_writer(
        &self,
        id: &str,
    ) -> crate::live_output::LiveToolOutputWriter {
        crate::live_output::LiveToolOutputRegistry::default()
            .writer_for(id)
            .await
    }

    async fn session_id(&self) -> Option<String> {
        None
    }

    async fn register_stream_tool_call_identity(&self, _: &str, _: &str, _: Option<&str>) {}
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArgumentFixture {
    pub(crate) text: String,
    pub(crate) mode: Option<ArgumentMode>,
}

#[derive(Debug, serde::Deserialize)]
pub(crate) enum ArgumentMode {
    Normal,
}

pub(crate) struct ParseOnlyTool;

impl Tool for ParseOnlyTool {
    const NAME: &'static str = "parse";
    type Error = ToolError;
    type Args = ArgumentFixture;
    type Output = String;

    async fn definition(&self, _: String) -> ToolDefinition {
        ToolDefinition {
            name: "parse".into(),
            description: String::new(),
            parameters: json!({"type":"object"}),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<String, Self::Error> {
        panic!(
            "invalid arguments must never execute; parsed text {:?} in mode {:?}",
            args.text, args.mode
        )
    }
}

#[derive(Default)]
pub(crate) struct EffectHook {
    pub(crate) invoked: AtomicBool,
    pub(crate) rejected: AtomicBool,
    pub(crate) yield_before: bool,
    pub(crate) cleanup_fails: bool,
    pub(crate) cleaned: AtomicBool,
    pub(crate) parent_settled: AtomicBool,
    pub(crate) terminate_before: bool,
}

#[async_trait]
impl SessionHook for EffectHook {
    type Error = std::convert::Infallible;

    async fn admit_tool_effect(
        &self,
        _: &str,
        _: u32,
        _: &str,
        _: &str,
        _: &ToolCallEnvelope,
    ) -> Result<String, String> {
        Ok("derived-call".into())
    }

    async fn finish_tool_effect(
        &self,
        _: &str,
        interruption: Option<&ToolOutcome>,
    ) -> Result<(), String> {
        if interruption.is_some() {
            self.cleaned.store(true, Ordering::SeqCst);
            if self.cleanup_fails {
                return Err("durable cleanup unavailable".into());
            }
        }
        Ok(())
    }

    async fn on_completion_call_with_context(
        &self,
        _: &Message,
        _: &[Message],
        _: Option<&Message>,
    ) -> HookAction {
        HookAction::Continue
    }

    async fn on_tool_call(
        &self,
        _: &str,
        _: Option<String>,
        _: &str,
        _: &str,
        _: &ToolCallEnvelope,
    ) -> ToolCallHookAction {
        self.invoked.store(true, Ordering::SeqCst);
        if self.terminate_before {
            return ToolCallHookAction::Terminate {
                reason: "child hook terminated".into(),
            };
        }
        if self.yield_before {
            nuclei::task::yield_now().await;
        }
        ToolCallHookAction::Skip {
            reason: "specialized side effect".into(),
        }
    }

    async fn on_tool_admission_rejected(
        &self,
        _: &str,
        _: Option<String>,
        _: &str,
        _: &str,
        _: &ToolOutcome,
    ) -> HookAction {
        self.rejected.store(true, Ordering::SeqCst);
        HookAction::Continue
    }

    async fn on_tool_result(
        &self,
        _: &str,
        _: Option<String>,
        internal_id: &str,
        _: &str,
        _: &ToolOutcome,
    ) -> crate::ToolResultHookAction {
        if internal_id == "parent" {
            self.parent_settled.store(true, Ordering::SeqCst);
        }
        crate::ToolResultHookAction::Continue
    }

    async fn foreground_live_output_writer(
        &self,
        id: &str,
    ) -> crate::live_output::LiveToolOutputWriter {
        crate::live_output::LiveToolOutputRegistry::default()
            .writer_for(id)
            .await
    }

    async fn session_id(&self) -> Option<String> {
        None
    }

    async fn register_stream_tool_call_identity(&self, _: &str, _: &str, _: Option<&str>) {}
}

pub(crate) struct ReadyAfterWallDeadline {
    pub(crate) deadline_at: DateTime<Utc>,
    pub(crate) called: Arc<AtomicBool>,
    pub(crate) fails: bool,
}

impl ToolDyn for ReadyAfterWallDeadline {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "ready_after_wall_deadline".into()
    }

    fn definition<'a>(&'a self, _prompt: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def(
            "ready_after_wall_deadline",
            "wall-clock deadline regression",
        )
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the tool must become ready past the wall deadline within one poll"
    )]
    fn call<'a>(
        &'a self,
        _args: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            self.called.store(true, Ordering::SeqCst);
            let remaining = (self.deadline_at - Utc::now()).to_std().unwrap_or_default();
            std::thread::sleep(remaining + Duration::from_millis(10));
            if self.fails {
                Err(ToolError::ReportedFailure {
                    class: FailureClass::ToolReturnedError,
                    text: "tool failed".into(),
                })
            } else {
                Ok("late success".into())
            }
        })
    }
}

pub(crate) struct AdmissionGateTool {
    pub(crate) name: &'static str,
    pub(crate) admitted: bool,
}

impl ToolDyn for AdmissionGateTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        self.name.into()
    }

    fn definition<'a>(&'a self, _prompt: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def(self.name, "")
    }

    fn call<'a>(
        &'a self,
        _args: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async { Ok(String::new()) })
    }

    fn admit(&self, _args: &str, _context: &ToolCallEnvelope) -> Result<(), ToolError> {
        if self.admitted {
            Ok(())
        } else {
            Err(ToolError::ReportedFailure {
                class: FailureClass::PolicyDenied,
                text: "refused by the tool's own admission".into(),
            })
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("strict tool error")]
pub(crate) struct StrictToolError;

#[derive(serde::Deserialize)]
pub(crate) struct StrictArgs {
    pub(crate) text: String,
}

pub(crate) struct StrictArgsTool {
    pub(crate) calls: Arc<AtomicUsize>,
}

impl Tool for StrictArgsTool {
    const NAME: &'static str = "strict";
    type Error = StrictToolError;
    type Args = StrictArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!("ran with {}", args.text))
    }
}

pub(crate) struct ReceiptTool(pub(crate) AtomicUsize);

impl Tool for ReceiptTool {
    const NAME: &'static str = "receipt_test";
    type Args = bool;
    type Output = String;
    type Error = std::io::Error;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: String::new(),
            parameters: json!({"type": "boolean"}),
        }
    }

    async fn call(
        &self,
        succeed: bool,
        _context: &ToolCallEnvelope,
    ) -> Result<String, Self::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        if succeed {
            Ok("visible output".into())
        } else {
            Err(std::io::Error::other("failed operation"))
        }
    }

    fn deferred_writes(&self, _output: &String) -> Option<DeferredToolWrites> {
        Some(DeferredToolWrites::new(17_u64))
    }
}

pub(crate) struct RequestProbe;

impl Tool for RequestProbe {
    const NAME: &'static str = "request_probe";
    type Args = bool;
    type Output = String;
    type Error = std::io::Error;

    async fn definition(&self, _: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: String::new(),
            parameters: json!({}),
        }
    }

    async fn call(&self, _: bool, _context: &ToolCallEnvelope) -> Result<String, Self::Error> {
        Err(std::io::Error::other("request required"))
    }

    async fn call_with_request(
        &self,
        _: bool,
        _context: &ToolCallEnvelope,
        request: &ToolRequestContext,
    ) -> Result<String, Self::Error> {
        Ok(format!(
            "{}:{}",
            request.request_doc_id,
            request.admitted_client.as_ref().unwrap().signer_did
        ))
    }
}

pub(crate) fn plugin_receipt() -> PluginExecutionReceipt {
    PluginExecutionReceipt {
        coordinate: "fixture@1".into(),
        artifact_digest: "artifact".into(),
        input_digest: "input".into(),
        output_digest: None,
        authority: None,
        limits: None,
        verdict: PluginExecutionVerdict::Failed,
    }
}

pub(crate) struct LifecycleReceiptTool {
    pub(crate) delay: bool,
    pub(crate) forge_text: bool,
}

impl ToolDyn for LifecycleReceiptTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        "receipt".into()
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        simple_tool_def("receipt", "fixture")
    }

    fn call<'a>(
        &'a self,
        _: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async { Ok(serde_json::to_string(&plugin_receipt()).unwrap()) })
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the tool must become ready past the deadline within one poll"
    )]
    fn call_with_receipt<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        Box::pin(async move {
            if self.delay {
                std::thread::sleep(Duration::from_millis(30));
            }
            ToolDispatchResult {
                result: self.call(args, context).await,
                plugin_receipt: (!self.forge_text).then(plugin_receipt),
                deferred_writes: None,
            }
        })
    }
}

#[derive(Default)]
pub(crate) struct StreamProcessorLifecycleDouble;

#[async_trait]
impl crate::request_lifecycle::RequestLifecycleControl for StreamProcessorLifecycleDouble {
    type Error = std::io::Error;

    async fn validate_owned_execution(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn record_end_reason(&mut self, _end_reason: Option<&'static str>) {}
}

#[derive(Default)]
pub(crate) struct StreamProcessorWriterDouble;

impl crate::stream_writer::StreamWriter for StreamProcessorWriterDouble {
    type Error = std::io::Error;

    fn write_tokens(
        &self,
        _doc_id: &str,
        _tokens: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(false))
    }

    fn write_reasoning(
        &self,
        _doc_id: &str,
        _reasoning: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(false))
    }

    fn flush_pending(
        &self,
        _doc_id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(false))
    }

    fn reset_tail(&self, _doc_id: &str) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(Ok(()))
    }
}

impl<L> crate::stream_writer::CanonicalStreamWriter<L> for StreamProcessorWriterDouble
where
    L: crate::request_lifecycle::RequestLifecycleControl,
{
    type AcceptedToolCall = ();

    fn publish_authored_message(
        &self,
        _lifecycle: &L,
        key: &str,
        _message: &Message,
    ) -> impl Future<Output = Result<String, Self::Error>> + Send {
        let doc_id = format!("authored-{key}");
        std::future::ready(Ok(doc_id))
    }

    fn start_provider_attempt(
        &self,
        _request_doc_id: &str,
        _turn: usize,
        _attempt: u32,
        _capture_scope: gents_protocol::rendered_request::CaptureScope,
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }

    fn flush_native_partial(
        &self,
        _lifecycle: &L,
        _message: &Message,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(false))
    }

    fn flush_reasoning_stop(
        &self,
        _lifecycle: &L,
        _message: &Message,
        _block_index: u32,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(false))
    }

    fn close_provider_attempt(
        &self,
        _lifecycle: &L,
        _turn: usize,
        _attempt: u32,
        _close: crate::stream_writer::ProviderAttemptClose,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(Ok(()))
    }

    fn publish_native_turn(
        &self,
        _lifecycle: &L,
        turn: usize,
        attempt: u32,
        _message: &Message,
    ) -> impl Future<
        Output = Result<
            crate::stream_writer::CanonicalPublishedTurn<Self::AcceptedToolCall>,
            Self::Error,
        >,
    > + Send {
        std::future::ready(Ok(crate::stream_writer::CanonicalPublishedTurn {
            message_doc_id: format!("msg-{turn}-{attempt}"),
            accepted_tools: Vec::new(),
            message_time: None,
        }))
    }
}

pub(crate) struct SteeringProcessorHookDouble {
    pub(crate) responses: Mutex<VecDeque<Result<Vec<crate::loop_stream::FoldedPrompt>, String>>>,
}

#[async_trait]
impl SessionHook for SteeringProcessorHookDouble {
    type Error = std::io::Error;

    async fn pending_steering_inputs(
        &self,
    ) -> Result<Vec<crate::loop_stream::FoldedPrompt>, Self::Error> {
        match self.responses.lock().unwrap().pop_front() {
            Some(Ok(inputs)) => Ok(inputs),
            Some(Err(message)) => Err(std::io::Error::other(message)),
            None => Ok(Vec::new()),
        }
    }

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
    ) -> crate::ToolResultHookAction {
        crate::ToolResultHookAction::Continue
    }

    async fn foreground_live_output_writer(
        &self,
        internal_call_id: &str,
    ) -> crate::live_output::LiveToolOutputWriter {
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

#[async_trait]
impl crate::session_hook::CanonicalSessionHook<()> for SteeringProcessorHookDouble {
    async fn adopt_accepted_tool_calls(
        &self,
        _calls: Vec<(String, ())>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}
