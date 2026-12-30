use std::future::Future;
use std::time::Duration;

use chrono::Utc;
use gents_protocol::operations::request::{
    BacklogStopInput, BacklogStopReceipt, BacklogStopRefusal, MessageSendBody, MessageSendInput,
    MessageSendRoute, ReissueDecision, ReissueKind, ReissueParent, ReissueReceipt,
    RequestInterruptInput, RequestInterruptReceipt, RequestLookup, RequestMatches,
    RequestOperationError, RequestReceipt, RequestRef, RequestReissueInput, RequestWaitInput,
};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose,
};
use gents_protocol::request_input::AttachmentFile;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
#[cfg(feature = "embedded-node")]
use gents_protocol::schemas::{
    AGENT_MESSAGE_NAME, AGENT_OUTPUT_SEGMENT_NAME, AGENT_REQUEST_NAME, AGENT_TOOL_CALL_NAME,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError, GraphqlSubscription};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
#[cfg(feature = "embedded-node")]
use gents_store::subscription_source::{subscribe_collections, ChangeSubscription};

use crate::request::lifecycle::{
    build_signed_client_request, client_request_key, held_client_request, queue_user_message_input,
    send_client_request, ClientRequestScope, ExecutionOrigin, RequestIdentity, RequestSigner,
    RequestSpec, RetryLink, TriggerLineage,
};
use crate::session::CanonicalRequestOutput;

#[cfg(test)]
mod conformance;
#[cfg(test)]
mod filed_request_tests;
mod follow;
mod read;
mod reissue;
#[cfg(test)]
mod round_trips;
mod target;

/// Lean `SessionOperations.requestLookup`.
pub fn request_lookup(found: RequestMatches) -> RequestLookup {
    match found {
        RequestMatches::None => RequestLookup::NotFound,
        RequestMatches::One => RequestLookup::Found,
        RequestMatches::Many => RequestLookup::Ambiguous,
    }
}

/// Lean `SessionOperations.reissueDecision`.
pub fn reissue_decision(
    kind: ReissueKind,
    parent: ReissueParent,
    successor_exists: bool,
    interactive: bool,
    budget_remains: bool,
    deadline_open: bool,
    latest: bool,
) -> ReissueDecision {
    if successor_exists {
        return ReissueDecision::ReturnExisting;
    }
    match (kind, parent) {
        (ReissueKind::Retry, ReissueParent::Failed) => {
            if !interactive {
                ReissueDecision::RefuseNotInteractive
            } else if !budget_remains {
                ReissueDecision::RefuseBudgetExhausted
            } else if !deadline_open {
                ReissueDecision::RefuseDeadlineClosed
            } else if !latest {
                ReissueDecision::RefuseNotLatest
            } else {
                ReissueDecision::Admit
            }
        }
        (ReissueKind::Resend, ReissueParent::StaleDead | ReissueParent::Failed) => {
            if budget_remains {
                ReissueDecision::Admit
            } else {
                ReissueDecision::RefuseBudgetExhausted
            }
        }
        _ => ReissueDecision::RefuseParentState,
    }
}

pub async fn get(
    access: &ConfigAccess,
    request: &RequestRef,
) -> Result<AgentRequestRow, RequestOperationError> {
    get_at(access, request, None).await
}

async fn get_at(
    access: &ConfigAccess,
    request: &RequestRef,
    doc_id: Option<&str>,
) -> Result<AgentRequestRow, RequestOperationError> {
    let node_did = target::required("node_did", &request.node_did)?;
    let request_id = target::required("request_id", &request.request_id)?;
    let mut rows = read::requests_by_id(
        access,
        node_did,
        request.requester_did.as_deref(),
        request_id,
        doc_id,
    )
    .await?;
    match (request_lookup(RequestMatches::of(rows.len())), rows.pop()) {
        (RequestLookup::Found, Some(row)) => Ok(row),
        (RequestLookup::Ambiguous, _) => Err(RequestOperationError::Ambiguous {
            node_did: node_did.to_owned(),
            request_id: request_id.to_owned(),
        }),
        _ => Err(RequestOperationError::NotFound {
            node_did: node_did.to_owned(),
            request_id: request_id.to_owned(),
        }),
    }
}

/// Resolves `request` through any verified `folded_into` or `replaced_by`
/// successor chain to the request row currently carrying its work.
pub async fn resolve_current(
    access: &ConfigAccess,
    request: &RequestRef,
) -> Result<Option<AgentRequestRow>, RequestOperationError> {
    let mut follower = follow::Follower::new(request);
    loop {
        match follower.step(access).await? {
            follow::Step::Successor => continue,
            follow::Step::Absent => return Ok(None),
            follow::Step::Row(row) => return Ok(Some(*row)),
        }
    }
}

pub async fn recover_send(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    route: &MessageSendRoute,
) -> Result<Option<RequestReceipt>, RequestOperationError> {
    let Some(request_id) = route
        .request_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    else {
        return Ok(None);
    };
    let Some(session_id) = route
        .session_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    else {
        return Ok(None);
    };
    let actor = target::client_actor(access, signer)?;
    let requester =
        crate::session::client_requester_scope(access, &route.node_did, session_id, &actor)
            .await
            .map_err(RequestOperationError::passthrough)?;
    recover_scoped_send(access, &route.node_did, session_id, &requester, request_id).await
}

