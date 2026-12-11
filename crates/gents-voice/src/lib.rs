//! A hands-free voice conversation with an agent: the microphone stays open
//! through `gents-media-host`, a pause ends the user's turn, the reply is
//! spoken sentence by sentence, and talking over it stops it. The decisions
//! are the Lean model `Voice` (`decide`).

pub mod decide;
mod engine;
mod listen;
mod media;
mod note;
mod sentences;
mod speaker;
mod speech;
#[cfg(test)]
mod test_support;

pub use decide::Phase;
pub use engine::{start, Agent, Turn, TurnEvent, Voice};
pub use note::without_note;

#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("voice audio: {0}")]
    Media(String),
    #[error("voice audio: {0}")]
    Io(#[from] std::io::Error),
    #[error("transcription: {0}")]
    Transcription(String),
    #[error("speech: {0}")]
    Speech(String),
    #[error("voice profile: {0}")]
    Profile(String),
    #[error("{0}")]
    Agent(String),
}
