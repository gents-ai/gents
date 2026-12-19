//! The OpenAI Responses wire: the request body of a completion request
//! ([`request_body`]) and its streamed response ([`ResponsesStream`]). No
//! I/O: a client sends the body and feeds the answer back.

mod output;
mod params;
mod request;
mod stream;

pub use request::{
    openai_assistant_message_id, openai_function_call_item_id, request_body, ResponsesDialect,
};
pub use stream::ResponsesStream;

#[cfg(test)]
mod tests;
