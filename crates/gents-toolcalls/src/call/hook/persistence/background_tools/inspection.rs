use super::*;
use gents_protocol::tool_names::PROCESS_TOOL_NAME;
use gents_session::session::tool_output_rows::{parse_process_command_str, ProcessCommand};
use gents_tools::native::background_args::ListStatusFilter;

impl DefraSessionHook {
    pub(in crate::call::hook::persistence) async fn persist_process_help_tool_call(
        &self,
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
                    tool_name: PROCESS_TOOL_NAME,
                    args,
                    deadline_at,
                },
                gents_protocol::tool_call::AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;

        let result = match parse_process_command_str(args) {
            Ok(ProcessCommand::Help(topic)) => {
                let allowlist = self.tool_bindings().background_tool_registry.allowlist();
                gents_tools::native::render_process_help(topic.as_deref(), &allowlist)
            }
            Ok(_) => background_invalid_tool_arguments_payload(
                PROCESS_TOOL_NAME,
                "/argv/0",
                "unexpected process command in help handler",
            ),
            Err(error) => background_invalid_tool_arguments_payload(
                PROCESS_TOOL_NAME,
                error.path,
                error.message,
            ),
        };
        self.complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
            .await
    }

    pub(in crate::call::hook::persistence) async fn persist_wait_tool_call(
        &self,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
    ) -> anyhow::Result<ToolCallHookAction> {
        let (session_id, request_id, parent_deadline_at, _seq) =
            self.ensure_assistant_turn_sequence().await?;
        let requester_did = self.active_requester_did().await;
        let mut lifecycle = self
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id,
                    provider_call_id: tool_call_id.as_deref(),
                    request_id: &request_id,
                    session_id: &session_id,
                    tool_name: PROCESS_TOOL_NAME,
                    args,
                    deadline_at: parent_deadline_at,
                },
                gents_protocol::tool_call::AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;

        let parsed = match parse_process_command_str(args) {
            Ok(ProcessCommand::Wait(args)) => args,
            Ok(_) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    "/argv/0",
                    "expected process wait command",
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
            Err(error) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    error.path,
                    error.message,
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
        };
        let background_tool_call_id = parsed.tool_call_id.trim();
        if background_tool_call_id.is_empty() {
            let result = background_invalid_tool_arguments_payload(
                PROCESS_TOOL_NAME,
                "/handle",
                "handle is required",
            );
            return self
                .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                .await;
        }

        let caller = ProcessControlScope {
            request_id,
            session_id,
            node_did: self.node_did.clone(),
            requester_did,
        };
        let wait_policy = match self
            .load_authorized_background_tool(&caller, background_tool_call_id)
            .await
        {
            Ok(target) => self
                .tool_bindings()
                .background_tool_registry
                .timeouts()
                .for_execution(target.tool_name(), target.selected_service_id()),
            Err(_) => gents_session::surface_root::timeouts::BackgroundTimeoutPolicy::default(),
        }
        .wait;
        let wait_deadline_at = chrono::Utc::now()
            + chrono::Duration::from_std(wait_policy.wait_for(parsed.timeout_secs))
                .context("wait timeout exceeds the representable range")?;
        self.in_flight_lifecycles
            .lock()
            .await
            .insert(internal_call_id.to_string(), lifecycle);
        let result = match self
            .await_background_tool(
                &caller,
                background_tool_call_id,
                parent_deadline_at,
                wait_deadline_at,
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                let Some(mut lifecycle) =
                    self.take_owned_in_flight_lifecycle(internal_call_id).await
                else {
                    anyhow::bail!(
                        "process wait lifecycle was terminalized while its observation failed"
                    );
                };
                if lifecycle.is_deadline_expired(chrono::Utc::now()) {
                    let _ = lifecycle.timeout().await?;
                    return Ok(ToolCallHookAction::terminate(
                        "request deadline exceeded while waiting for background process",
                    ));
                }
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    "/handle",
                    format!("{error:#}"),
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
        };
        let Some(mut lifecycle) = self.take_owned_in_flight_lifecycle(internal_call_id).await
        else {
            anyhow::bail!("process wait lifecycle was terminalized before observation completion");
        };
        if lifecycle.is_deadline_expired(chrono::Utc::now()) {
            let _ = lifecycle.timeout().await?;
            return Ok(ToolCallHookAction::terminate(
                "request deadline exceeded while waiting for background process",
            ));
        }
        self.complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
            .await
    }

    pub(in crate::call::hook::persistence) async fn persist_list_background_tools_tool_call(
        &self,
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
                    tool_name: PROCESS_TOOL_NAME,
                    args,
                    deadline_at,
                },
                gents_protocol::tool_call::AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;

        let parsed = match parse_process_command_str(args) {
            Ok(ProcessCommand::List(list_args)) => {
                let status = match list_args.status.as_deref() {
                    None | Some("running") => ListStatusFilter::Running,
                    Some("terminal") => ListStatusFilter::Terminal,
                    Some("all") => ListStatusFilter::All,
                    Some(other) => {
                        let result = background_invalid_tool_arguments_payload(
                            PROCESS_TOOL_NAME,
                            "/options/status",
                            format!("invalid status '{other}'; expected running, terminal, or all"),
                        );
                        return self
                            .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                            .await;
                    }
                };
                ListBackgroundToolsArgs {
                    status,
                    limit: list_args.limit.unwrap_or(20),
                }
            }
            Ok(_) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    "/argv/0",
                    "expected process list command",
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
            Err(error) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    error.path,
                    error.message,
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
        };
        let caller = ProcessControlScope {
            request_id,
            session_id,
            node_did: self.node_did.clone(),
            requester_did: self.active_requester_did().await,
        };
        let response = crate::background::status::handle_list_background_tools_with_access(
            &self.actor_access()?,
            &caller,
            &self.node_did,
            &self.background_live_outputs.registry,
            parsed,
        )
        .await?;
        let result = serde_json::to_value(response).map_err(|error| {
            anyhow::anyhow!("serialize list_background_tools response: {error}")
        })?;
        let result = json_string(result);
        self.complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
            .await
    }

    pub(in crate::call::hook::persistence) async fn persist_read_tool_output_tool_call(
        &self,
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
                    tool_name: PROCESS_TOOL_NAME,
                    args,
                    deadline_at,
                },
                gents_protocol::tool_call::AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;

        let parsed = match parse_process_command_str(args) {
            Ok(ProcessCommand::Read(read_args)) => ReadToolOutputArgs {
                tool_call_id: read_args.tool_call_id,
                offset: read_args.offset,
                max_tokens: read_args.max_tokens,
            },
            Ok(_) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    "/argv/0",
                    "expected process read command",
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
            Err(error) => {
                let result = background_invalid_tool_arguments_payload(
                    PROCESS_TOOL_NAME,
                    error.path,
                    error.message,
                );
                return self
                    .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                    .await;
            }
        };
        let background_tool_call_id = parsed.tool_call_id.trim().to_string();
        if background_tool_call_id.is_empty() {
            let result = background_invalid_tool_arguments_payload(
                PROCESS_TOOL_NAME,
                "/handle",
                "handle is required",
            );
            return self
                .complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
                .await;
        }

        let caller = ProcessControlScope {
            request_id,
            session_id,
            node_did: self.node_did.clone(),
            requester_did: self.active_requester_did().await,
        };
        let result = match crate::background::status::handle_read_tool_output_with_access(
            &self.actor_access()?,
            &caller,
            &self.background_live_outputs.registry,
            parsed,
        )
        .await?
        {
            ReadToolOutputOutcome::Found(response) => {
                let result = serde_json::to_value(response).map_err(|error| {
                    anyhow::anyhow!("serialize read_tool_output response: {error}")
                })?;
                json_string(result)
            }
            ReadToolOutputOutcome::NotBackgrounded => background_invalid_tool_arguments_payload(
                PROCESS_TOOL_NAME,
                "/handle",
                "handle must identify an ordinary backgrounded tool call",
            ),
            ReadToolOutputOutcome::NotAuthorized => background_tool_not_allowed_payload(
                PROCESS_TOOL_NAME,
                "/handle",
                &background_tool_call_id,
                "background tool call is not manageable by this session",
                Vec::new(),
            ),
        };
        self.complete_control_tool_call(&mut lifecycle, PROCESS_TOOL_NAME, result)
            .await
    }
}
