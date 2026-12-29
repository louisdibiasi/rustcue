//! Reading, matching and rewriting each subtitle format.

use super::*;

#[test]
fn offset_and_scene_splits_keep_the_correct_cue_timings() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("baseline");
    let reference_path = data.join("reference.srt");
    let reference = rustcue::SubtitleFileHandler::open_sub_file(&reference_path, None, 30.).unwrap();

    let cases: [(&str, &[&str]); 3] = [("offset", &["--no-split"]), ("split", &[]), ("split", &["--no-split"])];

    for (input, flags) in cases {
        let output_path = scratch.path("output.srt");
        let output = rustcue(
            &[&reference_path, &data.join(format!("{input}.srt")), &output_path],
            flags,
        );
        assert_success(&output);
        if input == "offset" {
            let actual = fs::read(&output_path).unwrap();
            let previous = fs::read(data.join("offset.before.srt")).unwrap();
            // Only the old serializer's extra line break differs.
            assert_eq!(actual, previous.strip_suffix(b"\n").unwrap());
            continue;
        }

        // The legacy split snapshots include an erroneous rate change. With only one shift,
        // the second scene stays 6 seconds early. With splits enabled, both scenes align.
        let expected: Vec<_> = reference
            .timespans()
            .iter()
            .enumerate()
            .map(|(i, span)| {
                let shift = if !flags.is_empty() && i >= 6 { -6000 } else { 0 };
                (span.start.msecs() + shift, span.end.msecs() + shift)
            })
            .collect();
        assert_eq!(worst_cue_error(&output_path, &expected), 0);
    }
}

#[test]
fn offset_limit_includes_negative_clamp() {
    let scratch = Scratch::new("clamp-limit");
    let input = scratch.file(
        "input.srt",
        "1\n-00:00:01,000 --> 00:00:01,000\nA\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n",
    );
    let dest = scratch.path("out.srt");
    for (extra, code, written) in [
        (None, 3, false),
        (Some("--dry-run"), 3, false),
        (Some("-n"), 0, true),
        (Some("--allow-low-confidence"), 0, true),
    ] {
        let mut flags = vec!["--max-offset", "0", "--json", "--no-split", "-g"];
        flags.extend(extra);
        let result = rustcue(&[&input, &input, &dest], &flags);
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(json["written"], written);
        assert_eq!(dest.exists(), written);
        if extra != Some("-n") {
            assert!(json["warnings"].to_string().contains("max-offset"));
        }
        if written {
            let expected = if extra == Some("-n") { (-1000, 1000) } else { (0, 2000) };
            assert_eq!(worst_cue_error(&dest, &[expected, (3000, 4000)]), 0);
            fs::remove_file(&dest).unwrap();
        }
    }
    fs::write(&dest, "sentinel").unwrap();
    let result = rustcue(
        &[&input, &input, &dest],
        &["--max-offset", "0", "--json", "--no-split", "-g"],
    );
    assert_eq!(result.status.code(), Some(3));
    assert_eq!(fs::read_to_string(dest).unwrap(), "sentinel");
}

#[test]
fn offset_limit_includes_ass_rounding() {
    let scratch = Scratch::new("ass-limit");
    let reference = scratch.file("reference.srt", &timed_srt(&[(1005, 2005), (4005, 5005)]));
    for (fraction, limit, code, start) in [
        ("00", "0.005", 3, ""),
        ("00", "0.010", 0, "0:00:01.01"),
        ("000", "0.005", 0, "0:00:01.005"),
    ] {
        let input = scratch.file("input.ass", &format!("[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.{fraction},0:00:02.{fraction},A\nDialogue: 0:00:04.{fraction},0:00:05.{fraction},B\n"));
        let dest = scratch.file("out.ass", "sentinel");
        let result = rustcue(
            &[&reference, &input, &dest],
            &["--max-offset", limit, "--interval", "1", "--json", "--no-split", "-g"],
        );
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        let actual = fs::read_to_string(dest).unwrap();
        if code == 3 {
            assert_eq!(actual, "sentinel");
        } else {
            assert!(actual.contains(start), "{actual}");
        }
    }
}

