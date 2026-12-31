//! Timing-jump inspection and confidence review checks.

use subparse::timetypes::TimeSpan;

use rustcue_core::{TimeDelta as AlgTimeDelta, TimeSpan as AlgTimeSpan, get_timeline_overlap, prepare_spans};

use rustcue::{VideoFileHandler, timings_to_alg_timespans};

use crate::audio_alignment::{BoundaryMove, DIFFERENT_BOUNDARY, boundary_alternatives, review_audio};

use super::fitting::has_splits;

#[derive(Default)]
pub(super) struct TimingJumps {
    pub(super) count: usize,
    pub(super) largest_ms: i64,
    pub(super) rewind_ms: i64,
}

pub(super) fn timing_jumps(input: &[AlgTimeSpan], deltas: &[AlgTimeDelta], interval: i64) -> TimingJumps {
    if !has_splits(deltas) {
        return TimingJumps::default();
    }
    let mut starts: Vec<_> = input
        .iter()
        .zip(deltas.iter().copied())
        .map(|(span, delta)| (span.start(), span.end(), delta))
        .collect();
    starts.sort_by_key(|&(start, end, _)| (start, end));
    let mut jumps = TimingJumps::default();
    for pair in starts.windows(2) {
        let [(before, _, first), (after, _, second)] = [pair[0], pair[1]];
        let change_ms = (second - first).as_i64().abs() * interval;
        if change_ms > 0 {
            jumps.rewind_ms = jumps
                .rewind_ms
                .max(((before + first) - (after + second)).as_i64() * interval);
        }
        if change_ms >= 500 {
            jumps.count += 1;
            jumps.largest_ms = jumps.largest_ms.max(change_ms);
        }
    }
    jumps
}

/// Where the correction changes noticeably, as positions in the corrected file. Audio cannot
/// place a cut to the exact cue, so the user is asked to look; this is not a low-confidence result.
pub(super) fn jump_warnings(input_starts: &[i64], offsets_ms: &[i64], corrected_starts: &[i64]) -> Vec<String> {
    const MIN_JUMP_MS: i64 = 500;
    let mut order: Vec<_> = (0..offsets_ms.len()).collect();
    order.sort_by_key(|&index| input_starts[index]);
    order
        .windows(2)
        .filter(|pair| (offsets_ms[pair[1]] - offsets_ms[pair[0]]).abs() >= MIN_JUMP_MS)
        .map(|pair| {
            let seconds = corrected_starts[pair[1]].max(0) / 1000;
            format!(
                "timing changes at {:02}:{:02}:{:02}; check nearby cues",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        })
        .collect()
}

pub(super) fn alignment_review(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    deltas: &[AlgTimeDelta],
    interval: i64,
) -> Option<&'static str> {
    let shifted: Vec<_> = input.iter().zip(deltas).map(|(&span, &delta)| span + delta).collect();
    // A small lead-in can be normal. A cue far before the start of the reference is
    // stronger evidence of a bad fit, even when repeated speech makes overlap look good.
    if shifted.iter().any(|span| span.start().as_i64() * interval < -1000) {
        return Some("the fit moves cues more than one second before the start of the reference");
    }
    let duration = get_timeline_overlap(&shifted, &shifted).as_i64();
    let overlap = get_timeline_overlap(reference, &shifted).as_i64();
    if 2 * overlap < duration {
        return Some("less than half of the matched cue time overlaps the reference");
    }
    let last_reference = reference.iter().map(|span| span.end()).max()?;
    let last_cue = shifted.iter().map(|span| span.start()).max()?;
    if (last_cue - last_reference).as_i64() * interval >= 5000 {
        return Some("the last cues extend beyond the detected speech or reference cues");
    }
    let jumps = timing_jumps(input, deltas, interval);
    if jumps.rewind_ms > 0 {
        return Some("timing jumps put cues out of order");
    }
    if jumps.largest_ms >= 10_000 || jumps.count >= 4 {
        return Some("the proposed timing has large or frequent jumps");
    }
    None
}

