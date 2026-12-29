// This file is part of the Rust library and binary `alass`.
//
// Copyright (C) 2017 kaegi
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.

#![deny(
    //missing_docs,
    missing_debug_implementations,
    //missing_copy_implementations,
    trivial_casts,
    //unsafe_code,
    unstable_features,
    unused_import_braces,
    unused_qualifications
)]
#![allow(unknown_lints)] // for clippy

//! `rustcue-core` takes two timespan arrays (e.g. from two subtitle files) and
//! tries to align the `incorrect` subtitles
//! to the `reference` subtitle. It automatically fixes offsets and
//! introduces/removes breaks between subtitles in the `incorrect`
//! subtitle to achive the best alignment.

mod alass;
#[cfg(test)]
mod alignment_differential;
mod pipeline;
mod rating_type;
mod segments;
mod time_types;
mod timespan_ops;

pub use crate::alass::NoProgressHandler;
pub use crate::alass::ProgressHandler;
use crate::alass::{Aligner, SplitFit};
use crate::rating_type::{Rating, RatingDelta, RatingExt};
pub use crate::time_types::{TimeDelta, TimePoint, TimeSpan};
use crate::timespan_ops::prepare_time_spans;
use std::cmp::{max, min};

fn denormalize_split_penalty(ref_list_len: usize, in_list_len: usize, split_penalty_normalized: f64) -> RatingDelta {
    RatingDelta::convert_from_f64(min(ref_list_len, in_list_len) as f64 * split_penalty_normalized / 1000.0)
}

pub type Score = f64;

/// The supplied timeline exceeds the fixed-point aligner's supported range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedTimeRange;

impl std::fmt::Display for UnsupportedTimeRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unsupported alignment time range")
    }
}
impl std::error::Error for UnsupportedTimeRange {}

fn validate_alignment_times(reference: &[TimeSpan], list: &[TimeSpan]) -> Result<(), UnsupportedTimeRange> {
    let bounds = |spans: &[TimeSpan]| -> Option<(i128, i128)> {
        Some((
            spans.iter().map(|s| i128::from(s.start().as_i64())).min()?,
            spans.iter().map(|s| i128::from(s.end().as_i64())).max()?,
        ))
    };
    for spans in [reference, list] {
        if spans
            .iter()
            .any(|s| i128::from(s.end().as_i64()) - i128::from(s.start().as_i64()) > (1_i128 << 32))
        {
            return Err(UnsupportedTimeRange);
        }
        if bounds(spans).is_some_and(|(start, end)| end - start >= i128::from(i64::MAX)) {
            return Err(UnsupportedTimeRange);
        }
    }
    if let (Some((rs, re)), Some((ls, le))) = (bounds(reference), bounds(list)) {
        let (low, high) = (rs - le, re - ls);
        if low <= i128::from(i64::MIN) || high >= i128::from(i64::MAX) || high - low > i128::from(i64::MAX) {
            return Err(UnsupportedTimeRange);
        }
    }
    Ok(())
}

/// This score is 1 for equally length spans and lower the more the spans are unequal in length (use this scoring if you're not sure what to take).
pub fn standard_scoring(a: TimeDelta, b: TimeDelta) -> Score {
    let min: f64 = min(a, b).as_f64();
    let max: f64 = max(a, b).as_f64();
    min / max
}

/// Calculate score based only on the overlapping length of the
/// intervals (better when comparing scaled subtitles; used for FPS correction).
pub fn overlap_scoring(a: TimeDelta, b: TimeDelta) -> Score {
    let min: f64 = min(a, b).as_f64();
    min * 0.00001
}

/// Matches an `incorrect` subtitle list to a `reference` subtitle list with only a single constant shift (no split).
///
/// Returns the delta for every time span in list.
///
/// This function takes usually less than 300ms on 2h30min subtitle data.
///
/// Use `standard_scoring` as score function if no fine tuning is required.
/// Panics on unsupported time ranges; use [`try_align_nosplit`] to handle them.
pub fn align_nosplit(
    reference: &[TimeSpan],
    list: &[TimeSpan],
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    progress_handler: impl ProgressHandler,
) -> (TimeDelta, Score) {
    try_align_nosplit(reference, list, score_fn, progress_handler).expect("unsupported alignment time range")
}

