//! Combining rating curves: the running maximum of one curve, the maximum of two and their sum.

use super::*;

pub(super) struct LeftToRightMaximumIterator<I>
where
    I: FullDualSegments,
{
    input_iter: I,

    current_best_rating: Rating,

    /// The start timepoint of the offset, which has the maximum rating
    current_best_timepoint: Point,

    pending_input: Option<DualFullSegment>,
    stored_segment: Option<DualFullSegment>,
}

impl<I: FullDualSegments> LeftToRightMaximumIterator<I> {
    #[inline]
    pub(super) fn new(i: I, start: Point) -> LeftToRightMaximumIterator<I> {
        LeftToRightMaximumIterator::<I> {
            input_iter: i,
            current_best_rating: Rating::zero(),
            current_best_timepoint: start,
            pending_input: None,
            stored_segment: None,
        }
    }

    #[inline]
    fn constant_dual_info(&self) -> DualInfo {
        DualInfo {
            rating_info: RatingInfo::constant(self.current_best_rating),
            offset_info: OffsetInfo::constant(self.current_best_timepoint),
        }
    }

    #[inline]
    fn constant_segment(&self, span: PointSpan) -> DualFullSegment {
        DualFullSegment {
            span,
            data: self.constant_dual_info(),
        }
    }
}

impl<I: FullDualSegments> Iterator for LeftToRightMaximumIterator<I> {
    type Item = DualFullSegment;

    #[inline] // XXX: is this really faster?
    fn next(&mut self) -> Option<DualFullSegment> {
        // TODO: rewrite when changing to 2018 edition
        if let Some(stored_segment) = self.stored_segment.take() {
            return Some(stored_segment);
        }

        let segment = self.pending_input.take().or_else(|| self.input_iter.next())?;

        let segment_start_rating = segment.start_rating();
        let segment_end_rating = segment.end_rating();

        if segment_start_rating <= self.current_best_rating && segment_end_rating <= self.current_best_rating {
            // A linear segment whose endpoints are dominated cannot improve the prefix.
            // Consecutive dominated segments have the same rating and predecessor, so
            // they would be merged by the simplifier before entering the envelope.
            let mut extent = segment.span;
            for next in self.input_iter.by_ref() {
                if next.start_rating() > self.current_best_rating || next.end_rating() > self.current_best_rating {
                    self.pending_input = Some(next);
                    break;
                }
                extent.end = next.span.end;
            }
            Some(self.constant_segment(extent))
        } else if segment_start_rating >= self.current_best_rating {
            if segment_start_rating >= segment_end_rating {
                self.current_best_rating = segment_start_rating;
                self.current_best_timepoint = segment.data.offset_info.offset;

                Some(self.constant_segment(segment.span))
            } else {
                self.current_best_rating = segment_end_rating;
                self.current_best_timepoint = segment.data.offset_info.end_offset(segment.span.len());

                Some(segment)
            }
        } else {
            /* implicit:
                segment_start_rating < self.current_best_rating &&
                (
                    segment_start_rating > self.current_best_rating ||
                    segment_end_rating > self.current_best_rating
                )

                which is equivalent to

                segment_start_rating < self.current_best_rating &&
                    segment_end_rating > self.current_best_rating
            */

            assert!(segment_start_rating < self.current_best_rating);
            assert!(segment_end_rating > self.current_best_rating);

            let switch_i64 = RatingDelta::div_by_delta_to_i64(
                self.current_best_rating - segment_start_rating,
                segment.data.rating_info.delta,
            ) + 1;
            assert!(0 < switch_i64);
            assert!(switch_i64 < segment.span.len().as_i64());

            let switch_timedelta = TimeDelta::from_i64(switch_i64);

            let segment1 = DualFullSegment {
                span: PointSpan::new(segment.span.start, segment.span.start + switch_timedelta),
                data: self.constant_dual_info(),
            };

            self.current_best_rating = segment_end_rating;
            self.current_best_timepoint = segment.data.offset_info.end_offset(segment.span.len());

            let segment2 = DualFullSegment {
                span: PointSpan::new(segment.span.start + switch_timedelta, segment.span.end),
                data: segment.data.advanced(switch_timedelta),
            };

            self.stored_segment = Some(segment2);
            Some(segment1)
        }
    }
}

pub(super) struct CombinedMaximumDualIterator<I1, I2>
where
    I1: DI,
    I2: DI,
{
    stored_segment: Option<DualFullSegment>,
    segment_start: Point,
    dual_seg1: DualSegment,
    dual_seg2: DualSegment,
    input_iter1: I1,
    input_iter2: I2,
    finished: bool,
}

