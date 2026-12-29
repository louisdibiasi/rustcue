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

use crate::rating_type::{Rating, RatingDelta, RatingDeltaDelta, RatingDeltaExt, RatingExt};
use crate::segments::{
    CollectToVecPushIterator, OffsetBuffer, PushIterator, RatingBuffer, RatingInfo, RatingIterator, RatingSegment,
    combined_maximum_of_dual_iterators,
};
use crate::time_types::{TimeDelta, TimePoint, TimeSpan};

use std::convert::TryInto;

/// Use this trait if you want more detailed information about the progress of the align operation
/// (which might take some seconds).
pub trait ProgressHandler {
    /// Will be called one time before `inc()` is called. `steps` is the
    /// number of times `inc()` will be called.
    ///
    /// The number of steps is around the number of lines in the "incorrect" subtitle.
    /// Be aware that this number can be zero!
    #[allow(unused_variables)]
    fn init(&mut self, steps: i64) {}

    /// We made (small) progress!
    fn inc(&mut self) {}

    /// Will be called after the last `inc()`, when `inc()` was called `steps` times.
    fn finish(&mut self) {}
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
/// `impl ProgressHandler` with empty functions
pub struct NoProgressHandler;
impl ProgressHandler for NoProgressHandler {}

/// The "main" structure which holds the infomation needed to align the subtitles to each other.
pub struct Aligner;

struct SpanRatingScratch {
    endpoints: Vec<TimePoint>,
    touching: Vec<usize>,
    slopes: Vec<RatingDeltaDelta>,
}

impl SpanRatingScratch {
    fn new(reference: &[TimeSpan]) -> Self {
        let endpoints = reference.iter().flat_map(|span| [span.start(), span.end()]).collect();
        let touching = reference
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0].end() == pair[1].start())
            .map(|(i, _)| 2 * i + 1)
            .collect();
        Self {
            endpoints,
            touching,
            slopes: Vec::with_capacity(2 * reference.len()),
        }
    }
}

/// Finds the best offset for every cue if a change of offset costs `split_penalty`. One row per cue:
/// the best total rating of all cues so far, for every offset of this cue.
pub struct SplitFit<'a, F> {
    ref_spans: &'a [TimeSpan],
    in_spans: &'a [TimeSpan],
    split_penalty: RatingDelta,
    speed_optimization: f64,
    score_fn: F,
    min_offset: TimeDelta,
    max_offset: TimeDelta,
}

/// Buffers that one thread reuses for all its rows.
pub struct RowScratch {
    span_scratch: SpanRatingScratch,
    single_span_buf: Vec<RatingSegment>,
}

impl RowScratch {
    pub fn new<F>(fit: &SplitFit<'_, F>) -> Self {
        Self {
            span_scratch: SpanRatingScratch::new(fit.ref_spans),
            single_span_buf: Vec::with_capacity(fit.ref_spans.len() * 4 + 1),
        }
    }
}

impl<'a, F: Fn(TimeDelta, TimeDelta) -> f64 + Copy> SplitFit<'a, F> {
    pub fn new(
        ref_spans: &'a [TimeSpan],
        in_spans: &'a [TimeSpan],
        split_penalty: RatingDelta,
        speed_optimization: Option<f64>,
        score_fn: F,
    ) -> Self {
        assert!(!in_spans.is_empty());
        assert!(!ref_spans.is_empty());
        let (min_offset, max_offset) = Aligner::get_offsets_bounds(ref_spans, in_spans);
        Self {
            ref_spans,
            in_spans,
            split_penalty,
            speed_optimization: speed_optimization.unwrap_or(0.0),
            score_fn,
            min_offset: min_offset - TimeDelta::one(),
            max_offset: max_offset + TimeDelta::one(),
        }
    }

    pub fn rows(&self) -> usize {
        self.in_spans.len()
    }

    fn fill_single_span_ratings(&self, row: usize, scratch: &mut RowScratch) {
        Aligner::fill_single_span_ratings(
            self.ref_spans,
            self.in_spans[row],
            self.score_fn,
            self.min_offset,
            self.max_offset,
            &mut scratch.span_scratch,
            &mut scratch.single_span_buf,
        );
    }

    pub fn first_row(&self, scratch: &mut RowScratch) -> Vec<RatingSegment> {
        self.fill_single_span_ratings(0, scratch);
        scratch.single_span_buf.clone()
    }

