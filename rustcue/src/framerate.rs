//! Finding out whether a subtitle was made for a video with another frame rate.

use std::borrow::Cow;
use std::sync::OnceLock;

use rustcue_core::{TimeDelta as AlgTimeDelta, TimeSpan as AlgTimeSpan};

pub fn guess_fps_ratio(
    ref_spans: &[AlgTimeSpan],
    in_spans: &[AlgTimeSpan],
    ratios: &[f64],
    interval: i64,
    progress_handler: impl rustcue_core::ProgressHandler,
) -> (Option<usize>, AlgTimeDelta) {
    FpsReference::new(Cow::Borrowed(ref_spans), interval).guess(in_spans, ratios, progress_handler)
}

/// Reference geometry reused across FPS guesses with the same interval.
#[doc(hidden)]
pub struct FpsReference<'a> {
    spans: Cow<'a, [AlgTimeSpan]>,
    interval: i64,
    prepared: OnceLock<Vec<AlgTimeSpan>>,
    starts: OnceLock<Vec<AlgTimeSpan>>,
}

impl<'a> FpsReference<'a> {
    pub fn new(spans: Cow<'a, [AlgTimeSpan]>, interval: i64) -> Self {
        Self {
            spans,
            interval,
            prepared: OnceLock::new(),
            starts: OnceLock::new(),
        }
    }

    pub fn spans(&self) -> &[AlgTimeSpan] {
        &self.spans
    }

    pub fn guess(
        &self,
        in_spans: &[AlgTimeSpan],
        ratios: &[f64],
        mut progress_handler: impl rustcue_core::ProgressHandler,
    ) -> (Option<usize>, AlgTimeDelta) {
        let ref_spans = self.spans();
        let interval = self.interval;
        let ref_prepared = self
            .prepared
            .get_or_init(|| rustcue_core::prepare_spans(ref_spans))
            .as_slice();
        let overlap_prepared = |reference: &[AlgTimeSpan], input: &[AlgTimeSpan]| {
            rustcue_core::align_nosplit_prepared(reference, input, rustcue_core::overlap_scoring)
        };
        let count = ref_spans.len().min(in_spans.len());
        let score_for = |ticks| {
            let duration = AlgTimeDelta::from_i64(ticks);
            rustcue_core::overlap_scoring(duration, duration) * count as f64
        };

        progress_handler.init(ratios.len() as i64 + 1);
        let ((delta, score), scores) = std::thread::scope(|scope| {
            let base_handle = scope.spawn(move || overlap_prepared(ref_prepared, in_spans));
            let ratio_handles: Vec<_> = ratios
                .iter()
                .map(|&ratio| {
                    scope.spawn(move || {
                        let stretched: Vec<_> = in_spans.iter().map(|ts| ts.scaled(ratio)).collect();
                        overlap_prepared(ref_prepared, &stretched)
                    })
                })
                .collect();
            let base = base_handle.join().expect("fps baseline worker panicked");
            let scores: Vec<_> = ratio_handles
                .into_iter()
                .map(|h| h.join().expect("fps ratio worker panicked"))
                .collect();
            (base, scores)
        });
        for _ in 0..=ratios.len() {
            progress_handler.inc();
        }
        progress_handler.finish();

        let (mut best_ratio, mut best_delta, mut best_score) = (None, delta, score);
        for (i, &(shift, candidate)) in scores.iter().enumerate() {
            if candidate > best_score {
                (best_ratio, best_delta, best_score) = (Some(i), shift, candidate);
            }
        }

        // A stretch can add overlap just by lengthening cues. Allow for that and for rounding.
        let margin = (best_score * 0.005).max(score_for(1));
        let full_cue_win = best_score - score > margin;
        let mut selected = if full_cue_win {
            (best_ratio, best_delta)
        } else {
            (None, delta)
        };

        // Full cues can fit within longer speech spans at several different rates. Compare their
        // starts in fixed-length windows so scaling alone cannot increase the overlap.
        if count < 3 || interval > 10 {
            return selected;
        }
        let width = 80 / interval;
        let min_win = score_for((10 + interval - 1) / interval);
        let min_overlap = best_score - margin.max(min_win);
        let candidates: Vec<_> = scores
            .iter()
            .enumerate()
            .filter(|&(_, &(_, candidate))| candidate >= min_overlap)
            .collect();
        if candidates.len() <= usize::from(full_cue_win) {
            return selected;
        }

        let ceiling = score_for(width);
        let starts = |spans: &[AlgTimeSpan], ratio: f64| -> Vec<_> {
            spans
                .iter()
                .map(|span| {
                    let start = span.scaled(ratio).start;
                    AlgTimeSpan::new(start, start + AlgTimeDelta::from_i64(width))
                })
                .collect()
        };
        let ref_starts = self
            .starts
            .get_or_init(|| rustcue_core::prepare_spans(&starts(ref_spans, 1.)))
            .as_slice();
        let start_score = |ratio| overlap_prepared(ref_starts, &starts(in_spans, ratio)).1;
        let baseline_ratio = selected.0.map_or(1., |i| ratios[i]);
        let (baseline_start_score, candidate_scores) = std::thread::scope(|scope| {
            let base_handle = scope.spawn(move || start_score(baseline_ratio));
            let handles: Vec<_> = candidates
                .iter()
                .map(|&(i, _)| scope.spawn(move || start_score(ratios[i])))
                .collect();
            let base = base_handle.join().expect("fps start baseline worker panicked");
            let list: Vec<_> = handles
                .into_iter()
                .map(|h| h.join().expect("fps start ratio worker panicked"))
                .collect();
            (base, list)
        });
        let mut best = baseline_start_score + min_win;
        for (&(i, &(shift, _)), candidate) in candidates.iter().zip(candidate_scores) {
            if best >= ceiling {
                break;
            }
            if candidate > best && candidate >= ceiling - min_win {
                best = candidate;
                selected = (Some(i), shift);
            }
        }
        selected
    }
}
