//! Opt-in scoring and search candidates for the tuning benchmark.

use std::collections::BTreeMap;

use rustcue_core::{TimeDelta, TimeSpan, align_nosplit_prepared, prepare_spans, standard_scoring};

#[derive(Clone, Copy, Debug)]
pub enum AlignmentExperiment {
    Dense,
    WindowVote,
    RobustSplit,
}

impl std::str::FromStr for AlignmentExperiment {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "dense" => Ok(Self::Dense),
            "window-vote" => Ok(Self::WindowVote),
            "robust-split" => Ok(Self::RobustSplit),
            _ => Err("expected dense, window-vote or robust-split"),
        }
    }
}

/// Reduce the influence of merged or fragmented speech spans. In the core aligner
/// this weight is applied in proportion to overlap, as with the ordinary score.
pub fn dense_scoring(a: TimeDelta, b: TimeDelta) -> f64 {
    let ratio = standard_scoring(a, b);
    ratio * ratio
}

fn preserves_order(before: TimeSpan, after: TimeSpan, a: TimeDelta, b: TimeDelta) -> bool {
    if before.start() == after.start() {
        a == b
    } else {
        before.start() + a <= after.start() + b
    }
}

pub fn window_vote(reference: &[TimeSpan], input: &[TimeSpan], interval: i64, seed: &[TimeDelta]) -> Vec<TimeDelta> {
    const WINDOW_CUES: usize = 12;
    const HOP_CUES: usize = 4;
    if input.len() < WINDOW_CUES || !input.is_sorted_by_key(|span| span.start()) {
        return seed.to_vec();
    }

    let reference = prepare_spans(reference);
    let last = input.len() - WINDOW_CUES;
    let mut estimates: Vec<_> = (0..last)
        .step_by(HOP_CUES)
        .chain(std::iter::once(last))
        .filter_map(|start| {
            let (offset, score) =
                align_nosplit_prepared(&reference, &input[start..start + WINDOW_CUES], standard_scoring);
            (score > 0.0).then_some((offset, start))
        })
        .collect();
    estimates.sort_unstable();

    // Cluster by offset before voting so ordinary VAD jitter doesn't create timing jumps.
    let tolerance = 250 / interval;
    let mut votes = vec![Vec::new(); input.len()];
    let mut remaining = estimates.as_slice();
    while let Some(&(first, _)) = remaining.first() {
        let count = remaining.partition_point(|&(offset, _)| (offset - first).as_i64() <= tolerance);
        let (cluster, rest) = remaining.split_at(count);
        let offset = cluster[(count - 1) / 2].0;
        for &(_, start) in cluster {
            for cue in &mut votes[start..start + WINDOW_CUES] {
                cue.push((offset, start + WINDOW_CUES / 2));
            }
        }
        remaining = rest;
    }

    let proposal: Vec<_> = votes
        .iter()
        .enumerate()
        .map(|(index, votes)| {
            votes
                .iter()
                .max_by_key(|&&(offset, center)| {
                    let support = votes.iter().filter(|&&(other, _)| offset == other).count();
                    (support, std::cmp::Reverse(index.abs_diff(center)))
                })
                .map_or(seed[index], |&(offset, _)| offset)
        })
        .collect();
    if input
        .windows(2)
        .zip(proposal.windows(2))
        .all(|(cues, offsets)| preserves_order(cues[0], cues[1], offsets[0], offsets[1]))
    {
        proposal
    } else {
        seed.to_vec()
    }
}

