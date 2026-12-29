use crate::{Aligner, NoProgressHandler, TimeDelta, TimeSpan, align, overlap_scoring, prepare_time_spans};
use std::fmt::Write;

fn span(start: i64, end: i64) -> TimeSpan {
    TimeSpan::new(start.into(), end.into())
}

fn random(state: &mut u64, bound: u64) -> i64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state % bound) as i64
}

fn spans(state: &mut u64, origin: i64, scale: i64) -> Vec<TimeSpan> {
    let mut spans: Vec<_> = (0..random(state, 14))
        .map(|i| {
            let start = origin + (i * 4 + random(state, 8)) * scale;
            span(start, start + random(state, 9) * scale.min(19))
        })
        .collect();
    for i in (1..spans.len()).rev() {
        spans.swap(i, random(state, (i + 1) as u64) as usize);
    }
    spans
}

#[test]
fn exact_alignment_matches_original() {
    let mut state = 0x5899_a643_34b7_8ef2;
    let mut cases = vec![
        (vec![span(0, 8), span(16, 24)], vec![span(-8, 0)]),
        (vec![span(0, 8)], vec![span(0, 0), span(8, 16)]),
        (vec![span(0, 8)], vec![span(0, 0), span(8, 8)]),
        (vec![span(-524_288, 0)], vec![span(-3, 3), span(262_141, 262_147)]),
        (vec![span(0, 1_i64 << 32)], vec![span(0, 1)]),
    ];
    // Vary offset width independently from the absolute timestamp and the duration.
    for i in 0..1536 {
        let (ref_origin, input_origin, scale) = match i % 6 {
            0 => (0, -30, 1),
            1 => (-300, 300, 3),
            2 => (0, -10, 17),
            3 => (0, -123, 8200),
            4 => (i64::MAX - 10_000, i64::MAX - 10_000 - (1 << 60), 3),
            _ => (i64::MIN + 10_000, i64::MIN + 10_000 + (1 << 60), 3),
        };
        cases.push((
            spans(&mut state, ref_origin, scale),
            spans(&mut state, input_origin, scale),
        ));
    }

    let mut transcript = String::new();
    for (i, (reference, input)) in cases.iter().enumerate() {
        let scorer = match i % 4 {
            0 => crate::standard_scoring,
            1 => overlap_scoring,
            2 => |_, _| 0.0,
            // Deliberately asymmetric, so exchanging duration arguments is observable.
            _ => |a: TimeDelta, b: TimeDelta| if a < b { 0.5 } else { 0.25 },
        };
        let (r, _) = prepare_time_spans(reference);
        let (s, _) = prepare_time_spans(input);
        if !r.is_empty() && !s.is_empty() {
            let (offset, rating) = Aligner::align_constant_delta_merge_sort(&r, &s, scorer);
            writeln!(transcript, "{i} merge {} {rating}", offset.as_i64()).unwrap();
            let (lo, hi) = Aligner::get_offsets_bounds(&r, &s);
            if (hi - lo).as_i64() <= 1_000_000 && hi.as_i64() < i64::MAX - 1 {
                let (offset, rating) = Aligner::align_constant_delta_bucket_sort(&r, &s, scorer);
                writeln!(transcript, "{i} bucket {} {rating}", offset.as_i64()).unwrap();
            }
            for (penalty, epsilon) in [(0, None), (1, Some(0.0)), (1 << 24, Some(1.0)), (1 << 30, Some(3.0))] {
                let (offsets, rating) = Aligner::align_with_splits(&r, &s, penalty, epsilon, scorer, NoProgressHandler);
                writeln!(transcript, "{i} split {rating} {offsets:?}").unwrap();
            }
        }
        let (offsets, score) = align(reference, input, 7.0, Some(1.0), scorer, NoProgressHandler);
        writeln!(transcript, "{i} mapped {:016x} {offsets:?}", score.to_bits()).unwrap();
    }
    // Optionally dump every result so two builds can be compared byte for byte.
    if let Some(path) = std::env::var_os("RUSTCUE_ALIGNMENT_TRANSCRIPT") {
        std::fs::write(path, &transcript).unwrap();
    }
    let fingerprint = transcript.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |acc, byte| {
        (acc ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    // Recorded before changing either alignment kernel or span preparation.
    assert_eq!(fingerprint, 0x42e4_7b9b_8379_6d78);
}
