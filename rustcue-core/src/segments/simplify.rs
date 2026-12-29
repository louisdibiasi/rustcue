//! Merging neighbouring segments that lie on, or close to, one line, and collecting the result.

use super::*;

pub trait PushIterator {
    type Item;
    type Output;

    /// False means the called function requests the end of the stream.
    fn push(&mut self, item: Self::Item);

    fn finish(self) -> Self::Output;
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

type Interval = (f64, f64);

struct AggressiveSimplifySegmentData {
    seg: RatingFullSegment,
    offset_interval: Interval,
    pivot: Point,
    pivot_rating: Rating,
}

struct AggressiveSimplifyRatingPushIterator<I: PushIterator<Item = RatingFullSegment>> {
    start: Point,
    epsilon: RatingDelta,
    current_segment: Option<AggressiveSimplifySegmentData>,
    iter: I,
}

impl<I: PushIterator<Item = RatingFullSegment>> AggressiveSimplifyRatingPushIterator<I> {
    fn get_min_max_offset_for_target(
        target_rating: Rating,
        target: Point,
        pivot_rating: Rating,
        pivot: Point,
        max_diff: RatingDelta,
    ) -> Interval {
        if target == pivot {
            return (f64::NEG_INFINITY, f64::INFINITY);
        }

        let x_div: f64 = 1.0 / (target - pivot).as_f64();

        let min_delta = (target_rating - pivot_rating - max_diff) as f64 * x_div;
        //RatingDelta::div_by_i64_to_delta(target_rating - pivot_rating - max_diff, (target - pivot).as_i64()); // BUG TODO: ROUND UP
        let max_delta = (target_rating - pivot_rating + max_diff) as f64 * x_div;

        if min_delta <= max_delta {
            (min_delta, max_delta)
        } else {
            (max_delta, min_delta)
        }
    }

    fn get_min_max_offset_for_segment(
        seg: RatingFullSegment,
        pivot_rating: Rating,
        pivot: Point,
        max_diff: RatingDelta,
    ) -> Interval {
        let last = seg.span.end - TimeDelta::one();
        #[cfg(target_arch = "x86_64")]
        if seg.span.start != pivot && last != pivot {
            return Self::segment_interval_sse2(seg, last, pivot_rating, pivot, max_diff);
        }
        let interval1 =
            Self::get_min_max_offset_for_target(seg.data.start_rating(), seg.span.start, pivot_rating, pivot, max_diff);
        let interval2 = Self::get_min_max_offset_for_target(
            seg.data.end_rating(seg.span.len()),
            last,
            pivot_rating,
            pivot,
            max_diff,
        );

        Self::intersect_intervals(interval1, interval2)
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn segment_interval_sse2(
        seg: RatingFullSegment,
        last: Point,
        pivot_rating: Rating,
        pivot: Point,
        max_diff: RatingDelta,
    ) -> Interval {
        use std::arch::x86_64::*;

        let first_diff = seg.data.start_rating() - pivot_rating;
        let last_diff = seg.end_rating() - pivot_rating;
        // SAFETY: SSE2 is part of every x86-64 processor, and none of these instructions access
        // memory. Each lane uses the same reciprocal and multiplication, with the same rounding,
        // as the scalar endpoint calculation.
        unsafe {
            let distances = _mm_set_pd((last - pivot).as_f64(), (seg.span.start - pivot).as_f64());
            let reciprocal = _mm_div_pd(_mm_set1_pd(1.0), distances);
            let first = _mm_mul_pd(
                _mm_set_pd((last_diff - max_diff) as f64, (first_diff - max_diff) as f64),
                reciprocal,
            );
            let second = _mm_mul_pd(
                _mm_set_pd((last_diff + max_diff) as f64, (first_diff + max_diff) as f64),
                reciprocal,
            );
            let lo = _mm_min_pd(first, second);
            let hi = _mm_max_pd(first, second);
            (
                _mm_cvtsd_f64(_mm_max_sd(lo, _mm_unpackhi_pd(lo, lo))),
                _mm_cvtsd_f64(_mm_min_sd(hi, _mm_unpackhi_pd(hi, hi))),
            )
        }
    }

    fn intersect_intervals(a: Interval, b: Interval) -> Interval {
        (f64::max(a.0, b.0), f64::min(a.1, b.1))
    }

    fn create_segment(&self, seg: RatingFullSegment) -> AggressiveSimplifySegmentData {
        let pivot = seg.span.half();
        let pivot_rating = seg.data.get_at(pivot - seg.span.start);

        AggressiveSimplifySegmentData {
            seg,
            pivot,
            pivot_rating,
            offset_interval: Self::get_min_max_offset_for_segment(seg, pivot_rating, pivot, self.epsilon),
        }
    }
}

impl<I: PushIterator<Item = RatingFullSegment>> PushIterator for AggressiveSimplifyRatingPushIterator<I> {
    type Item = RatingSegment;
    type Output = I::Output;