async fn recover_scoped_send(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester: &str,
    request_id: &str,
) -> Result<Option<RequestReceipt>, RequestOperationError> {
    let held = held_client_request(
        access,
        ClientRequestScope {
            node_did,
            session_id,
            requester_did: requester,
            request_id,
        },
    )
    .await
    .map_err(|error| target::submission_error(request_id, error))?;
    match held {
        Some(held) => read::receipt(
            access,
            node_did,
            &held.session_id,
            requester,
            &held.request_id,
            None,
        )
        .await
        .map(Some),
        None => Ok(None),
    }
}

pub async fn send(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    input: MessageSendInput,
) -> Result<RequestReceipt, RequestOperationError> {
    let (route, body) = input.into_parts();
    send_with(access, signer, route, |_, _| std::future::ready(Ok(body))).await
}

pub async fn send_with<P, F>(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    route: MessageSendRoute,
    prepare: P,
) -> Result<RequestReceipt, RequestOperationError>
where
    P: FnOnce(String, String) -> F,
    F: Future<Output = Result<MessageSendBody, RequestOperationError>>,
{
    send_retaining(access, signer, route, prepare, |_| {
        std::future::ready(Ok(()))
    })
    .await
}

pub async fn send_retaining<P, F, R, RF>(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    route: MessageSendRoute,
    prepare: P,
    retain: R,
) -> Result<RequestReceipt, RequestOperationError>
where
    P: FnOnce(String, String) -> F,
    F: Future<Output = Result<MessageSendBody, RequestOperationError>>,
    R: FnOnce(AgentRequestCreate) -> RF,
    RF: Future<Output = Result<(), RequestOperationError>>,
{
    let MessageSendRoute {
        node_did,
        session_id,
        request_id,
    } = route;
    let node_did = target::required("node_did", &node_did)?.to_owned();
    let actor = target::client_actor(access, signer)?;
    let session_id = target::nonblank(session_id).unwrap_or_else(fresh_id);
    let supplied_request_id = target::nonblank(request_id);
    let request_id = supplied_request_id.clone().unwrap_or_else(fresh_id);
    /* who is asking, and whether this request is already held, do not
    depend on the message body, so they are read while it is prepared */
    let lookups = async {
        let scope = crate::session::client_session_scope(access, &node_did, &session_id, &actor)
            .await
            .map_err(RequestOperationError::passthrough)?;
        let held = if supplied_request_id.is_some() {
            recover_scoped_send(
                access,
                &node_did,
                &session_id,
                &scope.requester_did,
                &request_id,
            )
            .await?
        } else {
            None
        };
        Ok::<_, RequestOperationError>((scope, held))
    };
    let (lookups, body) = futures::join!(lookups, prepare(node_did.clone(), session_id.clone()));
    let (scope, held) = lookups?;
    let crate::session::ClientSessionScope {
        requester_did: requester,
        agent_did: session_agent,
    } = scope;
    if let Some(receipt) = held {
        return Ok(receipt);
    }
    let MessageSendBody {
        agent_did,
        content,
        input: request_input,
        delivery,
        valid_until,
    } = body?;
    if !request_input.has_authored_input(&content) {
        return Err(RequestOperationError::ContentRequired);
    }
    let (request_input, files) = request_input
        .freeze()
        .map_err(RequestOperationError::passthrough_error)?;
    let (content, request_input) =
        gents_documents::skills::content_and_input_with_prompt_selected_skill_ids(
            Some(request_input),
            content.trim(),
        );
    /* queuing the input and resolving the agent are independent reads */
    let (request_input, agent_did) = futures::join!(
        queue_user_message_input(
            access,
            &node_did,
            &session_id,
            request_input,
            delivery.resolve(),
        ),
        target::resolve_agent(
            access,
            &node_did,
            &session_id,
            session_agent,
            agent_did.as_deref(),
        ),
    );
    let request_input = request_input.map_err(target::user_message_error)?;
    let agent_did = agent_did?;
    let question_id = request_input
        .question_reply
        .as_ref()
        .map(|reply| reply.source_doc_id.clone());
    if let Some(question_id) = question_id.as_deref() {
        use crate::session::question::reply::{
            check_submit, ReplyRoute, SubmitCheck, NO_QUESTION_TO_ANSWER,
        };
        let check = check_submit(
            access,
            question_id,
            ReplyRoute {
                node_did: &node_did,
                agent_did: &agent_did,
                session_id: &session_id,
            },
            &request_input,
            &content,
        )
        .await
        .map_err(RequestOperationError::passthrough)?;
        let refused = match check {
            SubmitCheck::Admitted => None,
            SubmitCheck::Refused(reason) => Some(reason),
            SubmitCheck::NotAQuestion => Some(NO_QUESTION_TO_ANSWER.to_owned()),
        };
        if let Some(reason) = refused {
            return Err(RequestOperationError::QuestionCause {
                question_id: question_id.to_owned(),
                reason,
            });
        }
    }
    let create = build_signed_client_request(
        access,
        RequestSpec {
            input: request_input,
            valid_until: valid_until.map(rfc3339),
            trigger_lineage: TriggerLineage {
                source_doc_id: question_id,
                ..TriggerLineage::default()
            },
            retry_key: Some(client_request_key(signer.did(), &request_id)),
            retry: Some(RetryLink {
                parent_request_id: None,
                parent_request_doc_id: None,
                root_request_id: request_id.clone(),
                retry_count: 0,
            }),
            ..RequestSpec::new(
                RequestPurpose::Normal,
                RequestIdentity {
                    requester_did: Some(requester.clone()),
                    request_id: request_id.clone(),
                    node_did: node_did.clone(),
                    agent_did,
                    session_id: session_id.clone(),
                    content,
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: rfc3339(Utc::now()),
                },
                AgentRequestAdmissionRecord::client(signer.did()),
            )
        },
        RequestSigner::Identity(signer),
    )
    .await
    .map_err(RequestOperationError::passthrough)?;
    retain(create.clone()).await?;
    send_prepared(access, signer, &create, &files).await
}

