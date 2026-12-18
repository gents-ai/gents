#[cfg(feature = "memory-embed")]
pub use gents_memory_embed::StaticEmbedder;
#[cfg(feature = "memory-embed")]
pub(crate) use gents_memory_embed::{EmbedError, DIMENSIONS, MODEL_ID};

#[cfg(not(feature = "memory-embed"))]
pub(crate) const MODEL_ID: &str = "";

#[cfg(not(feature = "memory-embed"))]
pub(crate) const DIMENSIONS: usize = 0;

#[cfg(not(feature = "memory-embed"))]
#[derive(Debug, thiserror::Error)]
#[error("the bundled embedding model is not compiled into this build")]
pub(crate) struct EmbedError;

#[cfg(not(feature = "memory-embed"))]
#[derive(Clone)]
pub struct StaticEmbedder;

#[cfg(not(feature = "memory-embed"))]
impl StaticEmbedder {
    pub(crate) async fn load() -> Result<Self, EmbedError> {
        Err(EmbedError)
    }

    pub(crate) async fn embed(&self, _texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedError> {
        Err(EmbedError)
    }

    pub(crate) async fn embed_one<S>(&self, _text: S) -> Result<Vec<f32>, EmbedError>
    where
        S: Into<String>,
    {
        Err(EmbedError)
    }
}