    #[inline]
    fn finish(mut self) -> Self::Output {
        if let Some(current_segment) = self.current_segment {
            self.iter.push(current_segment.seg);
        }
        self.iter.finish()
    }

    #[inline]
    fn push(&mut self, next_segment: RatingSegment) {
        let mut current_segment: AggressiveSimplifySegmentData;

        match self.current_segment.take() {
            None => {
                let seg = next_segment.with_start_point(self.start);
                self.current_segment = Some(self.create_segment(seg));
                return;
            }
            Some(v) => current_segment = v,
        }

        let seg = next_segment.with_start_point(current_segment.seg.span.end);

        let pivot_diff: TimeDelta = current_segment.pivot - current_segment.seg.span.start;
        // A merge reconstructs the start rating from this pivot and the new
        // slope, so evaluating the new line at the pivot gives the same integer.
        let pivot_rating = current_segment.pivot_rating;

        let interval = Self::get_min_max_offset_for_segment(seg, pivot_rating, current_segment.pivot, self.epsilon);

        let next_interval = Self::intersect_intervals(current_segment.offset_interval, interval);

        let lo = next_interval.0.ceil();
        let hi = next_interval.1.floor();
        let merged = (lo.is_finite() && hi.is_finite() && lo <= hi).then(|| {
            let new_delta = ((lo + hi) / 2.) as i64;
            let new_start_rating = Rating::add_mul(pivot_rating, new_delta, -pivot_diff);
            (new_delta, new_start_rating)
        });
        let preserves_non_negative = |new_delta: RatingDelta, new_start_rating: Rating| {
            let inputs_non_negative = current_segment.seg.data.start_rating() >= Rating::zero()
                && current_segment.seg.end_rating() >= Rating::zero()
                && seg.data.start_rating() >= Rating::zero()
                && seg.end_rating() >= Rating::zero();
            if !inputs_non_negative {
                return true;
            }
            let merged_len = next_segment.end_point - current_segment.seg.span.start;
            let new_end_rating = Rating::add_mul(new_start_rating, new_delta, merged_len - TimeDelta::one());
            new_start_rating >= Rating::zero() && new_end_rating >= Rating::zero()
        };

        if let Some((new_delta, new_start_rating)) =
            merged.filter(|&(new_delta, new_start_rating)| preserves_non_negative(new_delta, new_start_rating))
        {
            current_segment.seg.span.end = next_segment.end_point;
            current_segment.seg.data.delta = new_delta;
            current_segment.seg.data.rating = new_start_rating;
            current_segment.offset_interval = next_interval;
        } else {
            self.iter.push(current_segment.seg);
            current_segment = self.create_segment(seg);
        }

        self.current_segment = Some(current_segment);
    }
}

pub(super) fn aggressive_simplifiy_ratings_push_iter<I>(
    start: Point,
    epsilon: RatingDelta,
    iter: I,
) -> impl PushIterator<Item = RatingSegment, Output = I::Output>
where
    I: PushIterator<Item = RatingFullSegment>,
{
    AggressiveSimplifyRatingPushIterator {
        current_segment: None,
        epsilon,
        start,
        iter,
    }
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

struct SimplifyOffsetPushIterator<I: PushIterator<Item = OffsetFullSegment>> {
    start: Point,
    current_segment: Option<OffsetFullSegment>,
    iter: I,
}

impl<I: PushIterator<Item = OffsetFullSegment>> PushIterator for SimplifyOffsetPushIterator<I> {
    type Item = OffsetSegment;
    type Output = I::Output;

    #[inline]
    fn finish(mut self) -> Self::Output {
        if let Some(current_segment) = self.current_segment {
            self.iter.push(current_segment);
        }
        self.iter.finish()
    }

    #[inline]
    fn push(&mut self, next_segment: OffsetSegment) {
        let mut current_segment: OffsetFullSegment;

        match self.current_segment {
            None => {
                self.current_segment = Some(next_segment.with_start_point(self.start));
                return;
            }
            Some(v) => current_segment = v,
        }

        if current_segment.data.drag == next_segment.data.drag
            && current_segment.exclusive_end_offset() == next_segment.data.start_offset()
        {
            current_segment.span.end = next_segment.end_point;
        } else {
            self.iter.push(current_segment);

            current_segment = next_segment.with_start_point(current_segment.span.end);
        }

        self.current_segment = Some(current_segment);
    }
}

#[inline]
pub(super) fn simplifiy_offsets_push_iter<I>(
    start: Point,
    iter: I,
) -> impl PushIterator<Item = OffsetSegment, Output = I::Output>
where
    I: PushIterator<Item = OffsetFullSegment>,
{
    SimplifyOffsetPushIterator {
        current_segment: None,
        start,
        iter,
    }
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

struct SimplifyRatingPushIterator<I: PushIterator<Item = RatingFullSegment>> {
    start: Point,
    current_segment: Option<RatingFullSegment>,
    iter: I,
}

impl<I: PushIterator<Item = RatingFullSegment>> PushIterator for SimplifyRatingPushIterator<I> {
    type Item = RatingSegment;
    type Output = I::Output;

    #[inline]
    fn finish(mut self) -> Self::Output {
        if let Some(current_segment) = self.current_segment {
            self.iter.push(current_segment);
        }
        self.iter.finish()
    }

    #[inline]
    fn push(&mut self, next_segment: RatingSegment) {
        let mut current_segment: RatingFullSegment;

        match self.current_segment {
            None => {
                self.current_segment = Some(next_segment.with_start_point(self.start));
                return;
            }
            Some(v) => current_segment = v,
        }

        if current_segment.data.delta == next_segment.data.delta
            && current_segment.exclusive_end_rating() == next_segment.data.start_rating()
        {
            current_segment.span.end = next_segment.end_point;
        } else {
            self.iter.push(current_segment);
            current_segment = next_segment.with_start_point(current_segment.span.end);
        }

        self.current_segment = Some(current_segment);
    }
}

pub(super) fn simplifiy_ratings_push_iter<I>(
    start: Point,
    iter: I,
) -> impl PushIterator<Item = RatingSegment, Output = I::Output>
where
    I: PushIterator<Item = RatingFullSegment>,
{
    SimplifyRatingPushIterator {
        current_segment: None,
        start,
        iter,
    }
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

pub struct CollectToVecPushIterator<T> {
    v: Vec<T>,
}

impl<T> CollectToVecPushIterator<T> {
    /// Replaces the content of `v` and reuses its allocation.
    pub fn reusing(mut v: Vec<T>) -> Self {
        v.clear();
        Self { v }
    }
}

impl<T> PushIterator for CollectToVecPushIterator<T> {
    type Item = T;
    type Output = Vec<T>;

    #[inline]
    fn finish(self) -> Vec<T> {
        self.v
    }

    #[inline]
    fn push(&mut self, item: T) {
        self.v.push(item)
    }
}

pub(super) struct DualPushIterator<T, I1, I2>
where
    T: Clone,
    I1: PushIterator<Item = T>,
    I2: PushIterator<Item = T>,
{
    iter1: I1,
    iter2: I2,
}

impl<T, I1, I2> PushIterator for DualPushIterator<T, I1, I2>
where
    T: Clone,
    I1: PushIterator<Item = T>,
    I2: PushIterator<Item = T>,
{
    type Item = T;
    type Output = (I1::Output, I2::Output);

    #[inline]
    fn finish(self) -> (I1::Output, I2::Output) {
        (self.iter1.finish(), self.iter2.finish())
    }

    #[inline]
    fn push(&mut self, item: T) {
        self.iter1.push(item.clone());
        self.iter2.push(item);
    }
}

pub(super) fn dual_push_iter<T, I1, I2>(i1: I1, i2: I2) -> DualPushIterator<T, I1, I2>
where
    T: Clone,
    I1: PushIterator<Item = T>,
    I2: PushIterator<Item = T>,
{
    DualPushIterator { iter1: i1, iter2: i2 }
}

struct MapPushIterator<I, F, A, B>
where
    I: PushIterator<Item = B>,
    F: Fn(A) -> B,
{
    iter: I,
    f: F,
    _marker: std::marker::PhantomData<A>,
}

impl<I, F, A, B> PushIterator for MapPushIterator<I, F, A, B>
where
    I: PushIterator<Item = B>,
    F: Fn(A) -> B,
{
    type Item = A;
    type Output = I::Output;

    #[inline]
    fn finish(self) -> I::Output {
        self.iter.finish()
    }

    #[inline]
    fn push(&mut self, item: A) {
        self.iter.push((self.f)(item));
    }
}

pub(super) fn into_push_iter<T, I, O>(v: I, mut iter: O) -> O::Output
where
    I: Iterator<Item = T>,
    O: PushIterator<Item = T>,
{
    for item in v {
        iter.push(item);
    }

    iter.finish()
}

fn map_push_iterator<I, A, B>(iter: I, f: impl Fn(A) -> B) -> impl PushIterator<Item = A, Output = I::Output>
where
    I: PushIterator<Item = B>,
{
    MapPushIterator {
        iter,
        f,
        _marker: Default::default(),
    }
}

pub(super) fn only_ratings_push_iter<I>(iter: I) -> impl PushIterator<Item = DualSegment, Output = I::Output>
where
    I: PushIterator<Item = RatingSegment>,
{
    map_push_iterator(iter, |dual_segment: DualSegment| dual_segment.as_rating_segment())
}

pub(super) fn only_offsets_push_iter<I>(iter: I) -> impl PushIterator<Item = DualSegment, Output = I::Output>
where
    I: PushIterator<Item = OffsetSegment>,
{
    map_push_iterator(iter, |dual_segment: DualSegment| dual_segment.as_offset_segment())
}

pub(super) fn collect_to_vec_push_iter<T>() -> impl PushIterator<Item = T, Output = Vec<T>> {
    CollectToVecPushIterator { v: Vec::new() }
}

pub(super) fn discard_start_times_push_iter<I, D>(
    iter: I,
) -> impl PushIterator<Item = FullSegment<D>, Output = I::Output>
where
    I: PushIterator<Item = Segment<D>>,
{
    map_push_iterator(iter, |full_segment: FullSegment<D>| {
        assert!(full_segment.span.len() > TimeDelta::zero());
        full_segment.discard_start_time()
    })
}

pub(super) struct DualSimplifyIterator<I>
where
    I: DI,
{
    pub(super) current_segment: Option<DualFullSegment>,
    pub(super) iter: I,
}

impl<I: DI> Iterator for DualSimplifyIterator<I> {
    type Item = DualFullSegment;

    #[inline]
    fn next(&mut self) -> Option<DualFullSegment> {
        let mut current_segment: DualFullSegment;

        match self.current_segment.take() {
            None => {
                return None;
            }
            Some(v) => current_segment = v,
        }

        loop {
            match self.iter.next() {
                None => {
                    self.current_segment = None;
                    return Some(current_segment);
                }
                Some(next_segment) => {
                    if next_segment.data.rating_info.delta == current_segment.data.rating_info.delta
                        && next_segment.data.offset_info.drag == current_segment.data.offset_info.drag
                        && current_segment.exclusive_end_offset() == next_segment.start_offset()
                        && current_segment.exclusive_end_rating() == next_segment.start_rating()
                    {
                        current_segment.span.end = next_segment.end_point;
                    } else {
                        self.current_segment = Some(next_segment.with_start_point(current_segment.span.end));
                        return Some(current_segment);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(end_point: i64, start_rating: f64, delta: f64) -> RatingSegment {
        RatingSegment {
            end_point: TimeDelta::from_i64(end_point),
            data: RatingInfo {
                rating: Rating::convert_from_f64(start_rating),
                delta: RatingDelta::convert_from_f64(delta),
            },
        }
    }

    #[test]
    fn aggressive_simplify_never_makes_non_negative_curve_negative() {
        let input = vec![seg(1000, 0.0, 0.0), seg(1002, 0.0, 0.02)];
        let simplified: Vec<RatingFullSegment> = into_push_iter(
            input.into_iter(),
            aggressive_simplifiy_ratings_push_iter(
                TimeDelta::zero(),
                Rating::convert_from_f64(0.05),
                collect_to_vec_push_iter(),
            ),
        );
        for segment in simplified {
            assert!(segment.start_rating() >= Rating::zero());
            assert!(segment.end_rating() >= Rating::zero());
        }
    }

    #[test]
    fn aggressive_simplify_zero_epsilon_preserves_exact_segments() {
        let input = vec![seg(100, 0.0, 0.01), seg(150, 1.0, -0.01)];
        let simplified: Vec<RatingFullSegment> = into_push_iter(
            input.clone().into_iter(),
            aggressive_simplifiy_ratings_push_iter(TimeDelta::zero(), Rating::zero(), collect_to_vec_push_iter()),
        );
        assert_eq!(simplified.len(), input.len());
        assert_eq!(simplified[0].data.rating, input[0].data.rating);
        assert_eq!(simplified[0].data.delta, input[0].data.delta);
        assert_eq!(simplified[1].data.rating, input[1].data.rating);
        assert_eq!(simplified[1].data.delta, input[1].data.delta);
    }
    #[test]
    fn aggressive_simplify_zero_epsilon_merges_exact_flat_segments() {
        let input = vec![seg(100, 5.0, 0.0), seg(200, 5.0, 0.0)];
        let simplified: Vec<RatingFullSegment> = into_push_iter(
            input.into_iter(),
            aggressive_simplifiy_ratings_push_iter(TimeDelta::zero(), Rating::zero(), collect_to_vec_push_iter()),
        );
        assert_eq!(simplified.len(), 1);
    }
}
