use crate::{
    Aligner, NoProgressHandler, ProgressHandler, SplitFit, TimeDelta, TimeSpan, align, align_with_threads,
    overlap_scoring, pipeline, prepare_spans, prepare_time_spans,
};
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
fn fps_candidate_scores_match_sorted_event_sweep() {
    let mut state = 0x1a40_9a6c_5a37_be41;
    let ratios = [1.0, 24.0 / 25.0, 25.0 / 24.0, 1.001, 1.0 / 1.001];
    for case in 0..160 {
        let scale = [1, 3, 47, 4096, 65536][case % 5];
        // Include collisions, merged cues and signed times on either side of a bucket window.
        let mut reference = spans(&mut state, -3 * scale, scale);
        if case % 4 == 0 {
            // Enough events to exercise packing as well as the small sorted sweep.
            reference.extend((0..32).map(|i| {
                let start = (100 + 4 * i) * scale;
                span(start, start + random(&mut state, 4) + 1)
            }));
        }
        let input = if case % 2 == 0 {
            reference.iter().map(|cue| *cue + TimeDelta::from_i64(19)).collect()
        } else {
            spans(&mut state, 2 * scale, scale)
        };
        for width in [None, Some(8)] {
            let prepare = |cues: &[TimeSpan], ratio| {
                let scaled: Vec<_> = cues
                    .iter()
                    .map(|cue| {
                        let cue = cue.scaled(ratio);
                        width.map_or(cue, |width| {
                            TimeSpan::new(cue.start(), cue.start() + TimeDelta::from_i64(width))
                        })
                    })
                    .collect();
                prepare_spans(&scaled)
            };
            let reference = prepare(&reference, 1.0);
            for ratio in ratios {
                let input = prepare(&input, ratio);
                if reference.is_empty() || input.is_empty() {
                    continue;
                }
                let expected = Aligner::align_constant_delta_merge_sort(&reference, &input, overlap_scoring);
                let actual = Aligner::align_constant_delta(&reference, &input, overlap_scoring);
                assert_eq!(actual, expected, "case {case}, width {width:?}, ratio {ratio}");
                let (lo, hi) = Aligner::get_offsets_bounds(&reference, &input);
                if (hi - lo).as_i64() <= 400_000 {
                    let dense = Aligner::align_constant_delta_bucket_sort(&reference, &input, overlap_scoring);
                    assert_eq!(dense, expected, "dense case {case}, width {width:?}, ratio {ratio}");
                }
            }
        }
    }
}

