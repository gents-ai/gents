use super::{OrdinaryIndex, OrdinaryIndexField};

static AGENT_REQUEST_NODE_SESSION_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
];

static AGENT_REQUEST_NODE_RELATIONSHIPS_PENDING_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "relationships_pending",
        descending: false,
    },
];

static AGENT_REQUEST_NODE_LIFECYCLE_SESSION_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "lifecycle_state",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
];

static AGENT_REQUEST_NODE_TRIGGER_LIFECYCLE_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "lifecycle_state",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "caused_by_trigger_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "purpose",
        descending: false,
    },
];

static AGENT_REQUEST_TRIGGER_HISTORY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "caused_by_trigger_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "purpose",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "request_id",
        descending: true,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
];

static AGENT_REQUEST_PREDECESSOR_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "requester_did",
        descending: false,
    },
];

static AGENT_REQUEST_RETRY_CHILD_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "retry_parent_request",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "requester_did",
        descending: false,
    },
];

static MAILBOX_NODE_STATUS_ITEM_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "status",
        descending: false,
    },
    OrdinaryIndexField {
        name: "item_key",
        descending: false,
    },
];

static AGENT_OUTPUT_SOURCE_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "source",
        descending: false,
    },
];

static AGENT_OUTPUT_SOURCE_KEY_ORDINAL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "source_key",
        descending: false,
    },
    OrdinaryIndexField {
        name: "ordinal",
        descending: true,
    },
];

static AGENT_OUTPUT_CLOSE_SOURCE_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "is_close",
        descending: false,
    },
    OrdinaryIndexField {
        name: "source_key",
        descending: false,
    },
];

static AGENT_OUTPUT_CREATED_SOURCE_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: false,
    },
    OrdinaryIndexField {
        name: "source_key",
        descending: false,
    },
];

static MESSAGE_SESSION_SEQUENCE_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "sequence",
        descending: false,
    },
];

static MESSAGE_NODE_SESSION_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "message_key",
        descending: false,
    },
];

static SESSION_NODE_CREATED_SESSION_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: true,
    },
];

static TOOL_CALL_SESSION_ORDER_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "message_sequence",
        descending: false,
    },
    OrdinaryIndexField {
        name: "tool_call_key",
        descending: false,
    },
];

static TOOL_CALL_BACKGROUND_STATUS_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "await_mode",
        descending: false,
    },
    OrdinaryIndexField {
        name: "status",
        descending: false,
    },
];

static TOOL_CALL_SESSION_AWAIT_STATE_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "requester_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "await_mode",
        descending: false,
    },
    OrdinaryIndexField {
        name: "lifecycle_state",
        descending: false,
    },
];

static TOOL_CALL_JOB_PIN_NODE_SESSION_STARTED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "has_job_pin",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
];

static TOOL_CALL_JOB_PIN_SESSION_STARTED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "has_job_pin",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
];

static TOOL_CALL_JOB_PIN_NODE_STARTED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "has_job_pin",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
];

static TOOL_CALL_JOB_PIN_STARTED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "has_job_pin",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
];

static TOOL_CONTROL_CLAIM_AGENT_SETTLED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "agent_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "settled",
        descending: false,
    },
];

static SESSION_ARCHIVED_AT_FIELDS: &[OrdinaryIndexField<'static>] = &[OrdinaryIndexField {
    name: "archived_at",
    descending: false,
}];

static SESSION_STOPPED_AT_FIELDS: &[OrdinaryIndexField<'static>] = &[OrdinaryIndexField {
    name: "stopped_at",
    descending: false,
}];

/// The metrics scrape reads terminal inference calls that ended inside its
/// trailing window; without this range every scrape read every call.
static INFERENCE_CALL_TERMINAL_WINDOW_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "call_kind",
        descending: false,
    },
    OrdinaryIndexField {
        name: "ended_at",
        descending: false,
    },
];

