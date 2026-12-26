use super::{OrdinaryIndex, OrdinaryIndexField};

const fn asc(name: &'static str) -> OrdinaryIndexField<'static> {
    OrdinaryIndexField {
        name,
        descending: false,
    }
}

const fn desc(name: &'static str) -> OrdinaryIndexField<'static> {
    OrdinaryIndexField {
        name,
        descending: true,
    }
}

pub static ORDINARY_INDEXES: &[OrdinaryIndex<'static>] = &[
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_started_by_node_did_ASC",
        fields: &[asc("started_by_node_did")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_started_by_session_id_ASC",
        fields: &[asc("started_by_session_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_session_id_ASC",
        fields: &[asc("session_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_model_name_ASC",
        fields: &[asc("model_name")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_profile_id_ASC",
        fields: &[asc("profile_id")],
    },
    // The metrics scrape reads terminal inference calls that ended inside its
    // trailing window; without this range every scrape read every call.
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_kind_ended_at",
        fields: &[asc("call_kind"), asc("ended_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_node_backend_queued_call",
        fields: &[
            asc("node_did"),
            asc("backend_id"),
            desc("queued_at"),
            desc("call_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_node_backend_model_state_queued_call",
        fields: &[
            asc("node_did"),
            asc("backend_id"),
            asc("model_name"),
            asc("call_state"),
            desc("queued_at"),
            desc("call_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_ended_at_call_id",
        fields: &[desc("ended_at"), desc("call_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_request_node_started_call",
        fields: &[
            asc("request_doc_id"),
            asc("node_did"),
            desc("started_at"),
            desc("call_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_request_node_ended_call",
        fields: &[
            asc("request_doc_id"),
            asc("node_did"),
            desc("ended_at"),
            desc("call_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_node_kind_session_queued_seq_call",
        fields: &[
            asc("node_did"),
            asc("call_kind"),
            asc("session_id"),
            desc("queued_at"),
            desc("call_seq"),
            desc("call_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_session_sequence_key",
        fields: &[
            asc("session_id"),
            asc("message_sequence"),
            asc("tool_call_key"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_node_session_requester_sequence_key",
        fields: &[
            asc("node_did"),
            asc("session_id"),
            asc("requester_did"),
            asc("message_sequence"),
            asc("tool_call_key"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_request_node_started_key",
        fields: &[
            asc("request_doc_id"),
            asc("node_did"),
            desc("started_at"),
            desc("tool_call_key"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_request_node_completed_key",
        fields: &[
            asc("request_doc_id"),
            asc("node_did"),
            desc("completed_at"),
            desc("tool_call_key"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_MESSAGE_NAME,
        name: "AgentMessage_session_sequence",
        fields: &[asc("session_id"), asc("sequence")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_MESSAGE_NAME,
        name: "AgentMessage_node_session_message_key",
        fields: &[asc("node_did"), asc("session_id"), asc("message_key")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_MESSAGE_NAME,
        name: "AgentMessage_node_session_request_sequence",
        fields: &[
            asc("node_did"),
            asc("session_id"),
            asc("request_doc_id"),
            asc("sequence"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_node_created_session",
        fields: &[asc("node_did"), desc("created_at"), desc("session_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_node_await_status",
        fields: &[asc("node_did"), asc("await_mode"), asc("status")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_stopped_at_ASC",
        fields: &[asc("stopped_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_archived_at_ASC",
        fields: &[asc("archived_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_doc_id_source",
        fields: &[asc("request_doc_id"), asc("source")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_source_key_ordinal",
        fields: &[asc("request_doc_id"), asc("source_key"), desc("ordinal")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_close_source_key",
        fields: &[asc("request_doc_id"), asc("is_close"), asc("source_key")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_created_source_key",
        fields: &[asc("request_doc_id"), asc("created_at"), asc("source_key")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_did_session_id",
        fields: &[asc("node_did"), asc("session_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_did_relationships_pending",
        fields: &[asc("node_did"), asc("relationships_pending")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_lifecycle_session",
        fields: &[asc("lifecycle_state"), asc("node_did"), asc("session_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_trigger_lifecycle",
        fields: &[
            asc("lifecycle_state"),
            asc("node_did"),
            asc("caused_by_trigger_id"),
            asc("purpose"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_trigger_created_request",
        fields: &[
            asc("node_did"),
            asc("caused_by_trigger_id"),
            asc("purpose"),
            desc("created_at"),
            desc("request_id"),
            asc("session_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_request_node_session_requester",
        fields: &[
            asc("request_id"),
            asc("node_did"),
            asc("session_id"),
            asc("requester_did"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_retry_parent_node_session_requester",
        fields: &[
            asc("retry_parent_request"),
            asc("node_did"),
            asc("session_id"),
            asc("requester_did"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::MAILBOX_ITEM_NAME,
        name: "MailboxItem_node_status_item_key",
        fields: &[asc("node_did"), asc("status"), asc("item_key")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::RENDERED_REQUEST_NAME,
        name: "RenderedRequest_request_node_session_turn_attempt",
        fields: &[
            asc("request_doc_id"),
            asc("node_did"),
            asc("session_id"),
            asc("turn_index"),
            asc("attempt"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::RENDERED_REQUEST_BLOCK_NAME,
        name: "RenderedRequestBlock_content_key_session_doc_id",
        fields: &[asc("content_key"), asc("session_doc_id")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CONTROL_CLAIM_NAME,
        name: "AgentToolControlClaim_agent_did_settled",
        fields: &[asc("agent_did"), asc("settled")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_node_session_started",
        fields: &[
            asc("has_job_pin"),
            asc("node_did"),
            asc("session_id"),
            desc("started_at"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_session_started",
        fields: &[asc("has_job_pin"), asc("session_id"), desc("started_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_node_started",
        fields: &[asc("has_job_pin"), asc("node_did"), desc("started_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_started",
        fields: &[asc("has_job_pin"), desc("started_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_node_session_requester_await_state",
        fields: &[
            asc("node_did"),
            asc("session_id"),
            asc("requester_did"),
            asc("await_mode"),
            asc("lifecycle_state"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::CALLBACK_INVOCATION_NAME,
        name: "CallbackInvocation_owner_agent_state_created",
        fields: &[
            asc("owner_node_did"),
            asc("agent_did"),
            asc("lifecycle_state"),
            desc("created_at"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::CALLBACK_RESULT_NAME,
        name: "CallbackResult_owner_agent_created",
        fields: &[asc("owner_node_did"), asc("agent_did"), desc("created_at")],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::GOAL_NAME,
        name: "Goal_node_status_created_goal",
        fields: &[
            asc("node_did"),
            asc("status"),
            asc("created_at"),
            asc("goal_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_session_created_request",
        fields: &[
            asc("node_did"),
            asc("session_id"),
            desc("created_at"),
            desc("request_id"),
        ],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::TRIGGER_FIRE_NAME,
        name: "TriggerFire_owner_emit_created",
        fields: &[asc("owner_did"), asc("emit_outcome"), desc("created_at")],
    },
];
