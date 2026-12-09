//! The OpenRouter wire: Chat Completions with OpenRouter's content parts and
//! its `reasoning_details`, which carry a model's reasoning back to it. The
//! stream is [`ChatStream::openrouter`](crate::openai_chat_wire::ChatStream).

mod reasoning;
mod request;

pub(crate) use reasoning::StreamedDetails;
pub use request::request_body;

#[cfg(test)]
mod tests;
