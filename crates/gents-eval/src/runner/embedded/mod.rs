pub mod executor;
pub mod home;
mod inspect;
mod live;
mod live_context;
pub mod observe;
mod transcript;
mod transcript_fetch;

pub use executor::outcome::provider_reason_from_failure;
pub use executor::{
    boot_dedicated_child_cluster, capture_on_cluster, BootClusterOptions, ClusterReadyHook,
    EmbeddedExecutor, HostDrivenExecutor, MultiTenantProvisioner, NodeBackend,
};
pub use gents::runtime::embedded::{
    boot_runtime, wait_for_runtime_ready, EmbeddedHome, RunningRuntime,
};
pub use inspect::{
    inspect_retained_requests, RetainedRequest, POOLED_EVIDENCE_FILE, POOLED_REQUESTS_FILE,
    POOLED_TRANSCRIPT_FILE,
};
pub use observe::{
    classify_request_outcome, evidence_query, inference_sample_query,
    request_evidence_from_query_data, request_evidence_from_sources, InferenceCallEvidence,
    MessageEvidence, NoHook, ObservationHook, RequestEvidence, ResponseEvidence,
    TerminalObservation, ToolCallEvidence,
};
pub use transcript::{
    export_retained_transcript, export_retained_transcripts, AssistantOutput, ChildRequest,
    ContextReductions, ProviderCall, Reduction, StageTranscript, TokenUsage, ToolCallCounts,
    TranscriptCalls, TranscriptExport, TranscriptOptions, TrialTranscript,
};