impl<I1: DI, I2: DI> CombinedMaximumDualIterator<I1, I2> {
    #[inline]
    fn generate_maximum_segments(&mut self, len: TimeDelta, segment_end: Point) -> DualFullSegment {
        let start_rating1 = self.dual_seg1.data.rating_info.rating;
        let start_rating2 = self.dual_seg2.data.rating_info.rating;
        let end_rating1 = self.dual_seg1.data.rating_info.end_rating(len);
        let end_rating2 = self.dual_seg2.data.rating_info.end_rating(len);

        let delta1 = self.dual_seg1.data.rating_info.delta;
        let delta2 = self.dual_seg2.data.rating_info.delta;

        if start_rating1 >= start_rating2 && end_rating1 >= end_rating2 {
            // first segment is better

            DualFullSegment {
                span: PointSpan::new(self.segment_start, segment_end),
                data: self.dual_seg1.data,
            }
        } else if start_rating1 <= start_rating2 && end_rating1 <= end_rating2 {
            // second segment is better

            DualFullSegment {
                span: PointSpan::new(self.segment_start, segment_end),
                data: self.dual_seg2.data,
            }
        } else {
            // segments switch somewhere in this segment

            // spoint is the first offset where the second better segment is better
            let spoint = Self::get_switch_point(start_rating1, start_rating2, delta1, delta2);
            assert!(0 < spoint);
            assert!(spoint < len.as_i64());

            let spoint_delta = TimeDelta::from_i64(spoint);

            let segment1;
            let segment2;

            if start_rating1 > start_rating2 && end_rating1 < end_rating2 {
                // first segment starts above second segment

                segment1 = DualFullSegment {
                    span: PointSpan::new(self.segment_start, self.segment_start + spoint_delta),
                    data: self.dual_seg1.data,
                };
                segment2 = DualFullSegment {
                    span: PointSpan::new(self.segment_start + spoint_delta, segment_end),
                    data: self.dual_seg2.data.advanced(spoint_delta),
                };
            } else {
                // second segment starts above first segment

                segment1 = DualFullSegment {
                    span: PointSpan::new(self.segment_start, self.segment_start + spoint_delta),
                    data: self.dual_seg2.data,
                };
                segment2 = DualFullSegment {
                    span: PointSpan::new(self.segment_start + spoint_delta, segment_end),
                    data: self.dual_seg1.data.advanced(spoint_delta),
                }
            }

            self.stored_segment = Some(segment2);

            segment1
        }
    }

    #[inline]
    fn get_switch_point(start_rating1: Rating, start_rating2: Rating, delta1: RatingDelta, delta2: RatingDelta) -> i64 {
        // start_rating1 + delta1 * x = start_rating2 + delta2 * x
        // delta1 * x - delta2 * x = start_rating2 - start_rating1
        // (delta1 - delta2) * x = start_rating2 - start_rating1
        //
        // solving for x:
        //
        // x = (start_rating2 - start_rating1) / (delta1 - delta2)
        RatingDelta::div_by_delta_to_i64(start_rating2 - start_rating1, delta1 - delta2) + 1
    }
}

impl<I1: DI, I2: DI> Iterator for CombinedMaximumDualIterator<I1, I2> {
    type Item = DualFullSegment;

    #[inline]
    fn next(&mut self) -> Option<DualFullSegment> {
        if let Some(stored_segment) = self.stored_segment.take() {
            return Some(stored_segment);
        }

        if self.finished {
            return None;
        }

        assert!(self.segment_start < self.dual_seg1.end_point);
        assert!(self.segment_start < self.dual_seg2.end_point);

        let len;
        let result: DualFullSegment;

        if self.dual_seg1.end_point < self.dual_seg2.end_point {
            len = self.dual_seg1.end_point - self.segment_start;

            result = self.generate_maximum_segments(len, self.dual_seg1.end_point);

            self.segment_start = self.dual_seg1.end_point;

            self.dual_seg1 = self
                .input_iter1
                .next()
                .expect("CombinedMaximumDualIterator: First iterator ended before second");
            self.dual_seg2.advance(len);
        } else if self.dual_seg2.end_point < self.dual_seg1.end_point {
            len = self.dual_seg2.end_point - self.segment_start;

            result = self.generate_maximum_segments(len, self.dual_seg2.end_point);

            self.segment_start = self.dual_seg2.end_point;

            self.dual_seg1.advance(len);
            self.dual_seg2 = self
                .input_iter2
                .next()
                .expect("CombinedMaximumDualIterator: Second iterator ended before first");
        } else {
            match (self.input_iter1.next(), self.input_iter2.next()) {
                (Some(dual_seg1), Some(dual_seg2)) => {
                    len = self.dual_seg1.end_point - self.segment_start;

                    result = self.generate_maximum_segments(len, self.dual_seg1.end_point);

                    self.segment_start = self.dual_seg1.end_point;

                    self.dual_seg1 = dual_seg1;
                    self.dual_seg2 = dual_seg2;
                }
                (Some(_), None) => panic!("CombinedMaximumDualIterator: Second iterator ended before first"),
                (None, Some(_)) => panic!("CombinedMaximumDualIterator: First iterator ended before second"),
                (None, None) => {
                    len = self.dual_seg1.end_point - self.segment_start;

                    result = self.generate_maximum_segments(len, self.dual_seg1.end_point);

                    self.finished = true;
                }
            }
        }

        Some(result)
    }
}