#[test]
fn srt_repair_retains_mixed_newlines_and_utf16_bom() {
    let scratch = Scratch::new("mixed-repair");
    let reference = scratch.file("ref.srt", &timed_srt(&[(2000, 3000), (5000, 6000)]));
    let source = "1\r\n00:00:01,000 --> 00:00:02,000\nHello\r\n\r\nthere\n\n2\r00:00:04,000 --> 00:00:05,000\rWorld\r";
    let expected = "1\r\n00:00:02,000 --> 00:00:03,000\nHello\r\nthere\n\n2\r00:00:05,000 --> 00:00:06,000\rWorld\r";
    for utf16 in [false, true] {
        let encode = |text: &str| {
            if utf16 {
                [0xff, 0xfe]
                    .into_iter()
                    .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                    .collect()
            } else {
                text.as_bytes().to_vec()
            }
        };
        let input = scratch.path("input.srt");
        let dest = scratch.path("out.srt");
        fs::write(&input, encode(source)).unwrap();
        assert_success(&rustcue(&[&reference, &input, &dest], &["--no-split", "-g"]));
        assert_eq!(fs::read(dest).unwrap(), encode(expected));
    }
}

#[test]
fn unnumbered_srt_dialogue_warns_and_stays_unchanged() {
    let scratch = Scratch::new("unnumbered-diagnostic");
    let reference = scratch.file("ref.srt", &timed_srt(&[(2000, 3000), (8000, 9000)]));
    let middle = "00:00:04,000 --> 00:00:05,000";
    let source = format!("1\n00:00:01,000 --> 00:00:02,000\nA\n{middle}\nB\n\n2\n00:00:07,000 --> 00:00:08,000\nC\n");
    let dest = scratch.path("out.srt");
    for dialogue in [middle, "An arrow --> in prose"] {
        let input = scratch.file("input.srt", &source.replace(middle, dialogue));
        let result = rustcue(&[&reference, &input, &dest], &["--json", "--no-split", "-g"]);
        assert_success(&result);
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(json["written"], true);
        assert_eq!(
            json["warnings"].to_string().contains("unnumbered cue"),
            dialogue == middle
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).contains("unnumbered cue"),
            dialogue == middle
        );
        assert!(fs::read_to_string(&dest).unwrap().contains(dialogue));
        assert_eq!(worst_cue_error(&dest, &[(2000, 3000), (8000, 9000)]), 0);
    }
}

