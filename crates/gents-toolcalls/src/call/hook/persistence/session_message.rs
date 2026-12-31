use super::*;
use anyhow::Context;
use gents_protocol::tool_names::{is_agent_new_call_str, AGENT_TOOL_NAME};
use gents_session::session::message::MessageContent;

use crate::call::lifecycle::ToolCallLifecycle;
use gents_documents::AgentToolConfig;
use gents_protocol::request_lifecycle::{SessionMessageCause, SessionMessageTarget};
use gents_protocol::row::AgentRequest;
use gents_session::session::message::{
    parse_agent_command_str_for, AgentCommand, AgentMessageArgs, AgentMessageDelivery, Plan,
    RenderedBody,
};
use gents_store::config_client::{ConfigAccess, TransactionFailure};

fn unavailable_agent_payload(tool_name: &str) -> String {
    service_unavailable_payload(tool_name, "/agent", "selected agent is unavailable", false)
}

/// An `agent message` refusal for a session_id this caller cannot reach. Models
/// often pass an agent name or Agent DID there; the refusal then names the exact
/// `agent new` call that starts that agent with the same body. A triggered run
/// is told the route its Trigger offers instead.
fn unreachable_session_payload(
    tool_name: &str,
    requested: &str,
    args: &AgentMessageArgs,
    tools: &gents_documents::AgentToolConfig,
    starter: bool,
    triggered: bool,
) -> String {
    if starter {
        return json_string(json!({
            "ok": false,
            "failure_class": "tool_not_allowed",
            "path": "/session_id",
            "message": format!("'{requested}' started you and takes no messages. End your turn with your answer: it returns there once any helpers you started have reported."),
            "retryable": false,
            "service_id": "session",
            "tool_name": tool_name
        }));
    }
    let named = tools.targets.iter().find(|target| {
        target.name.eq_ignore_ascii_case(requested) || target.agent_did == requested
    });
    let only = match tools.targets.as_slice() {
        [target] => Some(target),
        _ => None,
    };
    let start = |target: &gents_documents::AgentTargetDocument| {
        let mut options = serde_json::Map::new();
        match (&args.message, &args.task) {
            (_, Some(task)) => {
                options.insert(
                    "task".into(),
                    json!({"task_id": task.task_id, "input": task.input}),
                );
            }
            (Some(message), None) => {
                options.insert("prompt".into(), json!(message));
            }
            (None, None) => {
                options.insert("prompt".into(), json!("<PROMPT>"));
            }
        }
        json!({
            "tool": AGENT_TOOL_NAME,
            "arguments": {
                "argv": ["new", target.name],
                "options": options
            }
        })
    };
    let sessions_call = json!({
        "tool": AGENT_TOOL_NAME,
        "arguments": { "argv": ["sessions"] }
    });
    let (message, next_call) = match (named, tools.agent_new_enabled()) {
        (Some(target), true) => (
            format!(
                "'{requested}' names the agent '{}', not a session. Start it with agent new as next_call shows; that call delivers this message, so do not send it again. Use agent message with the session_id returned only for a later follow-up. If that agent is unavailable, read why with config agent get {}.",
                target.name, target.agent_did
            ),
            start(target),
        ),
        (None, true) => (
            format!(
                "no session '{requested}' is reachable. To start a new conversation, call agent with argv=[\"new\", \"<agent>\"] using one of allowed_agents; to continue one, copy its session_id from agent sessions."
            ),
            only.map(start).unwrap_or(sessions_call),
        ),
        (_, false) => (
            format!(
                "no session '{requested}' is reachable, and this agent has no agent targets, so agent new is unavailable. Copy a session_id from agent sessions, or add an AgentTarget and select it in Tools.agents.target_ids (config help agent-target)."
            ),
            sessions_call,
        ),
    };
    let message = if triggered && named.is_none() {
        format!(
            "{message} To post into it, set the Trigger's session_id_template to '{requested}'."
        )
    } else {
        message
    };
    json_string(json!({
        "ok": false,
        "failure_class": "tool_not_allowed",
        "path": "/session_id",
        "message": message,
        "next_call": next_call,
        "retryable": false,
        "service_id": "session",
        "tool_name": tool_name,
        "requested_tool_name": requested,
        "allowed_agents": tools.target_names()
    }))
}

