//! The one model tests stand in for a provider with. Its behaviour is data:
//! the [`Reply`] each call answers with, played back as [`Step`]s, and a
//! [`CallRecord`] log the test reads or waits on.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use nuclei::sync::CancellationToken;
use nuclei::sync::{watch, Notify};

use crate::provider::completion::{CompletionRequest, StreamEnd};
use crate::provider::error::CompletionError;
use crate::provider::streaming::{ModelStream, RawStreamingChoice};
use crate::provider::ProviderModel;
use crate::provider_call::ProviderCall;

/// One element of a reply's stream, played in order.
pub enum Step {
    /// Yields this chunk.
    Chunk(RawStreamingChoice<StreamEnd>),
    /// Yields this error as the next item.
    Error(CompletionError),
    /// Notifies once when playback reaches it.
    Signal(Arc<Notify>),
    /// Holds playback until notified.
    Wait(Arc<Notify>),
    /// Holds playback for this long, as a provider paces its chunks.
    Delay(Duration),
    /// Yields `chunk` every `every` until `until` is cancelled, which ends
    /// the stream with no terminal response; forever without one.
    Repeat {
        chunk: RawStreamingChoice<StreamEnd>,
        every: Duration,
        until: Option<CancellationToken>,
    },
    /// Never yields again.
    Pending,
}

impl Step {
    /// A final response reporting `usage` the way a provider's
    /// `{"usage": ...}` payload reads.
    pub fn usage_end(usage: crate::provider::completion::Usage) -> Self {
        Self::Chunk(RawStreamingChoice::FinalResponse(StreamEnd {
            usage: Some(usage),
            token_usage: crate::provider::usage::observed_token_usage(&serde_json::json!(usage)),
            ..StreamEnd::default()
        }))
    }
}

/// How one provider call answers.
pub enum Reply {
    /// The call opens a stream that plays these steps.
    Stream(Vec<Step>),
    /// The call fails before a stream opens.
    Fail(CompletionError),
}

impl Reply {
    pub fn turn(chunks: Vec<RawStreamingChoice<StreamEnd>>) -> Self {
        Self::Stream(chunks.into_iter().map(Step::Chunk).collect())
    }

    /// A text message and a final response.
    pub fn text(text: impl Into<String>) -> Self {
        Self::turn(vec![
            RawStreamingChoice::Message(text.into()),
            RawStreamingChoice::FinalResponse(StreamEnd::default()),
        ])
    }

    /// A final response alone.
    pub fn end() -> Self {
        Self::turn(vec![
            RawStreamingChoice::FinalResponse(StreamEnd::default()),
        ])
    }

    pub fn provider_error(message: impl Into<String>) -> Self {
        Self::Fail(CompletionError::ProviderError(message.into()))
    }

    /// `chunks`, then a stream that never yields again.
    pub fn stalled(chunks: Vec<RawStreamingChoice<StreamEnd>>) -> Self {
        let mut steps = chunks.into_iter().map(Step::Chunk).collect::<Vec<_>>();
        steps.push(Step::Pending);
        Self::Stream(steps)
    }

    /// `chunks`, then `error` as the stream's next item.
    pub fn failing_mid_stream(
        chunks: Vec<RawStreamingChoice<StreamEnd>>,
        error: CompletionError,
    ) -> Self {
        let mut steps = chunks.into_iter().map(Step::Chunk).collect::<Vec<_>>();
        steps.push(Step::Error(error));
        Self::Stream(steps)
    }
}

impl From<Vec<RawStreamingChoice<StreamEnd>>> for Reply {
    fn from(chunks: Vec<RawStreamingChoice<StreamEnd>>) -> Self {
        Self::turn(chunks)
    }
}

/// One provider call as the provider received it.
#[derive(Clone)]
pub struct Dispatch {
    /// Its position among this provider's calls, from zero.
    pub index: usize,
    pub request: CompletionRequest,
    pub call: ProviderCall,
    /// The OpenAI wire body sent through the capture transport, when the
    /// provider captures that way.
    pub body: Option<serde_json::Value>,
}

/// A call and what its stream has done so far.
#[derive(Clone)]
pub struct CallRecord {
    pub dispatch: Dispatch,
    /// Items its stream has yielded.
    pub yielded: usize,
    /// Its stream ended or was dropped.
    pub closed: bool,
}