#[test]
fn framerate_guess_needs_a_clear_overlap_gain() {
    let scratch = Scratch::new("framerate");
    let output_path = scratch.path("output.srt");
    let mut failures = Vec::new();
    for (length, count, spacing) in [("short", 18, 18_000), ("hour", 180, 20_600)] {
        for seed in [3, 11] {
            let mut state = seed;
            let mut next = |limit| {
                state = (state * 48_271) % 2_147_483_647_i64;
                state % limit
            };
            let expected: Vec<_> = (0..count)
                .map(|i| {
                    let start = 5000 + i * spacing + next(spacing - 4000);
                    (start, start + 450 + next(2350))
                })
                .collect();
            for (name, ratio) in [
                ("matched", 1.),
                ("25/24", 25. / 24.),
                ("24/25", 24. / 25.),
                ("25/23.976", 25. / 23.976),
                ("23.976/25", 23.976 / 25.),
                ("24/23.976", 24. / 23.976),
                ("23.976/24", 23.976 / 24.),
            ] {
                // Different subtitle authors can start earlier or leave dialogue on screen longer.
                // This reference pads one edge, with different padding across the timeline.
                let reference: Vec<_> = expected
                    .iter()
                    .enumerate()
                    .map(|(i, &(start, end))| {
                        let padding = if name == "matched" { 350 + next(250) } else { next(30) };
                        if i < count as usize / 2 {
                            (start - padding, end)
                        } else {
                            (start, end + padding)
                        }
                    })
                    .collect();
                let input: Vec<_> = expected
                    .iter()
                    .map(|&(start, end)| {
                        let timestamp = |ms| (ms as f64 / ratio).round() as i64 + 1337;
                        (timestamp(start), timestamp(end))
                    })
                    .collect();
                let reference = scratch.file("reference.srt", &timed_srt(&reference));
                let input = scratch.file("input.srt", &timed_srt(&input));
                let output = rustcue(&[&reference, &input, &output_path], &[]);
                assert_success(&output);
                let stdout = String::from_utf8_lossy(&output.stderr);
                let guessed = stdout.lines().find_map(|line| line.split_once("ratio is ")).unwrap().1;
                let error = worst_cue_error(&output_path, &expected);
                println!("{length} {seed} {name}: {error} ms ({guessed})");
                let expected_ratio = if name == "matched" { "1" } else { name };
                if guessed != expected_ratio || error > 35 {
                    failures.push(format!("{length} {seed} {name}: guessed {guessed}, {error} ms error"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn precise_cue_starts_can_show_a_small_rate_change_when_durations_differ() {
    let scratch = Scratch::new("framerate-starts");
    let cues = [
        (5167, 6129),
        (19123, 21144),
        (35603, 36303),
        (53115, 56047),
        (76082, 77823),
        (99526, 101078),
    ];
    let padded: Vec<_> = cues.iter().map(|&(start, end)| (start, end + 170)).collect();
    let reference = scratch.file("reference.srt", &timed_srt(&padded));
    let output_path = scratch.path("output.srt");
    for (name, ratio) in [("1", 1.), ("24/23.976", 24. / 23.976), ("23.976/24", 23.976 / 24.)] {
        let input: Vec<_> = cues
            .iter()
            .map(|&(start, end)| {
                let timestamp = |ms| (ms as f64 / ratio).round() as i64 + 1337;
                (timestamp(start), timestamp(end))
            })
            .collect();
        let input = scratch.file("input.srt", &timed_srt(&input));
        let output = rustcue(&[&reference, &input, &output_path], &[]);
        assert_success(&output);
        let stdout = String::from_utf8_lossy(&output.stderr);
        assert!(
            stdout.lines().any(|line| line.ends_with(&format!("ratio is {name}"))),
            "{stdout}"
        );
        let corrected = rustcue::SubtitleFileHandler::open_sub_file(&output_path, None, 30.).unwrap();
        let spans = corrected.timespans();
        // The padded reference leaves several possible offsets. The first and last cues should
        // still be the right distance apart after any offset shared by the whole file.
        let duration = spans.last().unwrap().end.msecs() - spans[0].start.msecs();
        assert!((duration - (cues.last().unwrap().1 - cues[0].0)).abs() <= 2);
    }
}

#[test]
fn keeps_a_lone_accented_letter_in_a_utf8_file() {
    let scratch = Scratch::new("utf8");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let srt = TWO_CUE_REFERENCE.replace("\nB\n", "\n\u{e9}\n");
    let ass = "[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,A\nDialogue: 0,0:00:03.00,0:00:04.00,Default,\u{e9}\n";

    for (name, content) in [("in.srt", srt.as_str()), ("in.ass", ass)] {
        let input = scratch.file(name, content);
        let output_path = scratch.path(&name.replace("in", "out"));

        let output = rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]);

        assert_success(&output);
        assert_eq!(fs::read_to_string(&output_path).unwrap(), content, "{name}");
    }
}

#[test]
fn accepts_blank_lines_and_stray_marks_around_srt_cues() {
    const FIRST: &str = "1\n00:00:01,000 --> 00:00:02,000\n";
    const SECOND: &str = "2\n00:00:03,000 --> 00:00:04,000\nB\n\n";
    let font = r#"<font size="15">- Do not soak in water."#;
    let cases = [
        (
            "blank inside a cue",
            format!("{FIRST}A\n\n{font}\n\n{SECOND}"),
            format!("{FIRST}A\n{font}\n\n{SECOND}"),
        ),
        (
            "blank after the timing line",
            format!("{FIRST}\nA\n\n{SECOND}"),
            format!("{FIRST}A\n\n{SECOND}"),
        ),
        (
            "missing index number",
            format!("{FIRST}A\n\n00:00:03,000 --> 00:00:04,000\nB\n\n"),
            format!("{FIRST}A\n\n{SECOND}"),
        ),
        (
            "byte order mark between cues",
            format!("{FIRST}A\n\n\u{feff}{SECOND}"),
            format!("{FIRST}A\n\n{SECOND}"),
        ),
        (
            "zero-width space between cues",
            format!("{FIRST}A\n\n\u{200b}\n{SECOND}"),
            format!("{FIRST}A\n\n{SECOND}"),
        ),
        (
            "stray text after the last cue",
            format!("{FIRST}A\n\n{SECOND}<i>end</i>\n"),
            format!("{FIRST}A\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n<i>end</i>\n"),
        ),
    ];
    let scratch = Scratch::new("srt-repair");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);

    for (name, broken, repaired) in cases {
        let input = scratch.file("input.srt", &broken);
        let output_path = scratch.path("output.srt");

        let output = rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]);

        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&output_path).unwrap(), repaired, "{name}");
    }
}

