//! Speech detectors used by the audio reference path.

use webrtc_vad::{SampleRate, Vad, VadMode};

use crate::errors::{InputVideoError, InputVideoErrorKind};
use crate::video_decoder::AudioReceiver;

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

pub(crate) struct AlignmentAndReview {
    alignment: WebRtc,
    review: Energy,
}

impl AlignmentAndReview {
    pub(crate) fn new() -> Self {
        Self {
            alignment: WebRtc::new(VadMode::Quality),
            review: Energy::default(),
        }
    }
}

impl AudioReceiver for AlignmentAndReview {
    type Output = (Vec<bool>, Vec<bool>);
    type Error = InputVideoError;

    fn push_samples(&mut self, samples: &[i16]) -> Result<(), Self::Error> {
        self.alignment.push_samples(samples)?;
        self.review.push_samples(samples)
    }

    fn finish(self) -> Result<Self::Output, Self::Error> {
        Ok((self.alignment.finish()?, self.review.finish()?))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video_decoder::ChunkedAudioReceiver;

    #[test]
    fn shared_pcm_preserves_both_detectors_across_partial_frames() {
        let mut state = 17_u32;
        let samples: Vec<_> = (0..(80 * 900 + 37))
            .map(|index| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                if (100..170).contains(&(index / 80)) || (460..517).contains(&(index / 80)) {
                    (state >> 16) as i16
                } else {
                    0
                }
            })
            .collect();
        let mut alignment = ChunkedAudioReceiver::new(80, WebRtc::new(VadMode::Quality));
        let mut review = ChunkedAudioReceiver::new(80, Energy::default());
        let mut combined = ChunkedAudioReceiver::new(80, AlignmentAndReview::new());
        alignment.push_samples(&samples).unwrap();
        review.push_samples(&samples).unwrap();
        for chunk in samples.chunks(137) {
            combined.push_samples(chunk).unwrap();
        }
        let (alignment, review) = (alignment.finish().unwrap(), review.finish().unwrap());
        for frames in [&alignment, &review] {
            assert_eq!(frames.len(), 900);
            assert!(frames.contains(&true) && frames.contains(&false));
        }
        assert_eq!(combined.finish().unwrap(), (alignment, review));
    }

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
