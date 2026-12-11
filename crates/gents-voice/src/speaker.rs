use std::sync::Arc;

use gents_documents::VoiceSpeech;
use tokio::sync::{mpsc, Mutex};

use crate::media::Media;
use crate::speech::Services;
use crate::VoiceError;

/// Sentences waiting for synthesis; a reply rarely queues more than a few.
const QUEUED_SENTENCES: usize = 64;
/// Synthesized pieces waiting to be handed to the media host.
const QUEUED_PIECES: usize = 16;

struct Say {
    generation: u64,
    utterance: String,
    text: String,
}

/// What the speaker reports back to the conversation.
pub enum Said {
    /// `samples` of `utterance` have reached the media host so far.
    Progress { utterance: String, samples: u64 },
    /// The utterance will not play: synthesis failed.
    Failed {
        utterance: String,
        error: VoiceError,
    },
}

/// Speaks sentences one after another. A hush takes the same lock as each
/// handoff to the media host, so nothing queued before a hush plays after it.
pub struct Speaker {
    queue: mpsc::Sender<Say>,
    handoff: Arc<Mutex<u64>>,
}

impl Speaker {
    pub fn start(
        media: Arc<Media>,
        services: Services,
        speech: VoiceSpeech,
    ) -> (Self, mpsc::UnboundedReceiver<Said>) {
        let (queue, mut sentences) = mpsc::channel::<Say>(QUEUED_SENTENCES);
        let (said, reports) = mpsc::unbounded_channel();
        let handoff = Arc::new(Mutex::new(0u64));
        let generation = handoff.clone();
        tokio::spawn(async move {
            while let Some(say) = sentences.recv().await {
                if *generation.lock().await != say.generation {
                    continue;
                }
                let (pieces, mut synthesized) = mpsc::channel(QUEUED_PIECES);
                let synthesis = {
                    let services = services.clone();
                    let speech = speech.clone();
                    let text = say.text.clone();
                    tokio::spawn(async move { services.synthesize(&speech, &text, &pieces).await })
                };
                let mut samples = 0u64;
                let mut hushed = false;
                while let Some(piece) = synthesized.recv().await {
                    let current = generation.lock().await;
                    if *current != say.generation {
                        hushed = true;
                        break;
                    }
                    if media.speak(&say.utterance, &piece, false).await.is_err() {
                        hushed = true;
                        break;
                    }
                    drop(current);
                    samples += piece.len() as u64;
                    let _ = said.send(Said::Progress {
                        utterance: say.utterance.clone(),
                        samples,
                    });
                }
                synthesis.abort();
                if hushed {
                    continue;
                }
                match synthesis.await {
                    Ok(Ok(())) | Err(_) => {}
                    Ok(Err(error)) => {
                        let _ = said.send(Said::Failed {
                            utterance: say.utterance.clone(),
                            error,
                        });
                    }
                }
                let current = generation.lock().await;
                if *current == say.generation && samples > 0 {
                    if let Err(error) = media.speak(&say.utterance, &[], true).await {
                        let _ = said.send(Said::Failed {
                            utterance: say.utterance.clone(),
                            error,
                        });
                    }
                } else if samples == 0 {
                    let _ = said.send(Said::Failed {
                        utterance: say.utterance.clone(),
                        error: VoiceError::Speech("no audio".into()),
                    });
                }
            }
        });
        (Self { queue, handoff }, reports)
    }

    pub async fn say(&self, utterance: String, text: String) -> Result<(), VoiceError> {
        let generation = *self.handoff.lock().await;
        self.queue
            .send(Say {
                generation,
                utterance,
                text,
            })
            .await
            .map_err(|_| VoiceError::Speech("The speaker stopped.".into()))
    }

    /// Drops every queued sentence and stops playback.
    pub async fn hush(
        &self,
        media: &Media,
    ) -> Result<gents_protocol::client_media::MediaHushed, VoiceError> {
        let mut generation = self.handoff.lock().await;
        *generation += 1;
        media.hush().await
    }
}
