use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use gents_protocol::output::{
    OutputOutcome, OutputSegment, OutputSource, OutputWriter, PayloadRef, SegmentRun, SourceClose,
    StreamDeclaration, StreamPayload,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;

use gents_protocol::output::rows::{
    decode_output_segment_row, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_store::config_client::session_children::{
    inline_child_publication_enabled, output_segment_inline_bound_variables,
    stage_inline_session_child_in_txn, SessionChildCollection,
};
use gents_store::config_client::{ConfigApplyTxn, IdempotentTransactionRetry};
use gents_store::graphql::{created_doc_id, escape_graphql_string};

use super::ToolCallLifecycle;
use gents_protocol::plugin_tool_call_limits::{
    MAX_COMPOSITION_DEPTH, MAX_EFFECTS, MAX_PAYLOAD_BYTES,
};
use gents_protocol::tool_call::ToolCallState;
use gents_session::session::plugin_effect_rows::{
    arguments_from_rows, receipt_from_rows, receipt_source, PluginEffectBinding, PluginEffectCall,
};

#[derive(Clone)]
pub(super) struct PluginEffectTerminal {
    pub parent: super::delivery::ToolOutputBinding,
    pub effect: PluginEffectBinding,
    pub generation: String,
}

impl ToolCallLifecycle {
    pub(super) fn plugin_effect_terminal(&self) -> Result<Option<PluginEffectTerminal>> {
        self.plugin_effect
            .as_ref()
            .map(|effect| {
                let parent = self.plugin_effect_parent_binding()?;
                Ok(PluginEffectTerminal {
                    parent,
                    effect: effect.clone(),
                    generation: self
                        .execution_generation
                        .clone()
                        .context("plugin effect lacks generation")?,
                })
            })
            .transpose()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn admit_plugin_effect(
        &self,
        ordinal: u32,
        name: &str,
        arguments: &str,
    ) -> Result<Self> {
        self.admit_plugin_effect_with_mode(
            ordinal,
            name,
            arguments,
            gents_protocol::tool_call::AwaitMode::Foreground,
            None,
        )
        .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn admit_background_plugin_effect(
        &self,
        ordinal: u32,
        name: &str,
        arguments: &str,
    ) -> Result<Self> {
        self.admit_plugin_effect_with_mode(
            ordinal,
            name,
            arguments,
            gents_protocol::tool_call::AwaitMode::Background,
            None,
        )
        .await
    }

    /// `call_deadline` is the deadline of the call the child serves, if any;
    /// the child's deadline is the earlier of it and the parent's.
    pub(crate) async fn admit_plugin_effect_with_mode(
        &self,
        ordinal: u32,
        name: &str,
        arguments: &str,
        mode: gents_protocol::tool_call::AwaitMode,
        call_deadline: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Self> {
        anyhow::ensure!(
            self.state == ToolCallState::Running,
            "plugin effects require a running parent with delegation authority"
        );
        anyhow::ensure!(
            (1..=MAX_EFFECTS).contains(&ordinal)
                && !name.trim().is_empty()
                && arguments.len() <= MAX_PAYLOAD_BYTES,
            "plugin effect exceeds its invocation bounds"
        );
        let _: serde_json::Map<String, serde_json::Value> = serde_json::from_str(arguments)
            .context("plugin effect arguments must be a JSON object")?;
        let binding = self.tool_output_binding()?;
        let header = self
            .accepted_header_doc_id
            .clone()
            .context("plugin parent lacks accepted header")?;
        let generation = self
            .execution_generation
            .clone()
            .context("plugin parent lacks generation")?;
        let name = name.to_owned();
        let arguments = arguments.to_owned();
        let sequence = self.message_sequence;
        let deadline =
            call_deadline.map_or(self.deadline_at, |deadline| deadline.min(self.deadline_at));
        let key = PluginEffectBinding::internal_id(&binding.tool_call_doc_id, ordinal);
        let internal_id = key.clone();
        let mode = mode.as_str();
        let (child, targets) = self.access()?.transact_idempotent(
            IdempotentTransactionRetry::Standard, "tool_call.admit_plugin_effect",
            |txn| {
                let binding = binding.clone(); let header = header.clone(); let generation = generation.clone();
                let name = name.clone(); let arguments = arguments.clone();
                let key = key.clone(); let internal_id = internal_id.clone();
                Box::pin(async move {
                    let request_id = validate_parent(txn, &binding, &header, &generation, sequence, deadline, true).await?;
                    let parent = escape_graphql_string(&binding.tool_call_doc_id);
                    let result = {
                        use gents_protocol::document_query::{fields::agent_tool_call as fields, session_scope, Filter, Query, Selection};
                        txn.run(&Query::select(
                            Selection::doc_id()
                                .field(fields::TOOL_CALL_KEY)
                                .field(fields::TOOL_CALL_ID)
                                .field(fields::TOOL_NAME)
                                .field(fields::REQUEST_ID)
                                .field(fields::REQUEST_DOC_ID)
                                .field(fields::MESSAGE_SEQUENCE)
                                .field(fields::DEADLINE_AT)
                                .field(fields::SPAWNED_BY_TOOL_CALL_DOC_ID),
                        )
                        .filter(session_scope(&binding.node_did, &binding.session_id, binding.requester_did.as_deref()))
                        .filter(Filter::eq(fields::PLUGIN_PARENT_TOOL_CALL_DOC_ID, &binding.tool_call_doc_id))
                        .filter(Filter::eq(fields::PLUGIN_EFFECT_ORDINAL, ordinal))
                        .limit(2)
                        .render()).await?
                    };
                    let rows = result["data"]["AgentToolCall"].as_array().context("plugin effect lookup omitted rows")?;
                    anyhow::ensure!(rows.len() <= 1, "plugin effect has conflicting physical identities");
                    if let Some(row) = rows.first() {
                        let child = row["_docID"].as_str().context("plugin effect lacks physical identity")?;
                        anyhow::ensure!(row["tool_call_key"].as_str() == Some(&key)
                            && row["tool_call_id"].as_str() == Some(&internal_id)
                            && row["tool_name"].as_str() == Some(&name)
                            && row["request_id"].as_str() == Some(&request_id)
                            && row["request_doc_id"].as_str() == Some(&binding.request_doc_id)
                            && row["message_sequence"].as_u64() == Some(u64::from(sequence))
                            && row["spawned_by_tool_call_doc_id"].is_null()
                            && DateTime::parse_from_rfc3339(row["deadline_at"].as_str().unwrap_or(""))?
                                .with_timezone(&Utc) == deadline,
                            "plugin effect replay changed immutable admission");
                        let (payload_ref, stored) = arguments_in_txn(txn, &binding, child, &generation, &internal_id, &name).await?;
                        anyhow::ensure!(stored == arguments, "plugin effect replay changed arguments");
                        return Ok((
                            child.to_owned(),
                            vec![
                                gents_store::config_client::session_children::SessionChildTarget::tool_call(
                                    child,
                                ),
                                gents_store::config_client::session_children::SessionChildTarget::output_segment(
                                    &payload_ref.close_doc_id,
                                ),
                            ],
                        ));
                    }
                    let inline_linked = inline_child_publication_enabled();
                    let (raw_session_doc_id, selected_agent) = gents_store::config_client::session_children::agent_session_child_binding_in_txn(
                        txn, &binding.node_did, &binding.session_id, binding.requester_did.as_deref()).await?;
                    let session_doc_id = escape_graphql_string(&raw_session_doc_id);
                    let selected_agent = escape_graphql_string(&selected_agent);
                    let created = txn.execute(&format!(r#"mutation {{ create_AgentToolCall(input: {{
                        _filed_underID: "{session_doc_id}", session_doc_id: "{session_doc_id}", agent_did: "{selected_agent}", creator_did: "{selected_agent}", parent_linked: {inline_linked},
                        tool_call_key: "{}", tool_call_id: "{}", tool_name: "{}", request_id: "{}",
                        request_doc_id: "{}", session_id: "{}", node_did: "{}", {}
                        message_sequence: {sequence}, deadline_at: "{}", status: "pending", lifecycle_state: "pending",
                        await_mode: "{mode}", plugin_parent_tool_call_doc_id: "{parent}", plugin_effect_ordinal: {ordinal}
                    }}) {{ _docID }} }}"#,
                        escape_graphql_string(&key), escape_graphql_string(&internal_id), escape_graphql_string(&name),
                        escape_graphql_string(&request_id), escape_graphql_string(&binding.request_doc_id),
                        escape_graphql_string(&binding.session_id), escape_graphql_string(&binding.node_did),
                        gents_store::graphql::requester_did_create_field(binding.requester_did.as_deref()),
                        escape_graphql_string(&deadline.to_rfc3339_opts(SecondsFormat::Nanos, true)))).await?;
                    let child = created_doc_id(&created, "AgentToolCall")?;
                    let mut targets = Vec::new();
                    if let Some(target) = stage_inline_session_child_in_txn(
                        txn,
                        SessionChildCollection::AgentToolCall,
                        &child,
                        &raw_session_doc_id,
                        inline_linked,
                    )
                    .await?
                    {
                        targets.push(target);
                    }
                    let segment = OutputSegment {
                        node_did: binding.node_did, requester_did: binding.requester_did,
                        session_id: binding.session_id, request_doc_id: binding.request_doc_id,
                        source: OutputSource::ToolEffectArguments { tool_call_doc_id: child.clone() },
                        writer: OutputWriter::RequestExecution { execution_generation: generation },
                        ordinal: Some(0),
                        runs: vec![SegmentRun { stream: 0, bytes: u32::try_from(arguments.len())?,
                            declaration: Some(StreamDeclaration { block_index: 0, part_index: 0,
                                payload: StreamPayload::ToolArguments { id: internal_id, call_id: None, name } }) }],
                        stream_bytes_after: Some(vec![arguments.len() as u64]),
                        close: Some(SourceClose::Closed { outcome: OutputOutcome::Complete, segments: 1,
                            stream_bytes: vec![arguments.len() as u64] }), payload: arguments,
                        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
                    };
                    let (seg_variables, seg_session_doc_id, seg_inline_linked) =
                        output_segment_inline_bound_variables(txn, &segment).await?;
                    let seg_response = txn.execute_with_variables(CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &seg_variables).await?;
                    let segment_doc_id = created_doc_id(&seg_response, "AgentOutputSegment")?;
                    if let Some(target) = stage_inline_session_child_in_txn(
                        txn,
                        SessionChildCollection::AgentOutputSegment,
                        &segment_doc_id,
                        &seg_session_doc_id,
                        seg_inline_linked,
                    )
                    .await?
                    {
                        targets.push(target);
                    }
                    Ok((child, targets))
                })
            }).await?;
        gents_store::config_client::session_children::publish_session_children_with_access(
            &self.access()?,
            &self.node_did,
            &self.actor,
            &self.session_id,
            &targets,
        )
        .await?;
        let mut effect = Self::load_by_doc_id_as(
            self.node.clone(),
            self.actor.clone(),
            &child,
            &self.node_did,
            &self.session_id,
            self.requester_did.as_deref(),
        )
        .await?
        .context("admitted plugin effect disappeared")?;
        effect.inherit_signer(self)?;
        Ok(effect)
    }

    fn plugin_effect_parent_binding(&self) -> Result<super::delivery::ToolOutputBinding> {
        let effect = self
            .plugin_effect
            .as_ref()
            .context("plugin effect lacks provenance")?;
        Ok(super::delivery::ToolOutputBinding {
            actor: self.actor.clone(),
            agent_signer: self.agent_signer.clone(),
            node: self.node.clone(),
            tool_call_doc_id: effect.parent_tool_call_doc_id.clone(),
            request_doc_id: self
                .request_doc_id
                .clone()
                .context("plugin effect lacks request binding")?,
            session_id: self.session_id.clone(),
            node_did: self.node_did.clone(),
            requester_did: self.requester_did.clone(),
        })
    }

    pub(crate) fn plugin_effect_internal_id(&self) -> &str {
        &self.tool_call_id
    }

    /// Whether the background invocation this `spawn_process` call starts
    /// receives a tool dispatcher. One that a plugin child spawned does not:
    /// it would compose with a fresh call budget, and so would whatever it
    /// spawned in turn, unbounded in depth (Lean
    /// `ToolPolicy.PluginCalls.dispatcherFor`).
    pub(crate) fn spawns_composing_invocation(&self) -> bool {
        spawned_may_compose(self.plugin_effect.is_some())
    }

    /// Terminalize one child whose invocation stopped before the child reached
    /// its own terminal write.
    pub(crate) async fn settle_interrupted_plugin_effect(
        &mut self,
        cause: gents_protocol::tool_call::CancelCause,
    ) -> Result<()> {
        match self.state {
            ToolCallState::Pending => self.cancel_before_dispatch(cause).await?,
            ToolCallState::Running
                if cause == gents_protocol::tool_call::CancelCause::Deadline
                    || self.is_deadline_expired(Utc::now()) =>
            {
                self.timeout().await?;
            }
            ToolCallState::Running => {
                self.cancel_during_run(cause).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Settle the foreground children this stopped invocation left pending or
    /// running, returning their internal ids. A stopped invocation drops its
    /// in-flight child call, and a drop between a child's admission commit and
    /// its registration leaves a row no in-memory owner knows, so the children
    /// are read from the durable rows. A background child (an asynchronous
    /// receipt, an adopted job) keeps its own owner.
    pub(crate) async fn settle_unfinished_plugin_effects(
        &self,
        cause: gents_protocol::tool_call::CancelCause,
    ) -> Result<Vec<String>> {
        let parent = self
            .doc_id()
            .context("stopped plugin parent lacks physical identity")?;
        let request = self
            .request_doc_id
            .as_deref()
            .context("stopped plugin parent lacks request binding")?;
        let filed_scope = gents_protocol::session::filed_session_scope_filter(
            &self.node_did,
            &self.session_id,
            self.requester_did.as_deref(),
        );
        let nonterminal = ToolCallState::nonterminal_graphql_list();
        let rows = self
            .access()?
            .execute(&format!(
                r#"{{ AgentToolCall(filter: {{ {filed_scope}, request_doc_id: {{ _eq: "{}" }},
                    plugin_parent_tool_call_doc_id: {{ _eq: "{}" }},
                    lifecycle_state: {{ _in: {nonterminal} }},
                    await_mode: {{ _eq: "foreground" }} }}) {{ _docID }} }}"#,
                escape_graphql_string(request),
                escape_graphql_string(parent)
            ))
            .await?;
        let rows = rows["data"]["AgentToolCall"]
            .as_array()
            .context("unfinished plugin effect lookup omitted rows")?;
        let mut settled = Vec::with_capacity(rows.len());
        for row in rows {
            let doc = row["_docID"]
                .as_str()
                .context("unfinished plugin effect lacks physical identity")?;
            let Some(mut child) = Self::load_by_doc_id_as(
                self.node.clone(),
                self.actor.clone(),
                doc,
                &self.node_did,
                &self.session_id,
                self.requester_did.as_deref(),
            )
            .await?
            else {
                continue;
            };
            child.inherit_signer(self)?;
            // Settle any nested foreground descendants before settling `child`
            // (TLA+ `NestedToolComposition.NoOrphanedDescendant`).
            let descendants = Box::pin(child.settle_unfinished_plugin_effects(cause)).await?;
            settled.extend(descendants);
            child.settle_interrupted_plugin_effect(cause).await?;
            settled.push(child.tool_call_id.clone());
        }
        Ok(settled)
    }

    pub(super) async fn start_running_plugin_effect(&mut self) -> Result<()> {
        self.start_running_canonical_with_time(None).await
    }
}

