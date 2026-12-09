//! Stateless Google Interactions API wire codec (`v1beta/interactions:createPerUserQuota`).

pub mod error;
pub mod models;
pub mod request;
pub mod stream;

#[cfg(test)]
mod tests;

pub use error::{classify_http_error, GoogleInteractionsError};
pub use models::{
    clamp_thinking_level, default_model_name, GoogleAiUltraModel, GOOGLE_AI_ULTRA_MODELS,
};
pub use request::{request_body, SKIP_THOUGHT_SIGNATURE};
pub use stream::GoogleInteractionsStream;