fn native_permission_denied<E>(error: &E) -> bool
where
    E: TransactionFailure,
{
    error
        .config_client_error()
        .is_some_and(|error| error.is_permission_denied() || error.is_create_refused())
}

type SessionMessagePhase<T> = anyhow::Result<Result<T, SessionMessageRefusal>>;

struct SessionMessageRefusal {
    class: FailureClass,
    payload: String,
}

macro_rules! refuse {
    ($class:expr, $payload:expr) => {{
        let payload = $payload;
        return Ok(Err(SessionMessageRefusal {
            class: $class,
            payload,
        }));
    }};
}

impl DefraSessionHook {
    pub(super) async fn persist_session_message_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
    ) -> anyhow::Result<ToolCallHookAction> {
        let (session_id, request_id, deadline_at, _seq) =
            self.ensure_assistant_turn_sequence().await?;
        let mut lifecycle = self
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id,
                    provider_call_id: tool_call_id.as_deref(),
                    request_id: &request_id,
                    session_id: &session_id,
                    tool_name,
                    args,
                    deadline_at,
                },
                AwaitMode::Background,
            )
            .await?;
        let create = is_agent_new_call_str(tool_name, args);
        let (access, caller, tools) =
            match self.session_message_caller(&lifecycle, tool_name).await? {
                Ok(caller) => caller,
                Err(refusal) => {
                    return self
                        .refuse_session_message(&mut lifecycle, tool_name, refusal)
                        .await
                }
            };
        let decided = match self
            .session_message_target(tool_name, args, &caller, &tools, &access)
            .await?
        {
            Ok(decided) => decided,
            Err(refusal) => {
                return self
                    .refuse_session_message(&mut lifecycle, tool_name, refusal)
                    .await
            }
        };
        let (cause, plan) = match self
            .session_message_plan(&lifecycle, tool_name, create, &caller, decided)
            .await?
        {
            Ok(planned) => planned,
            Err(refusal) => {
                return self
                    .refuse_session_message(&mut lifecycle, tool_name, refusal)
                    .await
            }
        };
        match self
            .session_message_commit(&mut lifecycle, tool_name, create, cause, plan)
            .await?
        {
            Ok(action) => Ok(action),
            Err(refusal) => {
                self.refuse_session_message(&mut lifecycle, tool_name, refusal)
                    .await
            }
        }
    }

    async fn refuse_session_message(
        &self,
        lifecycle: &mut ToolCallLifecycle,
        tool_name: &str,
        refusal: SessionMessageRefusal,
    ) -> anyhow::Result<ToolCallHookAction> {
        let SessionMessageRefusal { class, payload } = refusal;
        Box::pin(lifecycle.spawn_failed(class, &payload)).await?;
        Ok(self.skip_tool_result(tool_name, payload))
    }

    async fn session_message_caller(
        &self,
        lifecycle: &ToolCallLifecycle,
        tool_name: &str,
    ) -> SessionMessagePhase<(ConfigAccess, AgentRequest, AgentToolConfig)> {
        let caller_doc_id = lifecycle
            .request_doc_id()
            .context("session-message dispatch lacks its calling request document")?
            .to_owned();
        let access = self.actor_access()?;
        let caller = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
            &access,
            &caller_doc_id,
        )
        .await?
        .context("session-message calling request disappeared")?;
        let tools = gents_session::session::message::load_caller_session_tools(
            &self.node,
            &caller.node_did,
            &caller.agent_did,
        )
        .await?;
        if !tools.enabled {
            refuse!(
                FailureClass::ServiceUnavailable,
                tool_not_allowed_payload(
                    tool_name,
                    "/",
                    tool_name,
                    "the agents tools are not enabled for this agent",
                    tools.target_names(),
                )
            );
        }
        Ok(Ok((access, caller, tools)))
    }

    async fn session_message_target(
        &self,
        tool_name: &str,
        args: &str,
        caller: &AgentRequest,
        tools: &AgentToolConfig,
        access: &ConfigAccess,
    ) -> SessionMessagePhase<(
        SessionMessageTarget,
        RenderedBody,
        Option<String>,
        AgentMessageDelivery,
    )> {
        let command = match parse_agent_command_str_for(args, tools.agent_new_enabled()) {
            Ok(command) => command,
            Err(error) => refuse!(
                FailureClass::ArgumentInvalid,
                invalid_tool_arguments_payload(tool_name, error.path, error.message)
            ),
        };
        let create = matches!(command, AgentCommand::New(_));
        let (target, body, title, delivery) = match command {
            AgentCommand::New(parsed) => {
                let agent = parsed.agent.trim().to_owned();
                let Some(target) = tools.target(&agent).cloned() else {
                    refuse!(
                        FailureClass::ArgumentInvalid,
                        tool_not_allowed_payload(
                            tool_name,
                            "/agent",
                            &agent,
                            gents_session::session::message::disallowed_agent_target_message(
                                &agent
                            ),
                            tools.target_names(),
                        )
                    );
                };
                if target.target_node_did == caller.node_did {
                    match gents_session::session::message::target_agent_exists(
                        access,
                        &target.target_node_did,
                        &target.agent_did,
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => refuse!(
                            FailureClass::ServiceUnavailable,
                            unavailable_agent_payload(tool_name)
                        ),
                        Err(error) if native_permission_denied(&error) => {
                            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "agent new target observation denied");
                            refuse!(
                                FailureClass::ServiceUnavailable,
                                unavailable_agent_payload(tool_name)
                            );
                        }
                        Err(error) => return Err(error),
                    }
                }
                (
                    gents_protocol::request_lifecycle::SessionMessageTarget {
                        node_did: target.target_node_did,
                        agent_did: target.agent_did,
                        session_id: uuid::Uuid::new_v4().to_string(),
                    },
                    (parsed.prompt, parsed.task),
                    parsed.title,
                    gents_session::session::message::AgentMessageDelivery::Queue,
                )
            }
            AgentCommand::Message(parsed) => {
                let target_session = parsed.session_id.trim().to_owned();
                if target_session == caller.session_id {
                    refuse!(
                        FailureClass::ArgumentInvalid,
                        invalid_tool_arguments_payload(
                            tool_name,
                            "/session_id",
                            "agent message cannot address the calling session itself",
                        )
                    );
                }
                let Some(target) = gents_session::session::message::resolve_send_target(
                    &self.node,
                    &caller.node_did,
                    &caller.agent_did,
                    tools,
                    &target_session,
                )
                .await?
                else {
                    let starter = gents_session::session::message::is_starter(
                        &self.node,
                        caller,
                        &target_session,
                    )
                    .await?;
                    refuse!(
                        FailureClass::ArgumentInvalid,
                        unreachable_session_payload(
                            tool_name,
                            &target_session,
                            &parsed,
                            tools,
                            starter,
                            caller.has_automated_trigger_lineage()
                        )
                    );
                };
                let delivery = parsed.delivery();
                if delivery == gents_session::session::message::AgentMessageDelivery::Interrupt {
                    if let Some(reason) = gents_session::session::message::interrupt_refusal(
                        &self.node,
                        &caller.agent_did,
                        &gents_protocol::session::SessionScope::of_request(caller),
                        &gents_session::session::message::target_scope(&caller.agent_did, &target),
                    )
                    .await?
                    {
                        refuse!(
                            FailureClass::ArgumentInvalid,
                            interrupt_refused_payload(tool_name, &target_session, &reason)
                        );
                    }
                }
                (target, (parsed.message, parsed.task), None, delivery)
            }
            _ => refuse!(
                FailureClass::ArgumentInvalid,
                invalid_tool_arguments_payload(
                    tool_name,
                    "/argv/0",
                    "session message requires agent new or agent message",
                )
            ),
        };
        let field = if create { "prompt" } else { "message" };
        let body = match gents_session::session::message::message_body(
            field,
            body.0.as_ref(),
            body.1.as_ref(),
        ) {
            Ok(body) => body,
            Err(message) => refuse!(
                FailureClass::ArgumentInvalid,
                invalid_tool_arguments_payload(tool_name, "/", message)
            ),
        };

        let rendered = match gents_session::session::message::render_body(
            &self.node,
            &caller.agent_did,
            &caller.node_did,
            &target.agent_did,
            &target.session_id,
            body,
        )
        .await?
        {
            Ok(rendered) => rendered,
            Err(message) => refuse!(
                FailureClass::ArgumentInvalid,
                invalid_tool_arguments_payload(tool_name, "/task", message)
            ),
        };
        Ok(Ok((target, rendered, title, delivery)))
    }

    async fn session_message_plan(
        &self,
        lifecycle: &ToolCallLifecycle,
        tool_name: &str,
        create: bool,
        caller: &AgentRequest,
        decided: (
            SessionMessageTarget,
            RenderedBody,
            Option<String>,
            AgentMessageDelivery,
        ),
    ) -> SessionMessagePhase<(SessionMessageCause, Plan)> {
        let (target, rendered, title, delivery) = decided;
        let caller_hop = caller.request_hop;

        let tool_call_doc_id = lifecycle
            .doc_id()
            .context("session-message dispatch lacks its physical row")?
            .to_owned();
        let cause = gents_protocol::request_lifecycle::SessionMessageCause {
            caller_node_did: caller.node_did.clone(),
            caller_agent_did: caller.agent_did.clone(),
            caller_session_id: caller.session_id.clone(),
            caller_requester_did: caller.requester_did.clone(),
            caller_request_id: caller.request_id.clone(),
            caller_request_doc_id: caller.doc_id.clone(),
            caller_hop,
            tool_call_id: lifecycle.tool_call_id().to_owned(),
            tool_call_doc_id,
            correlation: caller.caused_by_correlation.clone(),
        };
        let signer = lifecycle
            .access()?
            .managed_agent_signer()
            .context("session message requires a managed Agent signer")?;
        let mut plan = match gents_session::session::message::plan_with_delivery(
            &self.node,
            self.session_goals.as_ref(),
            &cause,
            &target,
            MessageContent {
                rendered,
                title: title.as_deref(),
            },
            delivery,
            &signer,
        )
        .await
        {
            Ok(Ok(plan)) => plan,
            Ok(Err(refusal)) => match refusal {
                gents_session::session::message::PlanRefusal::CrossRuntimeDeliveryUnsupported => {
                    refuse!(
                        FailureClass::ServiceUnavailable,
                        service_unavailable_payload(
                            tool_name,
                            if create { "/agent" } else { "/session_id" },
                            refusal.to_string(),
                            false
                        )
                    )
                }
                gents_session::session::message::PlanRefusal::SessionStopped => refuse!(
                    FailureClass::ArgumentInvalid,
                    invalid_tool_arguments_payload(tool_name, "/session_id", refusal.to_string())
                ),
                gents_session::session::message::PlanRefusal::GoalRequiresIdleSession => refuse!(
                    FailureClass::ArgumentInvalid,
                    invalid_tool_arguments_payload(tool_name, "/task", refusal.to_string())
                ),
            },
            Err(error) if create => {
                tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "agent_new target planning failed");
                if native_permission_denied(&error) {
                    refuse!(
                        FailureClass::ServiceUnavailable,
                        unavailable_agent_payload(tool_name)
                    );
                }
                refuse!(
                    FailureClass::ServiceUnavailable,
                    service_unavailable_payload(
                        tool_name,
                        "/agent",
                        "selected agent is temporarily unavailable",
                        true
                    )
                );
            }
            Err(error) => refuse!(
                FailureClass::ServiceUnavailable,
                service_unavailable_payload(
                    tool_name,
                    "/session_id",
                    format!("the target chat could not be read: {error:#}"),
                    true,
                )
            ),
        };
        if create {
            plan.sign_agent_creation(&caller.node_did, &caller.input, &signer)
                .await?;
        }
        if target.node_did == caller.node_did {
            let observation =
                gents_session::request::admission::max_request_hop(&self.node, &caller.node_did)
                    .await?;
            match (observation.admit(plan.hop()), observation.bound()) {
                (None, _) => refuse!(
                    FailureClass::ServiceUnavailable,
                    service_unavailable_payload(
                        tool_name,
                        "/session_id",
                        "this node's max_request_hop could not be read".to_owned(),
                        true,
                    )
                ),
                (Some(false), Some(max_request_hop)) => refuse!(
                    FailureClass::ArgumentInvalid,
                    hop_exceeded_payload(tool_name, plan.hop(), max_request_hop)
                ),
                _ => {}
            }
        }
        Ok(Ok((cause, plan)))
    }

    async fn session_message_commit(
        &self,
        lifecycle: &mut ToolCallLifecycle,
        tool_name: &str,
        create: bool,
        cause: SessionMessageCause,
        plan: Plan,
    ) -> SessionMessagePhase<ToolCallHookAction> {
        let receipt = match gents_session::session::message::commit(
            &self.node,
            self.session_goals.as_ref(),
            &cause,
            lifecycle,
            plan,
            !create,
        )
        .await
        {
            Ok(receipt) => gents_session::session::output_render::render(
                &receipt,
                &["status", "session_id", "request_id", "tool_call_id"],
            )?,
            Err(gents_session::session::message::CommitError::Steer(refusal)) => {
                refuse!(
                    FailureClass::ArgumentInvalid,
                    invalid_tool_arguments_payload(tool_name, "/delivery", refusal.to_string())
                );
            }
            Err(error @ gents_session::session::message::CommitError::ObservedTerminal { .. }) => {
                return Ok(Ok(ToolCallHookAction::Terminate {
                    reason: error.to_string(),
                }));
            }
            Err(error) => {
                if let gents_session::session::message::CommitError::Other(ref error) = error {
                    if let Some(BackgroundSlotRefusal::CapacityExceeded { admitted, limit }) =
                        BackgroundSlotRefusal::in_failure(error)
                    {
                        refuse!(
                            FailureClass::ServiceUnavailable,
                            background_budget_exceeded_payload(tool_name, *admitted, *limit)
                        );
                    }
                }
                if create {
                    tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "agent_new publication failed");
                    if native_permission_denied(&error) {
                        refuse!(
                            FailureClass::ServiceUnavailable,
                            unavailable_agent_payload(tool_name)
                        );
                    }
                    refuse!(
                        FailureClass::ServiceUnavailable,
                        service_unavailable_payload(
                            tool_name,
                            "/agent",
                            "selected agent is temporarily unavailable",
                            true
                        )
                    );
                }
                refuse!(
                    FailureClass::ServiceUnavailable,
                    service_unavailable_payload(
                        tool_name,
                        "/",
                        format!("the message could not be delivered: {error:#}"),
                        true,
                    )
                );
            }
        };
        Ok(Ok(self.skip_tool_result(tool_name, receipt)))
    }
}

