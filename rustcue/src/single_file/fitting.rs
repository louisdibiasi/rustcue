//! Media alignment selection, split refinement and split-support helpers.

use std::collections::BTreeMap;

use rustcue_core::{
    TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan, align_nosplit, align_with_threads,
    get_timeline_overlap, prepare_spans, standard_scoring,
};

use rustcue::NoProgressInfo;

use crate::arguments::Arguments;
use crate::audio_alignment::{BOUNDARY_EDGE_WEIGHT, cue_score};

use super::review::timing_jumps;

pub(super) fn fit_media_timing(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    audio_end: Option<AlgTimePoint>,
    args: &Arguments,
    progress: impl rustcue_core::ProgressHandler,
) -> (Vec<AlgTimeDelta>, f64) {
    let ((deltas, split_score), (offset, fixed_score)) = std::thread::scope(|scope| {
        let nosplit_handle = scope.spawn(|| align_nosplit(reference, input, standard_scoring, NoProgressInfo {}));
        let split_res = align_with_threads(
            reference,
            input,
            args.split_penalty,
            args.speed_optimization,
            standard_scoring,
            progress,
            args.align_threads,
        );
        let nosplit_res = nosplit_handle.join().expect("align_nosplit worker panicked");
        (split_res, nosplit_res)
    });
    let jumps = timing_jumps(input, &deltas, args.interval);
    let first = input.iter().zip(&deltas).min_by_key(|(span, _)| span.start());
    let last = input.iter().map(|span| span.end() + offset).max();
    let last_speech = reference.iter().map(|span| span.end()).max();
    // With no speech left to match, a large rewind can reuse audio already matched earlier.
    // Keep the exact single offset when it agrees with the first block and places cues past
    // the last detected speech but still within the audio. The confidence check flags that tail.
    if jumps.largest_ms >= 10_000
        && first.is_some_and(|(_, &delta)| (delta - offset).as_i64().abs() * args.interval <= 1000)
        && last
            .zip(last_speech)
            .is_some_and(|(cue, speech)| (cue - speech).as_i64() * args.interval >= 5000)
        && last
            .zip(audio_end)
            .is_some_and(|(cue, end)| (cue - end).as_i64() * args.interval <= 1000)
    {
        let fixed = vec![offset; input.len()];
        if speech_overlap(reference, input, &fixed).as_i64() * 100
            >= speech_overlap(reference, input, &deltas).as_i64() * 85
        {
            return (fixed, fixed_score);
        }
    }
    // The split search approximates the score curve, even when it returns a single offset.
    // Only replace its result if the exact offset also covers more detected speech.
    if !has_splits(&deltas) || fixed_score >= split_score {
        let fixed = vec![offset; input.len()];
        if speech_overlap(reference, input, &fixed) > speech_overlap(reference, input, &deltas) {
            return (fixed, fixed_score);
        }
    }
    (deltas, split_score)
}

pub(super) fn has_splits(deltas: &[AlgTimeDelta]) -> bool {
    deltas.windows(2).any(|pair| pair[0] != pair[1])
}

pub(super) fn speech_overlap(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    deltas: &[AlgTimeDelta],
) -> AlgTimeDelta {
    let shifted: Vec<_> = input.iter().zip(deltas).map(|(&span, &delta)| span + delta).collect();
    get_timeline_overlap(reference, &shifted)
}

pub(super) fn has_supported_splits(input: &[AlgTimeSpan], deltas: &[AlgTimeDelta]) -> bool {
    let mut timed_offsets: Vec<_> = input
        .iter()
        .zip(deltas)
        .filter(|(span, _)| span.start() < span.end())
        .collect();
    timed_offsets.sort_by_key(|(span, _)| span.start());
    timed_offsets.dedup_by_key(|(span, _)| span.start());
    let mut blocks = timed_offsets.chunk_by(|a, b| a.1 == b.1).peekable();
    // A rate change affects the whole timeline. Require repeated cues in each block before
    // treating the jumps in a competing fit as evidence against it.
    blocks.next().is_some_and(|block| block.len() >= 3)
        && blocks.peek().is_some()
        && blocks.all(|block| block.len() >= 3)
}

fn preserves_order(before: AlgTimeSpan, after: AlgTimeSpan, a: AlgTimeDelta, b: AlgTimeDelta) -> bool {
    if before.start() == after.start() {
        a == b
    } else {
        before.start() + a <= after.start() + b
    }
}

pub(super) fn robust_splits(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    interval: i64,
    split_penalty: f64,
    seed: &[AlgTimeDelta],
) -> Vec<AlgTimeDelta> {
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
    let support = |cue| cue_score(&reference, cue, edge_tolerance, BOUNDARY_EDGE_WEIGHT);
    let jump_cost = input.len().min(reference.len()) as f64 * split_penalty / 1000.0;
    let mut previous: Vec<_> = offsets.iter().map(|&offset| support(input[0] + offset)).collect();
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
            next[target] = best + support(cues[1] + offset);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: i64, end: i64) -> AlgTimeSpan {
        AlgTimeSpan::new(start.into(), end.into())
    }

    #[test]
    fn robust_assignment_moves_a_boundary_and_preserves_order() {
        let reference = [span(100, 200), span(400, 500), span(700, 800), span(1300, 1400)];
        let input = [span(100, 200), span(400, 500), span(600, 700), span(1200, 1300)];
        let zero = AlgTimeDelta::zero();
        let later = AlgTimeDelta::from_i64(100);
        let early = AlgTimeDelta::from_i64(-300);
        let initial = [zero, later, later, early];
        assert_eq!(
            robust_splits(&reference, &input, 1, 7.0, &initial),
            [zero, zero, later, later]
        );
    }

    #[test]
    fn a_cue_belongs_where_speech_starts_with_it_rather_than_inside_long_speech() {
        // The detector missed the end of the second line, so long speech covers the cue better.
        let reference = [
            span(1000, 2000),
            span(4000, 4600),
            span(9000, 12_000),
            span(15_000, 16_000),
        ];
        let input = [span(1000, 2000), span(4000, 5000), span(9000, 10_000)];
        let (zero, later) = (AlgTimeDelta::zero(), AlgTimeDelta::from_i64(6000));
        assert_eq!(
            robust_splits(&reference, &input, 1, 7.0, &[zero, later, later]),
            [zero, zero, later]
        );
    }
}