#[test]
fn keeps_dialogue_that_looks_like_a_cue() {
    const PRINTED: &str = "Look:\n2\n00:00:55,000 --> 00:00:57,000\nIt is on the display.";
    let valid = TWO_CUE_REFERENCE.replace("\nA\n", &format!("\n{PRINTED}\n"));
    // A stray blank line elsewhere makes the repair necessary.
    let broken = valid.replace("\nB\n", "\nB\n\nC\n");
    let repaired = valid.replace("\nB\n", "\nB\nC\n");
    let scratch = Scratch::new("cue-like-dialogue");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let output_path = scratch.path("output.srt");

    for (content, expected) in [(&valid, &valid), (&broken, &repaired)] {
        let input = scratch.file("input.srt", content);

        assert_success(&rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]));

        assert_eq!(&fs::read_to_string(&output_path).unwrap(), expected);
    }
}

/// Even when the printed number is the one that the next cue would have.
#[test]
fn never_changes_the_text_of_a_valid_srt_file() {
    let content = TWO_CUE_REFERENCE.replace("\nA\n", "\nA\n2\n00:00:55,000 --> 00:00:57,000\nZ\n");
    let scratch = Scratch::new("valid-srt");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.file("input.srt", &content);
    let output_path = scratch.path("output.srt");

    assert_success(&rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]));

    assert_eq!(fs::read_to_string(&output_path).unwrap(), content);
}