    /// Computes a row from two iterators over the ratings of the previous row. Sends its ratings to
    /// `ratings` from left to right and returns the best offset of the previous cue for every
    /// offset of this one.
    #[inline]
    pub fn next_row<R: PushIterator<Item = RatingSegment>>(
        &self,
        row: usize,
        previous: [impl Iterator<Item = RatingSegment>; 2],
        scratch: &mut RowScratch,
        ratings: R,
    ) -> (R::Output, OffsetBuffer) {
        let (last_incorrect_span, incorrect_span) = (self.in_spans[row - 1], self.in_spans[row]);
        // Otherwise shift_simple/extend_to creates a zero-length segment.
        assert!(last_incorrect_span.len() > TimeDelta::zero());
        assert!(incorrect_span.len() > TimeDelta::zero());
        let span_distance = incorrect_span.start - last_incorrect_span.end;
        assert!(span_distance >= TimeDelta::zero());

        self.fill_single_span_ratings(row, scratch);
        let ratings_from = |iter| RatingIterator {
            start: self.min_offset,
            iter,
        };
        let [split, nosplit] = previous.map(ratings_from);

        let best_split_offsets = split
            .add_rating(-self.split_penalty)
            .shift_simple(-span_distance)
            .extend_to(self.max_offset)
            .annotate_with_segment_start_points()
            .annotate_with_offset_info(|offset| offset + span_distance)
            .left_to_right_maximum()
            .discard_start_times()
            .simplify()
            .discard_start_times();

        let nosplit_offsets = nosplit
            .annotate_with_segment_start_points()
            .annotate_with_offset_info(|offset| offset)
            .discard_start_times();

        let single_span_ratings = RatingIterator {
            start: self.min_offset,
            iter: scratch.single_span_buf.iter().copied(),
        };

        let progress_factor = row as f64 / self.in_spans.len() as f64;
        let epsilon = Rating::convert_from_f64(self.speed_optimization * 0.05 * (progress_factor * 0.8 + 0.2));

        combined_maximum_of_dual_iterators(nosplit_offsets, best_split_offsets)
            .discard_start_times()
            .add_ratings_from(single_span_ratings)
            .discard_start_times()
            .save_separate(epsilon, ratings)
    }

    /// Follows the best offsets back from the maximum of the last row.
    pub fn trace_back(
        &self,
        last_row: Vec<RatingSegment>,
        offset_buffers: Vec<OffsetBuffer>,
    ) -> (Vec<TimeDelta>, Rating) {
        assert!(offset_buffers.len() == self.in_spans.len() - 1);
        let last_row = RatingBuffer {
            start: self.min_offset,
            buffer: last_row,
        };
        let (total_rating, mut span_offset) = last_row.maximum();

        let mut result_deltas = Vec::with_capacity(self.in_spans.len());
        result_deltas.push(span_offset);
        for offset_buffer in offset_buffers.into_iter().rev() {
            span_offset = offset_buffer.get_offset_at(span_offset);
            result_deltas.push(span_offset);
        }
        // the deltas were inserted back-to-front
        result_deltas.reverse();
        (result_deltas, total_rating)
    }

    /// Computes all rows on the calling thread.
    pub fn run(&self, mut progress_handler: impl ProgressHandler) -> (Vec<TimeDelta>, Rating) {
        progress_handler.init(self.rows() as i64);
        let mut scratch = RowScratch::new(self);
        let mut ratings = self.first_row(&mut scratch);
        progress_handler.inc();

        let mut spare = Vec::new();
        let mut offset_buffers = Vec::with_capacity(self.rows() - 1);
        for row in 1..self.rows() {
            let previous = ratings.iter().copied();
            let sink = CollectToVecPushIterator::reusing(spare);
            let (next, offsets) = self.next_row(row, [previous.clone(), previous], &mut scratch, sink);
            spare = std::mem::replace(&mut ratings, next);
            offset_buffers.push(offsets);
            progress_handler.inc();
        }
        let result = self.trace_back(ratings, offset_buffers);
        progress_handler.finish();
        result
    }
}

impl Aligner {
    pub fn get_offsets_bounds(ref_spans: &[TimeSpan], in_spans: &[TimeSpan]) -> (TimeDelta, TimeDelta) {
        assert!(!ref_spans.is_empty());
        assert!(!in_spans.is_empty());

        let in_start: TimePoint = (*in_spans.first().unwrap()).start();
        let in_end: TimePoint = (*in_spans.last().unwrap()).end();

        let ref_start: TimePoint = (*ref_spans.first().unwrap()).start();
        let ref_end: TimePoint = (*ref_spans.last().unwrap()).end();

        assert!(in_start <= in_end);
        assert!(ref_start <= ref_end);

        (ref_start - in_end, ref_end - in_start)
    }