/// Like [`align_nosplit`], but returns an error for unsupported time ranges.
pub fn try_align_nosplit(
    reference: &[TimeSpan],
    list: &[TimeSpan],
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    mut progress_handler: impl ProgressHandler,
) -> Result<(TimeDelta, Score), UnsupportedTimeRange> {
    validate_alignment_times(reference, list)?;
    progress_handler.init(1);

    let (ref_nonoverlapping, _) = prepare_time_spans(reference);
    let (list_nonoverlapping, _) = prepare_time_spans(list);
    validate_alignment_times(&ref_nonoverlapping, &list_nonoverlapping)?;

    if list_nonoverlapping.is_empty() || ref_nonoverlapping.is_empty() {
        return Ok((TimeDelta::zero(), 0.));
    }

    // get deltas for non-overlapping timespans
    let (delta, score) = Aligner::align_constant_delta(&ref_nonoverlapping, &list_nonoverlapping, score_fn);
    progress_handler.inc();
    progress_handler.finish();

    Ok((delta, score.score_as_f64()))
}

/// Like `align_nosplit`, reusing an already prepared reference slice.
///
/// `ref_prepared` must be sorted, without overlaps and without empty spans, as [`prepare_spans`]
/// returns it. The result is unspecified otherwise.
///
/// # Panics
///
/// Panics on a time range this crate cannot represent: a single span longer than `u32::MAX` time
/// units, or times so far apart that their offsets overflow `i64`.
pub fn align_nosplit_prepared(
    ref_prepared: &[TimeSpan],
    list: &[TimeSpan],
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
) -> (TimeDelta, Score) {
    debug_assert!(
        ref_prepared.iter().all(|span| span.start() < span.end())
            && ref_prepared.windows(2).all(|pair| pair[0].end() <= pair[1].start()),
        "the reference spans must be prepared"
    );
    validate_alignment_times(ref_prepared, list).expect("unsupported alignment time range");
    let (list_nonoverlapping, _) = prepare_time_spans(list);
    validate_alignment_times(ref_prepared, &list_nonoverlapping).expect("unsupported alignment time range");
    if list_nonoverlapping.is_empty() || ref_prepared.is_empty() {
        return (TimeDelta::zero(), 0.);
    }
    let (delta, score) = Aligner::align_constant_delta(ref_prepared, &list_nonoverlapping, score_fn);
    (delta, score.score_as_f64())
}

/// Prepares time spans (sorted, non-overlapping, non-zero) for reuse across repeated alignment calls.
pub fn prepare_spans(spans: &[TimeSpan]) -> Vec<TimeSpan> {
    prepare_time_spans(spans).0
}

/// Matches an `incorrect` subtitle list to a `reference` subtitle list.
///
/// Returns the delta for every time span in list.
///
/// The `split_penalty_normalized` is a value between
/// 0 and 1000. Providing 0 will make the algorithm indifferent of splitting lines (resulting in MANY
/// different deltas), so this is not recommended. Providing 1000 will assure that no split will occur,
/// so only one/the best offset is applied to ALL lines. The most common useful values are in the
/// 4 to 20 range (optimum 7+-1).
///
/// Especially for larger subtitles (e.g. 1 hour in millisecond resolution and 1000 subtitle lines) this
/// process might take some seconds. To provide user feedback one can pass a `ProgressHandler` to
/// this function.
///
/// If you want to increase the speed of the alignment process, you can use the `speed_optimization`
/// parameter. This value can be between `0` and `+inf`, altough after `10` the accuracy
/// will have greatly degraded. It is recommended to supply a value around `3`.
///
/// Use `standard_scoring` as score function if no fine tuning is required.
///
/// # Panics
///
/// Panics on a time range this crate cannot represent: a single span longer than `u32::MAX` time
/// units, or times so far apart that their offsets overflow `i64`.
pub fn align(
    reference: &[TimeSpan],
    list: &[TimeSpan],
    split_penalty: f64,
    speed_optimization: Option<f64>,
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    progress_handler: impl ProgressHandler,
) -> (Vec<TimeDelta>, f64) {
    align_prepared(reference, list, split_penalty, |reference, list, split_penalty| {
        SplitFit::new(reference, list, split_penalty, speed_optimization, score_fn).run(progress_handler)
    })
}

/// Below this many cues the threads cost more than they save.
const MIN_PIPELINE_CUES: usize = 150;

/// More threads than this gave no further gain.
const MAX_PIPELINE_THREADS: usize = 6;

/// Same result as [`align`] on up to `threads` threads. Used by the `rustcue` program and not part of
/// the stable API.
#[doc(hidden)]
pub fn align_with_threads(
    reference: &[TimeSpan],
    list: &[TimeSpan],
    split_penalty: f64,
    speed_optimization: Option<f64>,
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy + Send + Sync,
    progress_handler: impl ProgressHandler,
    threads: usize,
) -> (Vec<TimeDelta>, f64) {
    align_prepared(reference, list, split_penalty, |reference, list, split_penalty| {
        let fit = SplitFit::new(reference, list, split_penalty, speed_optimization, score_fn);
        if threads < 2 || list.len() < MIN_PIPELINE_CUES {
            fit.run(progress_handler)
        } else {
            pipeline::run(&fit, threads.min(MAX_PIPELINE_THREADS), progress_handler)
        }
    })
}