#[test]
fn retimes_text_subtitles_without_rewriting_the_rest_of_the_file() {
    let scratch = Scratch::new("exact-text");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let cases = [
        (
            "srt",
            "\u{feff}001\r\n 00:00:02,000-->00:00:03,000 X1:10 X2:20\r\n  <i>Café</i>  \r\n\r\n002\r\n00:00:04,000 --> 00:00:05,000\r\n B",
            "\u{feff}001\r\n 00:00:01,000-->00:00:02,000 X1:10 X2:20\r\n  <i>Café</i>  \r\n\r\n002\r\n00:00:03,000 --> 00:00:04,000\r\n B",
        ),
        (
            "ass",
            "[Script Info]\r\nTitle: Test\r\n\r\n[Events]\r\n  Format: Style, End, Start, Text\r\nDialogue: Default, 0:00:03.00, 0:00:02.00,{\\i1}Café,  A\r\nDialogue: Default,0:00:05.00,0:00:04.00,B",
            "[Script Info]\r\nTitle: Test\r\n\r\n[Events]\r\n  Format: Style, End, Start, Text\r\nDialogue: Default, 0:00:02.00, 0:00:01.00,{\\i1}Café,  A\r\nDialogue: Default,0:00:04.00,0:00:03.00,B",
        ),
        (
            "sub",
            "{1}{1}30.000\r\n{60}{90}{Y:i}{C:$0000ff}Café|{y:b}A  \r\n{120}{150}B",
            "{1}{1}30.000\r\n{30}{60}{Y:i}{C:$0000ff}Café|{y:b}A  \r\n{90}{120}B",
        ),
    ];
    for (extension, input, expected) in cases {
        let input = scratch.file(&format!("input.{extension}"), input);
        let output = scratch.path(&format!("output.{extension}"));
        assert_success(&rustcue(&[&reference, &input, &output], &["-l", "-g"]));
        assert_eq!(fs::read(&output).unwrap(), expected.as_bytes(), "{extension}");
    }
}

#[test]
fn retimes_idx_without_changing_file_positions_or_crossing_language_tracks() {
    let scratch = Scratch::new("idx");
    let reference = scratch.file("reference.idx", "timestamp: 00:00:01:000\ntimestamp: 00:00:02:000\n");
    let input = scratch.file(
        "input.idx",
        "id: en, index: 0\r\n timestamp: 00:00:03:000, filepos: 000000010\r\ntimestamp: 00:00:04:000, filepos: 000000020\r\nid: fr, index: 1\r\ntimestamp: 00:00:03:000, filepos: 000000030\r\ntimestamp: 00:00:04:000, filepos: 000000040",
    );
    let output = scratch.path("output.idx");
    assert_success(&rustcue(&[&reference, &input, &output], &["-l", "-g"]));
    assert_eq!(
        fs::read_to_string(output).unwrap(),
        "id: en, index: 0\r\n timestamp: 00:00:01:000, filepos: 000000010\r\ntimestamp: 00:00:02:000, filepos: 000000020\r\nid: fr, index: 1\r\ntimestamp: 00:00:01:000, filepos: 000000030\r\ntimestamp: 00:00:02:000, filepos: 000000040",
    );
}

#[test]
fn idx_timestamps_that_would_be_written_negative_are_clamped_to_zero() {
    let scratch = Scratch::new("idx-negative-delay");
    let reference = scratch.file("reference.idx", "timestamp: 00:00:01:000\ntimestamp: 00:00:02:000\n");
    // The huge positive delay puts the cues' absolute time at ~99h. Matching against a
    // reference at ~0 shifts them back by the delay, so the written timestamp (absolute
    // time minus delay) would go negative even though the absolute time stays ~0.
    let input = scratch.file(
        "input.idx",
        "delay: 99:00:00:000\ntimestamp: 00:00:01:000\ntimestamp: 00:00:02:000\n",
    );
    let output = scratch.path("output.idx");
    let result = rustcue(&[&reference, &input, &output], &["-l", "-g", "--json"]);
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("IDX timestamps were clamped")))
    );
    let written = fs::read_to_string(&output).unwrap();
    for line in written.lines() {
        if line.trim_start().starts_with("timestamp:") {
            assert!(!line.contains('-'), "timestamp was written as a negative value: {line}");
        }
    }
    let result = rustcue(&[&reference, &input, &output], &["-l", "-g", "--json", "-n"]);
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        !json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("IDX timestamps were clamped")))
    );
    assert!(fs::read_to_string(output).unwrap().contains("timestamp: -"));
}

