use gents::support;

#[path = "automation_script_composition.rs"]
mod automation_script_composition;
#[path = "client_journal_isolation.rs"]
mod client_journal_isolation;
#[path = "conformance.rs"]
mod conformance;
#[path = "dataset_export.rs"]
mod dataset_export;
#[path = "e2e_background.rs"]
mod e2e_background;
#[path = "e2e_lifecycle.rs"]
mod e2e_lifecycle;
#[cfg(feature = "live-e2e")]
#[path = "e2e_live.rs"]
mod e2e_live;
#[path = "e2e_runtime.rs"]
mod e2e_runtime;
#[path = "misc.rs"]
mod misc;
#[path = "observe_script_composition.rs"]
mod observe_script_composition;
#[path = "owned_loop.rs"]
mod owned_loop;
#[path = "queue_goals.rs"]
mod queue_goals;
#[path = "root_candidate_boundaries.rs"]
mod root_candidate_boundaries;
#[cfg(feature = "live-e2e")]
#[path = "trigger_delivery_live.rs"]
mod trigger_delivery_live;
