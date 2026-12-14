use std::collections::VecDeque;

/// The listener runs at this rate: earshot's, and what transcription is sent.
pub const RATE: u32 = 16_000;
/// earshot scores 16 ms frames.
const FRAME: usize = 256;
const FRAME_MILLIS: u32 = 16;
/// Three voiced frames in a row make a run; a single loud frame does not.
const RUN_FRAMES: u32 = 3;
/// Audio kept from before a run starts, so its first syllable is transcribed.
const PREROLL: usize = (RATE as usize) * 3 / 10;
/// Silence kept around the speech in a trimmed turn.
const MARGIN: usize = (RATE as usize) / 10;

/// What the listener scores with, from the resolved voice script. The numbers
/// are the pack's: a different microphone or language may need different ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    /// A frame scored at least this is voiced. Measured against Silero on 60
    /// recorded phrases: onset 32 ms later at p50, speech ends 64 ms earlier.
    pub voiced: f32,
    /// A run quieter than this RMS (-36 dBFS) is not the user. Measured
    /// through a voice-processed headset: speech -21 to -29 dBFS; echo
    /// residue, breaths and clicks -42 dBFS and quieter.
    pub loud_rms: f64,
    /// Audio quieter than this RMS (-60 dBFS) is silence when trimming a turn.
    pub silent_rms: f64,
}

/// Where the microphone is, after the latest frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    /// How long the current voiced run has lasted; zero outside one.
    pub run_millis: u32,
    /// How long since the last frame of a voiced run.
    pub pause_millis: u32,
    /// Whether the current run is loud enough to be the user.
    pub loud: bool,
}

pub struct Listener {
    levels: Levels,
    detector: earshot::Detector,
    leftover: Vec<i16>,
    run: u32,
    /// Summed squares of the current run's samples.
    run_energy: f64,
    pause: u32,
    runs: u64,
    preroll: VecDeque<i16>,
    turn: Option<Vec<i16>>,
    /// Voiced frames since the turn opened, counting the run that opened it.
    voiced: u32,
}

impl Listener {
    pub fn new(levels: Levels) -> Self {
        Self {
            levels,
            detector: earshot::Detector::default(),
            leftover: Vec::with_capacity(FRAME),
            run: 0,
            run_energy: 0.0,
            pause: u32::MAX / 2,
            runs: 0,
            preroll: VecDeque::with_capacity(PREROLL),
            turn: None,
            voiced: 0,
        }
    }
}

impl Listener {
    /// Scores 16 kHz samples and records them into the open turn.
    pub fn push(&mut self, samples: &[i16]) -> Observation {
        match &mut self.turn {
            Some(turn) => turn.extend_from_slice(samples),
            None => {
                let overflow = (self.preroll.len() + samples.len()).saturating_sub(PREROLL);
                self.preroll.drain(..overflow.min(self.preroll.len()));
                self.preroll
                    .extend(samples.iter().rev().take(PREROLL).rev());
            }
        }
        let mut rest = samples;
        while !rest.is_empty() {
            let take = (FRAME - self.leftover.len()).min(rest.len());
            self.leftover.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.leftover.len() == FRAME {
                let voiced =
                    self.detector.predict(self.leftover.as_slice()).as_f32() >= self.levels.voiced;
                self.run_energy = if voiced {
                    self.run_energy + energy(&self.leftover)
                } else {
                    0.0
                };
                self.leftover.clear();
                self.run = if voiced { self.run + 1 } else { 0 };
                if voiced && self.turn.is_some() {
                    self.voiced += 1;
                }
                if self.run == RUN_FRAMES {
                    self.runs += 1;
                }
                self.pause = if self.run >= RUN_FRAMES {
                    0
                } else {
                    self.pause.saturating_add(1)
                };
            }
        }
        self.observation()
    }

    pub fn observation(&self) -> Observation {
        Observation {
            run_millis: if self.run >= RUN_FRAMES {
                self.run * FRAME_MILLIS
            } else {
                0
            },
            pause_millis: self.pause.saturating_mul(FRAME_MILLIS),
            loud: self.run > 0
                && self.run_energy / f64::from(self.run * FRAME as u32)
                    >= self.levels.loud_rms * self.levels.loud_rms,
        }
    }

    /// How many voiced runs have started so far.
    pub fn runs(&self) -> u64 {
        self.runs
    }

    /// Starts recording a turn, from the preroll on.
    pub fn open_turn(&mut self) {
        self.turn = Some(self.preroll.drain(..).collect());
        self.voiced = self.run;
    }

    /// How much of the open turn was voiced.
    pub fn voiced_millis(&self) -> u32 {
        self.voiced * FRAME_MILLIS
    }

    pub fn turn(&self) -> Option<&[i16]> {
        self.turn.as_deref()
    }

    pub fn close_turn(&mut self) {
        self.turn = None;
    }
}

fn energy(samples: &[i16]) -> f64 {
    samples
        .iter()
        .map(|sample| f64::from(*sample).powi(2))
        .sum()
}

/// The part of a turn between its first and last sound, with a margin of
/// silence; `None` when it is all silence. Transcription turns silence into
/// words nobody said.
pub fn speech_span(turn: &[i16], silent_rms: f64) -> Option<&[i16]> {
    let sounding = |frame: &[i16]| energy(frame) / frame.len() as f64 >= silent_rms * silent_rms;
    let first = turn.chunks(FRAME).position(sounding)?;
    let last = turn.chunks(FRAME).rposition(sounding)?;
    let start = (first * FRAME).saturating_sub(MARGIN);
    let end = ((last + 1) * FRAME + MARGIN).min(turn.len());
    Some(&turn[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels() -> Levels {
        Levels {
            voiced: 0.7,
            loud_rms: 519.0,
            silent_rms: 33.0,
        }
    }

    #[test]
    fn silence_is_never_a_run_and_the_pause_grows() {
        let mut listener = Listener::new(levels());
        let mut observation = Observation::default();
        for _ in 0..50 {
            observation = listener.push(&[0; 320]);
        }
        assert_eq!(observation.run_millis, 0);
        assert!(observation.pause_millis >= 1000);
    }

    #[test]
    fn a_turn_is_trimmed_to_its_sound_and_silence_is_nothing() {
        assert_eq!(speech_span(&[0; 16_000], 33.0), None);
        let mut turn = vec![0; 16_000];
        turn[8_000..9_000].fill(3_000);
        let span = speech_span(&turn, 33.0).unwrap();
        assert!(
            span.len() <= 1_000 + 2 * MARGIN + 2 * FRAME,
            "{}",
            span.len()
        );
        assert!(span.iter().filter(|sample| **sample != 0).count() == 1_000);
    }

    #[test]
    fn an_open_turn_starts_with_the_preroll_and_records_what_follows() {
        let mut listener = Listener::new(levels());
        for _ in 0..40 {
            listener.push(&[1; 320]);
        }
        listener.open_turn();
        listener.push(&[2; 320]);
        let turn = listener.turn().unwrap();
        assert_eq!(turn.len(), PREROLL + 320);
        assert_eq!(&turn[PREROLL..], &[2; 320]);
        listener.close_turn();
        assert!(listener.turn().is_none());
    }
}
