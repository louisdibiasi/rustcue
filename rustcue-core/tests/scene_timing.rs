use rustcue_core::{NoProgressHandler, TimeDelta, TimeSpan, align, align_nosplit, standard_scoring};

fn scene(cues: &[(i64, i64)]) -> Vec<TimeSpan> {
    cues.iter()
        .map(|&(start, end)| TimeSpan::new(start.into(), end.into()))
        .collect()
}

fn shift(spans: &[TimeSpan], offset: i64) -> Vec<TimeSpan> {
    let offset = TimeDelta::from_i64(offset);
    spans
        .iter()
        .map(|span| TimeSpan::new(span.start() + offset, span.end() + offset))
        .collect()
}

fn default_splits(reference: &[TimeSpan], input: &[TimeSpan]) -> Vec<TimeDelta> {
    align(reference, input, 7.0, Some(1.0), standard_scoring, NoProgressHandler).0
}

fn no_split(reference: &[TimeSpan], input: &[TimeSpan]) -> Vec<TimeDelta> {
    let (offset, _) = align_nosplit(reference, input, standard_scoring, NoProgressHandler);
    vec![offset; input.len()]
}

fn max_error(deltas: &[TimeDelta], expected_ms: &[i64]) -> i64 {
    assert_eq!(deltas.len(), expected_ms.len());
    deltas
        .iter()
        .zip(expected_ms)
        .map(|(delta, expected)| (delta.as_i64() - expected).abs())
        .max()
        .unwrap()
}

fn max_start_error(reference: &[TimeSpan], input: &[TimeSpan], deltas: &[TimeDelta]) -> i64 {
    let expected: Vec<i64> = reference
        .iter()
        .zip(input)
        .map(|(target, cue)| (target.start() - cue.start()).as_i64())
        .collect();
    max_error(deltas, &expected)
}

#[test]
fn issue_34_silent_scene_transition_with_a_constant_offset() {
    let reference = scene(&[
        (4400, 5330),
        (7240, 9450),
        (11080, 12480),
        (16710, 18700),
        (95000, 96340),
        (97910, 98300),
        (107600, 110000),
        (113810, 115290),
    ]);
    let input = shift(&reference, 3300);
    let expected = [-3300; 8];
    let default_error = max_error(&default_splits(&reference, &input), &expected);
    let no_split_error = max_error(&no_split(&reference, &input), &expected);
    println!("#34 max start error (ms): default={default_error}, no-split={no_split_error}");
    assert!(default_error <= 25);
    assert_eq!(no_split_error, 0);

    // Model missed speech after the transition. The late subtitles retain the same true shift,
    // but the detected speech track has no evidence after the silent stretch.
    let detected_speech = &reference[..4];
    let default_error = max_error(&default_splits(detected_speech, &input), &expected);
    let no_split_error = max_error(&no_split(detected_speech, &input), &expected);
    println!("#34 with missing late speech (ms): default={default_error}, no-split={no_split_error}");
    // The best detected peak no longer jumps over a minute, although missing speech can still misalign cues.
    assert!(default_error <= 15_000);
    assert_eq!(no_split_error, 0);
}

#[test]
fn issue_47_cut_commercials_with_different_local_offsets() {
    let first = scene(&[(4400, 5330), (7240, 9450), (11080, 12480), (16710, 18700)]);
    let second = scene(&[(24500, 25840), (27410, 27800), (37100, 39500), (43310, 44790)]);
    let third = scene(&[(51040, 52120), (54320, 56220), (59610, 61120), (66500, 68530)]);
    let reference = [&first[..], &second, &third].concat();
    // The subtitle timeline retains 30 and 45 seconds removed from the video.
    let input = [shift(&first, 1800), shift(&second, 31800), shift(&third, 76800)].concat();
    let expected = [
        -1800, -1800, -1800, -1800, -31800, -31800, -31800, -31800, -76800, -76800, -76800, -76800,
    ];
    let default_error = max_error(&default_splits(&reference, &input), &expected);
    let no_split_error = max_error(&no_split(&reference, &input), &expected);
    println!("#47 max start error (ms): default={default_error}, no-split={no_split_error}");
    assert_eq!(default_error, 0);
    assert!(no_split_error >= 37_500);

    // Add a 24/25 rate mismatch, then measure the effect of supplying the correct ratio.
    let wrong_rate: Vec<_> = input.iter().map(|span| span.scaled(25.0 / 24.0)).collect();
    let corrected_rate: Vec<_> = wrong_rate.iter().map(|span| span.scaled(24.0 / 25.0)).collect();
    let wrong_error = max_start_error(&reference, &wrong_rate, &default_splits(&reference, &wrong_rate));
    let corrected_error = max_start_error(
        &reference,
        &corrected_rate,
        &default_splits(&reference, &corrected_rate),
    );
    println!("#47 with rate mismatch (ms): uncorrected={wrong_error}, known ratio={corrected_error}");
    assert!(wrong_error > corrected_error);
    assert!(corrected_error <= 2);
}