impl DefraSessionHook {
    pub(super) async fn persist_agent_control_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
    ) -> anyhow::Result<ToolCallHookAction> {
        let (session_id, request_id, deadline_at, _seq) =
            self.ensure_assistant_turn_sequence().await?;
        let mut lifecycle = self
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id,
                    provider_call_id: tool_call_id.as_deref(),
                    request_id: &request_id,
                    session_id: &session_id,
                    tool_name,
                    args,
                    deadline_at,
                },
                AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;
        let result = self
            .agent_control_result(&lifecycle, tool_name, args)
            .await?;
        self.complete_control_tool_call(&mut lifecycle, tool_name, result)
            .await
    }

    async fn agent_control_result(
        &self,
        lifecycle: &crate::call::lifecycle::ToolCallLifecycle,
        tool_name: &str,
        args: &str,
    ) -> anyhow::Result<String> {
        let caller_doc_id = lifecycle
            .request_doc_id()
            .context("agents tool call lacks its calling request document")?
            .to_owned();
        let access = self.actor_access()?;
        let caller = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
            &access,
            &caller_doc_id,
        )
        .await?
        .context("agents tool calling request disappeared")?;
        let tools = gents_session::session::message::load_caller_session_tools(
            &self.node,
            &caller.node_did,
            &caller.agent_did,
        )
        .await?;
        if !tools.enabled {
            return Ok(tool_not_allowed_payload(
                tool_name,
                "/",
                tool_name,
                "the agents tools are not enabled for this agent",
                tools.target_names(),
            ));
        }
        let command = match parse_agent_command_str_for(args, tools.agent_new_enabled()) {
            Ok(command) => command,
            Err(error) => {
                return Ok(invalid_tool_arguments_payload(
                    tool_name,
                    error.path,
                    error.message,
                ));
            }
        };
        match command {
            AgentCommand::Help(topic) => Ok(gents_tools::native::render_agent_help(
                topic.as_deref(),
                &tools,
            )),
            AgentCommand::List(_) => Ok(json_string(
                gents_session::session::message::agent_list(&self.node, &caller, &tools).await?,
            )),
            AgentCommand::Sessions(parsed) => {
                if let Err(error) = parsed.validate() {
                    return Ok(invalid_tool_arguments_payload(
                        tool_name,
                        "/",
                        error.to_string(),
                    ));
                }
                Ok(json_string(
                    gents_session::session::message::agent_session_list(
                        &self.node, &caller, &tools, &parsed,
                    )
                    .await?,
                ))
            }
            AgentCommand::Read(mut parsed) => {
                if let Err(error) = parsed.validate() {
                    return Ok(invalid_tool_arguments_payload(
                        tool_name,
                        "/",
                        error.to_string(),
                    ));
                }
                // A request id alone resolves to its one owning session; the
                // read then runs on that exact session like a named one.
                use gents_session::session::message::ReadSession;
                match gents_session::session::message::read_session(
                    &self.node, &caller, &tools, &parsed,
                )
                .await?
                {
                    ReadSession::Session(session_id) => {
                        parsed.session_id.get_or_insert(session_id);
                    }
                    ReadSession::RequestNotReadable => {
                        return Ok(tool_not_allowed_payload(
                            tool_name,
                            "/request_id",
                            parsed.request_id().unwrap_or_default(),
                            gents_session::session::message::REQUEST_NOT_READABLE,
                            tools.target_names(),
                        ));
                    }
                    ReadSession::RequestAmbiguous => {
                        return Ok(invalid_tool_arguments_payload(
                            tool_name,
                            "/request_id",
                            gents_session::session::message::REQUEST_AMBIGUOUS,
                        ));
                    }
                }
                let requested_session = parsed.session_id.as_deref().unwrap_or_default();
                let session_id = requested_session.trim();
                if session_id == caller.session_id {
                    return Ok(invalid_tool_arguments_payload(
                        tool_name,
                        "/session_id",
                        "agent read cannot address the calling session; use sessions to inspect this conversation",
                    ));
                }
                let Some(target) = gents_session::session::message::resolve_send_target(
                    &self.node,
                    &caller.node_did,
                    &caller.agent_did,
                    &tools,
                    session_id,
                )
                .await?
                else {
                    return Ok(tool_not_allowed_payload(
                        tool_name,
                        "/session_id",
                        requested_session,
                        "session is not messageable; discover available sessions with agent sessions",
                        tools.target_names(),
                    ));
                };
                if let Err(error) = parsed.validate_target(
                    &gents_session::session::message::target_scope(&caller.agent_did, &target),
                ) {
                    return Ok(invalid_tool_arguments_payload(
                        tool_name,
                        "/cursor",
                        error.to_string(),
                    ));
                }
                Ok(json_string(
                    gents_session::session::message::agent_session_read(
                        &self.node,
                        self.session_goals.as_ref(),
                        &caller,
                        &tools,
                        &parsed,
                    )
                    .await?,
                ))
            }
            AgentCommand::Interrupt(parsed)
            | AgentCommand::Stop(parsed)
            | AgentCommand::Resume(parsed) => {
                let kind = match gents_protocol::tool_names::agent_verb_from_str(args) {
                    gents_protocol::tool_names::AgentVerb::Interrupt => "interrupt",
                    gents_protocol::tool_names::AgentVerb::Stop => "stop",
                    gents_protocol::tool_names::AgentVerb::Resume => "resume",
                    _ => unreachable!(),
                };
                let session = parsed.session_id.trim();
                let Some(target) = gents_session::session::message::resolve_send_target(
                    &self.node,
                    &caller.node_did,
                    &caller.agent_did,
                    &tools,
                    session,
                )
                .await?
                else {
                    return Ok(interrupt_refused_payload(
                        tool_name,
                        session,
                        "only the session that started this session may control it",
                    ));
                };
                let target =
                    gents_session::session::message::target_scope(&caller.agent_did, &target);
                if let Some(reason) = gents_session::session::message::interrupt_refusal(
                    &self.node,
                    &caller.agent_did,
                    &gents_protocol::session::SessionScope::of_request(&caller),
                    &target,
                )
                .await?
                {
                    return Ok(interrupt_refused_payload(tool_name, session, &reason));
                }
                if matches!(kind, "stop" | "resume") && target.node_did != caller.node_did {
                    return Ok(interrupt_refused_payload(
                        tool_name,
                        session,
                        "stop and resume currently require a session on this node; use agent message with delivery=\"interrupt\" for a remote session",
                    ));
                }
                match kind {
                    "interrupt" => {
                        let interrupted =
                            match gents_session::session::message::interrupt_session_with_access(
                                &self.node,
                                &self.actor_access()?,
                                &target,
                            )
                            .await
                            {
                                Ok(interrupted) => interrupted,
                                Err(
                                    gents_session::request::interrupt::SessionInterruptError::Refused(
                                        refusal,
                                    ),
                                ) => {
                                    return Ok(interrupt_refused_payload(
                                        tool_name,
                                        session,
                                        &refusal.to_string(),
                                    ));
                                }
                                Err(
                                    gents_session::request::interrupt::SessionInterruptError::Store(
                                        error,
                                    ),
                                ) => return Err(error),
                            };
                        Ok(json_string(json!({
                            "ok": true,
                            "session_id": session,
                            "status": if interrupted.is_some() { "interrupting" } else { "idle" },
                            "request_id": interrupted
                        })))
                    }
                    "stop" => {
                        let receipt = gents_session::operations::session::stop(
                            &self.node,
                            &self.actor_access()?,
                            &session_ref(&target),
                        )
                        .await?;
                        Ok(json_string(json!({"ok": true, "session_id": session,
                            "status": receipt.status,
                            "interrupted_request_id": receipt.interrupted_request_id,
                            "drained_request_ids": receipt.drained_request_ids,
                            "next": "call agent with argv=[\"read\", session_id] and options={\"view\":\"status\"} to observe request and tool settlement"})))
                    }
                    "resume" => {
                        let Some(job_driver) = self.job_driver.clone() else {
                            anyhow::bail!("agent resume cannot verify plugin execution settlement because the runtime job owner is unavailable; retry after runtime recovery")
                        };
                        gents_session::operations::session::resume(
                            &self.node,
                            &self.actor_access()?,
                            &session_ref(&target),
                            std::sync::Arc::new(
                                crate::call::hook::background_executions::RuntimeExecutionWitness {
                                    background_executions: self.background_executions.clone(),
                                    job_driver,
                                },
                            ),
                        )
                        .await?;
                        Ok(json_string(
                            json!({"ok": true, "session_id": session, "status": "resumed"}),
                        ))
                    }
                    _ => unreachable!(),
                }
            }
            AgentCommand::New(_) | AgentCommand::Message(_) => Ok(invalid_tool_arguments_payload(
                tool_name,
                "/argv/0",
                "agent new and agent message run through the session-message hook",
            )),
        }
    }
}