/// A corrected-file gap of at least three seconds that sits over reference speech is a
/// hole the alignment did not explain: the timeline has a cut or the file is wrong. A
/// gap the reference is also silent over is normal (scene breaks, pauses between lines).
/// Judge it on all lines of the file, so ignored lines (lyrics, sound descriptions) do
/// not fake a hole between matched cues.
pub(super) fn leaves_gap_over_reference_speech(
    reference: &[AlgTimeSpan],
    spans: &[AlgTimeSpan],
    deltas: &[AlgTimeDelta],
    interval: i64,
) -> bool {
    const GAP_FLOOR_MS: i64 = 3000;
    let reference = prepare_spans(reference);
    let corrected: Vec<_> = spans
        .iter()
        .copied()
        .zip(deltas.iter().copied())
        .map(|(span, delta)| span + delta)
        .collect();
    let ordered = prepare_spans(&corrected);
    let mut remaining = reference.as_slice();
    ordered.windows(2).any(|pair| {
        let gap_start = pair[0].end();
        let gap_end = pair[1].start();
        if (gap_end - gap_start).as_i64() * interval < GAP_FLOOR_MS {
            return false;
        }
        let gap = AlgTimeSpan::new(gap_start, gap_end);
        // Gaps are disjoint and chronological. Keep a span that can still reach a later gap.
        while remaining.first().is_some_and(|span| span.end() <= gap_start) {
            remaining = &remaining[1..];
        }
        let covered_ms: i64 = remaining
            .iter()
            .take_while(|span| span.start() < gap_end)
            .map(|span| span.get_overlapping_length(gap).as_i64() * interval)
            .sum();
        covered_ms > GAP_FLOOR_MS
    })
}

pub(super) struct AudioReview {
    /// Why the fit needs a review, if it does.
    pub reason: Option<&'static str>,
    /// Cues that could belong on the other side of a timing jump.
    pub disputed: Vec<String>,
}

pub(super) fn verify_audio_timing(
    audio: &VideoFileHandler,
    reference_speech: &[TimeSpan],
    input: &[TimeSpan],
    proposed: &[TimeSpan],
    matched: &[bool],
    offsets_ms: &[i64],
) -> AudioReview {
    let refuse = |reason| AudioReview {
        reason: Some(reason),
        disputed: Vec::new(),
    };
    if proposed.iter().any(|span| span.start.msecs() < -1000) {
        return refuse("the fit moves cues more than one second before the start of the reference");
    }
    if let Some(end) = audio.audio_end()
        && proposed.iter().any(|span| (span.end - end).msecs() > 1000)
    {
        return refuse("the corrected cues extend beyond the audio");
    }
    let mut ordered: Vec<_> = proposed
        .iter()
        .enumerate()
        .filter(|&(index, span)| matched[index] && span.start < span.end)
        .collect();
    ordered.sort_by_key(|&(index, _)| (input[index].start, input[index].end));
    // Preserve the warning for a subtitle tail with no detected speech, even if the
    // rest of the fit has enough supported cues to pass the independent audio check.
    if let Some(end) = reference_speech.iter().map(|span| span.end).max()
        && ordered.iter().any(|&(_, span)| (span.start - end).msecs() >= 5000)
    {
        return refuse("the last cues extend beyond the detected speech or reference cues");
    }
    let cues: Vec<_> = ordered
        .into_iter()
        .map(|(index, span)| {
            (
                AlgTimeSpan::new(span.start.msecs().into(), span.end.msecs().into()),
                AlgTimeDelta::from_i64(offsets_ms[index]),
            )
        })
        .collect();
    if has_scattered_jumps(&cues) {
        return refuse("the proposed timing jumps every few cues");
    }
    let speech = [reference_speech, audio.timespans()].map(|spans| timings_to_alg_timespans(spans, 1));
    let alternatives = boundary_alternatives([&speech[0], &speech[1]], &cues);
    let reason = review_audio(&speech[1], &cues)
        .or_else(|| prefers_another_boundary(&alternatives).then_some(DIFFERENT_BOUNDARY));
    AudioReview {
        reason,
        disputed: dispute_warnings(&cues, &alternatives, reason == Some(DIFFERENT_BOUNDARY)),
    }
}

