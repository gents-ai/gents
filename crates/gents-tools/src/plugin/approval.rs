#[cfg(test)]
use gents_documents::plugin_allowed as allowed;
#[cfg(test)]
use gents_protocol::operations::pack::BindAccess;
#[cfg(any(test, feature = "test-fixtures"))]
pub use gents_session::plugin_approval::testing;
pub use gents_session::plugin_approval::{
    ask, consent, decide, mark_listening, pending, pending_requests, prepare_listener, queue_dir,
    queue_dirs, Answer, CommandApproval, Consent, FilesystemApproval, Request, WAIT,
};
#[cfg(test)]
use gents_session::plugin_approval::{
    testing::{decide_with_clock, write_atomic},
    Decision, Queue,
};
#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::Duration;

pub mod workspace;

#[cfg(test)]
mod command_grant_contract_tests;

#[cfg(all(test, target_os = "macos"))]
mod command_browser_approval_tests;