pub async fn send_prepared(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    create: &AgentRequestCreate,
    files: &[AttachmentFile],
) -> Result<RequestReceipt, RequestOperationError> {
    let actor = target::client_actor(access, signer)?;
    if create.admission.signer_did != actor {
        return Err(RequestOperationError::passthrough(anyhow::anyhow!(
            "the prepared request belongs to another client"
        )));
    }
    let held = send_client_request(access, create, files)
        .await
        .map_err(|error| target::submission_error(&create.request_id, error))?;
    read::receipt(
        access,
        &create.node_did,
        &create.session_id,
        &create.requester_did,
        &held,
        Some(create),
    )
    .await
}

pub async fn reissue(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    input: RequestReissueInput,
) -> Result<ReissueReceipt, RequestOperationError> {
    let actor = target::client_actor(access, signer)?;
    let parent = get(access, &input.parent).await?;
    let node_did = input.parent.node_did.trim().to_owned();
    let parent_doc_id = target::row_field("_docID", parent.doc_id.clone())?;
    let retry_count = parent.retry_count.unwrap_or(0);
    let max_retries = crate::request::retry_budget::read_pin(access, &node_did, &parent_doc_id)
        .await
        .map_err(RequestOperationError::passthrough_error)?;
    let lineage = reissue::Lineage {
        node_did,
        parent_request_id: parent.request_id.clone(),
        root_request_id: target::nonblank(parent.retry_root_request.clone())
            .unwrap_or_else(|| parent.request_id.clone()),
        parent_doc_id,
        retry_count: retry_count + 1,
        max_retries,
    };
    let mut facts = reissue::ReissueFacts {
        class: ReissueParent::of(parent.lifecycle_state, parent.failure_reason.as_deref()),
        interactive: parent.execution_origin.as_deref()
            == Some(ExecutionOrigin::Interactive.as_str()),
        budget_remains: crate::request::retry_budget::successor_budget_remains(
            false,
            retry_count,
            max_retries,
        ),
        deadline_open: reissue::deadline_open(parent.deadline.as_deref())?,
    };
    match input.kind {
        ReissueKind::Retry => {
            reissue::retry(
                access,
                signer,
                &actor,
                &parent,
                lineage,
                &mut facts,
                input.request_id,
            )
            .await
        }
        ReissueKind::Resend => {
            reissue::resend(
                access,
                signer,
                &actor,
                &parent,
                lineage,
                &facts,
                input.request_id,
            )
            .await
        }
    }
}

fn rfc3339(at: chrono::DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn fresh_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

const WAIT_LOCAL_SUBSCRIBED_FALLBACK: Duration = Duration::from_secs(30);
const WAIT_REMOTE_SUBSCRIBED_FALLBACK: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum WaitWakeMode {
    #[cfg(feature = "embedded-node")]
    Local,
    Remote,
    Polling,
}

enum WaitWakeStream {
    #[cfg(feature = "embedded-node")]
    Local(ChangeSubscription),
    /// A node-wide scope re-runs every waiter's query on every update.
    Remote {
        subscription: GraphqlSubscription,
        request_doc_id: String,
    },
}

impl WaitWakeStream {
    fn mode(&self) -> WaitWakeMode {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(_) => WaitWakeMode::Local,
            Self::Remote { .. } => WaitWakeMode::Remote,
        }
    }
}

/// Only the waiter's own request can change its answer.
fn wait_wake_query(doc_ids: &str) -> String {
    format!(r#"subscription {{ AgentRequest(docIDs: [{doc_ids}]) {{ _docID }} }}"#)
}

fn wait_wake_scope(request_doc_id: &str) -> String {
    format!("\"{}\"", escape_graphql_string(request_doc_id))
}

fn wait_fallback_delay(
    mode: WaitWakeMode,
    fallback_poll: Duration,
    terminal_loading: bool,
) -> Duration {
    match (mode, terminal_loading) {
        #[cfg(feature = "embedded-node")]
        (WaitWakeMode::Local, _) => WAIT_LOCAL_SUBSCRIBED_FALLBACK.max(fallback_poll),
        (WaitWakeMode::Remote, true) | (WaitWakeMode::Polling, _) => fallback_poll,
        (WaitWakeMode::Remote, false) => WAIT_REMOTE_SUBSCRIBED_FALLBACK.max(fallback_poll),
    }
}

struct WaitWake<'a> {
    access: &'a ConfigAccess,
    stream: Option<WaitWakeStream>,
    unsupported: bool,
}

