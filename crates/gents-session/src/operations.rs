//! Handlers for the operations `gents_protocol::operations` declares over the
//! documents this crate owns. Every client calls these.

pub mod agent;
pub mod document;
pub mod mcp_service;
pub mod question;
pub mod removal;
pub mod request;
pub mod retention;
pub mod session;
pub mod session_access;
pub mod skill;
pub mod tools;