    pub fn align_constant_delta_bucket_sort(
        ref_spans: &[TimeSpan],
        in_spans: &[TimeSpan],
        score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    ) -> (TimeDelta, Rating) {
        let (min_offset, max_offset) = Self::get_offsets_bounds(ref_spans, in_spans);

        let len: usize = (max_offset - min_offset).as_i64().try_into().unwrap();
        let total_slots = len.checked_add(1).unwrap();

        // Keep the difference array inside L2 cache instead of allocating one slot per
        // millisecond across multi-hour timelines.
        const WINDOW_SLOTS: usize = 256 * 1024;
        let buf_len = total_slots.min(WINDOW_SLOTS);
        let mut deltas: Vec<RatingDeltaDelta> = vec![RatingDeltaDelta::zero(); buf_len];

        let mut delta: RatingDelta = RatingDelta::zero();
        let mut rating: Rating = Rating::zero();
        let mut maximum: (Rating, TimeDelta) = (Rating::zero(), min_offset);

        let mut w_offset = 0usize;
        while w_offset < total_slots {
            let w_len = (total_slots - w_offset).min(WINDOW_SLOTS);
            let w_lo = min_offset + TimeDelta::from_i64(w_offset as i64);
            let w_hi = w_lo + TimeDelta::from_i64(w_len as i64);
            let window = &mut deltas[..w_len];
            if w_offset > 0 {
                window.fill(RatingDeltaDelta::zero());
            }

            // Both span slices are sorted and non-overlapping, so the active index range
            // in `in_spans` advances monotonically as `ref_ts` moves forward.
            let mut j_start = 0usize;
            let mut j_end = 0usize;
            let in_len = in_spans.len();

            for reference_ts in ref_spans {
                let ref_start = reference_ts.start();
                let ref_end = reference_ts.end();
                let lo_need = ref_start - w_hi;
                let hi_allow = ref_end - w_lo;

                while j_start < in_len && in_spans[j_start].end() <= lo_need {
                    j_start += 1;
                }
                while j_end < in_len && in_spans[j_end].start() <= hi_allow {
                    j_end += 1;
                }
                if j_start >= j_end {
                    continue;
                }

                let ref_dur = reference_ts.len();
                for incorrect_ts in &in_spans[j_start..j_end] {
                    let in_start = incorrect_ts.start();
                    let in_end = incorrect_ts.end();
                    let p0 = ref_start - in_end;
                    let p3 = ref_end - in_start;
                    if p0 >= w_hi || p3 < w_lo {
                        continue;
                    }

                    let rdd = RatingDelta::compute_rating_delta(incorrect_ts.len(), ref_dur, score_fn);
                    let p1 = ref_end - in_end;
                    let p2 = ref_start - in_start;

                    if p0 >= w_lo && p3 < w_hi {
                        window[(p0 - w_lo).as_i64() as usize] += rdd;
                        window[(p1 - w_lo).as_i64() as usize] -= rdd;
                        window[(p2 - w_lo).as_i64() as usize] -= rdd;
                        window[(p3 - w_lo).as_i64() as usize] += rdd;
                    } else {
                        if p0 >= w_lo && p0 < w_hi {
                            window[(p0 - w_lo).as_i64() as usize] += rdd;
                        }
                        if p1 >= w_lo && p1 < w_hi {
                            window[(p1 - w_lo).as_i64() as usize] -= rdd;
                        }
                        if p2 >= w_lo && p2 < w_hi {
                            window[(p2 - w_lo).as_i64() as usize] -= rdd;
                        }
                        if p3 >= w_lo && p3 < w_hi {
                            window[(p3 - w_lo).as_i64() as usize] += rdd;
                        }
                    }
                }
            }

            for (sigma, &jump_value) in window.iter().enumerate() {
                rating += delta;
                delta += jump_value;
                if rating > maximum.0 {
                    maximum = (rating, w_lo + TimeDelta::from_i64(sigma as i64));
                }
            }

            w_offset += w_len;
        }

        assert!(rating.is_zero_score());

        (maximum.1, maximum.0)
    }

