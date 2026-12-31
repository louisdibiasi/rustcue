//! Split refinement and independent verification for an audio reference.

use std::ops::Range;

use rustcue_core::{TimeDelta, TimeSpan, prepare_spans};

const EDGE_TOLERANCE_MS: f64 = 500.0;
/// The share of a cue's score that depends on its edges when checking a finished fit.
const REVIEW_EDGE_WEIGHT: f64 = 0.25;
/// The same share when choosing between two offsets for a cue. Dense speech covers a cue almost
/// anywhere, so where the speech starts and ends says more about the right place.
pub(crate) const BOUNDARY_EDGE_WEIGHT: f64 = 0.5;

/// How well detected speech fits `cue`, from 0 to 1.
pub(crate) fn cue_score(reference: &[TimeSpan], cue: TimeSpan, edge_tolerance: f64, edge_weight: f64) -> f64 {
    let duration = (cue.end() - cue.start()).as_f64();
    if duration <= 0.0 {
        return 0.0;
    }
    let first = reference.partition_point(|span| span.end() <= cue.start());
    let overlapping = &reference[first..];
    let count = overlapping.partition_point(|span| span.start() < cue.end());
    let overlapping = &overlapping[..count];
    let (Some(first), Some(last)) = (overlapping.first(), overlapping.last()) else {
        return 0.0;
    };
    let coverage: f64 = overlapping
        .iter()
        .map(|span| span.get_overlapping_length(cue).as_f64())
        .sum();
    let proximity = |distance: TimeDelta| 1.0 - (distance.as_f64().abs() / edge_tolerance).min(1.0);
    let edges = (proximity(cue.start() - first.start()) + proximity(cue.end() - last.end())) / 2.0;
    (1.0 - edge_weight) * coverage / duration + edge_weight * edges
}

/// Check the embedded track at its original timestamps across the whole audio timeline.
pub fn embedded_timing_matches(speech: &[TimeSpan], cues: &[TimeSpan]) -> bool {
    let unchanged: Vec<_> = cues.iter().map(|&cue| (cue, TimeDelta::zero())).collect();
    if review_audio(speech, &unchanged).is_some() {
        return false;
    }

    let speech = prepare_spans(speech);
    let score = |cue| cue_score(&speech, cue, EDGE_TOLERANCE_MS, REVIEW_EDGE_WEIGHT);
    // Compare alternatives in overlapping groups as well as checking overall support.
    // A track from a different cut can fit the start and end while drifting in one scene.
    const WINDOW_CUES: usize = 8;
    let last_start = cues.len().saturating_sub(WINDOW_CUES);
    (0..last_start)
        .step_by(WINDOW_CUES / 2)
        .chain([last_start])
        .all(|start| {
            let window = &cues[start..(start + WINDOW_CUES).min(cues.len())];
            let current = window.iter().copied().map(score).sum::<f64>() / window.len() as f64;
            [-4000, -3000, -2000, -1500, 1500, 2000, 3000, 4000]
                .into_iter()
                .all(|shift_ms| {
                    let shift = TimeDelta::from_i64(shift_ms);
                    let shifted = window.iter().map(|&cue| score(cue + shift)).sum::<f64>() / window.len() as f64;
                    shifted < 0.5 || shifted - current < 0.15
                })
        })
}

/// Cues next to a timing jump, moved to the offset on the other side of it.
#[derive(Debug, PartialEq)]
pub struct BoundaryMove {
    pub cues: Range<usize>,
    pub shift: TimeDelta,
    /// How much better the audio supports the moved cues, summed over them.
    pub gain: f64,
    /// The support for the moved cue farthest from the jump.
    last_support: f64,
}

/// For every large jump, the moves of the cues beside it that keep the cues in order.
fn boundary_moves(cues: &[(TimeSpan, TimeDelta)], score: impl Fn(TimeSpan) -> f64) -> Vec<Vec<BoundaryMove>> {
    const MIN_JUMP_MS: i64 = 1500;
    const BOUNDARY_CUES: isize = 12;

    let mut jumps = Vec::new();
    for (index, pair) in cues.windows(2).enumerate() {
        let jump = pair[1].1 - pair[0].1;
        if jump.as_i64().abs() < MIN_JUMP_MS {
            continue;
        }
        let mut moves = Vec::new();
        // Compare placements contiguous with this boundary. A coincidental match farther
        // away cannot count by itself, and neither can a move that would reorder the cues.
        for (start, step, shift) in [(index, -1, jump), (index + 1, 1, -jump)] {
            let original_offset = cues[start].1;
            let mut gain = 0.0;
            for distance in 0..BOUNDARY_CUES {
                let Some(current) = start.checked_add_signed(distance * step) else {
                    break;
                };
                let Some(&(cue, _)) = cues.get(current).filter(|&&(_, offset)| offset == original_offset) else {
                    break;
                };
                let alternative = cue + shift;
                let last_support = score(alternative);
                gain += last_support - score(cue);
                if let Some(next) = current.checked_add_signed(step).and_then(|next| cues.get(next))
                    && ((step < 0 && alternative.start() < next.0.start())
                        || (step > 0 && alternative.start() > next.0.start()))
                {
                    // Moving another cue along with this one may still preserve order.
                    continue;
                }
                moves.push(BoundaryMove {
                    cues: start.min(current)..start.max(current) + 1,
                    shift,
                    gain,
                    last_support,
                });
            }
        }
        jumps.push(moves);
    }
    jumps
}