/// Cuts and ad breaks leave long stretches with one offset. With little dialogue under music and
/// effects, the fit can instead move every few cues to whatever sound is near.
fn has_scattered_jumps(cues: &[(AlgTimeSpan, AlgTimeDelta)]) -> bool {
    const MIN_JUMP_MS: i64 = 500;
    const MIN_JUMPS: usize = 4;
    const MIN_BLOCK_CUES: usize = 3;
    let blocks: Vec<_> = cues
        .chunk_by(|before, after| (after.1 - before.1).as_i64().abs() < MIN_JUMP_MS)
        .map(<[_]>::len)
        .collect();
    blocks.len() > MIN_JUMPS
        && blocks[1..blocks.len() - 1]
            .iter()
            .any(|&length| length < MIN_BLOCK_CUES)
}

/// Both detectors together support other cues around a jump better than the proposed ones.
fn prefers_another_boundary(alternatives: &[BoundaryMove]) -> bool {
    alternatives.iter().any(|other| other.gain > 0.0)
}

/// Names both placements of the cues at a jump unless the audio clearly rules the other one out.
/// A refusal over a boundary always names the most likely one.
fn dispute_warnings(cues: &[(AlgTimeSpan, AlgTimeDelta)], alternatives: &[BoundaryMove], refused: bool) -> Vec<String> {
    // On the tuning recordings this names 95% of the misplaced cuts and half of the right ones,
    // see docs/accuracy.md. Every jump already has a warning, so this only adds where to look.
    const RULED_OUT_GAIN: f64 = -0.5;
    let best = alternatives
        .iter()
        .map(|other| other.gain)
        .fold(f64::NEG_INFINITY, f64::max);
    alternatives
        .iter()
        .filter(|other| other.gain > RULED_OUT_GAIN || (refused && other.gain >= best))
        .map(|other| {
            let start = cues[other.cues.start].0.start();
            let subject = match other.cues.len() {
                1 => "the cue".to_string(),
                count => format!("the {count} cues starting"),
            };
            format!(
                "uncertain cut: {subject} at {} could belong at {} instead; check both places",
                timestamp(start.as_i64()),
                timestamp((start + other.shift).as_i64())
            )
        })
        .collect()
}