    pub fn align_constant_delta(
        ref_spans: &[TimeSpan],
        in_spans: &[TimeSpan],
        score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    ) -> (TimeDelta, Rating) {
        let (min_offset, max_offset) = Self::get_offsets_bounds(ref_spans, in_spans);

        let num_slots: usize = TryInto::<usize>::try_into((max_offset - min_offset).as_i64()).unwrap();
        let num_entries: usize = in_spans.len() * ref_spans.len() * 4;

        if num_entries as f64 > num_slots as f64 * 0.1 {
            Self::align_constant_delta_bucket_sort(ref_spans, in_spans, score_fn)
        } else {
            Self::align_constant_delta_sort(ref_spans, in_spans, score_fn, true)
        }
    }

    #[cfg(test)]
    pub fn align_constant_delta_merge_sort(
        ref_spans: &[TimeSpan],
        in_spans: &[TimeSpan],
        score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
    ) -> (TimeDelta, Rating) {
        Self::align_constant_delta_sort(ref_spans, in_spans, score_fn, false)
    }

    fn align_constant_delta_sort(
        ref_spans: &[TimeSpan],
        in_spans: &[TimeSpan],
        score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
        allow_packed: bool,
    ) -> (TimeDelta, Rating) {
        #[derive(Clone, Copy)]
        struct DeltaCorrect {
            rating: RatingDeltaDelta,
            time: TimeDelta,
        }

        impl DeltaCorrect {
            fn new(rating: RatingDeltaDelta, time: TimeDelta) -> DeltaCorrect {
                DeltaCorrect { rating, time }
            }
        }

        let row_len = ref_spans.len().checked_mul(4).expect("too many offset events");
        assert!(row_len != 0 && !in_spans.is_empty(), "delta corrects cannot be empty");
        let len = row_len.checked_mul(in_spans.len()).expect("too many offset events");
        let mut slopes = in_spans.iter().flat_map(|input| {
            ref_spans
                .iter()
                .map(move |reference| RatingDelta::compute_rating_delta(input.len(), reference.len(), score_fn))
        });
        let (mut uniform_slope, mut uniform_count, mut mismatch) = (RatingDelta::zero(), 0, None);
        if allow_packed && len >= 1024 {
            uniform_slope = slopes.next().unwrap();
            uniform_count = 1;
            // A uniform positive slope (as used by overlap scoring) only needs
            // a time and sign. Bound the sum so simultaneous events can be reordered.
            if uniform_slope > 0 && uniform_slope.checked_mul(len as i64).is_some() {
                for slope in slopes.by_ref() {
                    if slope != uniform_slope {
                        mismatch = Some(slope);
                        break;
                    }
                    uniform_count += 1;
                }
                if mismatch.is_none() {
                    return Self::align_uniform_delta_sort(ref_spans, in_spans, uniform_slope, len);
                }
            }
        }
        // Replay the consumed coefficients, then evaluate the remaining pairs
        // in the original order. User-supplied scorers are called once per pair.
        let mut slopes = std::iter::repeat_n(uniform_slope, uniform_count)
            .chain(mismatch)
            .chain(slopes);
        let mut all_delta_corrects = vec![DeltaCorrect::new(0, TimeDelta::zero()); len];

        for (incorrect_ts, row) in in_spans.iter().zip(all_delta_corrects.chunks_exact_mut(row_len)) {
            // Keep the original event order before sorting, including coincident endpoints.
            let (rise, rest) = row.split_at_mut(ref_spans.len());
            let (up, rest) = rest.split_at_mut(ref_spans.len());
            let (fall, down) = rest.split_at_mut(ref_spans.len());
            for (i, reference_ts) in ref_spans.iter().enumerate() {
                let (rise_time, up_time, fall_time, down_time) = if incorrect_ts.len() < reference_ts.len() {
                    (
                        reference_ts.start() - incorrect_ts.len(),
                        reference_ts.start(),
                        reference_ts.end() - incorrect_ts.len(),
                        reference_ts.end(),
                    )
                } else {
                    (
                        reference_ts.start() - incorrect_ts.len(),
                        reference_ts.end() - incorrect_ts.len(),
                        reference_ts.start(),
                        reference_ts.end(),
                    )
                };

                let rating_delta_delta = slopes.next().unwrap();

                rise[i] = DeltaCorrect::new(rating_delta_delta, rise_time - incorrect_ts.start());
                up[i] = DeltaCorrect::new(-rating_delta_delta, up_time - incorrect_ts.start());
                fall[i] = DeltaCorrect::new(-rating_delta_delta, fall_time - incorrect_ts.start());
                down[i] = DeltaCorrect::new(rating_delta_delta, down_time - incorrect_ts.start());
            }
        }

        all_delta_corrects.sort_unstable_by_key(|dc| dc.time);
        let first_delta_correct = all_delta_corrects.first().expect("delta corrects cannot be empty");
        let sorted_delta_corrects_iter = all_delta_corrects.iter();

        // compute maximum rating
        let mut delta: RatingDelta = RatingDelta::zero();
        let mut rating: Rating = Rating::zero();
        let mut maximum: (Rating, TimeDelta) = (Rating::zero(), first_delta_correct.time);
        for (delta_correct, next_delta_correct) in sorted_delta_corrects_iter
            .clone()
            .zip(sorted_delta_corrects_iter.skip(1))
        {
            delta += delta_correct.rating;
            rating = Rating::add_mul(rating, delta, next_delta_correct.time - delta_correct.time);
            if rating > maximum.0 {
                maximum = (rating, next_delta_correct.time);
            }
        }

        assert!(rating.is_zero_score());

        (maximum.1, maximum.0)
    }