#[inline]
pub fn combined_maximum_of_dual_iterators<I1: DI, I2: DI>(
    mut iter1: DualIterator<I1>,
    mut iter2: DualIterator<I2>,
) -> DualFullSegmentIterator<impl FullDualSegments> {
    assert!(iter1.start == iter2.start);
    let start = iter1.start;

    let dual_seg1 = iter1
        .iter
        .next()
        .expect("First iterator should have at least one element");
    let dual_seg2 = iter2
        .iter
        .next()
        .expect("Second iterator should have at least one element");

    DualFullSegmentIterator::<_> {
        start,
        iter: CombinedMaximumDualIterator::<_, _> {
            stored_segment: None,
            segment_start: start,
            dual_seg1,
            dual_seg2,
            input_iter1: iter1.iter,
            input_iter2: iter2.iter,
            finished: false,
        },
    }
}

pub(super) struct RatingAdderIterator2<I1, I2>
where
    I1: DI,
    I2: RI,
{
    pub(super) segment_start: Point,
    pub(super) dual_seg1: DualSegment,
    pub(super) dual_seg2: RatingSegment,
    pub(super) input_iter1: I1,
    pub(super) input_iter2: I2,
    pub(super) finished: bool,
}

impl<I1: DI, I2: RI> RatingAdderIterator2<I1, I2> {
    #[inline]
    fn generate_segment(&mut self, segment_end: Point) -> DualFullSegment {
        let start_rating1 = self.dual_seg1.data.rating_info.rating;
        let start_rating2 = self.dual_seg2.data.rating;

        let delta1 = self.dual_seg1.data.rating_info.delta;
        let delta2 = self.dual_seg2.data.delta;

        DualFullSegment {
            span: PointSpan::new(self.segment_start, segment_end),
            data: DualInfo {
                rating_info: RatingInfo {
                    rating: start_rating1 + start_rating2,
                    delta: delta1 + delta2,
                },
                offset_info: self.dual_seg1.data.offset_info,
            },
        }
    }
}

impl<I1: DI, I2: RI> Iterator for RatingAdderIterator2<I1, I2> {
    type Item = DualFullSegment;

    #[inline]
    fn next(&mut self) -> Option<DualFullSegment> {
        if self.finished {
            return None;
        }

        let len;
        let result: DualFullSegment;

        if self.dual_seg1.end_point < self.dual_seg2.end_point {
            len = self.dual_seg1.end_point - self.segment_start;

            result = self.generate_segment(self.dual_seg1.end_point);

            self.segment_start = self.dual_seg1.end_point;

            self.dual_seg1 = self
                .input_iter1
                .next()
                .expect("RatingAdderIterator: First iterator ended before second");
            self.dual_seg2.advance(len);
        } else if self.dual_seg2.end_point < self.dual_seg1.end_point {
            len = self.dual_seg2.end_point - self.segment_start;

            result = self.generate_segment(self.dual_seg2.end_point);

            self.segment_start = self.dual_seg2.end_point;

            self.dual_seg1.advance(len);
            self.dual_seg2 = self
                .input_iter2
                .next()
                .expect("RatingAdderIterator: Second iterator ended before first");
        } else {
            // self.dual_seg2.end_point === self.dual_seg1.end_point

            match (self.input_iter1.next(), self.input_iter2.next()) {
                (Some(dual_seg1), Some(dual_seg2)) => {
                    result = self.generate_segment(self.dual_seg1.end_point);

                    self.segment_start = self.dual_seg1.end_point;

                    self.dual_seg1 = dual_seg1;
                    self.dual_seg2 = dual_seg2;
                }
                (Some(new_dual_seg1), None) => {
                    panic!(
                        "RatingAdderIterator: Second iterator ended before first {}",
                        new_dual_seg1.end_point
                    );
                }
                (None, Some(new_dual_seg2)) => {
                    panic!(
                        "RatingAdderIterator: First iterator ended before second {}",
                        new_dual_seg2.end_point
                    );
                }
                (None, None) => {
                    result = self.generate_segment(self.dual_seg1.end_point);

                    self.finished = true;
                }
            }
        }

        Some(result)
    }
}