fn spawned_may_compose(spawner_is_plugin_child: bool) -> bool {
    !spawner_is_plugin_child
}

pub(super) async fn validate_parent(
    txn: &ConfigApplyTxn<'_>,
    binding: &super::delivery::ToolOutputBinding,
    header: &str,
    generation: &str,
    sequence: u32,
    deadline: DateTime<Utc>,
    require_live: bool,
) -> Result<String> {
    let (accepted, ancestry) = ToolCallLifecycle::load_accepted_binding_with_ancestry_in_txn(
        txn,
        &binding.tool_call_doc_id,
        &binding.node_did,
        &binding.session_id,
        binding.requester_did.as_deref(),
        true,
    )
    .await?;
    let rows = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(
                Selection::new()
                    .field(fields::TOOL_CALL_ID)
                    .field(fields::TOOL_NAME)
                    .field(fields::MESSAGE_SEQUENCE)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::SPAWNED_BY_TOOL_CALL_DOC_ID)
                    .field(fields::PLUGIN_PARENT_TOOL_CALL_DOC_ID)
                    .field(fields::PLUGIN_EFFECT_ORDINAL)
                    .field(fields::DEADLINE_AT)
                    .field(fields::AWAIT_MODE),
            )
            .filter(session_scope(
                &binding.node_did,
                &binding.session_id,
                binding.requester_did.as_deref(),
            ))
            .filter(Filter::eq(fields::DOC_ID, &binding.tool_call_doc_id))
            .filter(Filter::eq(fields::REQUEST_DOC_ID, &binding.request_doc_id))
            .limit(2)
            .render(),
        )
        .await?
    };
    let rows = rows["data"]["AgentToolCall"]
        .as_array()
        .context("plugin parent lookup omitted rows")?;
    anyhow::ensure!(rows.len() == 1, "plugin parent is missing or ambiguous");
    let parent = &rows[0];
    let parent_deadline = DateTime::parse_from_rfc3339(
        parent["deadline_at"]
            .as_str()
            .context("plugin parent lacks deadline")?,
    )?
    .with_timezone(&Utc);
    anyhow::ensure!(
        deadline <= parent_deadline && (!require_live || deadline > Utc::now()),
        "plugin effect deadline exceeds parent or has expired"
    );
    anyhow::ensure!(
        !ancestry.spawned_by_plugin_child
            && ancestry.plugin_effect_depth < MAX_COMPOSITION_DEPTH
            && parent["message_sequence"].as_u64() == Some(u64::from(sequence))
            && (!require_live || parent["lifecycle_state"].as_str() == Some("running"))
            && accepted.session_id == binding.session_id
            && accepted.request_doc_id == binding.request_doc_id
            && accepted.message_sequence == sequence
            && accepted.accepted_header_doc_id == header
            && accepted.execution_generation == generation
            && Some(accepted.id.as_str()) == parent["tool_call_id"].as_str()
            && Some(accepted.tool_name.as_str()) == parent["tool_name"].as_str(),
        "plugin effect has no exact accepted parent"
    );
    let rows = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, session_scope, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(
                Selection::new()
                    .field(fields::REQUEST_ID)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::EXECUTION_GENERATION)
                    .field(fields::EXECUTION_LEASE_EXPIRES_AT)
                    .field(fields::INTERRUPT_GENERATION),
            )
            .filter(session_scope(
                &binding.node_did,
                &binding.session_id,
                binding.requester_did.as_deref(),
            ))
            .filter(Filter::eq(fields::DOC_ID, &binding.request_doc_id))
            .limit(2)
            .render(),
        )
        .await?
    };
    let rows = rows["data"]["AgentRequest"]
        .as_array()
        .context("plugin request lookup omitted rows")?;
    anyhow::ensure!(rows.len() == 1, "plugin request is missing or ambiguous");
    let request = &rows[0];
    if require_live && !ancestry.has_running_background_ancestor {
        let interrupted = gents_session::request::interrupt::request_interrupted_at_in_txn(
            txn,
            &binding.node_did,
            &binding.session_id,
            request["interrupt_generation"].as_i64(),
        )
        .await?
        .is_some();
        anyhow::ensure!(
            RequestLifecycleState::parse_opt(request["lifecycle_state"].as_str())
                == Some(RequestLifecycleState::Processing)
                && request["execution_generation"].as_str() == Some(generation)
                && !interrupted
                && DateTime::parse_from_rfc3339(
                    request["execution_lease_expires_at"].as_str().unwrap_or("")
                )?
                .with_timezone(&Utc)
                    > Utc::now(),
            "plugin effect lost live request authority"
        );
    }
    request["request_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .context("plugin request lacks logical identity")
}

