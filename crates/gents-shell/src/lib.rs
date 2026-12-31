//! Client adapter layer: terminal user interface and interactive shell for Gents.
//!
//! Presents sessions, transcripts, and slash commands over `ratatui`.

mod alert;
pub mod app;
mod backend;
mod caret;
pub mod cli;
pub mod commands;
pub mod draw;
pub mod filter;
mod herdr;
pub mod host;
pub mod jump;
pub mod keys;
pub mod layout;
pub mod picker;
pub mod resume;
pub mod sample;
pub mod session_file;
pub mod source;
pub mod terminal;
#[cfg(test)]
mod testing;
