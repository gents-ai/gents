#[path = "suites/cli_adapter_interop_roundtrip.rs"]
mod cli_adapter_interop_roundtrip;
#[path = "suites/cli_background.rs"]
mod cli_background;
#[path = "suites/cli_eval_cluster.rs"]
mod cli_eval_cluster;
#[cfg(feature = "vera")]
#[path = "suites/cli_eval_cluster_shared_vera.rs"]
mod cli_eval_cluster_shared_vera;
#[path = "suites/cli_mcp_probe.rs"]
mod cli_mcp_probe;
#[path = "suites/cli_trace_export.rs"]
mod cli_trace_export;