/// Holds each call at dispatch, before its request is sent: `entered` is
/// notified, then the call waits for `release`.
#[derive(Default)]
pub struct DispatchGate {
    pub entered: Notify,
    pub release: Notify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observed {
    Dispatch,
    Poll,
}

/// Sees each dispatch and each yielded item with the call it belongs to.
pub type Observer = Arc<dyn Fn(Observed, &ProviderCall) + Send + Sync>;

type Respond = Arc<dyn Fn(Dispatch) -> BoxFuture<'static, Reply> + Send + Sync>;

enum Capture {
    None,
    /// Claims the call's armed capture as a real transport send would.
    ClaimPending,
    /// Sends the request's OpenAI wire body for this model through the
    /// capturing transport.
    OpenAi(String),
    /// Sends the request's Claude Messages body for this model through the
    /// capturing transport.
    Claude(String),
}

struct Shared {
    queue: Mutex<VecDeque<Reply>>,
    respond: Option<Respond>,
    capture: Capture,
    gate: Option<Arc<DispatchGate>>,
    observer: Option<Observer>,
    log: Mutex<Vec<CallRecord>>,
    changed: watch::Sender<()>,
}

/// The scripted provider as the completion model the loop drives. Clones
/// share one script and one call log.
#[derive(Clone)]
pub struct ScriptedProvider {
    shared: Arc<Shared>,
}

impl fmt::Debug for ScriptedProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedProvider")
            .field("calls", &lock(&self.shared.log).len())
            .finish()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScriptedProvider {
    fn scripted(replies: VecDeque<Reply>) -> Self {
        Self {
            shared: Arc::new(Shared {
                queue: Mutex::new(replies),
                respond: None,
                capture: Capture::None,
                gate: None,
                observer: None,
                log: Mutex::new(Vec::new()),
                changed: watch::channel(()).0,
            }),
        }
    }

    fn changed(&self) {
        self.shared.changed.send_replace(());
    }

    async fn capture(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<Option<serde_json::Value>, CompletionError> {
        match &self.shared.capture {
            Capture::None => Ok(None),
            Capture::ClaimPending => {
                let _ = crate::rendered_request::scope::claim_pending(call.capture.as_ref());
                Ok(None)
            }
            Capture::OpenAi(model) => {
                let body = crate::openai_chat_wire::request_body(
                    model,
                    request,
                    None,
                    crate::openai_chat_wire::ChatDestination::Compatible,
                )
                .map_err(provider_error)?;
                captured_send(call, "/v1/chat/completions", body)
                    .await
                    .map(Some)
            }
            Capture::Claude(model) => {
                let body = crate::claude_messages_body::build_messages_body(model, request)
                    .map_err(provider_error)?;
                captured_send(call, "/v1/messages", body).await.map(Some)
            }
        }
    }
}

fn provider_error(error: impl fmt::Display) -> CompletionError {
    CompletionError::ProviderError(error.to_string())
}

async fn captured_send(
    call: &ProviderCall,
    path: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, CompletionError> {
    let inner = crate::test_support::counting_transport::CountingInner::default();
    let transport =
        crate::rendered_request::transport::RenderedRequestCapturingHttpClient::new(inner.clone());
    let outbound = crate::provider::http::Request::builder()
        .method("POST")
        .uri(format!("https://scripted-provider.invalid{path}"))
        .header("content-type", "application/json")
        .body(bytes::Bytes::from(
            serde_json::to_vec(&body).map_err(|error| provider_error(&error))?,
        ))
        .map_err(|error| provider_error(&error))?;
    crate::provider::http::Transport::send_streaming(&transport, call, outbound)
        .await
        .map_err(|error| provider_error(&error))?;
    assert_eq!(
        inner.send_count(),
        1,
        "capture must authorize the scripted provider send"
    );
    Ok(body)
}

impl ProviderModel for ScriptedProvider {
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        if let Some(observer) = &self.shared.observer {
            observer(Observed::Dispatch, call);
        }
        if let Some(gate) = &self.shared.gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        let body = self.capture(request, call).await?;
        let dispatch = {
            let mut log = lock(&self.shared.log);
            let dispatch = Dispatch {
                index: log.len(),
                request: request.clone(),
                call: call.clone(),
                body,
            };
            log.push(CallRecord {
                dispatch: dispatch.clone(),
                yielded: 0,
                closed: false,
            });
            dispatch
        };
        self.changed();
        let index = dispatch.index;
        let queued = lock(&self.shared.queue).pop_front();
        let reply = match (queued, &self.shared.respond) {
            (Some(reply), _) => reply,
            (None, Some(respond)) => respond(dispatch).await,
            (None, None) => panic!(
                "the scripted provider was called {} times, past its script",
                index + 1
            ),
        };
        let steps = match reply {
            Reply::Fail(error) => return Err(error),
            Reply::Stream(steps) => steps,
        };
        let playback = Playback {
            script: self.clone(),
            call: call.clone(),
            index,
            steps: steps.into(),
        };
        Ok(Box::pin(futures::stream::unfold(
            playback,
            |mut playback| async move {
                let item = playback.next().await?;
                Some((item, playback))
            },
        )))
    }
}

struct Playback {
    script: ScriptedProvider,
    call: ProviderCall,
    index: usize,
    steps: VecDeque<Step>,
}

impl Playback {
    async fn next(&mut self) -> Option<Result<RawStreamingChoice<StreamEnd>, CompletionError>> {
        let item = loop {
            match self.steps.pop_front()? {
                Step::Chunk(chunk) => break Ok(chunk),
                Step::Error(error) => break Err(error),
                Step::Signal(notify) => notify.notify_one(),
                Step::Wait(notify) => notify.notified().await,
                Step::Delay(delay) => nuclei::time::sleep(delay).await,
                Step::Pending => std::future::pending::<()>().await,
                Step::Repeat {
                    chunk,
                    every,
                    until,
                } => {
                    match &until {
                        Some(until) => nuclei::select! {
                            () = until.cancelled() => return None,
                            () = nuclei::time::sleep(every) => {}
                        },
                        None => nuclei::time::sleep(every).await,
                    }
                    let item = chunk.clone();
                    self.steps.push_front(Step::Repeat {
                        chunk,
                        every,
                        until,
                    });
                    break Ok(item);
                }
            }
        };
        lock(&self.script.shared.log)[self.index].yielded += 1;
        self.script.changed();
        if let Some(observer) = &self.script.shared.observer {
            observer(Observed::Poll, &self.call);
        }
        Some(item)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        lock(&self.script.shared.log)[self.index].closed = true;
        self.script.changed();
    }
}

impl ScriptedProvider {
    /// Answers its calls with `replies` in order; a call past them panics
    /// unless [`respond`](Self::respond) says otherwise.
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self::scripted(replies.into_iter().collect())
    }

    /// Answers each call with the next of `turns`.
    pub fn turns(turns: Vec<Vec<RawStreamingChoice<StreamEnd>>>) -> Self {
        Self::new(turns.into_iter().map(Reply::turn))
    }

    /// Answers its first call with `chunks`.
    pub fn turn(chunks: Vec<RawStreamingChoice<StreamEnd>>) -> Self {
        Self::turns(vec![chunks])
    }

    /// Answers every call from what it received.
    pub fn responding<F>(respond: F) -> Self
    where
        F: Fn(&Dispatch) -> Reply + Send + Sync + 'static,
    {
        Self::new([]).respond(respond)
    }

    fn configure(mut self, configure: impl FnOnce(&mut Shared)) -> Self {
        configure(
            Arc::get_mut(&mut self.shared)
                .expect("configure the scripted provider before cloning it"),
        );
        self
    }

    /// Answers each call past the scripted replies from what it received.
    pub fn respond<F>(self, respond: F) -> Self
    where
        F: Fn(&Dispatch) -> Reply + Send + Sync + 'static,
    {
        self.respond_async(move |dispatch| std::future::ready(respond(&dispatch)))
    }

    /// [`respond`](Self::respond), awaiting what each answer needs first.
    pub fn respond_async<F, Fut>(self, respond: F) -> Self
    where
        F: Fn(Dispatch) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply> + Send + 'static,
    {
        self.configure(|shared| {
            shared.respond = Some(Arc::new(move |dispatch| Box::pin(respond(dispatch))));
        })
    }

    /// Answers each call past the scripted replies with a final response
    /// alone.
    pub fn then_end(self) -> Self {
        self.respond(|_| Reply::end())
    }

    /// Claims each call's armed capture, as a real transport send would.
    pub fn claiming_capture(self) -> Self {
        self.configure(|shared| shared.capture = Capture::ClaimPending)
    }

    /// Sends each call's OpenAI wire body for `model` through the capturing
    /// transport, which makes the call's capture durable.
    pub fn capturing_openai(self, model: &str) -> Self {
        let model = model.to_owned();
        self.configure(|shared| shared.capture = Capture::OpenAi(model))
    }

    /// As [`Self::capturing_openai`], with the Claude Messages body, which is
    /// what lets later requests replay signed thinking.
    pub fn capturing_claude(self, model: &str) -> Self {
        let model = model.to_owned();
        self.configure(|shared| shared.capture = Capture::Claude(model))
    }

    pub fn gated(self, gate: Arc<DispatchGate>) -> Self {
        self.configure(|shared| shared.gate = Some(gate))
    }

    pub fn observed(self, observer: Observer) -> Self {
        self.configure(|shared| shared.observer = Some(observer))
    }

    pub fn calls(&self) -> usize {
        lock(&self.shared.log).len()
    }

    pub fn records(&self) -> Vec<CallRecord> {
        lock(&self.shared.log).clone()
    }

    pub fn requests(&self) -> Vec<CompletionRequest> {
        lock(&self.shared.log)
            .iter()
            .map(|record| record.dispatch.request.clone())
            .collect()
    }

    /// Each call's chat history as native messages.
    pub fn histories(&self) -> Vec<Vec<gents_protocol::message::Message>> {
        lock(&self.shared.log)
            .iter()
            .map(|record| record.dispatch.request.chat_history.clone())
            .collect()
    }

    /// Returns once `done` holds of the call log, checked after each call
    /// and each yielded item.
    pub async fn wait_until<F>(&self, done: F)
    where
        F: Fn(&[CallRecord]) -> bool,
    {
        let mut changed = self.shared.changed.subscribe();
        loop {
            let reached = done(&lock(&self.shared.log));
            if reached {
                return;
            }
            changed
                .changed()
                .await
                .expect("the provider holds its change sender");
        }
    }

    pub async fn wait_for_calls(&self, calls: usize) {
        self.wait_until(|log| log.len() >= calls).await;
    }
}
