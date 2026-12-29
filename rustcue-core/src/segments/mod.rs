//! Piecewise linear curves over the offset of one cue, and the lazy iterators that transform them.

mod combine;
mod simplify;

use crate::rating_type::{Rating, RatingDelta, RatingExt};
use crate::time_types::TimeDelta;
use std::ops::Add;

pub use combine::combined_maximum_of_dual_iterators;
use combine::{LeftToRightMaximumIterator, RatingAdderIterator2};
use simplify::*;
pub use simplify::{CollectToVecPushIterator, PushIterator};

type Point = TimeDelta;
type PointDiff = TimeDelta; // Pos - Pos

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct PointSpan {
    pub start: Point,
    pub end: Point,
}

//
type Offset = Point;

impl PointSpan {
    fn new(start: Point, end: Point) -> PointSpan {
        assert!(start < end);
        PointSpan { start, end }
    }

    fn len(self) -> PointDiff {
        self.end - self.start
    }

    fn half(self) -> Point {
        Point::from_i64((self.end.as_i64() + self.start.as_i64()) / 2)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OffsetInfo {
    pub offset: Point,
    pub drag: bool, // if true, offset has a "delta" of 1; if false it has a delta of 0
}

impl OffsetInfo {
    #[inline]
    fn constant(offset: Offset) -> OffsetInfo {
        OffsetInfo { offset, drag: false }
    }

    #[inline]
    pub fn start_offset(&self) -> Offset {
        self.offset
    }

    #[inline]
    pub fn end_offset(&self, span_length: PointDiff) -> Offset {
        if self.drag {
            self.offset + (span_length - PointDiff::one())
        } else {
            self.offset
        }
    }

    #[inline]
    pub fn exclusive_end_offset(&self, span_length: PointDiff) -> Offset {
        if self.drag {
            self.offset + span_length
        } else {
            self.offset
        }
    }

    #[inline]
    fn advanced_offset(self, time_delta: PointDiff) -> Offset {
        if self.drag {
            self.offset + time_delta
        } else {
            self.offset
        }
    }

    #[inline]
    fn advanced(self, time_delta: TimeDelta) -> OffsetInfo {
        if self.drag {
            OffsetInfo {
                offset: self.offset + time_delta,
                drag: true,
            }
        } else {
            OffsetInfo {
                offset: self.offset,
                drag: false,
            }
        }
    }

    #[inline]
    fn advance(&mut self, time_delta: TimeDelta) {
        if self.drag {
            self.offset += time_delta;
        }
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct RatingInfo {
    pub rating: Rating,
    pub delta: RatingDelta,
}

impl RatingInfo {
    #[inline]
    fn constant(rating: Rating) -> RatingInfo {
        RatingInfo {
            rating,
            delta: RatingDelta::zero(),
        }
    }

    #[inline]
    fn advanced(self, len: TimeDelta) -> RatingInfo {
        RatingInfo {
            rating: Rating::add_mul(self.rating, self.delta, len),
            delta: self.delta,
        }
    }

    #[inline]
    fn get_at(self, len: TimeDelta) -> Rating {
        Rating::add_mul(self.rating, self.delta, len)
    }

    #[inline]
    fn advance(&mut self, len: TimeDelta) {
        self.rating = Rating::add_mul(self.rating, self.delta, len);
    }

    #[inline]
    pub fn start_rating(self) -> Rating {
        self.rating
    }

    #[inline]
    pub fn end_rating(self, len: TimeDelta) -> Rating {
        Rating::add_mul(self.rating, self.delta, len - TimeDelta::one())
    }

    #[inline]
    pub fn exclusive_end_rating(self, len: TimeDelta) -> Rating {
        Rating::add_mul(self.rating, self.delta, len)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DualInfo {
    offset_info: OffsetInfo,
    rating_info: RatingInfo,
}

impl DualInfo {
    #[inline]
    fn advanced(self, len: TimeDelta) -> DualInfo {
        DualInfo {
            rating_info: self.rating_info.advanced(len),
            offset_info: self.offset_info.advanced(len),
        }
    }
}

impl Add<RatingInfo> for RatingInfo {
    type Output = RatingInfo;

    #[inline]
    fn add(self, rhs: RatingInfo) -> RatingInfo {
        RatingInfo {
            rating: self.rating + rhs.rating,
            delta: self.delta + rhs.delta,
        }
    }
}

#[derive(Debug)]
pub struct RatingBuffer {
    pub start: Point,
    pub buffer: Vec<RatingSegment>,
}

impl RatingBuffer {
    #[inline]
    pub fn maximum(&self) -> (Rating, Point) {
        let (max, max_point, _) = self.buffer.iter().fold(
            (Rating::zero(), self.start, self.start),
            #[inline]
            |(current_max, current_max_point, segment_start): (Rating, Point, Point), segment: &RatingSegment| {
                assert!(segment_start < segment.end_point);
                let start_rating = segment.start_rating();
                let end_rating = segment.end_rating(segment.end_point - segment_start);

                let (mut current_max, mut current_max_point) = (current_max, current_max_point);
                if start_rating > current_max {
                    current_max = start_rating;
                    current_max_point = segment_start;
                }
                if end_rating > current_max {
                    current_max = end_rating;
                    current_max_point = segment.end_point - TimeDelta::one();
                }
                (current_max, current_max_point, segment.end_point)
            },
        );
        (max, max_point)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Segment<D> {
    pub end_point: Point,
    pub data: D,
}

impl<D> Segment<D> {
    #[inline]
    fn with_start_point(self, start_point: Point) -> FullSegment<D> {
        assert!(start_point < self.end_point);

        FullSegment {
            span: PointSpan::new(start_point, self.end_point),
            data: self.data,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FullSegment<D> {
    pub span: PointSpan,
    pub data: D,
}
impl<D> FullSegment<D> {
    #[inline]
    fn discard_start_time(self) -> Segment<D> {
        Segment {
            end_point: self.span.end,
            data: self.data,
        }
    }
}

#[derive(Debug)]
pub struct FullSegmentIterator<D, I>
where
    I: Iterator<Item = FullSegment<D>>,
{
    start: TimeDelta,
    iter: I,
}

#[cfg(test)]
impl<D, I: Iterator<Item = FullSegment<D>>> FullSegmentIterator<D, I> {
    pub fn into_iter(self) -> I {
        self.iter
    }
}

#[derive(Debug)]
pub struct SegmentIterator<D, I>
where
    I: Iterator<Item = Segment<D>>,
{
    pub(crate) start: Point,
    pub(crate) iter: I,
}

impl<D, I> SegmentIterator<D, I>
where
    I: Iterator<Item = Segment<D>>,
{
    #[inline]
    pub fn annotate_with_segment_start_points(self) -> FullSegmentIterator<D, impl Iterator<Item = FullSegment<D>>> {
        FullSegmentIterator::<D, _> {
            start: self.start,
            iter: self.iter.scan(
                self.start,
                #[inline]
                |last_segment_end: &mut Point, segment: Segment<D>| {
                    assert!(*last_segment_end < segment.end_point);

                    let result = Some(FullSegment {
                        span: PointSpan::new(*last_segment_end, segment.end_point),
                        data: segment.data,
                    });

                    *last_segment_end = segment.end_point;
                    result
                },
            ),
        }
    }

    #[inline]
    pub fn shift_simple(self, t: TimeDelta) -> SegmentIterator<D, impl SI<D>> {
        SegmentIterator::<D, _> {
            start: self.start,
            iter: self.iter.map(
                #[inline]
                move |mut segment: Segment<D>| {
                    segment.end_point += t;
                    segment
                },
            ),
        }
    }
}

impl<D, I: FullSegments<D>> FullSegmentIterator<D, I> {
    #[inline]
    pub fn discard_start_times(self) -> SegmentIterator<D, impl SI<D>> {
        SegmentIterator::<D, _> {
            start: self.start,
            iter: self.iter.map(|segment: FullSegment<D>| Segment::<D> {
                end_point: segment.span.end,
                data: segment.data,
            }),
        }
    }
}

pub type OffsetSegment = Segment<OffsetInfo>;
pub type OffsetFullSegment = FullSegment<OffsetInfo>;
impl OffsetFullSegment {
    #[inline]
    pub fn exclusive_end_offset(self) -> Offset {
        self.data.exclusive_end_offset(self.span.len())
    }
}

pub type RatingSegment = Segment<RatingInfo>;
impl RatingSegment {
    #[inline]
    pub fn advance(&mut self, delta: TimeDelta) {
        self.data.advance(delta);
    }

    #[inline]
    pub fn start_rating(&self) -> Rating {
        self.data.start_rating()
    }

    #[inline]
    pub fn end_rating(&self, len: TimeDelta) -> Rating {
        self.data.end_rating(len)
    }
}

pub type DualSegment = Segment<DualInfo>;
impl DualSegment {
    #[inline]
    fn advance(&mut self, delta: TimeDelta) {
        self.data.rating_info.advance(delta);
        self.data.offset_info.advance(delta);
    }

    #[inline]
    fn as_rating_segment(&self) -> RatingSegment {
        RatingSegment {
            end_point: self.end_point,
            data: self.data.rating_info,
        }
    }

    #[inline]
    fn as_offset_segment(&self) -> OffsetSegment {
        OffsetSegment {
            end_point: self.end_point,
            data: self.data.offset_info,
        }
    }

    #[inline]
    pub fn start_rating(&self) -> Rating {
        self.data.rating_info.rating
    }

    #[inline]
    pub fn start_offset(&self) -> Offset {
        self.data.offset_info.offset
    }
}

pub type RatingFullSegment = FullSegment<RatingInfo>;
pub type DualFullSegment = FullSegment<DualInfo>;
impl DualFullSegment {
    #[inline]
    pub fn start_rating(&self) -> Rating {
        self.data.rating_info.rating
    }

    #[inline]
    pub fn end_rating(&self) -> Rating {
        Rating::add_mul(
            self.data.rating_info.rating,
            self.data.rating_info.delta,
            self.span.len() - TimeDelta::one(),
        )
    }

    #[inline]
    pub fn exclusive_end_offset(&self) -> Offset {
        self.data.offset_info.exclusive_end_offset(self.span.len())
    }

    #[inline]
    pub fn exclusive_end_rating(&self) -> Rating {
        self.data.rating_info.exclusive_end_rating(self.span.len())
    }
}

pub trait SI<D>: Iterator<Item = Segment<D>> {}
impl<T, D> SI<D> for T where T: Iterator<Item = Segment<D>> {}

pub trait RI: Iterator<Item = RatingSegment> {}
impl<T> RI for T where T: Iterator<Item = RatingSegment> {}

pub trait DI: Iterator<Item = DualSegment> {}
impl<T> DI for T where T: Iterator<Item = DualSegment> {}

pub trait FullSegments<D>: Iterator<Item = FullSegment<D>> {}
impl<T, D> FullSegments<D> for T where T: Iterator<Item = FullSegment<D>> {}

pub trait FullRatings: Iterator<Item = RatingFullSegment> {}
impl<T> FullRatings for T where T: Iterator<Item = RatingFullSegment> {}

pub trait FullDualSegments: Iterator<Item = DualFullSegment> {}
impl<T> FullDualSegments for T where T: Iterator<Item = DualFullSegment> {}

pub type DualIterator<I> = SegmentIterator<DualInfo, I>;
impl<I: DI> DualIterator<I> {
    #[inline]
    pub fn add_ratings_from(
        mut self,
        mut iter2: RatingIterator<impl RI>,
    ) -> DualFullSegmentIterator<impl FullDualSegments> {
        assert!(self.start == iter2.start);

        let start = self.start;

        let dual_seg1 = self
            .iter
            .next()
            .expect("First iterator should have at least one element");
        let dual_seg2 = iter2
            .iter
            .next()
            .expect("Second iterator should have at least one element");

        DualFullSegmentIterator::<_> {
            start,
            iter: RatingAdderIterator2::<_, _> {
                segment_start: start,
                dual_seg1,
                dual_seg2,
                input_iter1: self.iter,
                input_iter2: iter2.iter,
                finished: false,
            },
        }
    }

    /// Saves the offsets and sends the simplified ratings to `ratings`.
    #[inline]
    pub fn save_separate<R: PushIterator<Item = RatingSegment>>(
        self,
        epsilon: RatingDelta,
        ratings: R,
    ) -> (R::Output, OffsetBuffer) {
        let (ratings, buffer) = into_push_iter(
            self.iter,
            dual_push_iter(
                only_ratings_push_iter(simplifiy_ratings_push_iter(
                    self.start,
                    discard_start_times_push_iter(aggressive_simplifiy_ratings_push_iter(
                        self.start,
                        epsilon,
                        discard_start_times_push_iter(ratings),
                    )),
                )),
                only_offsets_push_iter(simplifiy_offsets_push_iter(
                    self.start,
                    discard_start_times_push_iter(collect_to_vec_push_iter()),
                )),
            ),
        );
        let start = self.start;
        (ratings, OffsetBuffer { start, buffer })
    }

    #[inline]
    pub fn simplify(mut self) -> DualFullSegmentIterator<impl FullDualSegments> {
        DualFullSegmentIterator {
            start: self.start,
            iter: DualSimplifyIterator {
                current_segment: self.iter.next().map(|seg| seg.with_start_point(self.start)),
                iter: self.iter,
            },
        }
    }
}

pub type RatingIterator<I> = SegmentIterator<RatingInfo, I>;
impl<I: RI> RatingIterator<I> {
    #[inline]
    pub fn extend_to(self, end_point: Point) -> RatingIterator<impl RI> {
        RatingIterator {
            start: self.start,
            iter: ExtendToIterator {
                input_iter: self.iter,
                data_to_extend: Some(RatingInfo {
                    rating: Rating::zero(),
                    delta: RatingDelta::zero(),
                }),
                end_point,
            },
        }
    }

    #[inline]
    pub fn add_rating(self, rating_delta: RatingDelta) -> RatingIterator<impl RI> {
        RatingIterator::<_> {
            start: self.start,
            iter: self.iter.map(move |rating_segment| RatingSegment {
                end_point: rating_segment.end_point,
                data: RatingInfo {
                    rating: rating_segment.data.rating + rating_delta,
                    delta: rating_segment.data.delta,
                },
            }),
        }
    }
}

struct ExtendToIterator<T, I>
where
    I: SI<T>,
{
    input_iter: I,
    data_to_extend: Option<T>,
    end_point: Point,
}

impl<T, I: SI<T>> Iterator for ExtendToIterator<T, I> {
    type Item = Segment<T>;

    #[inline]
    fn next(&mut self) -> Option<Segment<T>> {
        match self.input_iter.next() {
            Some(s) => {
                assert!(s.end_point <= self.end_point);
                if s.end_point == self.end_point {
                    self.data_to_extend.take();
                }
                Some(s)
            }
            None => match self.data_to_extend.take() {
                Some(s) => Some(Segment {
                    end_point: self.end_point,
                    data: s,
                }),
                None => None,
            },
        }
    }
}

#[derive(Debug)]
pub struct OffsetBuffer {
    start: Point,
    buffer: Vec<OffsetSegment>,
}

impl OffsetBuffer {
    #[inline]
    pub fn end_point(&self) -> Option<Point> {
        self.buffer.last().map(|rating_segment| rating_segment.end_point)
    }

    #[inline]
    pub fn get_offset_at(&self, t: Point) -> Offset {
        assert!(t >= self.start && t < self.end_point().unwrap());
        let idx = self.buffer.partition_point(|segment| segment.end_point <= t);
        let segment_start = if idx == 0 {
            self.start
        } else {
            self.buffer[idx - 1].end_point
        };
        self.buffer[idx].data.advanced_offset(t - segment_start)
    }
}

pub type DualFullSegmentIterator<I> = FullSegmentIterator<DualInfo, I>; // TODO: rename to DualFullIterator
impl<I: FullDualSegments> DualFullSegmentIterator<I> {
    #[inline]
    pub fn left_to_right_maximum(self) -> DualFullSegmentIterator<impl FullDualSegments> {
        DualFullSegmentIterator::<_> {
            start: self.start,
            iter: LeftToRightMaximumIterator::<_>::new(self.iter, self.start),
        }
    }
}

pub type RatingFullIterator<I> = FullSegmentIterator<RatingInfo, I>;
impl<I: FullRatings> RatingFullIterator<I> {
    #[inline]
    pub fn annotate_with_offset_info(
        self,
        offset_generate: impl Fn(/* segment_start */ Point) -> Offset,
    ) -> DualFullSegmentIterator<impl FullDualSegments> {
        DualFullSegmentIterator::<_> {
            start: self.start,
            iter: self.iter.map(
                #[inline]
                move |rating_full_segment| DualFullSegment {
                    span: rating_full_segment.span,
                    data: DualInfo {
                        rating_info: rating_full_segment.data,
                        offset_info: OffsetInfo {
                            offset: offset_generate(rating_full_segment.span.start),
                            drag: true,
                        },
                    },
                },
            ),
        }
    }
}

impl RatingFullSegment {
    #[cfg(test)]
    pub fn start_rating(self) -> Rating {
        self.data.rating
    }

    #[inline]
    pub fn end_rating(self) -> Rating {
        Rating::add_mul(self.data.rating, self.data.delta, self.span.len() - TimeDelta::one())
    }

    #[inline]
    pub fn exclusive_end_rating(&self) -> Rating {
        Rating::add_mul(self.data.rating, self.data.delta, self.span.len())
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
    fn maximum_tracks_end_rating_of_rising_segment_before_lower_plateau() {
        let buffer = RatingBuffer {
            start: TimeDelta::zero(),
            buffer: vec![seg(10, 0.0, 10.0), seg(20, 50.0, 0.0)],
        };
        let (max_rating, max_point) = buffer.maximum();
        assert_eq!(max_point, TimeDelta::from_i64(9));
        assert_eq!(max_rating, Rating::convert_from_f64(90.0));
    }

    #[test]
    fn maximum_picks_end_rating_when_rising_segment_starts_above_current_max() {
        let buffer = RatingBuffer {
            start: TimeDelta::zero(),
            buffer: vec![seg(10, 10.0, 10.0)],
        };
        let (max_rating, max_point) = buffer.maximum();
        assert_eq!(max_point, TimeDelta::from_i64(9));
        assert_eq!(max_rating, Rating::convert_from_f64(100.0));
    }

    #[test]
    fn maximum_keeps_earliest_offset_on_flat_tie() {
        let buffer = RatingBuffer {
            start: TimeDelta::zero(),
            buffer: vec![seg(10, 5.0, 0.0), seg(20, 5.0, 0.0)],
        };
        let (max_rating, max_point) = buffer.maximum();
        assert_eq!(max_point, TimeDelta::zero());
        assert_eq!(max_rating, Rating::convert_from_f64(5.0));
    }
}