fn session_ref(
    target: &gents_protocol::session::SessionScope,
) -> gents_protocol::operations::session::SessionRef {
    gents_protocol::operations::session::SessionRef {
        node_did: target.node_did.clone(),
        session_id: target.session_id.clone(),
        requester_did: target.requester_did.clone(),
    }
}

fn interrupt_refused_payload(tool_name: &str, session_id: &str, reason: &str) -> String {
    json_string(json!({
        "ok": false,
        "failure_class": "tool_not_allowed",
        "code": "interrupt_not_permitted",
        "path": "/session_id",
        "message": reason,
        "retryable": false,
        "service_id": "session",
        "tool_name": tool_name,
        "session_id": session_id
    }))
}

fn hop_exceeded_payload(tool_name: &str, hop: u32, max_request_hop: u32) -> String {
    json_string(json!({
        "ok": false,
        "failure_class": "invalid_tool_arguments",
        "code": "request_hop_exceeded",
        "path": "/",
        "message": format!(
            "this message would be hop {hop}, beyond the node's max_request_hop {max_request_hop}"
        ),
        "retryable": false,
        "service_id": "session",
        "tool_name": tool_name,
        "hop": hop,
        "max_request_hop": max_request_hop
    }))
}

#[cfg(test)]
mod unreachable_session_tests {
    use super::*;