/// Runs `fit` on sorted, non-overlapping spans and maps its offsets back to `list`.
fn align_prepared(
    reference: &[TimeSpan],
    list: &[TimeSpan],
    split_penalty: f64,
    fit: impl FnOnce(&[TimeSpan], &[TimeSpan], RatingDelta) -> (Vec<TimeDelta>, Rating),
) -> (Vec<TimeDelta>, f64) {
    validate_alignment_times(reference, list).expect("unsupported alignment time range");
    let (list_nonoverlapping, list_indices) = prepare_time_spans(list);
    let (ref_nonoverlapping, _) = prepare_time_spans(reference);
    validate_alignment_times(&ref_nonoverlapping, &list_nonoverlapping).expect("unsupported alignment time range");

    if list_nonoverlapping.is_empty() || ref_nonoverlapping.is_empty() {
        return (vec![TimeDelta::zero(); list.len()], 0.);
    }

    let nosplit_bonus = denormalize_split_penalty(ref_nonoverlapping.len(), list_nonoverlapping.len(), split_penalty);

    // get deltas for non-overlapping timespans
    let (deltas, score) = fit(&ref_nonoverlapping, &list_nonoverlapping, nosplit_bonus);

    // get deltas for overlapping timspan-list
    (
        list_indices.into_iter().map(|i| deltas[i]).collect(),
        score.score_as_f64(),
    )
}

/// Calculate the split score (see the thesis in [kaegi/alass](https://github.com/kaegi/alass/blob/master/documentation/thesis.pdf)).
pub fn get_split_rating(
    ref_spans: &[TimeSpan],
    in_spans: &[TimeSpan],
    offets: &[TimeDelta],
    split_penalty: f64,
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
) -> Score {
    assert_eq!(in_spans.len(), offets.len());
    let shifted: Vec<TimeSpan> = in_spans
        .iter()
        .zip(offets)
        .map(|(&span, &offset)| span + offset)
        .collect();
    let (ref_prepared, _) = prepare_time_spans(ref_spans);
    let (in_prepared, _) = prepare_time_spans(&shifted);
    if ref_prepared.is_empty() || in_prepared.is_empty() {
        return 0.;
    }
    let nosplit_bonus = denormalize_split_penalty(ref_prepared.len(), in_prepared.len(), split_penalty);
    let mut total_rating = get_nosplit_rating_iter(ref_prepared.into_iter(), in_prepared.into_iter(), score_fn);
    let split_count = offets.windows(2).filter(|pair| pair[0] != pair[1]).count();
    total_rating = Rating::add_mul_usize(total_rating, -nosplit_bonus, split_count);

    total_rating.score_as_f64()
}

/// Calculate the no-split score (see the thesis in [kaegi/alass](https://github.com/kaegi/alass/blob/master/documentation/thesis.pdf)).
pub fn get_nosplit_score(
    ref_spans: impl Iterator<Item = TimeSpan>,
    in_spans: impl Iterator<Item = TimeSpan>,
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
) -> Score {
    get_nosplit_rating_iter(ref_spans, in_spans, score_fn).score_as_f64()
}

/// Measures overlap between already aligned timelines, counting overlapping cues only once.
pub fn get_timeline_overlap(reference: &[TimeSpan], aligned: &[TimeSpan]) -> TimeDelta {
    let (reference, _) = prepare_time_spans(reference);
    let (aligned, _) = prepare_time_spans(aligned);
    let (mut i, mut j) = (0, 0);
    let mut overlap = TimeDelta::zero();
    while let (Some(&reference), Some(&aligned)) = (reference.get(i), aligned.get(j)) {
        overlap += reference.get_overlapping_length(aligned);
        if reference.end() <= aligned.end() {
            i += 1;
        } else {
            j += 1;
        }
    }
    overlap
}