pub fn robust_splits(
    reference: &[TimeSpan],
    input: &[TimeSpan],
    interval: i64,
    split_penalty: f64,
    seed: &[TimeDelta],
) -> Vec<TimeDelta> {
    // Restrict the search to the most supported offsets from the ordinary fit.
    let mut counts = BTreeMap::new();
    for &offset in seed {
        *counts.entry(offset).or_insert(0usize) += 1;
    }
    let mut candidates: Vec<_> = counts.into_iter().collect();
    candidates.sort_unstable_by_key(|&(offset, count)| (std::cmp::Reverse(count), offset));
    candidates.truncate(16);
    let offsets: Vec<_> = candidates.into_iter().map(|(offset, _)| offset).collect();
    if offsets.len() < 2 || !input.is_sorted_by_key(|span| span.start()) {
        return seed.to_vec();
    }

    let reference = prepare_spans(reference);
    let edge_tolerance = (500 / interval).max(1) as f64;
    let jump_cost = input.len().min(reference.len()) as f64 * split_penalty / 1000.0;
    let mut previous: Vec<_> = offsets
        .iter()
        .map(|&offset| cue_score(&reference, input[0] + offset, edge_tolerance))
        .collect();
    let mut next = previous.clone();
    let mut backtrack = Vec::with_capacity(input.len() - 1);
    // Choose the best ordered path over cue/offset pairs. Each cue contributes at most
    // one point, so a very long cue cannot dominate a boundary decision on its own.
    for cues in input.windows(2) {
        let mut predecessors = Vec::with_capacity(offsets.len());
        for (target, &offset) in offsets.iter().enumerate() {
            let mut best = previous[target];
            let mut predecessor = target;
            for (source, &before) in offsets.iter().enumerate() {
                let score = previous[source] - jump_cost;
                if score > best && preserves_order(cues[0], cues[1], before, offset) {
                    best = score;
                    predecessor = source;
                }
            }
            next[target] = best + cue_score(&reference, cues[1] + offset, edge_tolerance);
            predecessors.push(predecessor);
        }
        backtrack.push(predecessors);
        std::mem::swap(&mut previous, &mut next);
    }
    let mut state = (1..offsets.len()).fold(
        0,
        |best, next| {
            if previous[next] > previous[best] { next } else { best }
        },
    );
    let mut result = vec![offsets[state]; input.len()];
    for (index, predecessors) in backtrack.iter().enumerate().rev() {
        state = predecessors[state];
        result[index] = offsets[state];
    }
    result
}

fn cue_score(reference: &[TimeSpan], cue: TimeSpan, edge_tolerance: f64) -> f64 {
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

    #[test]
    fn dense_score_discounts_a_merged_speech_span() {
        let second = TimeDelta::from_i64(1000);
        assert_eq!(dense_scoring(second, second), 1.0);
        assert_eq!(dense_scoring(second * 4, second), 0.0625);
    }

    #[test]
    fn windows_recover_the_offsets_on_both_sides_of_a_cut() {
        let reference: Vec<_> = (0..32)
            .map(|i| {
                let start = 1_000 + 8_000 * i + 37 * i * i;
                span(start, start + 1_000 + 187 * (i * i % 13))
            })
            .collect();
        let input: Vec<_> = reference
            .iter()
            .enumerate()
            .map(|(i, &cue)| cue + TimeDelta::from_i64(if i < 16 { 800 } else { -4000 }))
            .collect();
        let initial = vec![TimeDelta::zero(); input.len()];
        let offsets = window_vote(&reference, &input, 1, &initial);
        assert_eq!(offsets[..8], [TimeDelta::from_i64(-800); 8]);
        assert_eq!(offsets[24..], [TimeDelta::from_i64(4000); 8]);
    }

    #[test]
    fn robust_assignment_moves_a_boundary_and_preserves_order() {
        let reference = [span(100, 200), span(400, 500), span(700, 800), span(1300, 1400)];
        let input = [span(100, 200), span(400, 500), span(600, 700), span(1200, 1300)];
        let zero = TimeDelta::zero();
        let later = TimeDelta::from_i64(100);
        let early = TimeDelta::from_i64(-300);
        let initial = [zero, later, later, early];
        assert_eq!(
            robust_splits(&reference, &input, 1, 7.0, &initial),
            [zero, zero, later, later]
        );
    }
}
