//! The OpenAI Chat Completions wire: the request body of a completion
//! request ([`request_body`]) and its streamed response ([`ChatStream`]). No
//! I/O: a client sends the body and feeds the answer back.

mod control_markup;
mod request;
mod stream;

pub use control_markup::is_control_markup;
pub(crate) use request::{body, is_visible, system_message, user_messages};
pub use request::{request_body, ChatDestination, ChatReasoningField};
pub use stream::ChatStream;

#[cfg(test)]
mod tests;