fn timestamp(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcue_core::TimePoint as AlgTimePoint;

    #[test]
    fn looks_for_cues_that_would_be_clamped_well_before_zero() {
        let span = |a, b| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let reference = [span(0_i64, 6000_i64)];
        let input = [span(100, 3200), span(3100, 4000), span(5500, 6500)];

        assert!(alignment_review(&reference, &input, &[AlgTimeDelta::from_i64(-1500); 3], 1).is_some());
        assert!(alignment_review(&reference, &input, &[AlgTimeDelta::from_i64(-500); 3], 1).is_none());
    }
    #[test]
    fn flags_sub_500ms_split_that_reorders_cues() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let reference = [span(0, 5000)];
        let input = [span(1000, 1150), span(1200, 2200)];
        let deltas = [AlgTimeDelta::zero(), AlgTimeDelta::from_i64(-400)];
        assert_eq!(timing_jumps(&input, &deltas, 1).rewind_ms, 200);
        assert!(alignment_review(&reference, &input, &deltas, 1).is_some());

        let unsplit = [AlgTimeDelta::zero(), AlgTimeDelta::zero()];
        assert_eq!(timing_jumps(&input, &unsplit, 1).rewind_ms, 0);
    }

    #[test]
    fn timing_jumps_is_deterministic_when_cues_share_a_start_time() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let input_a = [span(1000, 2000), span(1000, 3000)];
        let deltas_a = [AlgTimeDelta::from_i64(600), AlgTimeDelta::zero()];
        let input_b = [input_a[1], input_a[0]];
        let deltas_b = [deltas_a[1], deltas_a[0]];

        let ja = timing_jumps(&input_a, &deltas_a, 1);
        let jb = timing_jumps(&input_b, &deltas_b, 1);
        assert_eq!(
            (ja.count, ja.largest_ms, ja.rewind_ms),
            (jb.count, jb.largest_ms, jb.rewind_ms)
        );
        assert_eq!(ja.rewind_ms, 600);
    }

    #[test]
    fn reports_only_noticeable_jumps_in_timeline_order() {
        // Cues 0 and 2 precede cue 1 in time, although the file lists cue 1 between them.
        let input_starts = [1000, 60_000, 2000, 70_000];
        let offsets = [0, 5000, 100, 5000];
        let corrected_starts = [1000, 65_000, 2100, 75_000];
        assert_eq!(
            jump_warnings(&input_starts, &offsets, &corrected_starts),
            ["timing changes at 00:01:05; check nearby cues"]
        );
    }

    #[test]
    fn overlapping_corrected_cues_do_not_create_a_false_gap() {
        let span = |a, b| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let input = [span(0, 10000), span(1000, 2000), span(7000, 8000)];
        assert!(!leaves_gap_over_reference_speech(
            &input,
            &input,
            &[AlgTimeDelta::zero(); 3],
            1
        ));
    }

    #[test]
    fn flags_a_corrected_file_gap_left_over_reference_speech() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let delta = |v: i64| AlgTimeDelta::from_i64(v);
        // Continuous reference speech and a 4 s hole in the file, left by a constant shift.
        let reference = [span(0, 10000)];
        let input = [span(0, 1000), span(5000, 6000)];
        let constant = [delta(0), delta(0)];
        assert!(leaves_gap_over_reference_speech(&reference, &input, &constant, 1));
        // The same hole over reference silence is a normal pause.
        let silent_reference = [span(0, 1000), span(9000, 10000)];
        assert!(!leaves_gap_over_reference_speech(
            &silent_reference,
            &input,
            &constant,
            1
        ));
        // A fit that closes the hole leaves nothing to flag, even over speech.
        let closed = [delta(0), delta(-4000)];
        assert!(!leaves_gap_over_reference_speech(&reference, &input, &closed, 1));
        // A gap below the floor is not evidence of anything.
        let small_gap = [span(0, 1000), span(3500, 4500)];
        assert!(!leaves_gap_over_reference_speech(&reference, &small_gap, &constant, 1));
    }

    #[test]
    fn gap_review_sorts_cues_into_timeline_order() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let delta = AlgTimeDelta::from_i64;
        let reference = [span(0, 12_000)];

        // Dense cues listed out of order have no real gap over speech.
        let dense_unsorted = [
            span(0, 1000),
            span(10_000, 11_000),
            span(2000, 3000),
            span(4000, 5000),
            span(6000, 7000),
            span(8000, 9000),
        ];
        assert!(!leaves_gap_over_reference_speech(
            &reference,
            &dense_unsorted,
            &[delta(0); 6],
            1
        ));

        // A 4s chronological gap is still caught when the cues are reversed in file order.
        let reversed_gap = [span(5000, 6000), span(0, 1000)];
        assert!(leaves_gap_over_reference_speech(
            &reference,
            &reversed_gap,
            &[delta(0); 2],
            1
        ));
    }

    #[test]
    fn gap_review_does_not_double_count_overlapping_reference_spans() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let delta = AlgTimeDelta::from_i64;
        // Two overlapping 2s spans cover only 2.5s in total (below the 3s floor).
        let overlapping_reference = [span(1000, 3000), span(1500, 3500)];
        let input = [span(0, 1000), span(5000, 6000)];
        assert!(!leaves_gap_over_reference_speech(
            &overlapping_reference,
            &input,
            &[delta(0); 2],
            1
        ));
    }

    #[test]
    fn gap_review_matches_full_scan_with_shifted_and_overlapping_cues() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(a.into(), b.into());
        let mut seed = 17u64;
        let mut next = |max| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 32) as i64) % max
        };
        for interval in [1, 2, 7, 60] {
            for _ in 0..128 {
                let reference: Vec<_> = (0..20)
                    .map(|_| {
                        let start = next(40_000) - 5000;
                        span(start, start + next(2000))
                    })
                    .collect();
                let input: Vec<_> = (0..12)
                    .map(|_| {
                        let start = next(40_000) - 5000;
                        span(start, start + next(1000))
                    })
                    .collect();
                let deltas: Vec<_> = (0..input.len())
                    .map(|_| AlgTimeDelta::from_i64(next(2000) - 1000))
                    .collect();
                let shifted: Vec<_> = input.iter().zip(&deltas).map(|(&cue, &offset)| cue + offset).collect();
                let prepared = prepare_spans(&reference);
                let expected = prepare_spans(&shifted).windows(2).any(|pair| {
                    let gap = AlgTimeSpan::new(pair[0].end(), pair[1].start());
                    gap.len().as_i64() * interval >= 3000
                        && prepared
                            .iter()
                            .map(|cue| cue.get_overlapping_length(gap).as_i64() * interval)
                            .sum::<i64>()
                            > 3000
                });
                assert_eq!(
                    leaves_gap_over_reference_speech(&reference, &input, &deltas, interval),
                    expected
                );
            }
        }
    }

    #[test]
    fn only_jumps_every_few_cues_count_as_scattered() {
        let cues = |blocks: &[(usize, i64)]| -> Vec<_> {
            let offsets = blocks.iter().flat_map(|&(length, offset)| vec![offset; length]);
            offsets
                .enumerate()
                .map(|(index, offset)| {
                    let start = index as i64 * 5000 + offset;
                    (
                        AlgTimeSpan::new(start.into(), (start + 1000).into()),
                        AlgTimeDelta::from_i64(offset),
                    )
                })
                .collect()
        };
        let scattered = [(2, 0), (3, 9000), (2, 20_000), (1, 25_000), (5, 31_000)];
        assert!(has_scattered_jumps(&cues(&scattered)));
        // A recording with several ad breaks, the last just before the end.
        let ad_breaks = [(9, 0), (12, 30_000), (8, 61_000), (15, 90_000), (1, 120_000)];
        assert!(!has_scattered_jumps(&cues(&ad_breaks)));
        assert!(!has_scattered_jumps(&cues(&scattered[..4])));
        let small_steps = scattered.map(|(length, offset)| (length, offset / 100));
        assert!(!has_scattered_jumps(&cues(&small_steps)));
    }

    #[test]
    fn a_disputed_cut_names_both_placements() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(a.into(), b.into());
        let (zero, later) = (AlgTimeDelta::zero(), AlgTimeDelta::from_i64(6000));
        let speech = [
            span(1000, 2000),
            span(4000, 5000),
            span(9000, 12_000),
            span(15_000, 16_000),
        ];
        let misplaced = [(speech[0], zero), (span(10_000, 11_000), later), (speech[3], later)];
        let alternatives = boundary_alternatives([&speech, &speech], &misplaced);
        assert!(prefers_another_boundary(&alternatives));
        assert_eq!(
            dispute_warnings(&misplaced, &alternatives, false),
            ["uncertain cut: the cue at 00:00:10.000 could belong at 00:00:04.000 instead; check both places"]
        );

        let right = [(speech[0], zero), (speech[1], zero), (speech[3], later)];
        let speech = right.map(|(cue, _)| cue);
        let alternatives = boundary_alternatives([&speech, &speech], &right);
        assert!(!prefers_another_boundary(&alternatives));
        assert!(dispute_warnings(&right, &alternatives, false).is_empty());
        // The independent check can still refuse, and then the user needs a place to look.
        assert_eq!(dispute_warnings(&right, &alternatives, true).len(), 1);
    }
}
