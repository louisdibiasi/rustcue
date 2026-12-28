//! Speech detectors used by the audio reference path.

use webrtc_vad::{SampleRate, Vad, VadMode};

use crate::errors::{InputVideoError, InputVideoErrorKind};
use crate::video_decoder::AudioReceiver;

/// Selects a single detector and bypasses the CLI's normal detector retry.
pub enum SpeechExperiment {
    Quality,
    Aggressive,
    Energy,
    #[cfg(feature = "experiment-silero")]
    Silero(std::path::PathBuf),
}

pub(crate) struct WebRtc {
    detector: Vad,
    frames: Vec<bool>,
}

impl WebRtc {
    pub(crate) fn new(mode: VadMode) -> Self {
        Self {
            detector: Vad::new_with_rate_and_mode(SampleRate::Rate8kHz, mode),
            frames: Vec::new(),
        }
    }
}

impl AudioReceiver for WebRtc {
    type Output = Vec<bool>;
    type Error = InputVideoError;

    fn push_samples(&mut self, samples: &[i16]) -> Result<(), Self::Error> {
        let voice = self
            .detector
            .is_voice_segment(samples)
            .map_err(|_| InputVideoErrorKind::VadAnalysisFailed)?;
        self.frames.push(voice);
        Ok(())
    }

    fn finish(self) -> Result<Self::Output, Self::Error> {
        Ok(self.frames)
    }
}

#[derive(Default)]
pub(crate) struct Energy {
    previous_sample: f32,
    levels_db: Vec<f32>,
}

impl AudioReceiver for Energy {
    type Output = Vec<bool>;
    type Error = InputVideoError;

    fn push_samples(&mut self, samples: &[i16]) -> Result<(), Self::Error> {
        // First differences reduce stationary low-frequency energy and remove DC.
        let mut power = 0.0;
        for &sample in samples {
            let sample = f32::from(sample);
            power += (sample - self.previous_sample).powi(2);
            self.previous_sample = sample;
        }
        let rms = (power / samples.len() as f32).sqrt();
        self.levels_db.push(20.0 * (rms.max(1.0) / 32768.0).log10());
        Ok(())
    }

    fn finish(self) -> Result<Self::Output, Self::Error> {
        const FRAMES_PER_SECOND: usize = 100;
        const NEIGHBOR_FRAMES: usize = 2 * FRAMES_PER_SECOND;
        let levels = self.levels_db;
        let mut frames = Vec::with_capacity(levels.len());
        let mut neighborhood = Vec::new();
        for (second, block) in levels.chunks(FRAMES_PER_SECOND).enumerate() {
            let start = second * FRAMES_PER_SECOND;
            // Estimate the noise floor from the quietest fifth of a local five-second window.
            neighborhood.clear();
            neighborhood.extend_from_slice(
                &levels
                    [start.saturating_sub(NEIGHBOR_FRAMES)..(start + block.len() + NEIGHBOR_FRAMES).min(levels.len())],
            );
            let percentile = neighborhood.len() / 5;
            let (_, floor, _) = neighborhood.select_nth_unstable_by(percentile, f32::total_cmp);
            let threshold = (*floor + 6.0).max(-56.0);
            frames.extend(block.iter().map(|&level| level > threshold));
        }
        bridge_short_pauses(&mut frames);
        Ok(frames)
    }
}

fn bridge_short_pauses(frames: &mut [bool]) {
    const MAX_GAP_FRAMES: usize = 12;
    let mut previous = None;
    for index in 0..frames.len() {
        if frames[index] {
            if let Some(last) = previous
                && index - last <= MAX_GAP_FRAMES + 1
            {
                frames[last + 1..index].fill(true);
            }
            previous = Some(index);
        }
    }
}

#[cfg(feature = "experiment-silero")]
mod silero {
    use std::path::Path;

    use anyhow::{Context, ensure};
    use ort::session::Session;
    use ort::value::TensorRef;

    use super::{AudioReceiver, InputVideoError, InputVideoErrorKind, bridge_short_pauses};

    const HOP: usize = 256;
    const CONTEXT: usize = 32;
    const FRAME: usize = 80;

    pub(crate) struct Silero {
        session: Session,
        input: [f32; CONTEXT + HOP],
        state: [f32; 256],
        filled: usize,
        processed: usize,
        frames: Vec<bool>,
    }