static INFERENCE_CALL_NODE_BACKEND_MODEL_STATE_QUEUED_CALL_FIELDS: &[OrdinaryIndexField<
    'static,
>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "backend_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "model_name",
        descending: false,
    },
    OrdinaryIndexField {
        name: "call_state",
        descending: false,
    },
    OrdinaryIndexField {
        name: "queued_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "call_id",
        descending: true,
    },
];

static INFERENCE_CALL_NODE_BACKEND_QUEUED_CALL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "backend_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "queued_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "call_id",
        descending: true,
    },
];

static TOOL_CALL_REQUEST_NODE_STARTED_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "tool_call_key",
        descending: true,
    },
];

static TOOL_CALL_REQUEST_NODE_COMPLETED_KEY_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "completed_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "tool_call_key",
        descending: true,
    },
];

static INFERENCE_CALL_REQUEST_NODE_STARTED_CALL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "started_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "call_id",
        descending: true,
    },
];

static INFERENCE_CALL_REQUEST_NODE_ENDED_CALL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "ended_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "call_id",
        descending: true,
    },
];

static INFERENCE_CALL_ENDED_AT_CALL_ID_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "ended_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "call_id",
        descending: true,
    },
];

static RENDERED_REQUEST_CALL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "request_doc_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "turn_index",
        descending: false,
    },
    OrdinaryIndexField {
        name: "attempt",
        descending: false,
    },
];

static CALLBACK_INVOCATION_OWNER_AGENT_STATE_CREATED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "owner_node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "agent_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "lifecycle_state",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
];

static CALLBACK_RESULT_OWNER_AGENT_CREATED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "owner_node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "agent_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
];

static GOAL_NODE_STATUS_CREATED_GOAL_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "status",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: false,
    },
    OrdinaryIndexField {
        name: "goal_id",
        descending: false,
    },
];

static AGENT_REQUEST_NODE_SESSION_CREATED_REQUEST_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "node_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "session_id",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
    OrdinaryIndexField {
        name: "request_id",
        descending: true,
    },
];

static TRIGGER_FIRE_OWNER_EMIT_CREATED_FIELDS: &[OrdinaryIndexField<'static>] = &[
    OrdinaryIndexField {
        name: "owner_did",
        descending: false,
    },
    OrdinaryIndexField {
        name: "emit_outcome",
        descending: false,
    },
    OrdinaryIndexField {
        name: "created_at",
        descending: true,
    },
];