#[test]
fn sparse_sweep_preserves_large_keys_and_custom_scorer_calls() {
    let reference: Vec<_> = (0..32)
        .map(|i| {
            let start = i << 58;
            span(start, start + i + 1)
        })
        .collect();
    let input: Vec<_> = (0..8).map(|i| span(2 * i, 2 * i + 1)).collect();
    assert_eq!(
        Aligner::align_constant_delta(&reference, &input, overlap_scoring),
        Aligner::align_constant_delta_merge_sort(&reference, &input, overlap_scoring)
    );

    let calls = std::cell::RefCell::new(Vec::new());
    let scorer = |a, b| {
        let mut calls = calls.borrow_mut();
        calls.push((a, b));
        if calls.len() < 43 { 0.5 } else { 0.25 }
    };
    let expected = Aligner::align_constant_delta_merge_sort(&reference, &input, scorer);
    let expected_calls = calls.take();
    assert_eq!(Aligner::align_constant_delta(&reference, &input, scorer), expected);
    assert_eq!(calls.take(), expected_calls);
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
                let (offsets, rating) = SplitFit::new(&r, &s, penalty, epsilon, scorer).run(NoProgressHandler);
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

fn timeline(state: &mut u64, cues: usize, gap: u64, duration: u64) -> Vec<TimeSpan> {
    let mut end = random(state, 50_000) - 25_000;
    (0..cues)
        .map(|_| {
            let start = end + random(state, gap);
            end = start + 1 + random(state, duration);
            span(start, end)
        })
        .collect()
}

#[test]
fn pipeline_matches_the_serial_fit_exactly() {
    let mut state = 0x0b5e_55ed_c0de_2026;
    let cases = if cfg!(debug_assertions) { 400 } else { 4000 };
    for case in 0..cases {
        // Mostly short timelines with every degenerate shape, and some long enough for many blocks.
        let limit = if case % 50 == 0 { 400 } else { 60 };
        let [cues, reference_cues] = [0; 2].map(|_| 1 + random(&mut state, limit) as usize);
        let gap = [1, 20, 3000, 200_000][random(&mut state, 4) as usize];
        let duration = [1, 30, 3000][random(&mut state, 3) as usize];
        let reference = timeline(&mut state, reference_cues, gap, duration);
        let mut input = if case % 3 == 0 {
            reference.clone()
        } else {
            timeline(&mut state, cues, gap, duration)
        };
        let half = input.len() / 2;
        input[half..]
            .iter_mut()
            .for_each(|cue| *cue = *cue + TimeDelta::from_i64(777));
        let penalty = [0, 1, 1 << 24, 1 << 30][random(&mut state, 4) as usize];
        let speed = [None, Some(1.0), Some(3.0), Some(100.0)][random(&mut state, 4) as usize];
        let scorers: [fn(TimeDelta, TimeDelta) -> f64; 3] =
            [
                crate::standard_scoring,
                overlap_scoring,
                |a, b| if a < b { 0.5 } else { 0.25 },
            ];
        let scorer = scorers[case % 3];
        let fit = SplitFit::new(&reference, &input, penalty, speed, scorer);
        let threads = 1 + case % 8;
        assert_eq!(
            pipeline::run(&fit, threads, NoProgressHandler),
            fit.run(NoProgressHandler),
            "case {case}, {threads} threads"
        );
    }
}

#[test]
fn threads_change_no_public_result_and_only_the_caller_sees_progress() {
    #[derive(Default)]
    struct Steps(Vec<i64>, Option<std::thread::ThreadId>);
    impl ProgressHandler for &mut Steps {
        fn init(&mut self, steps: i64) {
            self.1 = Some(std::thread::current().id());
            self.0.push(steps);
        }
        fn inc(&mut self) {
            assert_eq!(self.1, Some(std::thread::current().id()));
            self.0[0] -= 1;
        }
        fn finish(&mut self) {
            self.0.push(-1);
        }
    }
    let mut state = 0x7357_0000_1111_2222;
    let reference = timeline(&mut state, 320, 5000, 3500);
    let mut input: Vec<_> = reference.iter().map(|&cue| cue + TimeDelta::from_i64(2800)).collect();
    // Overlapping and unsorted cues are mapped back to the caller's order.
    input.extend_from_within(10..20);
    let expected = align(
        &reference,
        &input,
        7.0,
        Some(1.0),
        crate::standard_scoring,
        NoProgressHandler,
    );
    for threads in [0, 1, 2, 6, 64] {
        let mut steps = Steps::default();
        let scorer = crate::standard_scoring;
        let actual = align_with_threads(&reference, &input, 7.0, Some(1.0), scorer, &mut steps, threads);
        assert_eq!(actual.0, expected.0);
        assert_eq!(actual.1.to_bits(), expected.1.to_bits());
        assert_eq!(steps.0, [0, -1], "{threads} threads");
    }
}

#[test]
fn a_panic_in_any_row_ends_the_pipeline_with_the_original_message() {
    let mut state = 0x1234_5678_9abc_def1;
    let reference = timeline(&mut state, 40, 5000, 3500);
    // Every cue has its own length, so the scorer can recognize a row.
    let input: Vec<_> = (0..40).map(|i| span(i * 5000, i * 5000 + 1000 + i)).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for bad_row in [0, 1, 2, 5, 20, 39] {
            for threads in [2, 3, 6] {
                let scorer = move |_: TimeDelta, cue: TimeDelta| {
                    assert_ne!(cue.as_i64(), 1000 + bad_row, "scorer rejected the cue");
                    0.5
                };
                let run = || {
                    pipeline::run(
                        &SplitFit::new(&reference, &input, 5, None, scorer),
                        threads,
                        NoProgressHandler,
                    )
                };
                let panic = std::panic::catch_unwind(run).unwrap_err();
                sender.send(panic.downcast::<String>().map(|message| *message)).unwrap();
            }
        }
    });
    for _ in 0..18 {
        let message = receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the pipeline hangs");
        assert!(message.expect("the original panic").contains("scorer rejected the cue"));
    }
}

#[test]
fn a_long_unread_row_is_freed_without_recursion() {
    // Block lists are only this long after a panic, but then they must not overflow the stack.
    pipeline::drop_unread_row(200_000);
}