impl<'a> WaitWake<'a> {
    fn new(access: &'a ConfigAccess) -> Self {
        Self {
            access,
            stream: None,
            unsupported: false,
        }
    }

    /// A remote waiter without a document to name would scope the whole node.
    async fn ensure_armed(&mut self, request_doc_id: Option<&str>) {
        if self.unsupported {
            return;
        }
        #[cfg(feature = "embedded-node")]
        if let Some(node) = self.access.local_node() {
            if self.stream.is_some() {
                return;
            }
            match subscribe_collections(
                node,
                [
                    AGENT_REQUEST_NAME,
                    AGENT_MESSAGE_NAME,
                    AGENT_OUTPUT_SEGMENT_NAME,
                    AGENT_TOOL_CALL_NAME,
                ],
            ) {
                Ok(sub) => self.stream = Some(WaitWakeStream::Local(sub)),
                Err(error) => {
                    tracing::warn!(%error, "request wait falling back to polling");
                    self.unsupported = true;
                }
            }
            return;
        }
        let Some(request_doc_id) = request_doc_id else {
            return;
        };
        if let Some(WaitWakeStream::Remote {
            request_doc_id: armed,
            ..
        }) = self.stream.as_ref()
        {
            if armed == request_doc_id {
                return;
            }
        }
        // A failed re-arm must not leave the old document's stream armed.
        self.stream = None;
        self.arm_remote(request_doc_id).await;
    }

    async fn arm_remote(&mut self, request_doc_id: &str) {
        let scope = wait_wake_scope(request_doc_id);
        match self.access.subscribe(&wait_wake_query(&scope)).await {
            Ok(subscription) => {
                self.stream = Some(WaitWakeStream::Remote {
                    subscription,
                    request_doc_id: request_doc_id.to_owned(),
                });
            }
            Err(
                ConfigClientError::RemoteSubscriptionRequired | ConfigClientError::BearerRequired,
            ) => {
                self.unsupported = true;
            }
            Err(error) => {
                tracing::warn!(%error, "request wait subscription unavailable; falling back to polling");
            }
        }
    }

