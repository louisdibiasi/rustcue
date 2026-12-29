//! Media alignment selection and split-support helpers.

use rustcue_core::{
    TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan, align_nosplit, align_with_threads,
    get_timeline_overlap, standard_scoring,
};

use rustcue::NoProgressInfo;

use crate::arguments::Arguments;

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
