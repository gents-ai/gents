use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Result};

use gents_protocol::client_media::{MediaHushed, MAX_QUEUED_SECONDS};

/// Utterances queued and not yet spoken.
const MAX_UTTERANCES: usize = 256;

/// Sample indices count every sample ever queued. The device thread advances
/// `position` past each sample it renders or discards; a hush moves
/// `discard_until` to the end of the queue.
#[derive(Default)]
struct Cursor {
    position: AtomicU64,
    discard_until: AtomicU64,
}

struct Queued {
    utterance: String,
    start: u64,
    end: u64,
    complete: bool,
}

/// The client side of the speech queue.
pub struct Speaker {
    producer: rtrb::Producer<f32>,
    cursor: Arc<Cursor>,
    written: u64,
    discarded: u64,
    limit: u64,
    queued: VecDeque<Queued>,
    hushed_open: Option<String>,
    rate: u32,
}

/// The device side of the speech queue.
pub struct Render {
    consumer: rtrb::Consumer<f32>,
    cursor: Arc<Cursor>,
}

/// The ring holds twice the queue limit, so speech queued right after a hush
/// fits while the device thread still has the hushed samples to discard.
pub fn queue(rate: u32) -> (Speaker, Render) {
    let limit = u64::from(rate) * u64::from(MAX_QUEUED_SECONDS);
    let (producer, consumer) = rtrb::RingBuffer::new(2 * limit as usize);
    let cursor = Arc::new(Cursor::default());
    (
        Speaker {
            producer,
            cursor: cursor.clone(),
            written: 0,
            discarded: 0,
            limit,
            queued: VecDeque::new(),
            hushed_open: None,
            rate,
        },
        Render { consumer, cursor },
    )
}

impl Render {
    /// Runs on the device's real-time thread: it neither locks nor allocates.
    /// Silence fills whatever the queue cannot, and whatever a hush dropped
    /// while this pass was copying it.
    pub fn fill(&mut self, output: &mut [f32]) {
        let mut position = self.cursor.position.load(Ordering::Relaxed);
        let discard = self.cursor.discard_until.load(Ordering::Acquire);
        if position < discard {
            let skip = usize::try_from(discard - position)
                .unwrap_or(usize::MAX)
                .min(self.consumer.slots());
            if let Ok(chunk) = self.consumer.read_chunk(skip) {
                chunk.commit_all();
                position += skip as u64;
            }
        }
        let available = output.len().min(self.consumer.slots());
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            let (first, second) = chunk.as_slices();
            output[..first.len()].copy_from_slice(first);
            output[first.len()..available].copy_from_slice(second);
            chunk.commit_all();
        }
        output[available..].fill(0.0);
        let hushed = self.cursor.discard_until.load(Ordering::Acquire);
        if hushed > position {
            let silenced =
                usize::try_from(hushed - position).map_or(available, |count| count.min(available));
            output[..silenced].fill(0.0);
        }
        self.cursor
            .position
            .store(position + available as u64, Ordering::Release);
    }
}

impl Speaker {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Queues `samples` behind everything already queued. An utterance is
    /// continued until a chunk marks its end; another utterance cannot start
    /// before then, and cannot start empty.
    pub fn speak(&mut self, utterance: String, samples: &[f32], end: bool) -> Result<()> {
        if self.hushed_open.as_deref() == Some(utterance.as_str()) {
            if end {
                self.hushed_open = None;
            }
            return Ok(());
        }
        self.hushed_open = None;
        let continues = match self.queued.back() {
            Some(last) if !last.complete => {
                ensure!(
                    last.utterance == utterance,
                    "Finish the current utterance before speaking another."
                );
                true
            }
            _ => false,
        };
        ensure!(
            continues || !samples.is_empty(),
            "An utterance starts with speech audio."
        );
        ensure!(
            continues || self.queued.len() < MAX_UTTERANCES,
            "Too many utterances are queued. Hush or wait for them to play."
        );
        let pending = self.written
            - self
                .cursor
                .position
                .load(Ordering::Acquire)
                .max(self.discarded);
        ensure!(
            pending + samples.len() as u64 <= self.limit && self.producer.slots() >= samples.len(),
            "Too much speech is queued. Hush or wait for it to play."
        );
        if let Ok(mut chunk) = self.producer.write_chunk(samples.len()) {
            let (first, second) = chunk.as_mut_slices();
            let split = first.len();
            first.copy_from_slice(&samples[..split]);
            second.copy_from_slice(&samples[split..]);
            chunk.commit_all();
        }
        let start = self.written;
        self.written += samples.len() as u64;
        if continues {
            let last = self.queued.back_mut().expect("continued utterance");
            last.end = self.written;
            last.complete = end;
        } else {
            self.queued.push_back(Queued {
                utterance,
                start,
                end: self.written,
                complete: end,
            });
        }
        Ok(())
    }

    /// Drops every queued sample. Samples the device already took are past
    /// recall, so `played_millis` can differ from what was heard by one device
    /// buffer. Returns any utterances already completed before the hush alongside
    /// the interrupted utterance, using a single cursor read.
    pub fn hush(&mut self) -> (Vec<String>, MediaHushed) {
        let position = self.cursor.position.load(Ordering::Acquire);
        self.discarded = self.written;
        self.cursor
            .discard_until
            .store(self.written, Ordering::Release);
        let mut spoken = Vec::new();
        let mut playing: Option<Queued> = None;
        self.hushed_open = None;
        for queued in self.queued.drain(..) {
            if queued.complete && queued.end <= position {
                spoken.push(queued.utterance);
                continue;
            }
            if !queued.complete {
                self.hushed_open = Some(queued.utterance.clone());
            }
            if playing.is_none() {
                playing = Some(queued);
            }
        }
        let hushed = match playing {
            Some(queued) => MediaHushed {
                played_millis: self.millis(position.clamp(queued.start, queued.end) - queued.start),
                utterance: Some(queued.utterance),
            },
            None => MediaHushed {
                utterance: None,
                played_millis: 0,
            },
        };
        (spoken, hushed)
    }

