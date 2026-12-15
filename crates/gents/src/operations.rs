//! Callable entry points for the operations `gents_protocol::operations`
//! declares. Front ends call these; the owners below keep the behaviour, and
//! none of them names this module.

pub mod agent;
pub use gents_session::operations::mcp_service;
pub mod request;
pub use gents_session::operations::skill;
pub use gents_session::operations::tools;