#[test]
fn preserves_noncanonical_shift_jis_bytes() {
    let scratch = Scratch::new("encoded-bytes");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.path("input.srt");
    let output = scratch.path("output.srt");
    // Shift-JIS decodes 87 90 and 81 E0 to the same character.
    let expected = TWO_CUE_REFERENCE.replace("\nA\n", "\n@\n");
    let to_shift_jis = |text: &str| {
        let (prefix, suffix) = text.split_once('@').unwrap();
        [prefix.as_bytes(), &[0x87, 0x90], suffix.as_bytes()].concat()
    };
    let late = expected
        .replace("00:00:01,000", "00:00:06,000")
        .replace("00:00:02,000", "00:00:07,000")
        .replace("00:00:03,000", "00:00:08,000")
        .replace("00:00:04,000", "00:00:09,000");
    fs::write(&input, to_shift_jis(&late)).unwrap();
    assert_success(&rustcue(
        &[&reference, &input, &output],
        &["-l", "-g", "--encoding-inc", "shift_jis"],
    ));
    assert_eq!(fs::read(output).unwrap(), to_shift_jis(&expected));
}

#[test]
fn empty_and_invalid_inputs_do_not_create_output() {
    let scratch = Scratch::new("invalid-inputs");
    let valid = scratch.file("valid.srt", TWO_CUE_REFERENCE);
    let empty = scratch.file("empty.srt", "");
    let overflowing = scratch.file("overflow.srt", "1\n9223372036854775807:00:00,000 --> 00:00:02,000\nA");
    let output = scratch.path("output.srt");
    for paths in [
        [empty.as_path(), valid.as_path(), output.as_path()],
        [valid.as_path(), empty.as_path(), output.as_path()],
        [valid.as_path(), overflowing.as_path(), output.as_path()],
    ] {
        let result = rustcue(&paths, &["-g"]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(!output.exists());
    }
}

#[test]
fn warns_when_the_encoding_is_only_a_guess() {
    let scratch = Scratch::new("guessed-encoding");
    let utf8 = scratch.file("utf8.srt", &TWO_CUE_REFERENCE.replace("\nA\n", "\né\n"));
    let latin1 = |name: &str, content: &str| {
        let path = scratch.path(name);
        let data: Vec<u8> = content.chars().map(|c| u8::try_from(c).unwrap()).collect();
        fs::write(&path, data).unwrap();
        path
    };
    let srt = latin1(
        "latin1.srt",
        &TWO_CUE_REFERENCE.replace("\nA\n", "\nCaf\u{e9} d\u{e9}j\u{e0} vu\n"),
    );
    let micro_dvd = latin1("latin1.sub", "{30}{60}Caf\u{e9} d\u{e9}j\u{e0} vu\n{90}{120}B\n");

    for (reference, input, flag, other_flag) in [
        (&utf8, &srt, "--encoding-inc", "--encoding-ref"),
        (&utf8, &micro_dvd, "--encoding-inc", "--encoding-ref"),
        (&srt, &utf8, "--encoding-ref", "--encoding-inc"),
    ] {
        let output_path = scratch.path("output").with_extension(input.extension().unwrap());
        let output = rustcue(&[reference, input, &output_path], &["--no-split", "-g"]);

        assert_success(&output);
        let stdout = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("guessed"), "{stdout}");
        assert!(stdout.contains(flag), "{stdout}");
        assert!(!stdout.contains(other_flag), "{stdout}");
        let json_run = rustcue(
            &[reference, input, &output_path],
            &["--no-split", "-g", "--json", "--dry-run"],
        );
        assert_success(&json_run);
        let value: serde_json::Value = serde_json::from_slice(&json_run.stdout).unwrap();
        assert!(
            value["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("guessed"))
        );
    }
}

#[test]
fn recognises_subtitle_extensions_in_any_case() {
    let scratch = Scratch::new("case");
    for extension in ["SRT", "Srt"] {
        let reference = scratch.file(&format!("reference.{extension}"), TWO_CUE_REFERENCE);
        let output_path = scratch.path(&format!("output.{extension}"));

        let output = rustcue(&[&reference, &reference, &output_path], &["--no-split", "-g"]);

        assert_success(&output);
        assert_eq!(fs::read_to_string(&output_path).unwrap(), TWO_CUE_REFERENCE);
    }
}

#[test]
fn ignores_lyrics_and_sound_descriptions_but_keeps_and_shifts_them() {
    let others = [
        "<i>♪ la la ♪</i>",
        "♪♪～",
        "[door slams]",
        "(SIGHS)",
        "{\\an8}- [thunder]\n- ♫ oh",
    ];
    let scratch = Scratch::new("lyrics");
    let reference = scratch.file("reference.srt", &srt(&speech_and_others(0, &others)));
    let input = scratch.file("input.srt", &srt(&speech_and_others(LATE, &others)));
    let output_path = scratch.path("output.srt");

    assert_success(&rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]));
    let expected: Vec<(u32, &str)> = speech_and_others(LATE, &others)
        .into_iter()
        .map(|(start, text)| (start - LATE, text))
        .collect();
    assert_eq!(fs::read_to_string(&output_path).unwrap(), srt(&expected));

    assert_success(&rustcue(
        &[&reference, &input, &output_path],
        &["--no-split", "-g", "--match-all-lines"],
    ));
    assert_eq!(
        fs::read_to_string(&output_path).unwrap(),
        srt(&speech_and_others(LATE, &others))
    );
}