/// The best other placement at each timing jump, by the average of two speech detectors. The
/// gain is negative if the audio supports the current placement better.
pub fn boundary_alternatives(detectors: [&[TimeSpan]; 2], cues: &[(TimeSpan, TimeDelta)]) -> Vec<BoundaryMove> {
    let detectors = detectors.map(prepare_spans);
    let score = |cue| {
        let score = |speech: &Vec<_>| cue_score(speech, cue, EDGE_TOLERANCE_MS, BOUNDARY_EDGE_WEIGHT);
        detectors.iter().map(score).sum::<f64>() / detectors.len() as f64
    };
    boundary_moves(cues, score)
        .into_iter()
        .filter_map(|moves| moves.into_iter().max_by(|a, b| a.gain.total_cmp(&b.gain)))
        .collect()
}

pub const DIFFERENT_BOUNDARY: &str = "the audio favors a different cue boundary at a timing jump";

/// Verify the proposed timing against speech detected for review, before applying it.
/// Cue times and offsets are in milliseconds, with cues ordered by their input starts.
pub fn review_audio(speech: &[TimeSpan], cues: &[(TimeSpan, TimeDelta)]) -> Option<&'static str> {
    const MIN_CUE_SUPPORT: f64 = 0.25;
    const MAX_UNSUPPORTED_RUN: usize = 4;
    const MIN_AVERAGE_GAIN: f64 = 0.05;

    let speech = prepare_spans(speech);
    if speech.is_empty() || cues.is_empty() {
        return Some("there was no timed speech or no usable cue to verify against the audio");
    }
    let score = |cue| cue_score(&speech, cue, EDGE_TOLERANCE_MS, REVIEW_EDGE_WEIGHT);
    let scores: Vec<_> = cues.iter().map(|&(cue, _)| score(cue)).collect();
    if scores
        .split(|&support| support >= MIN_CUE_SUPPORT)
        .any(|run| run.len() >= MAX_UNSUPPORTED_RUN)
        || scores.iter().sum::<f64>() < MIN_CUE_SUPPORT * scores.len() as f64
    {
        return Some("the audio does not support the proposed timing for the matched cues");
    }
    boundary_moves(cues, score)
        .iter()
        .flatten()
        .any(|other| other.gain > MIN_AVERAGE_GAIN * other.cues.len() as f64 && other.last_support >= 0.5)
        .then_some(DIFFERENT_BOUNDARY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: i64, end: i64) -> TimeSpan {
        TimeSpan::new(start.into(), end.into())
    }

    #[test]
    fn verifies_an_edit_against_audio_on_both_sides() {
        let speech = [span(1000, 2000), span(4000, 5100), span(7000, 8000), span(10000, 11000)];
        let offset = TimeDelta::from_i64(2500);
        let zero = TimeDelta::from_i64(0);
        let good = [(speech[0], zero), (speech[3], offset)];
        let bad = [
            (speech[0], zero),
            (speech[3] + -offset, zero),
            (span(13000, 14000), offset),
        ];
        assert_eq!(review_audio(&speech, &good), None);
        assert_eq!(
            review_audio(&speech, &bad),
            Some("the audio favors a different cue boundary at a timing jump")
        );
    }

    #[test]
    fn sustained_missing_speech_requires_review() {
        let speech = [span(1000, 2000)];
        let cues = [1000, 4000, 6000, 8000, 10000].map(|t| (span(t, t + 1000), TimeDelta::from_i64(0)));
        assert_eq!(
            review_audio(&speech, &cues),
            Some("the audio does not support the proposed timing for the matched cues")
        );
    }

    #[test]
    fn reports_the_other_placement_at_a_jump() {
        let zero = TimeDelta::zero();
        let offset = TimeDelta::from_i64(6000);
        let speech = [
            span(1000, 2000),
            span(4000, 5000),
            span(9000, 12000),
            span(15000, 16000),
        ];
        // The second cue lies inside long speech, but fits a short passage at the first offset.
        let cues = [(speech[0], zero), (span(10000, 11000), offset), (speech[3], offset)];
        let [other] = &boundary_alternatives([&speech, &speech], &cues)[..] else {
            panic!("expected one jump");
        };
        assert_eq!((other.cues.clone(), other.shift), (1..2, -offset));
        assert!((other.gain - 0.5).abs() < 1e-9, "{}", other.gain);

        let right = [(speech[0], zero), (speech[1], zero), (speech[3], offset)];
        assert!(boundary_alternatives([&speech, &speech], &right)[0].gain < 0.0);
        assert!(boundary_alternatives([&speech, &speech], &right[..2]).is_empty());
    }
}