    impl Silero {
        pub(crate) fn new(model: &Path) -> anyhow::Result<Self> {
            ensure!(model.is_file(), "Silero model file does not exist: {}", model.display());
            let runtime = std::env::var("ORT_DYLIB_PATH")
                .context("set ORT_DYLIB_PATH to the absolute path of an installed ONNX Runtime library")?;
            ensure!(
                Path::new(&runtime).is_absolute() && Path::new(&runtime).is_file(),
                "ORT_DYLIB_PATH must name an existing absolute path"
            );
            // ort's dynamic loader may panic on an incompatible native library.
            std::panic::catch_unwind(|| ort::init_from(runtime).commit())
                .map_err(|_| anyhow::anyhow!("could not load ONNX Runtime from ORT_DYLIB_PATH"))??;
            let session = Session::builder()?.with_intra_threads(1)?.commit_from_file(model)?;
            Ok(Self {
                session,
                input: [0.0; CONTEXT + HOP],
                state: [0.0; 256],
                filled: 0,
                processed: 0,
                frames: Vec::new(),
            })
        }

        fn classify_hop(&mut self) -> anyhow::Result<()> {
            let audio = TensorRef::from_array_view(([1, CONTEXT + HOP], self.input.as_slice()))?;
            let state = TensorRef::from_array_view(([2, 1, 128], self.state.as_slice()))?;
            let rate = TensorRef::from_array_view(([0_usize; 0], [8000_i64].as_slice()))?;
            let output = self
                .session
                .run(ort::inputs!["input" => audio, "state" => state, "sr" => rate])?;
            let (_, probability) = output
                .get("output")
                .context("missing Silero output tensor")?
                .try_extract_tensor::<f32>()?;
            let [probability] = probability else {
                anyhow::bail!("expected a single Silero probability per hop");
            };
            ensure!(probability.is_finite(), "Silero returned a non-finite probability");
            let (_, state) = output
                .get("stateN")
                .context("missing Silero state tensor")?
                .try_extract_tensor::<f32>()?;
            self.state = state.try_into().context("unexpected Silero state length")?;
            let voiced = *probability >= 0.5;
            self.processed += HOP;
            // Give each 10 ms frame the decision for the hop containing its midpoint.
            while self.frames.len() * FRAME + FRAME / 2 < self.processed {
                self.frames.push(voiced);
            }
            self.input.copy_within(HOP.., 0);
            self.filled = 0;
            Ok(())
        }
    }

    impl AudioReceiver for Silero {
        type Output = Vec<bool>;
        type Error = InputVideoError;

        fn push_samples(&mut self, mut samples: &[i16]) -> Result<(), Self::Error> {
            while !samples.is_empty() {
                let count = (HOP - self.filled).min(samples.len());
                let start = CONTEXT + self.filled;
                for (dest, &sample) in self.input[start..start + count].iter_mut().zip(samples) {
                    *dest = f32::from(sample) / 32768.0;
                }
                samples = &samples[count..];
                self.filled += count;
                if self.filled == HOP {
                    self.classify_hop()
                        .map_err(|error| InputVideoErrorKind::VadAnalysisFailed.with_source(error))?;
                }
            }
            Ok(())
        }

        fn finish(mut self) -> Result<Self::Output, Self::Error> {
            let complete_frames = (self.processed + self.filled) / FRAME;
            if self.filled != 0 {
                self.input[CONTEXT + self.filled..].fill(0.0);
                self.classify_hop()
                    .map_err(|error| InputVideoErrorKind::VadAnalysisFailed.with_source(error))?;
            }
            self.frames.truncate(complete_frames);
            bridge_short_pauses(&mut self.frames);
            Ok(self.frames)
        }
    }
}

#[cfg(feature = "experiment-silero")]
pub(crate) use silero::Silero;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridges_only_short_pauses_bounded_by_speech() {
        let mut frames = [false; 31];
        for index in [2, 15, 29] {
            frames[index] = true;
        }
        bridge_short_pauses(&mut frames);
        assert!(frames[2..=15].iter().all(|&voice| voice));
        assert!(frames[16..29].iter().all(|&voice| !voice));
        assert!(!frames[0] && !frames[1] && frames[29] && !frames[30]);
    }

    #[test]
    fn stationary_pcm_does_not_activate_energy_detector() {
        let mut detector = Energy::default();
        for _ in 0..600 {
            let stationary = std::array::from_fn::<_, 80, _>(|index| if index % 2 == 0 { 512 } else { -512 });
            detector.push_samples(&stationary).unwrap();
        }
        assert_eq!(detector.finish().unwrap(), vec![false; 600]);
    }
}