pub static ORDINARY_INDEXES: &[OrdinaryIndex<'static>] = &[
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_started_by_node_did_ASC",
        fields: &[OrdinaryIndexField {
            name: "started_by_node_did",
            descending: false,
        }],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_started_by_session_id_ASC",
        fields: &[OrdinaryIndexField {
            name: "started_by_session_id",
            descending: false,
        }],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_session_id_ASC",
        fields: &[OrdinaryIndexField {
            name: "session_id",
            descending: false,
        }],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_model_name_ASC",
        fields: &[OrdinaryIndexField {
            name: "model_name",
            descending: false,
        }],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_profile_id_ASC",
        fields: &[OrdinaryIndexField {
            name: "profile_id",
            descending: false,
        }],
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_kind_ended_at",
        fields: INFERENCE_CALL_TERMINAL_WINDOW_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_node_backend_queued_call",
        fields: INFERENCE_CALL_NODE_BACKEND_QUEUED_CALL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_node_backend_model_state_queued_call",
        fields: INFERENCE_CALL_NODE_BACKEND_MODEL_STATE_QUEUED_CALL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_ended_at_call_id",
        fields: INFERENCE_CALL_ENDED_AT_CALL_ID_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_request_node_started_call",
        fields: INFERENCE_CALL_REQUEST_NODE_STARTED_CALL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::INFERENCE_CALL_NAME,
        name: "InferenceCall_request_node_ended_call",
        fields: INFERENCE_CALL_REQUEST_NODE_ENDED_CALL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_session_sequence_key",
        fields: TOOL_CALL_SESSION_ORDER_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_request_node_started_key",
        fields: TOOL_CALL_REQUEST_NODE_STARTED_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_request_node_completed_key",
        fields: TOOL_CALL_REQUEST_NODE_COMPLETED_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_MESSAGE_NAME,
        name: "AgentMessage_session_sequence",
        fields: MESSAGE_SESSION_SEQUENCE_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_MESSAGE_NAME,
        name: "AgentMessage_node_session_message_key",
        fields: MESSAGE_NODE_SESSION_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_node_created_session",
        fields: SESSION_NODE_CREATED_SESSION_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_node_await_status",
        fields: TOOL_CALL_BACKGROUND_STATUS_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_stopped_at_ASC",
        fields: SESSION_STOPPED_AT_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_SESSION_NAME,
        name: "AgentSession_archived_at_ASC",
        fields: SESSION_ARCHIVED_AT_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_doc_id_source",
        fields: AGENT_OUTPUT_SOURCE_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_source_key_ordinal",
        fields: AGENT_OUTPUT_SOURCE_KEY_ORDINAL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_close_source_key",
        fields: AGENT_OUTPUT_CLOSE_SOURCE_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_OUTPUT_SEGMENT_NAME,
        name: "AgentOutputSegment_request_created_source_key",
        fields: AGENT_OUTPUT_CREATED_SOURCE_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_did_session_id",
        fields: AGENT_REQUEST_NODE_SESSION_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_did_relationships_pending",
        fields: AGENT_REQUEST_NODE_RELATIONSHIPS_PENDING_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_lifecycle_session",
        fields: AGENT_REQUEST_NODE_LIFECYCLE_SESSION_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_trigger_lifecycle",
        fields: AGENT_REQUEST_NODE_TRIGGER_LIFECYCLE_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_trigger_created_request",
        fields: AGENT_REQUEST_TRIGGER_HISTORY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_request_node_session_requester",
        fields: AGENT_REQUEST_PREDECESSOR_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_retry_parent_node_session_requester",
        fields: AGENT_REQUEST_RETRY_CHILD_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::MAILBOX_ITEM_NAME,
        name: "MailboxItem_node_status_item_key",
        fields: MAILBOX_NODE_STATUS_ITEM_KEY_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::RENDERED_REQUEST_NAME,
        name: "RenderedRequest_request_node_session_turn_attempt",
        fields: RENDERED_REQUEST_CALL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CONTROL_CLAIM_NAME,
        name: "AgentToolControlClaim_agent_did_settled",
        fields: TOOL_CONTROL_CLAIM_AGENT_SETTLED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_node_session_started",
        fields: TOOL_CALL_JOB_PIN_NODE_SESSION_STARTED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_session_started",
        fields: TOOL_CALL_JOB_PIN_SESSION_STARTED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_node_started",
        fields: TOOL_CALL_JOB_PIN_NODE_STARTED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_has_job_pin_started",
        fields: TOOL_CALL_JOB_PIN_STARTED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_TOOL_CALL_NAME,
        name: "AgentToolCall_node_session_requester_await_state",
        fields: TOOL_CALL_SESSION_AWAIT_STATE_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::CALLBACK_INVOCATION_NAME,
        name: "CallbackInvocation_owner_agent_state_created",
        fields: CALLBACK_INVOCATION_OWNER_AGENT_STATE_CREATED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::CALLBACK_RESULT_NAME,
        name: "CallbackResult_owner_agent_created",
        fields: CALLBACK_RESULT_OWNER_AGENT_CREATED_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::GOAL_NAME,
        name: "Goal_node_status_created_goal",
        fields: GOAL_NODE_STATUS_CREATED_GOAL_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::AGENT_REQUEST_NAME,
        name: "AgentRequest_node_session_created_request",
        fields: AGENT_REQUEST_NODE_SESSION_CREATED_REQUEST_FIELDS,
    },
    OrdinaryIndex {
        collection: gents_protocol::schemas::TRIGGER_FIRE_NAME,
        name: "TriggerFire_owner_emit_created",
        fields: TRIGGER_FIRE_OWNER_EMIT_CREATED_FIELDS,
    },
];