/// The lines of the first scene are spoken, but all in parentheses. The scenes need different shifts.
#[test]
fn uses_a_scene_of_parenthesized_dialogue_for_matching() {
    let scenes = |first: u32, second: u32| {
        let aside = [10, 17, 30, 41, 58, 69, 85, 102].map(|start| (start + first, "(Spoken aside)"));
        let plain = [170, 181, 212, 250, 261, 290, 310, 335].map(|start| (start + second, "Where were you?"));
        srt(&[aside, plain].concat())
    };
    let scratch = Scratch::new("asides");
    let reference = scratch.file("reference.srt", &scenes(0, 0));
    let input = scratch.file("input.srt", &scenes(4, 14));
    let output_path = scratch.path("output.srt");

    assert_success(&rustcue(
        &[&reference, &input, &output_path],
        &["-g", "--allow-low-confidence"],
    ));

    assert_eq!(fs::read_to_string(&output_path).unwrap(), scenes(0, 0));
}

#[test]
fn ignores_ass_signs_and_songs_by_style_and_position() {
    let others = [
        ("Signs", "Bakery"),
        ("OP-Romaji", "kimi no na wa"),
        ("Default", "{\\pos(320,40)}Station"),
        ("Default", "{\\fad(100,100)\\move(0,0,9,9)}Exit"),
    ];
    let ass = |speech_start: u32, others_start: u32| {
        let line = |start: u32, style: &str, text: &str| {
            let time = |seconds: u32| format!("0:{:02}:{:02}.00", seconds / 60, seconds % 60);
            format!(
                "Dialogue: 0,{},{},{style},,0,0,0,,{text}\n",
                time(start),
                time(start + 2)
            )
        };
        let mut file = String::from(
            "[Script Info]\nTitle: test\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        );
        for start in SPEECH {
            file += &line(start + speech_start, "Default", "Where were you, then?");
        }
        for (start, (style, text)) in OTHERS.iter().zip(others.iter().cycle()) {
            file += &line(start - LATE + others_start, style, text);
        }
        file
    };
    let scratch = Scratch::new("signs");
    let reference = scratch.file("reference.ass", &ass(0, LATE));
    let input = scratch.file("input.ass", &ass(LATE, LATE));
    let output_path = scratch.path("output.ass");

    assert_success(&rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]));

    assert_eq!(fs::read_to_string(&output_path).unwrap(), ass(0, 0));
}