    fn align_uniform_delta_sort(
        ref_spans: &[TimeSpan],
        in_spans: &[TimeSpan],
        slope: RatingDelta,
        len: usize,
    ) -> (TimeDelta, Rating) {
        let (lo, _) = Self::get_offsets_bounds(ref_spans, in_spans);
        // Offsets relative to lo use at most 63 bits in a validated alignment.
        let encode = |point: TimeDelta, negative: bool| (((point - lo).as_i64() as u64) << 1) | u64::from(negative);
        let mut events = Vec::with_capacity(len);
        for input in in_spans {
            for reference in ref_spans {
                events.extend_from_slice(&[
                    encode(reference.start() - input.end(), false),
                    encode(reference.end() - input.end(), true),
                    encode(reference.start() - input.start(), true),
                    encode(reference.end() - input.start(), false),
                ]);
            }
        }
        events.sort_unstable();
        let offset = |event| TimeDelta::from_i64((event >> 1) as i64);
        let mut rating = Rating::zero();
        let mut delta = RatingDelta::zero();
        let mut maximum = (Rating::zero(), lo);
        for pair in events.windows(2) {
            delta += if pair[0] & 1 == 0 { slope } else { -slope };
            let next = offset(pair[1]);
            rating = Rating::add_mul(rating, delta, next - offset(pair[0]));
            if rating > maximum.0 {
                maximum = (rating, lo + next);
            }
        }
        assert!(rating.is_zero_score());
        (maximum.1, maximum.0)
    }

