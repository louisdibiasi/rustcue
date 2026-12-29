//! Split refinement and independent verification for an audio reference.

use rustcue_core::{TimeDelta, TimeSpan, prepare_spans};

pub(crate) fn cue_score(reference: &[TimeSpan], cue: TimeSpan, edge_tolerance: f64) -> f64 {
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
    0.75 * coverage / duration + 0.25 * edges
}

/// Check the embedded track at its original timestamps across the whole audio timeline.
pub fn embedded_timing_matches(speech: &[TimeSpan], cues: &[TimeSpan]) -> bool {
    let unchanged: Vec<_> = cues.iter().map(|&cue| (cue, TimeDelta::zero())).collect();
    if review_audio(speech, &unchanged).is_some() {
        return false;
    }

    let speech = prepare_spans(speech);
    let score = |cue| cue_score(&speech, cue, 500.0);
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

/// Verify the proposed timing against speech detected for review, before applying it.
/// Cue times and offsets are in milliseconds, with cues ordered by their input starts.
pub fn review_audio(speech: &[TimeSpan], cues: &[(TimeSpan, TimeDelta)]) -> Option<&'static str> {
    const EDGE_TOLERANCE_MS: f64 = 500.0;
    const MIN_JUMP_MS: i64 = 1500;
    const MIN_CUE_SUPPORT: f64 = 0.25;
    const MAX_UNSUPPORTED_RUN: usize = 4;
    const BOUNDARY_CUES: isize = 12;
    const MIN_AVERAGE_GAIN: f64 = 0.05;

    let speech = prepare_spans(speech);
    if speech.is_empty() || cues.is_empty() {
        return Some("there was no timed speech or no usable cue to verify against the audio");
    }
    let score = |cue| cue_score(&speech, cue, EDGE_TOLERANCE_MS);
    let scores: Vec<_> = cues.iter().map(|&(cue, _)| score(cue)).collect();
    if scores
        .split(|&support| support >= MIN_CUE_SUPPORT)
        .any(|run| run.len() >= MAX_UNSUPPORTED_RUN)
        || scores.iter().sum::<f64>() < MIN_CUE_SUPPORT * scores.len() as f64
    {
        return Some("the audio does not support the proposed timing for the matched cues");
    }

    for (index, pair) in cues.windows(2).enumerate() {
        let jump = pair[1].1 - pair[0].1;
        if jump.as_i64().abs() < MIN_JUMP_MS {
            continue;
        }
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
                let alternative_score = score(alternative);
                gain += alternative_score - scores[current];
                if let Some(next) = current.checked_add_signed(step).and_then(|next| cues.get(next))
                    && ((step < 0 && alternative.start() < next.0.start())
                        || (step > 0 && alternative.start() > next.0.start()))
                {
                    // Moving another cue along with this one may still preserve order.
                    continue;
                }
                if gain > MIN_AVERAGE_GAIN * (distance + 1) as f64 && alternative_score >= 0.5 {
                    return Some("the audio favors a different cue boundary at a timing jump");
                }
            }
        }
    }
    None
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
}