    /// The utterances whose last sample the device has taken since the last call.
    pub fn spoken(&mut self) -> Vec<String> {
        let position = self.cursor.position.load(Ordering::Acquire);
        let mut spoken = Vec::new();
        while self
            .queued
            .front()
            .is_some_and(|queued| queued.complete && queued.end <= position)
        {
            spoken.extend(self.queued.pop_front().map(|queued| queued.utterance));
        }
        spoken
    }

    fn millis(&self, samples: u64) -> u32 {
        u32::try_from(samples * 1000 / u64::from(self.rate)).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(render: &mut Render, samples: usize) -> Vec<f32> {
        let mut output = vec![1.0; samples];
        render.fill(&mut output);
        output
    }

    #[test]
    fn utterances_play_in_order_and_are_spoken_once_their_end_is_taken() {
        let (mut speaker, mut device) = queue(1000);
        speaker.speak("a".into(), &[0.1, 0.2], false).unwrap();
        assert_eq!(render(&mut device, 3), [0.1, 0.2, 0.0]);
        assert!(speaker.spoken().is_empty());
        speaker.speak("a".into(), &[0.3], true).unwrap();
        speaker.speak("b".into(), &[0.4, 0.5], true).unwrap();
        assert_eq!(render(&mut device, 2), [0.3, 0.4]);
        assert_eq!(speaker.spoken(), ["a"]);
        assert_eq!(render(&mut device, 2), [0.5, 0.0]);
        assert_eq!(speaker.spoken(), ["b"]);
        assert!(speaker.spoken().is_empty());
    }

    #[test]
    fn an_empty_final_chunk_ends_an_utterance_already_played() {
        let (mut speaker, mut device) = queue(1000);
        speaker.speak("a".into(), &[0.1], false).unwrap();
        render(&mut device, 4);
        speaker.speak("a".into(), &[], true).unwrap();
        assert_eq!(speaker.spoken(), ["a"]);
    }

    #[test]
    fn another_utterance_waits_for_the_current_one_to_end() {
        let (mut speaker, _device) = queue(1000);
        speaker.speak("a".into(), &[0.1], false).unwrap();
        assert!(speaker.speak("b".into(), &[0.2], true).is_err());
    }

    #[test]
    fn an_utterance_cannot_start_empty_and_their_number_is_bounded() {
        let (mut speaker, _device) = queue(1000);
        assert!(speaker.speak("a".into(), &[], true).is_err());
        for index in 0..MAX_UTTERANCES {
            speaker.speak(format!("u{index}"), &[0.1], true).unwrap();
        }
        assert!(speaker.speak("over".into(), &[0.1], true).is_err());
    }

    #[test]
    fn hush_drops_the_queue_and_reports_the_utterance_it_cut() {
        let (mut speaker, mut device) = queue(1000);
        speaker.speak("a".into(), &[0.1; 10], true).unwrap();
        speaker.speak("b".into(), &[0.2; 10], true).unwrap();
        render(&mut device, 13);
        let (spoken, hushed) = speaker.hush();
        assert_eq!(spoken, ["a"]);
        assert_eq!(hushed.utterance.as_deref(), Some("b"));
        assert_eq!(hushed.played_millis, 3);
        assert_eq!(render(&mut device, 4), [0.0; 4]);
        assert!(speaker.spoken().is_empty());
        speaker.speak("c".into(), &[0.3], true).unwrap();
        assert_eq!(render(&mut device, 2), [0.3, 0.0]);
        assert_eq!(speaker.spoken(), ["c"]);
    }

    #[test]
    fn hush_with_nothing_playing_names_no_utterance() {
        let (mut speaker, mut device) = queue(1000);
        speaker.speak("a".into(), &[0.1], true).unwrap();
        render(&mut device, 2);
        let (spoken, hushed) = speaker.hush();
        assert_eq!(spoken, ["a"]);
        assert_eq!(hushed.utterance, None);
        assert_eq!(hushed.played_millis, 0);
    }

    #[test]
    fn late_chunks_of_a_hushed_incomplete_utterance_are_dropped() {
        let (mut speaker, mut device) = queue(1000);
        speaker.speak("a".into(), &[0.1; 4], false).unwrap();
        let (spoken, hushed) = speaker.hush();
        assert!(spoken.is_empty());
        assert_eq!(hushed.utterance.as_deref(), Some("a"));
        // Trailing chunks of the hushed utterance must not play as new speech.
        speaker.speak("a".into(), &[0.2; 4], false).unwrap();
        speaker.speak("a".into(), &[0.3; 4], true).unwrap();
        assert_eq!(render(&mut device, 8), [0.0; 8]);
        assert!(speaker.spoken().is_empty());
        // A new utterance plays normally afterward.
        speaker.speak("b".into(), &[0.4], true).unwrap();
        assert_eq!(render(&mut device, 2), [0.4, 0.0]);
        assert_eq!(speaker.spoken(), ["b"]);
    }

    #[test]
    fn a_full_queue_refuses_speech_without_queueing_part_of_it() {
        let (mut speaker, mut device) = queue(1);
        let capacity = MAX_QUEUED_SECONDS as usize;
        assert!(speaker
            .speak("a".into(), &vec![0.5; capacity + 1], true)
            .is_err());
        speaker
            .speak("a".into(), &vec![0.5; capacity], true)
            .unwrap();
        assert_eq!(
            render(&mut device, capacity + 1).iter().sum::<f32>(),
            0.5 * capacity as f32
        );
    }
}