    fn tools(names: &[&str]) -> gents_documents::AgentToolConfig {
        gents_documents::AgentToolConfig {
            enabled: true,
            targets: names
                .iter()
                .map(|name| gents_documents::AgentTargetDocument {
                    target_id: format!("{name}-target"),
                    node_did: "did:key:node".to_owned(),
                    target_node_did: "did:key:node".to_owned(),
                    agent_did: format!("did:key:{name}"),
                    name: (*name).to_owned(),
                    description: None,
                    tags: Vec::new(),
                })
                .collect(),
        }
    }

    fn refusal(session_id: &str, tools: &gents_documents::AgentToolConfig) -> serde_json::Value {
        refusal_as(session_id, tools, false)
    }

    fn refusal_as(
        session_id: &str,
        tools: &gents_documents::AgentToolConfig,
        triggered: bool,
    ) -> serde_json::Value {
        let args: AgentMessageArgs = serde_json::from_value(
            json!({"session_id": session_id, "message": "Reply with exactly TRAIN-111"}),
        )
        .unwrap();
        serde_json::from_str(&unreachable_session_payload(
            AGENT_TOOL_NAME,
            session_id,
            &args,
            tools,
            false,
            triggered,
        ))
        .unwrap()
    }

    #[test]
    fn an_agent_name_as_session_id_names_the_agent_new_call() {
        let tools = tools(&["research-helper", "reviewer"]);
        for requested in [
            "research-helper",
            "Research-Helper",
            "did:key:research-helper",
        ] {
            let refusal = refusal(requested, &tools);
            assert_eq!(
                refusal["next_call"],
                json!({
                    "tool": AGENT_TOOL_NAME,
                    "arguments": {
                        "argv": ["new", "research-helper"],
                        "options": {"prompt": "Reply with exactly TRAIN-111"}
                    }
                }),
                "{requested}"
            );
            assert!(refusal["message"]
                .as_str()
                .unwrap()
                .contains("not a session"));
        }
    }

    #[test]
    fn an_unknown_session_points_to_the_only_target_or_the_session_list() {
        assert_eq!(
            refusal("missing", &tools(&["helper"]))["next_call"]["arguments"]["argv"],
            json!(["new", "helper"])
        );
        assert_eq!(
            refusal("missing", &tools(&["a", "b"]))["next_call"],
            json!({"tool": AGENT_TOOL_NAME, "arguments": {"argv": ["sessions"]}})
        );
        let none = refusal("missing", &tools(&[]));
        assert_eq!(none["next_call"]["tool"], AGENT_TOOL_NAME);
        assert_eq!(none["next_call"]["arguments"]["argv"], json!(["sessions"]));
        assert!(none["message"]
            .as_str()
            .unwrap()
            .contains("agent new is unavailable"));
        assert!(refusal_as("user-chat", &tools(&[]), true)["message"]
            .as_str()
            .unwrap()
            .ends_with("set the Trigger's session_id_template to 'user-chat'."));
    }
}
