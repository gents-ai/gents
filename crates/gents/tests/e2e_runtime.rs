#[path = "e2e_runtime/agent_workers.rs"]
mod agent_workers;
#[path = "e2e_runtime/approval_names_its_call.rs"]
mod approval_names_its_call;
#[path = "e2e_runtime/attachment_paths.rs"]
mod attachment_paths;
#[cfg(unix)]
#[path = "e2e_runtime/background_admission_contention.rs"]
mod background_admission_contention;
#[cfg(unix)]
#[path = "e2e_runtime/background_wake_eligibility.rs"]
mod background_wake_eligibility;
#[path = "e2e_runtime/client_submission_contention.rs"]
mod client_submission_contention;
#[path = "e2e_runtime/completion_retry_tape.rs"]
mod completion_retry_tape;
#[path = "e2e_runtime/concurrent_tool_call_storage.rs"]
mod concurrent_tool_call_storage;
#[cfg(unix)]
#[path = "e2e_runtime/continuation_process_control.rs"]
mod continuation_process_control;
#[path = "e2e_runtime/document_config_bootstrap.rs"]
mod document_config_bootstrap;
#[path = "e2e_runtime/effective_model_binding.rs"]
mod effective_model_binding;
#[path = "e2e_runtime/fork_invariants.rs"]
mod fork_invariants;
#[path = "e2e_runtime/interrupt_latch_contention.rs"]
mod interrupt_latch_contention;
#[path = "e2e_runtime/interrupt_partial_output.rs"]
mod interrupt_partial_output;
#[path = "e2e_runtime/memory_recall.rs"]
mod memory_recall;
#[path = "e2e_runtime/open_loop_compaction.rs"]
mod open_loop_compaction;
#[path = "e2e_runtime/own_tools_rebinding.rs"]
mod own_tools_rebinding;
#[path = "e2e_runtime/plaintext_reasoning_replay.rs"]
mod plaintext_reasoning_replay;
#[path = "e2e_runtime/provider_fixture_redaction.rs"]
mod provider_fixture_redaction;
#[path = "e2e_runtime/rendered_request_capture.rs"]
mod rendered_request_capture;
#[path = "e2e_runtime/request_id_survives_stubbing.rs"]
mod request_id_survives_stubbing;
#[path = "e2e_runtime/runtime_observability.rs"]
mod runtime_observability;
#[path = "e2e_runtime/schedule_snapshot_reconcile.rs"]
mod schedule_snapshot_reconcile;
#[path = "e2e_runtime/self_config_tools.rs"]
mod self_config_tools;
#[path = "e2e_runtime/sticky_prune_cursor.rs"]
mod sticky_prune_cursor;
#[path = "e2e_runtime/storage_budget.rs"]
mod storage_budget;

#[test]
fn provider_wire_fixtures_do_not_contain_credentials() {
    provider_fixture_redaction::provider_wire_fixtures_do_not_contain_credentials()
        .expect("provider wire fixtures should be redacted");
}

#[path = "e2e_runtime/question_reply.rs"]
mod question_reply;
#[path = "e2e_runtime/queue_management.rs"]
mod queue_management;
#[path = "e2e_runtime/steering_delivery.rs"]
mod steering_delivery;

#[path = "e2e_runtime/session_input_edit.rs"]
mod session_input_edit;

#[path = "e2e_runtime/enrollment_levels.rs"]
mod enrollment_levels;
#[path = "e2e_runtime/enrollment_renewal.rs"]
mod enrollment_renewal;

#[path = "e2e_runtime/goal_stop_conditions.rs"]
mod goal_stop_conditions;
#[path = "e2e_runtime/graceful_restart_resume.rs"]
mod graceful_restart_resume;
#[path = "e2e_runtime/lease_renewal_starvation.rs"]
mod lease_renewal_starvation;
#[path = "e2e_runtime/queued_user_turns.rs"]
mod queued_user_turns;
#[path = "e2e_runtime/session_head_observation.rs"]
mod session_head_observation;
#[path = "e2e_runtime/session_search_indexing.rs"]
mod session_search_indexing;
#[path = "e2e_runtime/working_folder_context.rs"]
mod working_folder_context;
#[cfg(unix)]
#[path = "e2e_runtime/yolo_is_engineer.rs"]
mod yolo_is_engineer;