pub(super) async fn arguments_in_txn(
    txn: &ConfigApplyTxn<'_>,
    binding: &super::delivery::ToolOutputBinding,
    child: &str,
    generation: &str,
    internal_id: &str,
    name: &str,
) -> Result<(PayloadRef, String)> {
    let source = OutputSource::ToolEffectArguments {
        tool_call_doc_id: child.to_owned(),
    };
    let query = gents_protocol::output::rows::source_output_segments_query(
        gents_protocol::output::rows::RequestOutputScope {
            node_did: &binding.node_did,
            session_id: &binding.session_id,
            request_doc_id: &binding.request_doc_id,
        },
        &source,
    )?;
    let response = txn.execute(&query).await?;
    let rows = response["data"]["AgentOutputSegment"]
        .as_array()
        .context("plugin effect arguments query omitted segment rows")?;
    arguments_from_rows(
        rows,
        &binding.node_did,
        &binding.session_id,
        binding.requester_did.as_deref(),
        &binding.request_doc_id,
        PluginEffectCall {
            tool_call_doc_id: child,
            tool_call_id: internal_id,
            tool_name: name,
            execution_generation: generation,
        },
    )
}

pub(super) async fn publish_receipt_in_txn(
    txn: &ConfigApplyTxn<'_>,
    binding: &super::delivery::BackgroundReceiptBinding,
    text: &str,
) -> Result<(
    bool,
    Vec<gents_store::config_client::session_children::SessionChildTarget>,
)> {
    let effect = binding
        .effect
        .as_ref()
        .context("plugin receipt lacks provenance")?;
    anyhow::ensure!(
        text.len() <= MAX_PAYLOAD_BYTES,
        "plugin receipt exceeds its payload bound"
    );
    let filed_scope = gents_protocol::session::filed_session_scope_filter(
        &binding.node_did,
        &binding.session_id,
        binding.requester_did.as_deref(),
    );
    let rows = txn.execute(&format!(r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }},
        {filed_scope}, request_doc_id: {{ _eq: "{}" }}, plugin_parent_tool_call_doc_id: {{ _eq: "{}" }},
        plugin_effect_ordinal: {{ _eq: {} }}, tool_call_id: {{ _eq: "{}" }}, tool_name: {{ _eq: "{}" }},
        lifecycle_state: {{ _eq: "running" }}, await_mode: {{ _eq: "background" }} }}, limit: 2) {{ deadline_at }} }}"#,
        escape_graphql_string(&binding.tool_doc_id), escape_graphql_string(&binding.request_doc_id),
        escape_graphql_string(&effect.parent.tool_call_doc_id), effect.effect.ordinal,
        escape_graphql_string(&binding.tool_call_id), escape_graphql_string(&binding.tool_name))).await?;
    let rows = rows["data"]["AgentToolCall"]
        .as_array()
        .context("plugin receipt lookup omitted rows")?;
    anyhow::ensure!(
        rows.len() == 1,
        "plugin receipt requires its running background row"
    );
    let deadline = DateTime::parse_from_rfc3339(
        rows[0]["deadline_at"]
            .as_str()
            .context("plugin receipt lacks deadline")?,
    )?
    .with_timezone(&Utc);
    validate_parent(
        txn,
        &effect.parent,
        &binding.accepted_header_doc_id,
        &binding.generation,
        binding.message_sequence,
        deadline,
        false,
    )
    .await?;
    let source = receipt_source(&binding.session_id, &binding.tool_doc_id);
    let query = gents_protocol::output::rows::source_output_segments_query(
        gents_protocol::output::rows::RequestOutputScope {
            node_did: &binding.node_did,
            session_id: &binding.session_id,
            request_doc_id: &binding.request_doc_id,
        },
        &source,
    )?;
    let response = txn.execute(&query).await?;
    let rows = response["data"]["AgentOutputSegment"]
        .as_array()
        .context("plugin receipt segments query omitted rows")?;
    if let Some(prior) = receipt_from_rows(
        rows,
        &binding.node_did,
        &binding.session_id,
        binding.requester_did.as_deref(),
        &binding.request_doc_id,
        &binding.tool_doc_id,
    )? {
        anyhow::ensure!(prior == text, "plugin receipt replay changed its output");
        let replay_targets = rows
            .iter()
            .filter_map(|row| decode_output_segment_row(row).ok())
            .filter(|row| row.segment.source == source)
            .map(|row| {
                gents_store::config_client::session_children::SessionChildTarget::output_segment(
                    row.doc_id,
                )
            })
            .collect();
        return Ok((false, replay_targets));
    }
    let segment = OutputSegment {
        node_did: binding.node_did.clone(),
        requester_did: binding.requester_did.clone(),
        session_id: binding.session_id.clone(),
        request_doc_id: binding.request_doc_id.clone(),
        source,
        writer: OutputWriter::ToolExecution {
            tool_call_doc_id: binding.tool_doc_id.clone(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: u32::try_from(text.len())?,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::ToolOutput,
            }),
        }],
        stream_bytes_after: Some(vec![text.len() as u64]),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec![text.len() as u64],
        }),
        payload: text.to_owned(),
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
    };
    let (segment_variables, session_doc_id, inline_linked) =
        output_segment_inline_bound_variables(txn, &segment).await?;
    let created = txn
        .execute_with_variables(CREATE_AGENT_OUTPUT_SEGMENT_MUTATION, &segment_variables)
        .await?;
    let close_doc_id = created_doc_id(&created, "AgentOutputSegment")?;
    let targets = stage_inline_session_child_in_txn(
        txn,
        SessionChildCollection::AgentOutputSegment,
        &close_doc_id,
        &session_doc_id,
        inline_linked,
    )
    .await?
    .into_iter()
    .collect();
    Ok((true, targets))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::lifecycle::admission_fixture::{
        published_admission_with_owner, PublishedAdmission, PublishedAdmissionOptions,
    };

    fn payload(
        segment: &gents_lean_vocab::families::plugin_effects_admissions::SegmentWire,
    ) -> String {
        let bytes = segment
            .flush
            .as_ref()
            .unwrap()
            .payload
            .iter()
            .map(|byte| u8::try_from(*byte).unwrap())
            .collect();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn spawned_dispatchers_conform_to_lean() {
        gents_lean_vocab::families::plugin_resources_spawned_dispatchers::replay(|i| {
            gents_lean_vocab::families::plugin_resources_spawned_dispatchers::SpawnedOutput {
                spawned_dispatcher: spawned_may_compose(match i.spawner.as_str() {
                    "plugin_child" => true,
                    "accepted" => false,
                    spawner => panic!("unknown spawner {spawner}"),
                }),
            }
        });
    }

    #[nuclei::test]
    async fn generated_plugin_effect_admission_matches_execution_owner() {
        for case in gents_lean_vocab::families::plugin_effects_admissions::cases() {
            let input = &case.input;
            let name = input.name.as_str();
            let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
                name: format!("effect-{name}"),
                ..Default::default()
            })
            .await
            .unwrap();
            let PublishedAdmission {
                node,
                path,
                tool: mut parent,
                ..
            } = fixture;
            let ordinal = u32::try_from(input.ordinal).unwrap();
            let flush = input.arguments.flush.as_ref().unwrap();
            let tool = flush.runs[0]
                .declaration
                .as_ref()
                .unwrap()
                .tool
                .as_ref()
                .unwrap()
                .name
                .clone();
            let depth = input.parent.depth.unwrap_or(0);
            for _ in 0..depth {
                let mut child = parent.admit_plugin_effect(1, "query", "{}").await.unwrap();
                child.start_running().await.unwrap();
                parent = child;
            }
            let previous = match &input.prior {
                None => None,
                Some(prior) => Some(
                    parent
                        .admit_plugin_effect(ordinal, &tool, &payload(prior))
                        .await
                        .unwrap(),
                ),
            };
            if !input.parent.present {
                parent.doc_id = Some("missing-physical-parent".into());
            } else {
                if input.parent.request != Some(10) {
                    parent.request_doc_id = Some("foreign-physical-request".into());
                }
                if input.parent.session != Some(1) {
                    parent.session_id = "foreign-session".into();
                }
                if input.parent.await_mode.as_deref() == Some("background") {
                    parent.background().await.unwrap();
                }
                if input
                    .parent
                    .state
                    .as_deref()
                    .is_some_and(|state| state.contains("completed"))
                {
                    parent.complete("finished").await.unwrap();
                }
                let extra = i64::try_from(input.child.deadline).unwrap()
                    - i64::try_from(input.parent.deadline.unwrap()).unwrap();
                parent.deadline_at += chrono::Duration::seconds(extra);
            }
            if input.generation != 7 {
                parent.execution_generation = Some("stale-generation".into());
            }
            let result = parent
                .admit_plugin_effect_with_mode(
                    ordinal,
                    &tool,
                    &payload(&input.arguments),
                    gents_protocol::tool_call::AwaitMode::from_persisted(&input.child.await_mode)
                        .unwrap(),
                    None,
                )
                .await;
            if let Ok(child) = &result {
                assert_eq!(child.state(), ToolCallState::Pending, "{name}");
                assert!(child.arguments.is_some(), "{name}");
                if let Some(previous) = &previous {
                    assert_eq!(
                        child.doc_id(),
                        previous.doc_id(),
                        "replay must retain physical identity"
                    );
                }
            }
            drop(owner);
            node.shutdown().await.expect("shut down test node");
            let _ = std::fs::remove_dir_all(path);
            case.check(result.is_ok());
        }
    }
    #[nuclei::test]
    async fn asynchronous_receipts_conform_to_the_execution_owner() {
        for (index, case) in gents_lean_vocab::families::plugin_effects_receipts::cases()
            .into_iter()
            .enumerate()
        {
            let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
                name: format!("effect-receipt-{index}"),
                ..Default::default()
            })
            .await
            .unwrap();
            let PublishedAdmission {
                node,
                path,
                tool: parent,
                ..
            } = fixture;
            let mut child = parent
                .admit_plugin_effect_with_mode(
                    1,
                    "query",
                    "{}",
                    gents_protocol::tool_call::AwaitMode::Background,
                    None,
                )
                .await
                .unwrap();
            child.start_running().await.unwrap();
            let binding = child.background_receipt_binding().unwrap();
            if case.input.terminal {
                child.complete("done").await.unwrap();
            }
            if case.input.replay {
                child
                    .access()
                    .unwrap()
                    .transact_idempotent(
                        IdempotentTransactionRetry::Standard,
                        "test.effect_receipt",
                        |txn| {
                            let binding = binding.clone();
                            Box::pin(
                                async move { publish_receipt_in_txn(txn, &binding, "{}").await },
                            )
                        },
                    )
                    .await
                    .unwrap();
            }
            let text = if case.input.changed { "null" } else { "{}" };
            let result = child
                .access()
                .unwrap()
                .transact_idempotent(
                    IdempotentTransactionRetry::Standard,
                    "test.effect_receipt",
                    |txn| {
                        let binding = binding.clone();
                        Box::pin(async move { publish_receipt_in_txn(txn, &binding, text).await })
                    },
                )
                .await;
            drop(owner);
            node.shutdown().await.unwrap();
            let _ = std::fs::remove_dir_all(path);
            case.check(result.is_ok());
        }
    }

    #[nuclei::test]
    async fn background_wake_notifications_conform_to_the_execution_owner() {
        for (index, case) in gents_lean_vocab::families::plugin_effects_wake_notifications::cases()
            .into_iter()
            .enumerate()
        {
            let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
                name: format!("effect-wake-{index}"),
                ..Default::default()
            })
            .await
            .unwrap();
            let PublishedAdmission {
                node,
                path,
                tool: parent,
                ..
            } = fixture;
            let mode = if case.input.background {
                gents_protocol::tool_call::AwaitMode::Background
            } else {
                gents_protocol::tool_call::AwaitMode::Foreground
            };
            let mut child = parent
                .admit_plugin_effect_with_mode(1, "workflow", "{}", mode, None)
                .await
                .unwrap();
            child.start_running().await.unwrap();
            if case.input.background {
                child.publish_background_receipt("accepted").await.unwrap();
            }
            if case.input.terminal {
                child.complete("effect output").await.unwrap();
            }
            let parent_request_id = child.calling_request_id().await.unwrap();
            let child_doc = child.doc_id().unwrap().to_owned();
            let access = child.access().unwrap();
            let notify = |result_text: &str| {
                let node = node.clone();
                let access = access.clone();
                let session_id = child.session_id.clone();
                let parent_request_id = parent_request_id.clone();
                let child_doc = child_doc.clone();
                let result_text = result_text.to_owned();
                async move {
                    crate::background::completion::append_background_tool_completion(
                        &node,
                        &access,
                        &crate::background::completion::BackgroundToolCompletion {
                            parent_session_id: &session_id,
                            parent_request_id: &parent_request_id,
                            tool_call_doc_id: &child_doc,
                            tool_name: "workflow",
                            status: "completed",
                            result: &result_text,
                            reason: None,
                            wake: gents_protocol::request_lifecycle::RequestHopCause::Continuation,
                        },
                    )
                    .await
                }
            };
            if case.input.replay {
                notify("effect output").await.unwrap();
            }
            let candidate = if case.input.changed {
                "changed output"
            } else {
                "effect output"
            };
            let result = notify(candidate).await;
            if result.is_ok() {
                let node_did = child.node_did.clone();
                let session_id = child.session_id.clone();
                let requester = child.requester_did.clone();
                let read = access
                    .transact_write("test.effect_wake_read", |txn| {
                        let child_doc = child_doc.clone();
                        let node_did = node_did.clone();
                        let session_id = session_id.clone();
                        let requester = requester.clone();
                        Box::pin(async move {
                            gents_session::tool_call::query::result::load_tool_call_read_in_txn(
                                txn,
                                &child_doc,
                                &node_did,
                                &session_id,
                                requester.as_deref(),
                            )
                            .await
                        })
                    })
                    .await
                    .unwrap();
                assert_eq!(read.raw_result.as_deref(), Some("effect output"));
            }
            drop(owner);
            node.shutdown().await.unwrap();
            let _ = std::fs::remove_dir_all(path);
            case.check(result.is_ok());
        }
    }

    #[nuclei::test]
    async fn settling_unfinished_plugin_effects_recursively_settles_nested_descendants() {
        let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
            name: "effect-recursive-settle".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let PublishedAdmission {
            node,
            path,
            tool: parent,
            ..
        } = fixture;
        let mut child = parent.admit_plugin_effect(1, "darwin", "{}").await.unwrap();
        child.start_running().await.unwrap();
        let grandchild = child
            .admit_plugin_effect(1, "decision", "{}")
            .await
            .unwrap();
        let child_id = child.plugin_effect_internal_id().to_owned();
        let grandchild_id = grandchild.plugin_effect_internal_id().to_owned();
        let settled = parent
            .settle_unfinished_plugin_effects(gents_protocol::tool_call::CancelCause::Interrupted)
            .await
            .unwrap();
        assert_eq!(settled, vec![grandchild_id, child_id]);
        let reloaded_child = ToolCallLifecycle::load_by_doc_id_as(
            node.clone(),
            parent.actor.clone(),
            child.doc_id().unwrap(),
            &parent.node_did,
            &parent.session_id,
            parent.requester_did.as_deref(),
        )
        .await
        .unwrap()
        .unwrap();
        let reloaded_grandchild = ToolCallLifecycle::load_by_doc_id_as(
            node.clone(),
            parent.actor.clone(),
            grandchild.doc_id().unwrap(),
            &parent.node_did,
            &parent.session_id,
            parent.requester_did.as_deref(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reloaded_child.state(), ToolCallState::Cancelled);
        assert_eq!(reloaded_grandchild.state(), ToolCallState::Cancelled);
        drop(owner);
        node.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(path);
    }

    #[nuclei::test]
    async fn live_background_ancestor_authorizes_nested_foreground_effects_and_prune_protection() {
        let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
            name: "effect-bg-nested".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let PublishedAdmission {
            node,
            path,
            tool: mut parent,
            ..
        } = fixture;
        let request_doc_id = parent.request_doc_id().unwrap().to_owned();
        parent.background().await.unwrap();
        let mut child = parent.admit_plugin_effect(1, "darwin", "{}").await.unwrap();
        child.start_running().await.unwrap();
        // Expire the parent request lease so only the live background ancestor
        // can authorize further nested admission and dispatch.
        let expired = (Utc::now() - chrono::Duration::seconds(60))
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        parent
            .access()
            .unwrap()
            .write(
                "test.expire_request_lease",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ execution_lease_expires_at: "{}" }}) {{ _docID }} }}"#,
                    escape_graphql_string(&request_doc_id),
                    escape_graphql_string(&expired),
                ),
            )
            .await
            .unwrap();
        let mut grandchild = child
            .admit_plugin_effect(1, "load_skill", "{}")
            .await
            .expect("live background ancestor must authorize nested foreground admission");
        grandchild
            .start_running()
            .await
            .expect("live background ancestor must authorize nested foreground dispatch");
        let child_names = gents_session::session::load_plugin_child_tool_names(
            &parent.access().unwrap(),
            &parent.node_did,
            &parent.session_id,
            parent.requester_did.as_deref(),
            &[parent.tool_call_id().to_owned()],
        )
        .await
        .unwrap();
        let names = child_names
            .get(parent.tool_call_id())
            .expect("root background call must attribute nested child tool names");
        assert!(names.iter().any(|name| name == "darwin"), "{names:?}");
        assert!(names.iter().any(|name| name == "load_skill"), "{names:?}");
        drop(owner);
        node.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(path);
    }
}