#[test]
fn matches_every_line_when_nothing_else_would_be_left() {
    let lyrics = |delay: u32| {
        let cues: Vec<(u32, &str)> = SPEECH.iter().map(|start| (start + delay, "♪ la ♪")).collect();
        srt(&cues)
    };
    let scratch = Scratch::new("only-lyrics");
    let reference = scratch.file("reference.srt", &lyrics(0));
    let input = scratch.file("input.srt", &lyrics(LATE));
    let output_path = scratch.path("output.srt");

    assert_success(&rustcue(&[&reference, &input, &output_path], &["--no-split", "-g"]));

    assert_eq!(fs::read_to_string(&output_path).unwrap(), lyrics(0));
}

#[test]
fn subtitle_review_uses_matched_deltas_when_leading_cues_are_ignored() {
    let scratch = Scratch::new("subtitle-review-ignored-leading");
    let reference = scratch.file(
        "reference.srt",
        "1\n00:00:05,000 --> 00:00:07,000\nFirst.\n\n\
         2\n00:00:21,000 --> 00:00:23,000\nSecond.\n\n\
         3\n00:00:25,000 --> 00:00:27,000\nThird.\n\n\
         4\n00:00:29,000 --> 00:00:31,000\nFourth.\n",
    );
    let input = scratch.file(
        "input.srt",
        "1\n00:00:01,000 --> 00:00:02,000\n[sighs]\n\n\
         2\n00:00:02,500 --> 00:00:03,500\n[cough]\n\n\
         3\n00:00:04,000 --> 00:00:04,500\n[wind]\n\n\
         4\n00:00:05,000 --> 00:00:07,000\nFirst.\n\n\
         5\n00:00:15,000 --> 00:00:17,000\nSecond.\n\n\
         6\n00:00:19,000 --> 00:00:21,000\nThird.\n\n\
         7\n00:00:23,000 --> 00:00:25,000\nFourth.\n",
    );
    let output = scratch.path("output.srt");

    let result = rustcue(&[&reference, &input, &output], &["-g", "--json"]);
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["status"], "done");
    assert_eq!(json["written"], true);
    let offsets = json["offsets_ms"].as_array().unwrap();
    assert_eq!(offsets.len(), 7);
    assert_eq!(offsets[0].as_i64(), Some(0));
    assert_eq!(offsets[3].as_i64(), Some(0));
    // The aligner lands within 1 ms of the 6 s cut.
    for offset in &offsets[4..] {
        let offset = offset.as_i64().unwrap();
        assert!((5999..=6000).contains(&offset), "{offset}");
    }
    let written = fs::read_to_string(&output).unwrap();
    assert!(written.contains("\n00:00:05,000 --> 00:00:07,000"), "{written}");
}

#[test]
fn missing_srt_separator_does_not_silently_leave_timing_unretimed() {
    let scratch = Scratch::new("missing-separator");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.file(
        "input.srt",
        "1\n00:00:02,000 --> 00:00:03,000\nA\n2\n00:00:04,000 --> 00:00:05,000\nB\n",
    );
    let output = scratch.path("output.srt");
    let run = rustcue(&[&reference, &input, &output], &["--no-split", "-g"]);
    assert!(!run.status.success(), "ambiguous timing must be refused");
    assert!(!output.exists());
}

#[test]
fn missing_separator_with_out_of_range_timestamp_is_not_silently_written() {
    let scratch = Scratch::new("missing-separator-out-of-range");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.file(
        "input.srt",
        "1\n00:00:02,000 --> 00:00:03,000\nA\n2\n999:00:04,000 --> 999:00:05,000\nB\n",
    );
    let output = scratch.path("output.srt");
    let run = rustcue(
        &[&reference, &input, &output],
        &["--no-split", "-g", "--allow-low-confidence"],
    );
    assert!(
        !run.status.success(),
        "out-of-range hidden cue must be refused: {run:?}"
    );
    assert!(!output.exists());
}