    async fn wait_for_change(
        &mut self,
        remaining: Duration,
        fallback_poll: Duration,
        terminal_loading: bool,
    ) {
        let mode = self
            .stream
            .as_ref()
            .map_or(WaitWakeMode::Polling, WaitWakeStream::mode);
        let fallback = wait_fallback_delay(mode, fallback_poll, terminal_loading);
        let delay = remaining.min(fallback);
        match self.stream.as_mut() {
            #[cfg(feature = "embedded-node")]
            Some(WaitWakeStream::Local(sub)) => {
                nuclei::select! {
                    _ = nuclei::time::sleep(delay) => {}
                    batch = sub.recv() => {
                        if batch.is_none() {
                            self.stream = None;
                        }
                    }
                }
            }
            Some(WaitWakeStream::Remote { subscription, .. }) => {
                let ended = nuclei::select! {
                    _ = nuclei::time::sleep(delay) => false,
                    event = subscription.recv() => match event {
                        Ok(Some(_)) => false,
                        Ok(None) => true,
                        Err(error) => {
                            tracing::warn!(%error, "request wait subscription stream ended; re-arming");
                            true
                        }
                    },
                };
                if ended {
                    self.stream = None;
                }
            }
            None => nuclei::time::sleep(delay).await,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
enum WaitRead {
    Pending,
    Terminal,
    QueryTimeout,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
enum WaitDisposition {
    Poll,
    Finish,
    Follow,
}

fn wait_disposition(observed: WaitRead, idle_budget_left: bool) -> WaitDisposition {
    match observed {
        WaitRead::Terminal => WaitDisposition::Finish,
        WaitRead::Pending | WaitRead::QueryTimeout if idle_budget_left => WaitDisposition::Poll,
        _ => WaitDisposition::Follow,
    }
}

pub async fn wait<F, Fut>(
    access: &ConfigAccess,
    input: RequestWaitInput,
    last_state: &mut Option<RequestLifecycleState>,
    mut progress: F,
) -> Result<(AgentRequestRow, CanonicalRequestOutput), RequestOperationError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<bool>>,
{
    let RequestWaitInput {
        request,
        timeout_secs,
        poll_secs,
    } = input;
    let idle_timeout = Duration::from_secs(timeout_secs);
    let poll = Duration::from_secs(poll_secs);
    let mut follower = follow::Follower::new(&request);
    let mut wake = WaitWake::new(access);
    let mut last_progress_at = nuclei::time::Instant::now();
    let mut last_marker = None;
    loop {
        wake.ensure_armed(follower.watched_doc_id()).await;
        if progress()
            .await
            .map_err(RequestOperationError::passthrough)?
        {
            last_progress_at = nuclei::time::Instant::now();
        }
        let pair = match follower.observe(access, last_state).await {
            Ok(follow::Observation::Successor) => continue,
            Ok(follow::Observation::Absent) => None,
            Ok(follow::Observation::Read(pair)) => Some(pair),
            Err(error) => {
                let observed = if gents_store::config_client::access_error(&error)
                    .is_some_and(ConfigClientError::is_query_timeout)
                {
                    WaitRead::QueryTimeout
                } else {
                    WaitRead::Unavailable
                };
                let remaining = idle_timeout.saturating_sub(last_progress_at.elapsed());
                if wait_disposition(observed, !remaining.is_zero()) != WaitDisposition::Poll {
                    return Err(error);
                }
                wake.wait_for_change(remaining, poll, true).await;
                continue;
            }
        };
        let row = pair.as_ref().map(|pair| &pair.0);
        let output = pair.as_ref().map(|pair| &pair.1);
        let marker = follow::WaitProgressMarker::of(row, output);
        if last_marker.as_ref() != Some(&marker) {
            last_marker = Some(marker);
            last_progress_at = nuclei::time::Instant::now();
        }
        let state = row.and_then(|row| row.lifecycle_state);
        let terminal = state.is_some_and(RequestLifecycleState::is_terminal);
        let observed = if terminal && !matches!(output, Some(CanonicalRequestOutput::Loading)) {
            WaitRead::Terminal
        } else {
            WaitRead::Pending
        };
        let remaining = idle_timeout.saturating_sub(last_progress_at.elapsed());
        match (wait_disposition(observed, !remaining.is_zero()), pair) {
            (WaitDisposition::Poll, _) => wake.wait_for_change(remaining, poll, terminal).await,
            (WaitDisposition::Finish, Some(pair)) => return Ok(*pair),
            _ => {
                return Err(RequestOperationError::WaitTimedOut {
                    request_id: request.request_id.clone(),
                    timeout_secs,
                    state: state
                        .map_or("absent", RequestLifecycleState::as_str)
                        .to_owned(),
                })
            }
        }
    }
}

pub fn interrupt_settled(terminal: bool, interrupted: bool) -> bool {
    terminal || interrupted
}

pub async fn interrupt(
    access: &ConfigAccess,
    input: RequestInterruptInput,
) -> Result<RequestInterruptReceipt, RequestOperationError> {
    interrupt_at(access, input, None).await
}

/// Narrow the normal scoped lookup to the physical row the operator saw.
pub async fn interrupt_at(
    access: &ConfigAccess,
    input: RequestInterruptInput,
    doc_id: Option<&str>,
) -> Result<RequestInterruptReceipt, RequestOperationError> {
    use crate::request::interrupt::{RequestInterrupt, SessionInterruptError};
    let target = get_at(access, &input.request, doc_id).await?;
    let request_doc_id = target::row_field("_docID", target.doc_id.clone())?;
    let node_did = input.request.node_did.trim().to_owned();
    let receipt = |interrupted_at, already_interrupted| RequestInterruptReceipt {
        request_id: target.request_id.clone(),
        request_doc_id: request_doc_id.clone(),
        node_did: node_did.clone(),
        interrupted_at,
        already_interrupted,
    };
    let interrupted_at = crate::request::interrupt::request_interrupted_at_by_doc_id_with_access(
        access,
        &request_doc_id,
    )
    .await
    .map_err(RequestOperationError::passthrough)?;
    if interrupt_settled(
        target
            .lifecycle_state
            .is_some_and(|state| state.is_terminal()),
        interrupted_at.is_some(),
    ) {
        return Ok(receipt(interrupted_at, true));
    }
    match crate::request::interrupt::interrupt_request_by_doc_id_with_access(
        access,
        &request_doc_id,
        &node_did,
        target.requester_did.as_deref(),
    )
    .await
    {
        Ok(RequestInterrupt::Interrupted { at, already }) => Ok(receipt(at, already)),
        Ok(RequestInterrupt::InterruptedBeforeClaim { at }) => Ok(receipt(Some(at), false)),
        Ok(RequestInterrupt::Settled) => Ok(receipt(None, true)),
        Err(SessionInterruptError::Refused(refusal)) => {
            Err(RequestOperationError::InterruptRefused {
                request_id: target.request_id.clone(),
                reason: refusal.to_string(),
            })
        }
        Err(SessionInterruptError::Store(error)) => Err(RequestOperationError::passthrough(error)),
    }
}

/// Stops up to `limit` of the selected pending automated requests. The
/// requests alone record progress, so the same call continues after a cancel,
/// a failure or a restart.
pub async fn stop_backlog(
    access: &ConfigAccess,
    input: BacklogStopInput,
) -> Result<BacklogStopReceipt, RequestOperationError> {
    use crate::request::interrupt::backlog::{self, BacklogSelection};
    let input = input.validate()?;
    let node_did = target::required("node_did", &input.node_did)?;
    let selection = BacklogSelection {
        node_did,
        trigger_id: input.trigger_id.as_deref(),
        agent_did: input.agent_did.as_deref(),
    };
    let run = backlog::stop_backlog(access, selection, input.limit)
        .await
        .map_err(RequestOperationError::passthrough)?;
    Ok(BacklogStopReceipt {
        node_did: node_did.to_owned(),
        stopped: run.stopped,
        refused: run
            .refused
            .into_iter()
            .map(|refused| BacklogStopRefusal {
                request_doc_id: refused.request_doc_id,
                reason: format!("{:#}", refused.error),
            })
            .collect(),
        more: run.more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn a_failed_receipt_read_retains_the_sent_request() {
        let home = gents_documents::test_support::SignedHome::start(
            "receipt-unavailable",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = send(
            &home.user_access,
            &home.user,
            MessageSendInput {
                node_did: home.node_did().to_owned(),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let unsigned = ConfigAccess::graphql_as(home.store.graphql_endpoint(), home.user.did());
        let error = read::receipt(
            &unsigned,
            &receipt.node_did,
            &receipt.session_id,
            home.user.did(),
            &receipt.request_id,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, RequestOperationError::ReceiptUnavailable { request_id, session_id, .. }
            if request_id == receipt.request_id && session_id == receipt.session_id)
        );
        home.store.node.shutdown().await.unwrap();
    }

    /// The accept gate spares a waiter every update outside its own document.
    #[test]
    fn a_remote_wake_only_wakes_for_the_document_it_follows() {
        let scope = wait_wake_scope("bae-cd8b7c50-0000-0000-0000-000000000001");
        let query = wait_wake_query(&scope);
        let accepted = query::subscription::subscription_doc_ids(&query, None, None)
            .expect("the pinned parser reads the wake's docIDs scope");
        assert!(
            query::subscription::subscription_accepts_doc_id(
                Some(&accepted),
                "bae-cd8b7c50-0000-0000-0000-000000000001",
            ),
            "the request's own update must wake its waiter: {query}"
        );
        assert!(
            !query::subscription::subscription_accepts_doc_id(
                Some(&accepted),
                "bae-cd8b7c50-0000-0000-0000-000000000002",
            ),
            "another request's update must not re-run this waiter's query: {query}"
        );
    }

    #[test]
    fn wait_fallback_delay_respects_remote_loading_and_poll_interval() {
        let poll = Duration::from_secs(1);
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Remote, poll, true),
            Duration::from_secs(1)
        );
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Remote, poll, false),
            Duration::from_secs(5)
        );
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Local, poll, true),
            Duration::from_secs(30)
        );
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Local, poll, false),
            Duration::from_secs(30)
        );
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Polling, poll, true),
            Duration::from_secs(1)
        );
        assert_eq!(
            wait_fallback_delay(WaitWakeMode::Remote, Duration::from_secs(10), false),
            Duration::from_secs(10)
        );
    }

    #[nuclei::test]
    async fn wait_over_remote_graphql_resolves_terminal_loading_at_poll_interval() {
        use gents_protocol::output::TerminalOutput;
        use gents_store::config_client::GraphqlEndpoint;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let signed_home = gents_documents::test_support::SignedHome::start(
            "wait-remote-terminal-loading",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let mut claimed =
            crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
                .ids("req-wait-loading", "sess-wait-loading")
                .drive(crate::test_support::Stage::Executing)
                .await;
        claimed
            .writer()
            .start_provider_attempt(
                &claimed.lifecycle.request().doc_id,
                0,
                0,
                "inference.1".parse().unwrap(),
            )
            .await;
        let expected = gents_protocol::message::Message::assistant("resolved after link");
        let published = claimed
            .writer()
            .publish_native_turn(&claimed.lifecycle, 0, 0, &expected)
            .await
            .unwrap();
        assert_eq!(
            claimed
                .lifecycle
                .terminalize_owned(
                    crate::request::lifecycle::RequestTerminalOutcome::Completed,
                    TerminalOutput::Message {
                        message_doc_id: published.message_doc_id.clone(),
                    },
                    None,
                )
                .await
                .unwrap(),
            crate::request::lifecycle::TerminalizeResult::Won,
        );
        let session_query = format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
            escape_graphql_string(&claimed.lifecycle.request().session_id),
        );
        let session_row = claimed.agent_access.execute(&session_query).await.unwrap();
        let session_doc_id = session_row["data"]["AgentSession"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        claimed
            .agent_access
            .delete_resource_relationship(
                AGENT_MESSAGE_NAME,
                &published.message_doc_id,
                "parent",
                "sessions",
                &session_doc_id,
            )
            .await
            .unwrap();

        let remote_access = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(
                signed_home.store.graphql_endpoint(),
                signed_home.user.did(),
            )
            .with_client_signing_capability(signed_home.user.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
        );
        let row = get(
            &remote_access,
            &RequestRef {
                node_did: signed_home.node_did().to_owned(),
                request_id: "req-wait-loading".to_owned(),
                requester_did: Some(signed_home.user.did().to_owned()),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            crate::session::observe_request_output(&remote_access, &row)
                .await
                .unwrap(),
            CanonicalRequestOutput::Loading
        ));

        let escaped_node = escape_graphql_string(signed_home.node_did());
        let probe_sub = remote_access
            .subscribe(&format!(
                r#"subscription {{ AgentRequest(filter: {{ node_did: {{ _eq: "{escaped_node}" }} }}) {{ _docID }} }}"#
            ))
            .await
            .unwrap();
        drop(probe_sub);

        let polls = Arc::new(AtomicUsize::new(0));
        let polls_in_cb = Arc::clone(&polls);
        let agent_access = claimed.agent_access.clone();
        let message_doc_id = published.message_doc_id.clone();
        let started = std::time::Instant::now();
        let (_row, output) = wait(
            &remote_access,
            RequestWaitInput {
                request: RequestRef {
                    node_did: signed_home.node_did().to_owned(),
                    request_id: "req-wait-loading".to_owned(),
                    requester_did: Some(signed_home.user.did().to_owned()),
                },
                timeout_secs: 15,
                poll_secs: 1,
            },
            &mut None,
            move || {
                let polls = Arc::clone(&polls_in_cb);
                let agent_access = agent_access.clone();
                let message_doc_id = message_doc_id.clone();
                let session_doc_id = session_doc_id.clone();
                async move {
                    if polls.fetch_add(1, Ordering::SeqCst) == 1 {
                        agent_access
                            .add_resource_relationship(
                                AGENT_MESSAGE_NAME,
                                &message_doc_id,
                                "parent",
                                "sessions",
                                &session_doc_id,
                            )
                            .await?;
                    }
                    Ok(false)
                }
            },
        )
        .await
        .unwrap();
        assert!(
            started.elapsed() < WAIT_REMOTE_SUBSCRIBED_FALLBACK,
            "remote wait stalled for {:?} while terminal_loading=true",
            started.elapsed()
        );
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        match output {
            CanonicalRequestOutput::TerminalMessage { message, .. } => {
                assert_eq!(message, expected);
            }
            other => panic!("expected TerminalMessage, got {other:?}"),
        }
        signed_home.store.node.shutdown().await.unwrap();
    }

    /// A backlog of other documents must not wake a waiter scoped to its own.
    #[nuclei::test]
    async fn a_remote_wake_ignores_a_backlog_of_unrelated_request_updates() {
        use gents_store::config_client::GraphqlEndpoint;

        const BACKLOG: usize = 8;
        let signed_home = gents_documents::test_support::SignedHome::start(
            "wait-remote-backlog",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let waiter = crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
            .ids("req-wait-backlog", "sess-wait-backlog")
            .drive(crate::test_support::Stage::Executing)
            .await;
        let waiter_doc_id = waiter.lifecycle.request().doc_id.clone();

        // The backlog: other pending requests on the same node and Agent.
        let mut backlog = Vec::new();
        for index in 0..BACKLOG {
            let pending =
                crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
                    .ids(
                        &format!("req-backlog-{index}"),
                        &format!("sess-backlog-{index}"),
                    )
                    .drive(crate::test_support::Stage::Executing)
                    .await;
            backlog.push(pending.doc_id.clone());
        }

        let remote_access = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(
                signed_home.store.graphql_endpoint(),
                signed_home.user.did(),
            )
            .with_client_signing_capability(signed_home.user.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
        );
        let mut wake = remote_access
            .subscribe(&wait_wake_query(&wait_wake_scope(&waiter_doc_id)))
            .await
            .expect("the pinned parser accepts the wake's docIDs scope");

        // Every backlog row changes while the waiter's own request does not.
        for doc_id in &backlog {
            waiter
                .agent_access
                .write(
                    "test.wait.backlog",
                    &format!(
                        r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ interrupt_generation: 1 }}) {{ _docID }} }}"#,
                        escape_graphql_string(doc_id),
                    ),
                )
                .await
                .expect("backlog update");
        }

        // Then the waiter's own request changes, which must wake it.
        waiter
            .agent_access
            .write(
                "test.wait.own",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ interrupt_generation: 1 }}) {{ _docID }} }}"#,
                    escape_graphql_string(&waiter_doc_id),
                ),
            )
            .await
            .expect("own update");

        let event = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, wake.recv())
            .await
            .expect("the wake must report the waiter's own update")
            .expect("subscription stream stays open")
            .expect("an update event arrives");
        assert_eq!(
            event["data"]["AgentRequest"][0]["_docID"],
            waiter_doc_id,
            "only the waiter's own document may wake it; a {BACKLOG}-request backlog re-ran its query"
        );

        signed_home.store.node.shutdown().await.unwrap();
    }

    /// A replaced wait follows the replacement document to its terminal state.
    #[nuclei::test]
    async fn a_remote_wait_follows_a_replaced_request_to_its_successor() {
        use gents_protocol::output::TerminalOutput;
        use gents_store::config_client::GraphqlEndpoint;

        let signed_home = gents_documents::test_support::SignedHome::start(
            "wait-remote-successor",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let mut successor =
            crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
                .ids("req-wait-successor", "sess-wait-successor")
                .drive(crate::test_support::Stage::Executing)
                .await;
        let successor_doc_id = successor.doc_id.clone();
        // The session runs one request at a time, so the original queues behind the successor.
        let original = crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
            .ids("req-wait-original", "sess-wait-successor")
            .drive(crate::test_support::Stage::Submitted)
            .await;
        let original_doc_id = original.doc_id.clone();
        assert_ne!(original_doc_id, successor_doc_id);

        let replacement = crate::request::lifecycle::queue::supersede_pending_mutation(
            &original_doc_id,
            signed_home.node_did(),
            Some((
                successor.lifecycle.request().request_id.as_str(),
                &successor_doc_id,
            )),
            crate::request::lifecycle::queue::REPLACED_REASON,
            None,
        )
        .expect("a pending request can be replaced");
        let superseded = original
            .agent_access
            .write("test.wait.replaced", &replacement)
            .await
            .expect("the original request is replaced by its successor");
        assert_eq!(
            gents_store::graphql::mutation_documents(&superseded, "update_AgentRequest")
                .expect("the supersede mutation reports no errors")
                .expect("the supersede mutation returns its documents")
                .len(),
            1,
            "the original request must actually be superseded"
        );

        assert_eq!(
            successor
                .lifecycle
                .terminalize_owned(
                    crate::request::lifecycle::RequestTerminalOutcome::Completed,
                    TerminalOutput::NoMessage,
                    None,
                )
                .await
                .unwrap(),
            crate::request::lifecycle::TerminalizeResult::Won,
        );

        let remote_access = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(
                signed_home.store.graphql_endpoint(),
                signed_home.user.did(),
            )
            .with_client_signing_capability(signed_home.user.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
        );
        let waited = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            wait(
                &remote_access,
                RequestWaitInput {
                    request: RequestRef {
                        node_did: signed_home.node_did().to_owned(),
                        request_id: "req-wait-original".to_owned(),
                        requester_did: Some(signed_home.user.did().to_owned()),
                    },
                    timeout_secs: gents_store::test_support::STALL_CEILING.as_secs(),
                    poll_secs: 1,
                },
                &mut None,
                || async { Ok(false) },
            ),
        )
        .await
        .expect("the wait must settle through the successor")
        .expect("the successor reaches a terminal state");
        assert_eq!(
            waited.0.doc_id.as_deref(),
            Some(successor_doc_id.as_str()),
            "the wait must end on the successor document, not the replaced one"
        );
        assert_eq!(waited.1, CanonicalRequestOutput::TerminalNoMessage);

        signed_home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn resend_recovers_expired_lease_failed_request_and_shares_idempotency_with_retry() {
        use gents_store::identity::NodeIdentity;

        let signed_home = gents_documents::test_support::SignedHome::start(
            "resend-expired-lease",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let node_did = signed_home.node_did().to_owned();
        let managed = gents_store::identity::resolve_agent_identity(
            signed_home.store.node_identity.as_ref(),
            &binding,
        )
        .unwrap();

        let session_a = "sess-expired-resend";
        let parent_a = "req-expired-parent";
        let claimed_a = crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
            .ids(parent_a, session_a)
            .content("recover this expired turn")
            .drive(crate::test_support::Stage::Executing)
            .await;
        crate::request::lifecycle::test_support::expire_observed_execution(
            &claimed_a.agent_access,
            &claimed_a.doc_id,
        )
        .await;
        let report = crate::request::lifecycle::RequestLifecycle::recover_all_with_identities(
            &signed_home.store.node,
            &node_did,
            std::slice::from_ref(&managed),
        )
        .await
        .unwrap();
        assert_eq!(report.requests_recovered, 1);

        let followup = send(
            &signed_home.user_access,
            &signed_home.user,
            MessageSendInput {
                node_did: node_did.clone(),
                session_id: Some(session_a.to_owned()),
                agent_did: Some(binding.agent_did.clone()),
                content: "continue message after lease expiry".to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(followup.session_id, session_a);

        let parent_a_ref = RequestRef {
            node_did: node_did.clone(),
            requester_did: Some(signed_home.user.did().to_owned()),
            request_id: parent_a.to_owned(),
        };
        let retry_err = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Retry,
                parent: parent_a_ref.clone(),
                request_id: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(retry_err, RequestOperationError::ReissueNotLatest { .. }),
            "retry in the original session must refuse when a newer turn exists: {retry_err}"
        );

        let resent = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Resend,
                parent: parent_a_ref.clone(),
                request_id: None,
            },
        )
        .await
        .expect("resend must recover a failed execution-lease-expired request");
        assert_ne!(resent.session_id, session_a);
        assert_eq!(resent.retry_parent_request, parent_a);
        assert_eq!(resent.retry_count, 1);

        let stored = get(
            &signed_home.user_access,
            &RequestRef {
                node_did: node_did.clone(),
                requester_did: Some(signed_home.user.did().to_owned()),
                request_id: resent.request_id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(stored.lifecycle_state, Some(RequestLifecycleState::Pending));
        assert_eq!(stored.content.as_deref(), Some("recover this expired turn"));

        let resent_again = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Resend,
                parent: parent_a_ref.clone(),
                request_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(resent_again, resent);

        let retry_after_resend = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Retry,
                parent: parent_a_ref,
                request_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(retry_after_resend, resent);

        let session_b = "sess-retry-then-resend";
        let parent_b = "req-retry-first";
        let claimed_b = crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
            .ids(parent_b, session_b)
            .content("retry before resend")
            .drive(crate::test_support::Stage::Executing)
            .await;
        crate::request::lifecycle::test_support::expire_observed_execution(
            &claimed_b.agent_access,
            &claimed_b.doc_id,
        )
        .await;
        let report_b = crate::request::lifecycle::RequestLifecycle::recover_all_with_identities(
            &signed_home.store.node,
            &node_did,
            std::slice::from_ref(&managed),
        )
        .await
        .unwrap();
        assert_eq!(report_b.requests_recovered, 1);

        let parent_b_ref = RequestRef {
            node_did: node_did.clone(),
            requester_did: Some(signed_home.user.did().to_owned()),
            request_id: parent_b.to_owned(),
        };
        let retried = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Retry,
                parent: parent_b_ref.clone(),
                request_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(retried.session_id, session_b);

        let resend_after_retry = reissue(
            &signed_home.user_access,
            &signed_home.user,
            RequestReissueInput {
                kind: ReissueKind::Resend,
                parent: parent_b_ref,
                request_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(resend_after_retry, retried);

        signed_home.store.node.shutdown().await.unwrap();
    }
}