fn get_nosplit_rating_iter(
    mut ref_spans: impl Iterator<Item = TimeSpan>,
    mut in_spans: impl Iterator<Item = TimeSpan>,
    score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
) -> Rating {
    let mut total_rating = Rating::zero();

    let mut ref_span;
    let mut in_span;

    let ref_span_opt = ref_spans.next();
    match ref_span_opt {
        None => return total_rating,
        Some(v) => ref_span = v,
    }

    let in_span_opt = in_spans.next();
    match in_span_opt {
        None => return total_rating,
        Some(v) => in_span = v,
    }

    loop {
        let rating = Rating::from_timespans(ref_span, in_span, score_fn);
        total_rating += rating;

        if ref_span.end() <= in_span.end() {
            let ref_span_opt = ref_spans.next();
            match ref_span_opt {
                None => return total_rating,
                Some(v) => ref_span = v,
            }
        } else {
            let in_span_opt = in_spans.next();
            match in_span_opt {
                None => return total_rating,
                Some(v) => in_span = v,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fallible_alignment_reports_unsupported_ranges() {
        let long = TimeSpan::new(super::TimePoint::from(0), super::TimePoint::from(5_000_000_000));
        assert_eq!(
            try_align_nosplit(&[long], &[long], standard_scoring, NoProgressHandler),
            Err(UnsupportedTimeRange)
        );
        let left = TimeSpan::new(
            super::TimePoint::from(i64::MIN + 10),
            super::TimePoint::from(i64::MIN + 11),
        );
        let right = TimeSpan::new(
            super::TimePoint::from(i64::MAX - 11),
            super::TimePoint::from(i64::MAX - 10),
        );
        assert_eq!(
            try_align_nosplit(&[left], &[right], standard_scoring, NoProgressHandler),
            Err(UnsupportedTimeRange)
        );
        let normal = TimeSpan::new(super::TimePoint::from(0), super::TimePoint::from(1000));
        assert_eq!(
            try_align_nosplit(&[normal], &[normal], standard_scoring, NoProgressHandler).unwrap(),
            align_nosplit(&[normal], &[normal], standard_scoring, NoProgressHandler)
        );
    }
    #[test]
    #[should_panic(expected = "unsupported alignment time range")]
    fn rejects_unrepresentable_long_span() {
        let span = TimeSpan::new(super::TimePoint::from(0), super::TimePoint::from(5_000_000_000));
        align_nosplit(&[span], &[span], standard_scoring, NoProgressHandler);
    }

    #[test]
    #[should_panic(expected = "unsupported alignment time range")]
    fn rejects_overflowing_offset_range() {
        let span = TimeSpan::new(super::TimePoint::from(0), super::TimePoint::from(i64::MAX));
        align_nosplit(&[span], &[span], standard_scoring, NoProgressHandler);
    }
    use super::*;
    use crate::{TimePoint, prepare_time_spans};
    use rand::Rng;

    /// Some special time span sequences.
    fn predefined_time_spans() -> Vec<Vec<TimeSpan>> {
        let t0 = TimePoint::from(0);
        let t1000 = TimePoint::from(1000);
        let t2000 = TimePoint::from(2000);
        vec![
            vec![],
            vec![TimeSpan::new(t0, t0)],
            vec![TimeSpan::new(t0, t1000)],
            vec![TimeSpan::new(t0, t1000), TimeSpan::new(t1000, t1000)],
            vec![
                TimeSpan::new(t0, t1000),
                TimeSpan::new(t1000, t1000),
                TimeSpan::new(t1000, t2000),
            ],
            vec![TimeSpan::new(t1000, t1000), TimeSpan::new(t1000, t1000)],
        ]
    }

    /// Generate random time span sequences
    fn generate_random_time_spans() -> Vec<TimeSpan> {
        let mut rng = rand::rng();

        let len: usize = (rng.next_u32() % 400) as usize;
        let mut v = Vec::with_capacity(len);
        let mut current_pos = 0i64;
        for _ in 0..len {
            current_pos += (rng.next_u32() % 200) as i64 - 50;
            let current_len = (rng.next_u32() % 400) as i64;
            v.push(TimeSpan::new(
                TimePoint::from(current_pos),
                TimePoint::from(current_pos + current_len),
            ));
        }

        v
    }

    /// All test time span sequences (some are predefined some are random).
    pub fn get_test_time_spans() -> Vec<Vec<TimeSpan>> {
        (0..1000)
            .map(|_| generate_random_time_spans())
            .chain(predefined_time_spans())
            .collect()
    }

    /// All test time span sequences (some are predefined some are random).
    pub fn get_random_prepared_test_time_spans() -> Vec<TimeSpan> {
        prepare_time_spans(&generate_random_time_spans()).0
    }
    #[test]
    fn split_rating_applies_offsets_and_ignores_zero_length_spans() {
        let span = |a: i64, b: i64| TimeSpan::new(TimePoint::from(a), TimePoint::from(b));
        let reference = [span(1000, 2000), span(5000, 6000)];
        let shifted_input = [span(3000, 4000), span(3000, 3000), span(9000, 10_000)];
        let offsets = [
            TimeDelta::from_i64(-2000),
            TimeDelta::from_i64(-2000),
            TimeDelta::from_i64(-4000),
        ];
        let score = get_split_rating(&reference, &shifted_input, &offsets, 7.0, standard_scoring);
        let expected = 2.0 - 2.0 * 7.0 / 1000.0;
        assert!((score - expected).abs() < 1e-6, "score={score}, expected={expected}");
    }
}