    /// Writes the piecewise-linear rating curve for aligning `in_span` against sorted,
    /// non-overlapping `ref_spans` across `[min_offset, max_offset)` using a zero-allocation
    /// two-way merge of the reference edges shifted by each input endpoint.
    fn fill_single_span_ratings(
        ref_spans: &[TimeSpan],
        in_span: TimeSpan,
        score_fn: impl Fn(TimeDelta, TimeDelta) -> f64 + Copy,
        min_offset: TimeDelta,
        max_offset: TimeDelta,
        scratch: &mut SpanRatingScratch,
        out: &mut Vec<RatingSegment>,
    ) {
        let in_start = in_span.start();
        let in_end = in_span.end();
        let in_len = in_span.len();

        scratch.slopes.clear();
        for &ref_span in ref_spans {
            let slope = RatingDelta::compute_rating_delta(ref_span.len(), in_len, score_fn);
            scratch.slopes.extend_from_slice(&[slope, -slope]);
        }
        // The four-stream merge processed starts before ends at a shared edge.
        for &i in &scratch.touching {
            scratch.slopes.swap(i, i + 1);
        }

        out.clear();
        let mut rating = Rating::zero();
        let mut delta = RatingDelta::zero();
        let mut last_end = min_offset;
        let mut pending_end: Option<TimeDelta> = None;
        let mut pending_dd: RatingDeltaDelta = 0;

        #[inline]
        fn flush_segment(
            end_point: TimeDelta,
            dd: RatingDeltaDelta,
            last_end: &mut TimeDelta,
            rating: &mut Rating,
            delta: &mut RatingDelta,
            out: &mut Vec<RatingSegment>,
        ) {
            debug_assert!(*last_end < end_point);
            out.push(RatingSegment {
                end_point,
                data: RatingInfo {
                    rating: *rating,
                    delta: *delta,
                },
            });
            *rating = Rating::add_mul(*rating, *delta, end_point - *last_end);
            *delta += dd;
            *last_end = end_point;
        }

        #[inline]
        #[allow(clippy::too_many_arguments)]
        fn emit(
            end_point: TimeDelta,
            dd: RatingDeltaDelta,
            pending_end: &mut Option<TimeDelta>,
            pending_dd: &mut RatingDeltaDelta,
            last_end: &mut TimeDelta,
            rating: &mut Rating,
            delta: &mut RatingDelta,
            out: &mut Vec<RatingSegment>,
        ) {
            match *pending_end {
                Some(prev) if prev == end_point => {
                    *pending_dd += dd;
                }
                Some(prev) => {
                    debug_assert!(prev < end_point);
                    flush_segment(prev, *pending_dd, last_end, rating, delta, out);
                    *pending_end = Some(end_point);
                    *pending_dd = dd;
                }
                None => {
                    *pending_end = Some(end_point);
                    *pending_dd = dd;
                }
            }
        }

        let max_t = i64::MAX;
        let (mut i, mut j) = (0, 0);
        let edge_at = |index: usize, input_edge: TimePoint| {
            scratch
                .endpoints
                .get(index)
                .map_or(max_t, |&edge| (edge - input_edge).as_i64())
        };
        let (mut t0, mut t1) = (edge_at(i, in_end), edge_at(j, in_start));
        loop {
            let next_t = t0.min(t1);
            if next_t == max_t {
                break;
            }

            let dd = if next_t == t0 {
                let d = scratch.slopes[i];
                i += 1;
                t0 = edge_at(i, in_end);
                d
            } else {
                let d = -scratch.slopes[j];
                j += 1;
                t1 = edge_at(j, in_start);
                d
            };

            emit(
                TimeDelta::from_i64(next_t),
                dd,
                &mut pending_end,
                &mut pending_dd,
                &mut last_end,
                &mut rating,
                &mut delta,
                out,
            );
        }

        // Extend to max_offset (merging if the last changepoint already sits at max_offset).
        emit(
            max_offset,
            RatingDeltaDelta::zero(),
            &mut pending_end,
            &mut pending_dd,
            &mut last_end,
            &mut rating,
            &mut delta,
            out,
        );
        if let Some(prev) = pending_end {
            flush_segment(prev, pending_dd, &mut last_end, &mut rating, &mut delta, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::rating_type::RatingExt;
    use crate::segments::RatingFullSegment;
    use crate::tests::get_random_prepared_test_time_spans;

    fn get_dummy_spans() -> Vec<TimeSpan> {
        loop {
            let ts = get_random_prepared_test_time_spans();

            // this is unlikely
            if ts.is_empty() {
                continue;
            }

            // new will return None, if both lists are empty -> highly unlikely
            return ts;
        }
    }

    #[test]
    /// Aligns random timespans to each other and calls alass. General test whether any internal
    /// assertions are invalidated.
    fn run_aligner() {
        for _ in 0..40 {
            let (ref_spans, in_spans) = (get_dummy_spans(), get_dummy_spans());
            let split_penalty = RatingDelta::convert_from_f64(0.001);
            SplitFit::new(&ref_spans, &in_spans, split_penalty, None, crate::standard_scoring).run(NoProgressHandler);
        }
    }

    #[test]
    fn test_single_span_ratings() {
        for _ in 0..30 {
            let (ref_spans, in_spans) = (get_dummy_spans(), get_dummy_spans());
            let (min_offset, max_offset) = Aligner::get_offsets_bounds(&ref_spans, &in_spans);
            let (min_offset, max_offset) = (min_offset - TimeDelta::one(), max_offset + TimeDelta::one());

            for in_span in in_spans {
                let mut span_scratch = SpanRatingScratch::new(&ref_spans);
                let mut single_span_buf = Vec::new();
                Aligner::fill_single_span_ratings(
                    &ref_spans,
                    in_span,
                    crate::standard_scoring,
                    min_offset,
                    max_offset,
                    &mut span_scratch,
                    &mut single_span_buf,
                );
                let last: RatingFullSegment = RatingIterator {
                    start: min_offset,
                    iter: single_span_buf.into_iter(),
                }
                .annotate_with_segment_start_points()
                .into_iter()
                .last()
                .unwrap();
                assert!(last.end_rating().is_zero_score());
            }
        }
    }
}
