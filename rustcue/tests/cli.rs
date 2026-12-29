//! End-to-end tests that run the `rustcue` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A scratch directory that is removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rustcue-test-{}-{}", std::process::id(), name));
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rustcue(paths: &[&Path], flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .args(paths)
        .args(flags)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "rustcue failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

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

const TWO_CUE_REFERENCE: &str = "1\n00:00:01,000 --> 00:00:02,000\nA\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n\n";

#[cfg(windows)]
#[test]
fn replaces_a_file_in_a_protected_directory() {
    let scratch = Scratch::new("private-directory");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.file("input.srt", &timed_srt(&[(2000, 3000), (4000, 5000)]));
    let private = scratch.path("private");
    let powershell = |path: &Path, script: &str| {
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("RUSTCUE_TEST_FILE", path)
            .output()
            .unwrap();
        assert_success(&output);
        output.stdout
    };
    powershell(
        &private,
        "$ErrorActionPreference='Stop'; $acl=New-Object System.Security.AccessControl.DirectorySecurity; $acl.SetSecurityDescriptorSddlForm('D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)'); [void][IO.Directory]::CreateDirectory($env:RUSTCUE_TEST_FILE,$acl)",
    );
    let destination = private.join("output.srt");
    fs::write(&destination, "prior").unwrap();
    let descriptor = || {
        powershell(
            &destination,
            "$ErrorActionPreference='Stop'; [IO.File]::GetAccessControl($env:RUSTCUE_TEST_FILE).Sddl",
        )
    };
    let prior = descriptor();
    let output = rustcue(&[&reference, &input, &destination], &["--no-split", "-g"]);
    assert_success(&output);
    assert_eq!(descriptor(), prior);
    assert_eq!(worst_cue_error(&destination, &[(1000, 2000), (3000, 4000)]), 0);
    assert_eq!(fs::read_dir(&private).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn replacement_preserves_destination_metadata() {
    use std::os::windows::fs::MetadataExt;
    let scratch = Scratch::new("destination-metadata");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let original = timed_srt(&[(2000, 3000), (4000, 5000)]);
    let input = scratch.file("input.srt", &original);
    for name in ["input.srt", "distinct.srt"] {
        let destination = scratch.file(name, &original);
        let powershell = |script: &str| {
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("RUSTCUE_TEST_FILE", &destination)
                .output()
                .unwrap();
            assert_success(&output);
            output.stdout
        };
        powershell(
            "$ErrorActionPreference='Stop'; $p=$env:RUSTCUE_TEST_FILE; $acl=[IO.File]::GetAccessControl($p); $acl.SetAccessRuleProtection($true,$false); $rule=New-Object System.Security.AccessControl.FileSystemAccessRule([System.Security.Principal.WindowsIdentity]::GetCurrent().User,'FullControl','Allow'); $acl.SetAccessRule($rule); [IO.File]::SetAccessControl($p,$acl); [IO.File]::SetAttributes($p,'Hidden,System,NotContentIndexed')",
        );
        let descriptor =
            || powershell("$ErrorActionPreference='Stop'; [IO.File]::GetAccessControl($env:RUSTCUE_TEST_FILE).Sddl");
        let prior = descriptor();
        let streams: [(&str, &[u8]); 3] = [
            ("Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n"),
            ("binary", b"\x00\xff\x12"),
            ("empty", b""),
        ];
        for (name, bytes) in streams {
            fs::write(format!("{}:{name}", destination.display()), bytes).unwrap();
        }
        powershell(
            "$ErrorActionPreference='Stop'; [IO.File]::SetAttributes($env:RUSTCUE_TEST_FILE,'Hidden,System,Archive,NotContentIndexed')",
        );
        let flags = fs::metadata(&destination).unwrap().file_attributes();
        let output = rustcue(&[&reference, &input, &destination], &["--no-split", "-g"]);
        assert_success(&output);
        assert_eq!(worst_cue_error(&destination, &[(1000, 2000), (3000, 4000)]), 0);
        assert_eq!(fs::metadata(&destination).unwrap().file_attributes(), flags);
        assert_eq!(descriptor(), prior);
        for (name, bytes) in streams {
            assert_eq!(fs::read(format!("{}:{name}", destination.display())).unwrap(), bytes);
        }
        let original_bytes = fs::read(&destination).unwrap();
        powershell(
            "$ErrorActionPreference='Stop'; [IO.File]::SetAttributes($env:RUSTCUE_TEST_FILE,'Hidden,System,NotContentIndexed')",
        );
        // A cleared Archive bit must not block the write; Windows sets it again.
        let rewritten = rustcue(&[&reference, &destination, &destination], &["--no-split", "-g"]);
        assert_success(&rewritten);
        assert_eq!(worst_cue_error(&destination, &[(1000, 2000), (3000, 4000)]), 0);
        assert_eq!(fs::read(&destination).unwrap(), original_bytes);
        assert_eq!(fs::metadata(&destination).unwrap().file_attributes(), flags);
        assert_eq!(descriptor(), prior);
        for (name, bytes) in streams {
            assert_eq!(fs::read(format!("{}:{name}", destination.display())).unwrap(), bytes);
        }
        assert_eq!(
            fs::read_dir(&scratch.0).unwrap().count(),
            if name == "input.srt" { 2 } else { 3 }
        );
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
fn numbered_srt_diagnostics_are_labelled_in_json_and_stderr() {
    let scratch = Scratch::new("numbered-diagnostic");
    let reference = scratch.file(
        "ambiguous.srt",
        &TWO_CUE_REFERENCE.replace("\nA\n", "\nA\n8\n00:00:08,000 --> 00:00:09,000\nDialogue\n"),
    );
    let clean = scratch.file("clean.srt", TWO_CUE_REFERENCE);
    for (input, dry) in [(&reference, true), (&reference, false), (&clean, true)] {
        let dest = scratch.path("out.srt");
        let mut flags = vec!["--json", "--no-split", "-g"];
        if dry {
            flags.push("--dry-run");
        }
        let result = rustcue(&[&reference, input, &dest], &flags);
        assert_success(&result);
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(json["written"], !dry);
        for (role, count) in [("reference", 1), ("input", usize::from(input == &reference))] {
            let prefix = format!("{role} SRT dialogue");
            assert_eq!(json["warnings"].to_string().matches(&prefix).count(), count);
            assert_eq!(String::from_utf8_lossy(&result.stderr).matches(&prefix).count(), count);
        }
    }
}

#[test]
fn force_audio_rejects_subtitle_references() {
    let scratch = Scratch::new("force-audio-subtitle");
    let input = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let dest = scratch.file("out.srt", "sentinel");
    let message = "--force-audio requires a video or audio reference";
    let result = rustcue(&[&input, &input, &dest], &["--force-audio", "--json", "--dry-run"]);
    assert_eq!(result.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["status"], "error");
    assert!(json.to_string().contains(message));
    let result = rustcue(&[&input, Path::new("_"), &dest], &["--force-audio"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains(message));
    assert_eq!(fs::read_to_string(dest).unwrap(), "sentinel");
}

#[test]
fn closed_result_and_diagnostic_pipes() {
    let scratch = Scratch::new("closed-pipes");
    let reference = scratch.file("ref.srt", TWO_CUE_REFERENCE);
    let input = scratch.file("input.srt", &timed_srt(&[(2000, 3000), (4000, 5000)]));
    let dest = scratch.file("out.srt", "sentinel");
    let run = |flags: &[&str], stdout: bool| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustcue"));
        cmd.args([&reference, &input, &dest])
            .args(["--json", "--no-split", "-g"])
            .args(flags);
        if stdout {
            cmd.stdout(writer);
        } else {
            cmd.stderr(writer);
        }
        cmd.output().unwrap()
    };
    for (flags, message) in [
        (&["--max-offset", "0"][..], "output not written"),
        (&["--unknown"][..], "unexpected argument"),
        (&[][..], "output was written"),
    ] {
        let result = run(flags, true);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("panicked") && stderr.contains(message), "{stderr}");
        if !flags.is_empty() {
            assert_eq!(fs::read_to_string(&dest).unwrap(), "sentinel");
        }
    }
    assert_eq!(worst_cue_error(&dest, &[(1000, 2000), (3000, 4000)]), 0);
    let result = run(&["--dry-run"], false);
    assert_success(&result);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["written"],
        false
    );
    fs::write(&input, "invalid subtitle").unwrap();
    let result = run(&["--dry-run"], false);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["status"],
        "error"
    );
}

fn timed_srt(cues: &[(i64, i64)]) -> String {
    let timestamp = |ms: i64| {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    cues.iter()
        .enumerate()
        .map(|(i, &(start, end))| format!("{}\n{} --> {}\nDialogue\n\n", i + 1, timestamp(start), timestamp(end)))
        .collect()
}

fn worst_cue_error(output: &Path, expected: &[(i64, i64)]) -> i64 {
    let subtitle = rustcue::SubtitleFileHandler::open_sub_file(output, None, 30.).unwrap();
    assert_eq!(subtitle.timespans().len(), expected.len());
    subtitle
        .timespans()
        .iter()
        .zip(expected)
        .map(|(actual, &(start, end))| {
            (actual.start.msecs() - start)
                .abs()
                .max((actual.end.msecs() - end).abs())
        })
        .max()
        .unwrap()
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
fn rejects_non_finite_options_and_unusable_microdvd_rates() {
    let scratch = Scratch::new("invalid-floats");
    let input = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let output = scratch.path("output.srt");
    for option in [
        "--split-penalty=NaN",
        "--speed-optimization=inf",
        "--speed-optimization=NaN",
        "--speed-optimization=1e300",
        "--sub-fps-ref=0",
        "--sub-fps-inc=NaN",
        "--sub-fps-inc=1e-300",
    ] {
        let result = rustcue(&[&input, &input, &output], &[option]);
        assert_eq!(result.status.code(), Some(2), "{option}: {result:?}");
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

/// Runs rustcue on two copies of the reference and expects it to fail with a normal error message.
fn expect_argument_error(name: &str, flag: &str, expected: &str) {
    let scratch = Scratch::new(name);
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);

    let output = rustcue(&[&reference, &reference, &scratch.path("output.srt")], &[flag]);

    let stdout = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains(expected), "{stdout}");
}

#[test]
fn reports_an_unknown_encoding_label() {
    expect_argument_error(
        "encoding",
        "--encoding-inc=klingon",
        "unknown encoding 'klingon' for 'encoding-inc'",
    );
}

#[test]
fn rejects_a_negative_speed_optimization() {
    expect_argument_error(
        "speed",
        "--speed-optimization=-1",
        "non-negative number for 'speed-optimization'",
    );
}

#[test]
fn names_the_split_penalty_when_it_is_out_of_range() {
    expect_argument_error(
        "penalty",
        "--split-penalty=2000",
        "value 'split-penalty' to be in range",
    );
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
fn reports_tools_that_exit_unsuccessfully() {
    let scratch = Scratch::new("broken-tools");
    let subtitle = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let executable = Path::new(env!("CARGO_BIN_EXE_rustcue"));
    let broken = std::env::current_exe().unwrap();
    let output = Command::new(executable)
        .args([&scratch.path("movie.mp4"), &subtitle, &scratch.path("output.srt")])
        .env("RUSTCUE_FFMPEG_PATH", &broken)
        .env("RUSTCUE_FFPROBE_PATH", &broken)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot run ffmpeg ("), "{stderr}");
    assert!(stderr.contains("ffprobe ("), "{stderr}");
}

#[test]
fn says_which_ffmpeg_tool_is_missing() {
    let scratch = Scratch::new("tools");
    let subtitle = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let missing = scratch.path("no-such-program");
    let present = Path::new(env!("CARGO_BIN_EXE_rustcue"));

    for (ffmpeg, ffprobe, expected) in [
        (present, missing.as_path(), "ffprobe ("),
        (missing.as_path(), present, "cannot run ffmpeg ("),
        (missing.as_path(), missing.as_path(), "cannot run ffmpeg ("),
    ] {
        let output = Command::new(present)
            .args([&scratch.path("movie.mp4"), &subtitle, &scratch.path("output.srt")])
            .env("RUSTCUE_FFMPEG_PATH", ffmpeg)
            .env("RUSTCUE_FFPROBE_PATH", ffprobe)
            .stdin(Stdio::null())
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(4), "{stdout}");
        assert!(stdout.contains(expected), "{stdout}");
        assert!(stdout.contains("RUSTCUE_FFMPEG_PATH"), "{stdout}");
        assert!(stdout.contains("RUSTCUE_FFPROBE_PATH"), "{stdout}");
        assert!(!stdout.contains("caused by"), "{stdout}");
    }
}

#[test]
fn prints_usage_and_exits_when_started_without_arguments() {
    let output = rustcue(&[], &[]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("Run it from a terminal"), "{stdout}");
    assert!(stdout.contains("Usage:"), "{stdout}");
    assert!(!stdout.contains("Press Enter"), "{stdout}");
}

/// Start times in seconds of the spoken lines in the reference; the file to fix is `LATE` behind.
const SPEECH: [u32; 4] = [100, 117, 141, 180];
const LATE: u32 = 5;
/// Start times of lines that are already in place in both files. There are more of them than spoken
/// lines, so they decide the offset whenever they take part in matching.
const OTHERS: [u32; 8] = [300, 320, 345, 375, 410, 450, 495, 545];

fn srt(cues: &[(u32, &str)]) -> String {
    cues.iter()
        .enumerate()
        .map(|(i, (start, text))| {
            let time = |seconds: u32| format!("00:{:02}:{:02},000", seconds / 60, seconds % 60);
            format!("{}\n{} --> {}\n{text}\n\n", i + 1, time(*start), time(start + 2))
        })
        .collect()
}

fn speech_and_others<'a>(speech_delay: u32, others: &[&'a str]) -> Vec<(u32, &'a str)> {
    let speech = SPEECH.iter().map(|start| (start + speech_delay, "Where were you?"));
    let others = OTHERS
        .iter()
        .zip(others.iter().cycle())
        .map(|(start, text)| (*start, *text));
    speech.chain(others).collect()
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

fn sync_folder(folder: &Path, ffmpeg: Option<&Path>, flags: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustcue"));
    if let Some(program) = ffmpeg {
        command.env("RUSTCUE_FFMPEG_PATH", program);
        command.env("RUSTCUE_FFPROBE_PATH", program);
    }
    command
        .arg("--folder")
        .arg(folder)
        .args(flags)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn folder_sync_reports_every_failure_and_leaves_the_files_alone() {
    let scratch = Scratch::new("folder-failures");
    for name in ["a.mkv", "b.mkv"] {
        scratch.file(name, "not a video");
    }
    let subtitles = ["a.en.srt", "b.srt", "other.srt"].map(|name| scratch.file(name, TWO_CUE_REFERENCE));

    // rustcue itself stands in for ffmpeg: it can be started, but it cannot read videos
    let output = sync_folder(&scratch.0, Some(Path::new(env!("CARGO_BIN_EXE_rustcue"))), &[]);

    let stdout = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("0 synced, 0 unchanged, 2 failed, 1 skipped"),
        "{stdout}"
    );
    assert!(stdout.contains("no video with this name"), "{stdout}");
    for subtitle in subtitles {
        assert_eq!(fs::read_to_string(subtitle).unwrap(), TWO_CUE_REFERENCE);
    }
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 5);
}

#[test]
fn folder_sync_reports_an_ambiguous_pair_without_attempting_it() {
    let scratch = Scratch::new("folder-ambiguous");
    scratch.file("movie.mkv", "unused");
    scratch.file("movie.mp4", "unused");
    let subtitle = scratch.file("movie.en.srt", TWO_CUE_REFERENCE);
    let output = sync_folder(&scratch.0, None, &[]);
    let stdout = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("fits several videos"), "{stdout}");
    assert!(
        stdout.contains("0 synced, 0 unchanged, 0 failed, 1 skipped"),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(subtitle).unwrap(), TWO_CUE_REFERENCE);
}

#[test]
fn recursive_folder_sync_pairs_files_within_each_subfolder() {
    let scratch = Scratch::new("folder-recursive");
    for season in ["Season 1", "Season 2/extras"] {
        fs::create_dir_all(scratch.path(season)).unwrap();
    }
    scratch.file("Season 1/a.mkv", "not a video");
    scratch.file("Season 1/a.en.srt", TWO_CUE_REFERENCE);
    scratch.file("Season 2/extras/b.mkv", "not a video");
    scratch.file("Season 2/extras/b.srt", TWO_CUE_REFERENCE);
    // The video with this name is in another folder, so it is not a match.
    scratch.file("Season 2/a.srt", TWO_CUE_REFERENCE);
    let stand_in = Path::new(env!("CARGO_BIN_EXE_rustcue"));

    let flat = sync_folder(&scratch.0, Some(stand_in), &[]);
    let log = String::from_utf8_lossy(&flat.stderr);
    assert!(log.contains("0 synced, 0 unchanged, 0 failed, 0 skipped"), "{log}");

    let output = sync_folder(&scratch.0, Some(stand_in), &["--recursive"]);
    let log = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{log}");
    assert!(log.contains("0 synced, 0 unchanged, 2 failed, 1 skipped"), "{log}");
    assert!(log.contains("no video with this name"), "{log}");
}

#[cfg(unix)]
#[test]
fn recursive_folder_sync_does_not_follow_linked_folders() {
    let scratch = Scratch::new("folder-recursive-link");
    fs::create_dir(scratch.path("show")).unwrap();
    scratch.file("show/a.srt", TWO_CUE_REFERENCE);
    std::os::unix::fs::symlink(&scratch.0, scratch.path("show/loop")).unwrap();

    let output = sync_folder(&scratch.0, None, &["--recursive"]);
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("0 synced, 0 unchanged, 0 failed, 1 skipped"), "{log}");
}

#[test]
fn recursive_needs_a_folder() {
    let file = Path::new("a.srt");
    let output = rustcue(&[file, file, file], &["--recursive"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn folder_cannot_be_combined_with_file_arguments() {
    let file = Path::new("a.srt");
    let output = rustcue(&[file, file, file], &["--folder", "."]);
    assert_eq!(output.status.code(), Some(2));
}

/// A mono 16-bit WAV file with a buzzing, speech-like sound at the given times.
fn wav_with_speech(speech: &[(u32, u32)], seconds: u32) -> Vec<u8> {
    const RATE: u32 = 8000;
    let samples = (0..seconds * RATE).flat_map(|i| {
        let time = f64::from(i) / f64::from(RATE);
        let is_speech = speech
            .iter()
            .any(|&(start, end)| (f64::from(start)..f64::from(end)).contains(&time));
        let voice: f64 = (1..=20)
            .map(|harmonic| (std::f64::consts::TAU * 140. * f64::from(harmonic) * time).sin() / f64::from(harmonic))
            .sum();
        let loudness = 0.6 + 0.4 * (std::f64::consts::TAU * 4. * time).sin();
        let sample = if is_speech { voice * loudness * 9000. } else { 0. };
        (sample as i16).to_le_bytes()
    });
    let data: Vec<u8> = samples.collect();

    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend([1_u16, 1].iter().flat_map(|value| value.to_le_bytes()));
    wav.extend([RATE, RATE * 2].iter().flat_map(|value| value.to_le_bytes()));
    wav.extend([2_u16, 16].iter().flat_map(|value| value.to_le_bytes()));
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    wav
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn missing_late_speech_warns_and_folder_sync_skips_the_file() {
    let scratch = Scratch::new("missing-late-speech");
    let voice = scratch.path("voice.mkv");
    fs::write(&voice, wav_with_speech(&[(5, 8), (12, 16), (21, 24)], 95)).unwrap();
    let expected = [
        (5000, 7900),
        (12_000, 15_900),
        (21_000, 23_900),
        (70_000, 73_000),
        (85_000, 89_000),
    ];
    let shifted: Vec<_> = expected.iter().map(|&(a, b)| (a + 3300, b + 3300)).collect();
    let original = timed_srt(&shifted);
    let input = scratch.file("voice.srt", &original);
    let fixed = scratch.path("fixed.srt");
    let run = rustcue(&[&voice, &input, &input], &["-g"]);
    assert_eq!(run.status.code(), Some(3));
    assert_eq!(fs::read_to_string(&input).unwrap(), original);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("warn: low confidence alignment"), "{stderr}");
    assert!(stderr.contains("--no-split"), "{stderr}");
    let json_run = rustcue(&[&voice, &input, &fixed], &["--json", "--dry-run", "-g"]);
    assert_eq!(json_run.status.code(), Some(3));
    let result: serde_json::Value = serde_json::from_slice(&json_run.stdout).unwrap();
    assert_eq!(result["status"], "low_confidence");
    assert_eq!(result["confidence"], "low");
    let offsets = result["offsets_ms"].as_array().unwrap();
    assert_eq!(offsets.len(), expected.len());
    for offset in offsets {
        let error = (offset.as_i64().unwrap() + 3300).abs();
        assert!(error <= 350, "cue error: {error} ms");
    }
    assert!(!result["warnings"].as_array().unwrap().is_empty());
    assert!(!fixed.exists());
    let json_run = rustcue(&[&voice, &input, &input], &["--json", "-g"]);
    assert_eq!(json_run.status.code(), Some(3));
    let result: serde_json::Value = serde_json::from_slice(&json_run.stdout).unwrap();
    assert_eq!(result["written"], false);
    assert_eq!(fs::read_to_string(&input).unwrap(), original);

    let run = sync_folder(&scratch.0, None, &[]);
    assert_success(&run);
    let stdout = String::from_utf8_lossy(&run.stderr);
    assert!(stdout.contains("1 skipped"), "{stdout}");
    assert!(
        stdout.contains("voice.srt") && stdout.contains("low confidence"),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(input).unwrap(), original);
    assert!(!scratch.path("voice.srt.bak").exists());

    let run = rustcue(
        &[&voice, &scratch.path("voice.srt"), &fixed],
        &["--json", "-g", "--allow-low-confidence"],
    );
    assert_success(&run);
    let result: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(result["status"], "low_confidence");
    assert_eq!(result["written"], true);
    assert!(!result["warnings"].as_array().unwrap().is_empty());
    assert!(fixed.exists());
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn a_cut_in_media_can_look_like_a_framerate_change() {
    let scratch = Scratch::new("media-cut-and-rate");
    let speech = [(5, 10), (13, 24), (60, 67), (69, 83)];
    let voice = scratch.path("voice.wav");
    fs::write(&voice, wav_with_speech(&speech, 86)).unwrap();
    let expected: Vec<_> = speech
        .iter()
        .flat_map(|&(start, end)| {
            (start..end).step_by(3).map(move |time| {
                let start = i64::from(time) * 1000;
                (start, (start + 2700).min(i64::from(end) * 1000))
            })
        })
        .collect();
    let output = scratch.path("fixed.srt");
    for (expected_ratio, cut) in [("1", true), ("25/24", false)] {
        let change = |ms| {
            2800 + if cut {
                ms + if ms >= 60_000 { 7000 } else { 0 }
            } else {
                (ms * 24 + 12) / 25
            }
        };
        let shifted: Vec<_> = expected.iter().map(|&(a, b)| (change(a), change(b))).collect();
        let input = scratch.file("input.srt", &timed_srt(&shifted));
        let run = rustcue(&[&voice, &input, &output], &[]);
        assert_success(&run);
        let stdout = String::from_utf8_lossy(&run.stderr);
        assert!(
            stdout
                .lines()
                .any(|line| line.ends_with(&format!("ratio is {expected_ratio}"))),
            "{stdout}"
        );
        let error = worst_cue_error(&output, &expected);
        assert!(error <= 350, "{expected_ratio}: {error} ms\n{stdout}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn selected_audio_keeps_its_position_on_the_video_timeline() {
    let scratch = Scratch::new("delayed-audio");
    let voice = scratch.path("voice.wav");
    let silent = scratch.path("silent.wav");
    let media = scratch.path("two tracks.mkv");
    let starts = [4, 9, 17, 24];
    let speech: Vec<_> = starts.into_iter().map(|start| (start, start + 2)).collect();
    fs::write(&voice, wav_with_speech(&speech, 30)).unwrap();
    fs::write(&silent, wav_with_speech(&[], 35)).unwrap();
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let generated = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=64x64:r=2",
            "-i",
        ])
        .arg(silent)
        .args(["-itsoffset", "4", "-i"])
        .arg(voice)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
            "-t",
            "35",
        ])
        .arg(&media)
        .output()
        .unwrap();
    assert_success(&generated);

    let late: Vec<_> = starts.into_iter().map(|time| (time + 7, "Spoken line")).collect();
    let subtitle = scratch.file("input.srt", &srt(&late));
    let output = scratch.path("fixed.srt");
    let run = |flags: &[&str]| rustcue(&[&media, &subtitle, &output], flags);
    let silent = run(&["-l", "-g"]);
    assert_eq!(silent.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&silent.stderr).contains("no speech detected"));
    assert!(!output.exists());

    let invalid = run(&["--index", "0"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("available audio indices: [1, 2]"));
    assert!(!output.exists());

    assert_success(&run(&["-l", "-g", "--index", "2"]));
    let truth: Vec<_> = starts
        .into_iter()
        .map(|time| {
            let ms = i64::from(time + 4) * 1000;
            (ms, ms + 2000)
        })
        .collect();
    assert!(worst_cue_error(&output, &truth) < 150);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn automatic_audio_prefers_main_over_mono_commentary() {
    let scratch = Scratch::new("main-audio");
    let voice = scratch.path("voice.wav");
    let media = scratch.path("two tracks.mkv");
    fs::write(&voice, wav_with_speech(&[(1, 3), (5, 7)], 9)).unwrap();
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    assert_success(
        &Command::new(ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&voice)
            .args(["-itsoffset", "3", "-i"])
            .arg(&voice)
            .args([
                "-map",
                "0:a",
                "-map",
                "1:a",
                "-ac:a:0",
                "2",
                "-c:a",
                "pcm_s16le",
                "-disposition:a:0",
                "default",
                "-disposition:a:1",
                "comment",
                "-metadata:s:a:1",
                "title=Director Commentary",
            ])
            .arg(&media)
            .output()
            .unwrap(),
    );

    let extract = |name, index| {
        let dest = scratch.path(name);
        let mut flags = vec!["--force-audio"];
        if let Some(index) = index {
            flags.extend(["--index", index]);
        }
        assert_success(&rustcue(&[&media, Path::new("_"), &dest], &flags));
        fs::read(dest).unwrap()
    };
    let main = extract("main.srt", Some("0"));
    let commentary = extract("commentary.srt", Some("1"));
    assert_ne!(main, commentary);
    assert_eq!(extract("automatic.srt", None), main);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn folder_sync_fixes_subtitles_and_keeps_the_true_original() {
    let starts = [10, 17, 31, 40, 58, 66, 85];
    let late: Vec<(u32, &str)> = starts.iter().map(|start| (start + 5, "Where were you?")).collect();
    let speech: Vec<(u32, u32)> = starts.iter().map(|start| (*start, start + 2)).collect();
    let late = srt(&late);
    let scratch = Scratch::new("folder-sync");
    // FFmpeg probes the generated WAV contents regardless of the video extension.
    fs::write(scratch.path("show.mkv"), wav_with_speech(&speech, 100)).unwrap();
    let subtitle = scratch.file("show.en.srt", &late);
    scratch.file("broken.mkv", "not a video");
    let broken = scratch.file("broken.srt", &late);

    let preview = rustcue(&[], &["--folder", scratch.0.to_str().unwrap(), "--dry-run"]);
    assert_eq!(preview.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&preview.stderr).contains("1 would sync"));
    assert_eq!(fs::read(&subtitle).unwrap(), late.as_bytes());
    assert!(!scratch.path("show.en.srt.bak").exists());
    let output = sync_folder(&scratch.0, None, &[]);
    let stdout = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("1 synced, 0 unchanged, 1 failed, 0 skipped"),
        "{stdout}"
    );
    assert_eq!(fs::read(scratch.path("show.en.srt.bak")).unwrap(), late.as_bytes());
    assert_eq!(fs::read(&broken).unwrap(), late.as_bytes());
    let aligned = fs::read_to_string(&subtitle).unwrap();
    let first_line_start = &aligned.lines().nth(1).unwrap()[..12];
    assert!(
        ("00:00:09,800".."00:00:10,200").contains(&first_line_start),
        "{first_line_start}"
    );
    // The aligned file is not touched again, although aligning it once more moves cues slightly.
    fs::remove_file(scratch.path("broken.mkv")).unwrap();
    let again = sync_folder(&scratch.0, None, &[]);
    let stdout = String::from_utf8_lossy(&again.stderr);
    assert_success(&again);
    assert!(
        stdout.contains("0 synced, 1 unchanged, 0 failed, 1 skipped"),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(&subtitle).unwrap(), aligned);
    assert!(!scratch.path("show.en.srt.bak2").exists());
}

#[test]
fn json_result_and_dry_run_are_machine_readable() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("json-result");
    let output = scratch.path("output.srt");
    let run = rustcue(
        &[&data.join("reference.srt"), &data.join("offset.srt"), &output],
        &["--json", "--dry-run", "--no-split", "-g"],
    );
    assert_success(&run);
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["status"], "done");
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["written"], false);
    assert_eq!(value["output_path"], output.to_string_lossy().as_ref());
    assert!(value["backup_path"].is_null());
    assert_eq!(value["split_count"], 0);
    assert!(!value["offsets_ms"].as_array().unwrap().is_empty());
    assert!(value["warnings"].is_array());
    assert!(!output.exists());
    let run = rustcue(
        &[&data.join("reference.srt"), &data.join("split.srt"), &output],
        &["--json", "-g"],
    );
    assert_success(&run);
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["written"], true);
    assert!(value["split_count"].as_u64().unwrap() > 0);
    let warnings = value["warnings"].as_array().unwrap();
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.as_str().unwrap().contains("timing changes at"))
            .count(),
        value["split_count"].as_u64().unwrap() as usize
    );
    assert!(String::from_utf8_lossy(&run.stderr).contains("timing changes at"));
    assert!(output.exists());
}

#[test]
fn max_offset_accounts_for_framerate_scaling() {
    let scratch = Scratch::new("max-offset-rate");
    let mut state = 3_i64;
    let mut next = |limit| {
        state = state * 48_271 % 2_147_483_647;
        state % limit
    };
    let cues: Vec<_> = (0..180)
        .map(|i| {
            let start = 5000 + i * 20_600 + next(16_600);
            (start, start + 450 + next(2350))
        })
        .collect();
    let input: Vec<_> = cues
        .iter()
        .map(|&(a, b)| {
            (
                (a as f64 * 24. / 25.).round() as i64 + 1337,
                (b as f64 * 24. / 25.).round() as i64 + 1337,
            )
        })
        .collect();
    let reference = scratch.file("reference.srt", &timed_srt(&cues));
    let input = scratch.file("input.srt", &timed_srt(&input));
    let output = scratch.path("output.srt");
    let result = rustcue(&[&reference, &input, &output], &["--max-offset", "10", "--json"]);
    assert_eq!(result.status.code(), Some(3), "{:?}", result);
    assert!(!output.exists());
}

#[test]
fn max_offset_refuses_alignments_that_move_cues_too_far() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("max-offset");
    // offset.srt is the reference shifted by +1200 ms.
    let reference = data.join("reference.srt");
    let input = data.join("offset.srt");
    let output = scratch.path("output.srt");

    // A limit above the shift is applied as usual.
    let run = rustcue(
        &[&reference, &input, &output],
        &["--max-offset", "2", "--no-split", "-g"],
    );
    assert_success(&run);
    assert!(output.is_file());
    fs::remove_file(&output).unwrap();

    // Only more than the limit is refused, so exactly 1.2 s is still applied.
    let run = rustcue(
        &[&reference, &input, &output],
        &["--max-offset", "1.2", "--no-split", "-g"],
    );
    assert_success(&run);
    assert!(output.is_file());
    fs::remove_file(&output).unwrap();

    // A smaller limit refuses the result with the low-confidence exit code,
    // even without --dry-run and even without --json.
    let run = rustcue(
        &[&reference, &input, &output],
        &["--max-offset", "1", "--no-split", "-g", "--json"],
    );
    assert_eq!(run.status.code(), Some(3));
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["status"], "low_confidence");
    assert_eq!(value["confidence"], "low");
    assert_eq!(value["written"], false);
    assert!(
        value["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().is_some_and(|w| w.contains("--max-offset"))),
        "{value}"
    );
    assert!(!output.exists());

    let run = rustcue(
        &[&reference, &input, &output],
        &["--max-offset", "1", "--no-split", "-g"],
    );
    assert_eq!(run.status.code(), Some(3));
    assert!(!output.exists());
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("warn: low confidence alignment"), "{stderr}");
    assert!(
        stderr.contains("not written") && stderr.contains("--allow-low-confidence"),
        "{stderr}"
    );

    // A dry run reports the refusal too, without writing.
    let run = rustcue(
        &[&reference, &input, &output],
        &["--max-offset", "1", "--no-split", "-g", "--dry-run", "--json"],
    );
    assert_eq!(run.status.code(), Some(3));
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["dry_run"], true);
    assert!(!String::from_utf8_lossy(&run.stderr).contains("--allow-low-confidence"));
    assert!(!output.exists());
}

#[test]
fn rejects_a_max_offset_that_is_not_a_finite_number_of_seconds() {
    expect_argument_error(
        "max-offset-negative",
        "--max-offset=-1",
        "non-negative number for 'max-offset'",
    );
    expect_argument_error(
        "max-offset-nan",
        "--max-offset=nan",
        "non-negative number for 'max-offset'",
    );
    expect_argument_error(
        "max-offset-garbage",
        "--max-offset=soon",
        "argument 'max-offset' with value 'soon' could not be parsed",
    );
}

#[test]
fn allow_low_confidence_writes_a_flagged_result_and_preserves_json_warning() {
    let scratch = Scratch::new("allow-low-confidence");
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);
    let input = scratch.file("input.srt", &timed_srt(&[(6000, 7000), (8000, 9000)]));
    let output = scratch.path("out.srt");
    let run = rustcue(
        &[&reference, &input, &output],
        &[
            "--max-offset",
            "1",
            "--no-split",
            "-g",
            "--json",
            "--allow-low-confidence",
        ],
    );
    assert_success(&run);
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["status"], "low_confidence");
    assert_eq!(value["written"], true);
    assert!(output.exists());
    let preview = scratch.path("preview.srt");
    let run = rustcue(
        &[&reference, &input, &preview],
        &[
            "--max-offset",
            "1",
            "--no-split",
            "-g",
            "--json",
            "--allow-low-confidence",
            "--dry-run",
        ],
    );
    assert_success(&run);
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["written"], false);
    assert!(!preview.exists());
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn max_offset_can_skip_a_folder_sync() {
    let scratch = Scratch::new("max-offset-folder");
    // FFmpeg probes the generated WAV contents regardless of the video extension.
    let voice = scratch.path("voice.mkv");
    fs::write(&voice, wav_with_speech(&[(5, 8), (12, 16), (21, 24)], 30)).unwrap();
    let expected = [(5000, 7900), (12_000, 15_900), (21_000, 23_900)];
    let shifted: Vec<_> = expected.iter().map(|&(a, b)| (a + 3300, b + 3300)).collect();
    let shifted_srt = timed_srt(&shifted);
    let subtitle = scratch.file("voice.srt", &shifted_srt);

    // The one-second limit refuses the 3.3-second shift: the file is skipped and untouched.
    let run = sync_folder(&scratch.0, None, &["-g", "--max-offset", "1"]);
    assert_success(&run);
    let stdout = String::from_utf8_lossy(&run.stderr);
    assert!(stdout.contains("1 skipped"), "{stdout}");
    assert!(
        stdout.contains("voice.srt") && stdout.contains("low confidence"),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(subtitle).unwrap(), shifted_srt);
    assert!(!scratch.path("voice.srt.bak").exists());

    // A larger limit applies the same alignment.
    let run = sync_folder(&scratch.0, None, &["-g", "--max-offset", "10"]);
    assert_success(&run);
    let stdout = String::from_utf8_lossy(&run.stderr);
    assert!(stdout.contains("1 synced"), "{stdout}");
    assert!(scratch.path("voice.srt.bak").exists());
}

#[test]
fn json_errors_are_reported_and_missing_tools_have_their_own_code() {
    let scratch = Scratch::new("json-errors");
    let input = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let output = scratch.path("output.srt");
    let bad_args = rustcue(&[], &["--json", "--unknown"]);
    assert_eq!(bad_args.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&bad_args.stdout).unwrap();
    assert_eq!(value["exit_code"], 2);
    let bad = rustcue(&[&scratch.path("missing.srt"), &input, &output], &["--json"]);
    assert_eq!(bad.status.code(), Some(1));
    let value: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(value["status"], "error");
    assert_eq!(value["exit_code"], 1);
    let missing = scratch.path("missing-tool");
    let run = Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .args([&scratch.path("movie.mkv"), &input, &output])
        .arg("--json")
        .env("RUSTCUE_FFMPEG_PATH", &missing)
        .env("RUSTCUE_FFPROBE_PATH", &missing)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(4));
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(value["exit_code"], 4);
    assert!(!output.exists());
}

#[test]
fn alass_callers_options_and_shift_report_work() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("alass-callers");
    let reference = data.join("reference.srt");
    let input = data.join("offset.srt");
    let output = scratch.path("output.srt");
    // Representative options constructed by AutoSubSync, SubSyncr, arrsubsync,
    // subsyncarr and Bazarr. All use three positional paths.
    let options: &[&[&str]] = &[
        &[],
        &["-g"],
        &[
            "--encoding-inc",
            "utf-8",
            "--encoding-ref",
            "utf-8",
            "--split-penalty",
            "7",
        ],
        &[
            "--encoding-inc",
            "utf-8",
            "--no-split",
            "--speed-optimization",
            "0",
            "--interval",
            "2",
            "--allow-negative-timestamps",
            "--disable-fps-guessing",
        ],
        &["--split-penalty", "10", "--speed-optimization=0"],
        &["--no-split", "--encoding-inc", "windows-1252"],
        &["--statistics-required-tag", "example"],
        &["-t", "example"],
    ];
    for args in options {
        let run = rustcue(&[&reference, &input, &output], args);
        assert_success(&run);
        assert!(output.is_file(), "{args:?}");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            combined.contains("shifted block of ") && combined.contains(" by "),
            "{args:?}: {combined}"
        );
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn embedded_tracks_are_selected_and_can_be_overridden() {
    let scratch = Scratch::new("embedded-track");
    let speech: Vec<_> = (0..14).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues: Vec<_> = speech
        .iter()
        .map(|&(a, b)| (a as i64 * 1000, b as i64 * 1000))
        .collect();
    let delayed: Vec<_> = cues.iter().map(|&(a, b)| (a + 1000, b + 1000)).collect();
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 60)).unwrap();
    let good = scratch.file("good.srt", &timed_srt(&cues));
    let forced = scratch.file("forced.srt", &timed_srt(&cues[..3]));
    let input = scratch.file("movie.en.srt", &timed_srt(&delayed));
    let video = scratch.path("movie.mkv");
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let generated = Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-i"])
        .arg(&wav)
        .arg("-i")
        .arg(&forced)
        .arg("-i")
        .arg(&good)
        .args([
            "-map",
            "0:a",
            "-map",
            "1:s",
            "-map",
            "2:s",
            "-c:a",
            "pcm_s16le",
            "-c:s",
            "srt",
            "-disposition:s:0",
            "forced",
            "-disposition:s:1",
            "default",
        ])
        .arg(&video)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let output_path = scratch.path("out.srt");
    let listed = rustcue(&[], &["--list-tracks", video.to_str().unwrap(), "--json"]);
    assert_success(&listed);
    let listing: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listing["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(listing["tracks"][0]["forced"], true);
    let result = rustcue(&[&video, &input, &output_path], &["--json", "--no-split", "-g"]);
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["reference"], "embedded subtitle stream 2");
    assert!(worst_cue_error(&output_path, &cues) <= 10);
    let unrelated = scratch.file(
        "unrelated.srt",
        &timed_srt(&[(200_000, 201_000), (210_000, 211_000), (220_000, 221_000)]),
    );
    for json_mode in [false, true] {
        for allow in [false, true] {
            let target = scratch.path(&format!("review-{json_mode}-{allow}.srt"));
            let mut flags = vec!["--subtitle-track", "2", "--no-split", "-g"];
            if json_mode {
                flags.push("--json");
            }
            if allow {
                flags.push("--allow-low-confidence");
            }
            let run = rustcue(&[&video, &unrelated, &target], &flags);
            assert_eq!(
                run.status.code(),
                Some(if allow { 0 } else { 3 }),
                "{}",
                String::from_utf8_lossy(&run.stderr)
            );
            assert_eq!(target.exists(), allow);
        }
    }
    let explicit = rustcue(
        &[&video, &input, &output_path],
        &["--json", "--subtitle-track", "1", "--no-split", "-g"],
    );
    let json: serde_json::Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert_eq!(json["reference"], "embedded subtitle stream 1");
    let audio = rustcue(
        &[&video, &input, &output_path],
        &["--json", "--force-audio", "--no-split", "-g"],
    );
    let json: serde_json::Value = serde_json::from_slice(&audio.stdout).unwrap();
    assert_eq!(json["reference"], "audio");
    let folder = sync_folder(&scratch.0, None, &["--dry-run", "--no-split", "-g"]);
    assert!(String::from_utf8_lossy(&folder.stderr).contains("embedded subtitle stream 2"));
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn media_is_probed_once_for_embedded_tracks_and_audio() {
    let scratch = Scratch::new("probe-once");
    let root = &scratch.0;
    let speech = [(1, 2), (4, 5), (8, 10), (13, 15)];
    fs::write(root.join("talk.wav"), wav_with_speech(&speech, 17)).unwrap();
    let late: Vec<_> = speech
        .iter()
        .map(|&(start, end)| (i64::from(start) * 1000 + 800, i64::from(end) * 1000 + 800))
        .collect();
    fs::write(root.join("late.srt"), timed_srt(&late)).unwrap();

    // Counts every start of ffprobe and passes it on to the real program.
    let counted = root.join("probes.txt");
    let real = std::env::var("RUSTCUE_FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".into());
    let wrapper = if cfg!(windows) {
        let script = format!("@echo x>>\"{}\"\r\n@\"{real}\" %*\r\n", counted.display());
        let path = root.join("ffprobe-count.cmd");
        fs::write(&path, script).unwrap();
        path
    } else {
        let script = format!("#!/bin/sh\necho x >> '{}'\nexec '{real}' \"$@\"\n", counted.display());
        let path = root.join("ffprobe-count");
        fs::write(&path, script).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        path
    };
    for flags in [&[][..], &["--force-audio"], &["--index", "0"]] {
        let _ = fs::remove_file(&counted);
        let run = Command::new(env!("CARGO_BIN_EXE_rustcue"))
            .current_dir(root)
            .args(["talk.wav", "late.srt", "out.srt", "--allow-low-confidence", "-l", "-g"])
            .args(flags)
            .env("RUSTCUE_FFPROBE_PATH", &wrapper)
            .output()
            .unwrap();
        assert_success(&run);
        assert_eq!(fs::read_to_string(&counted).unwrap().lines().count(), 1, "{flags:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn unusable_embedded_tracks_fall_back_to_audio() {
    let scratch = Scratch::new("embedded-reject");
    let speech: Vec<_> = (0..14).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues: Vec<_> = speech
        .iter()
        .map(|&(a, b)| (a as i64 * 1000, b as i64 * 1000))
        .collect();
    let delayed: Vec<_> = cues.iter().map(|&(a, b)| (a + 2000, b + 2000)).collect();
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 60)).unwrap();
    let input = scratch.file("input.srt", &timed_srt(&cues));
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    for (name, track, disposition, title) in [
        ("forced", timed_srt(&cues), "forced", ""),
        ("sparse", timed_srt(&cues[..3]), "0", ""),
        ("signs", timed_srt(&cues), "0", "Signs and songs"),
        ("wrong", timed_srt(&delayed), "0", ""),
    ] {
        let track = scratch.file(&format!("{name}.srt"), &track);
        let video = scratch.path(&format!("{name}.mkv"));
        let generated = Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-i"])
            .arg(&wav)
            .arg("-i")
            .arg(&track)
            .args([
                "-map",
                "0:a",
                "-map",
                "1:s",
                "-c:a",
                "pcm_s16le",
                "-c:s",
                "srt",
                "-disposition:s:0",
                disposition,
                "-metadata:s:s:0",
                &format!("title={title}"),
            ])
            .arg(&video)
            .output()
            .unwrap();
        assert!(
            generated.status.success(),
            "{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        let output = rustcue(
            &[&video, &input, &scratch.path("out.srt")],
            &["--json", "--no-split", "-g"],
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json["reference"],
            "audio",
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn supported_embedded_text_codecs_in_video_containers() {
    let scratch = Scratch::new("embedded-formats");
    let speech: Vec<_> = (0..14).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues: Vec<_> = speech
        .iter()
        .map(|&(a, b)| (a as i64 * 1000, b as i64 * 1000))
        .collect();
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 60)).unwrap();
    let sub = scratch.file("input.srt", &timed_srt(&cues));
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    for (container, codec) in [("mkv", "srt"), ("mkv", "ass"), ("mkv", "webvtt"), ("mp4", "mov_text")] {
        let video = scratch.path(&format!("{codec}.{container}"));
        let generated = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=32x32:r=1:d=60",
                "-i",
            ])
            .arg(&wav)
            .arg("-i")
            .arg(&sub)
            .args([
                "-map", "0:v", "-map", "1:a", "-map", "2:s", "-c:v", "mpeg4", "-c:a", "aac", "-c:s", codec,
            ])
            .arg(&video)
            .output()
            .unwrap();
        assert!(
            generated.status.success(),
            "{codec}: {}",
            String::from_utf8_lossy(&generated.stderr)
        );
        let result = rustcue(
            &[&video, &sub, &scratch.path("out.srt")],
            &["--json", "--no-split", "-g"],
        );
        assert_success(&result);
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            json["reference"],
            "embedded subtitle stream 2",
            "{codec}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn rejects_an_embedded_track_with_a_bad_section_between_audio_samples() {
    let scratch = Scratch::new("embedded-local-error");
    let speech: Vec<_> = (0..44).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues: Vec<_> = speech
        .iter()
        .map(|&(a, b)| (i64::from(a) * 1000, i64::from(b) * 1000))
        .collect();
    let mut bad = cues.clone();
    for (start, end) in &mut bad[10..19] {
        *start += 2000;
        *end += 2000;
    }
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 180)).unwrap();
    let track = scratch.file("wrong.srt", &timed_srt(&bad));
    let input = scratch.file("input.srt", &timed_srt(&cues));
    let video = scratch.path("movie.mkv");
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let generated = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(&wav)
        .arg("-i")
        .arg(&track)
        .args(["-map", "0:a", "-map", "1:s", "-c", "copy"])
        .arg(&video)
        .output()
        .unwrap();
    assert_success(&generated);
    let output = scratch.path("out.srt");
    let result = rustcue(&[&video, &input, &output], &["--json", "--no-split", "-g"]);
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["reference"], "audio");
    assert!(worst_cue_error(&output, &cues) <= 200);
}

#[test]
#[ignore = "needs ffprobe; run with --include-ignored"]
fn lists_tracks_for_a_filename_beginning_with_a_dash() {
    let scratch = Scratch::new("embedded-relative-path");
    fs::write(scratch.path("-voice.wav"), wav_with_speech(&[(1, 3)], 4)).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .current_dir(&scratch.0)
        .args(["--list-tracks=-voice.wav", "--json"])
        .output()
        .unwrap();
    assert_success(&result);
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["tracks"], serde_json::json!([]));
}

#[test]
fn list_tracks_reports_an_unavailable_probe() {
    let scratch = Scratch::new("list-tracks-missing-tool");
    let media = scratch.file("movie.mkv", "");
    let result = Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .arg("--list-tracks")
        .arg(media)
        .arg("--json")
        .env("RUSTCUE_FFPROBE_PATH", scratch.path("missing-tool"))
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["exit_code"], 4);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn explicit_selection_reports_an_unavailable_extractor() {
    let scratch = Scratch::new("explicit-track-missing-tool");
    let cues = [(2000, 4000), (7000, 9000)];
    let sub = scratch.file("input.srt", &timed_srt(&cues));
    let media = scratch.path("subtitles.mkv");
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let generated = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(&sub)
        .args(["-c:s", "srt"])
        .arg(&media)
        .output()
        .unwrap();
    assert_success(&generated);
    let output = scratch.file("out.srt", "existing subtitle");
    let result = Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .args([&media, &sub, &output])
        .args(["--subtitle-track", "0", "--json"])
        .env("RUSTCUE_FFMPEG_PATH", scratch.path("missing-tool"))
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "existing subtitle");
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn limits_automatic_track_attempts_but_allows_an_explicit_late_track() {
    let scratch = Scratch::new("many-embedded-tracks");
    let speech: Vec<_> = (0..14).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues: Vec<_> = speech
        .iter()
        .map(|&(a, b)| (i64::from(a) * 1000, i64::from(b) * 1000))
        .collect();
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 60)).unwrap();
    let sparse = scratch.file("sparse.srt", &timed_srt(&cues[..2]));
    let good = scratch.file("input.srt", &timed_srt(&cues));
    let media = scratch.path("movie.mkv");
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let mut generate = Command::new(ffmpeg);
    generate
        .args(["-v", "error", "-i"])
        .arg(wav)
        .arg("-i")
        .arg(sparse)
        .arg("-i")
        .arg(&good)
        .args(["-map", "0:a"]);
    for _ in 0..17 {
        generate.args(["-map", "1:s"]);
    }
    assert_success(
        &generate
            .args(["-map", "2:s", "-c", "copy"])
            .arg(&media)
            .output()
            .unwrap(),
    );
    let listed = rustcue(&[], &["--list-tracks", media.to_str().unwrap(), "--json"]);
    assert_success(&listed);
    let listing: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listing["tracks"].as_array().unwrap().len(), 18);
    assert_eq!(listing["tracks"][17]["index"], 18);

    let output = scratch.path("out.srt");
    for (flags, reference) in [
        (&["--json", "--no-split", "-g"][..], "audio"),
        (
            &["--json", "--no-split", "-g", "--subtitle-track", "18"][..],
            "embedded subtitle stream 18",
        ),
    ] {
        let result = rustcue(&[&media, &good, &output], flags);
        assert_success(&result);
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(json["reference"], reference);
        assert!(worst_cue_error(&output, &cues) <= 200);
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn damaged_mp3_with_small_midstream_glitch_can_be_used() {
    let scratch = Scratch::new("damaged-mp3");
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&[(2, 4), (7, 9), (13, 16), (20, 22)], 28)).unwrap();
    let mp3 = scratch.path("voice.mp3");
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    assert_success(
        &Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-i"])
            .arg(&wav)
            .arg(&mp3)
            .output()
            .unwrap(),
    );
    let mut data = fs::read(&mp3).unwrap();
    let middle = data.len() / 2;
    data[middle..middle + 600].fill(0);
    fs::write(&mp3, data).unwrap();
    let input = scratch.file(
        "input.srt",
        &timed_srt(&[(2000, 4000), (7000, 9000), (13000, 16000), (20000, 22000)]),
    );
    let output = scratch.path("out.srt");
    let result = rustcue(&[&mp3, &input, &output], &["--force-audio", "--no-split", "-g"]);
    assert_success(&result);
    assert!(output.exists());
    assert!(String::from_utf8_lossy(&result.stderr).contains("decode"));
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn audio_shorter_than_its_video_is_accepted_with_a_warning() {
    let scratch = Scratch::new("short-audio-track");
    let speech = [(2, 4), (7, 9), (13, 16), (20, 22)];
    let wav = scratch.path("voice.wav");
    fs::write(&wav, wav_with_speech(&speech, 28)).unwrap();
    let input = scratch.file(
        "input.srt",
        &timed_srt(&[(2000, 4000), (7000, 9000), (13000, 16000), (20000, 22000)]),
    );
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    // Matroska stores no per-stream duration, so only the longer video length is known.
    for (name, delay) in [("early-end", "0"), ("late-start", "5")] {
        let media = scratch.path(&format!("{name}.mkv"));
        assert_success(
            &Command::new(&ffmpeg)
                .args(["-v", "error", "-f", "lavfi", "-t", "60", "-i", "color=s=64x64:r=5"])
                .args(["-itsoffset", delay, "-i"])
                .arg(&wav)
                .args(["-c:v", "mpeg4", "-c:a", "pcm_s16le"])
                .arg(&media)
                .output()
                .unwrap(),
        );
        let output = scratch.path(&format!("{name}.srt"));
        let result = rustcue(&[&media, &input, &output], &["--force-audio", "--no-split", "-g"]);
        assert_success(&result);
        assert!(output.exists());
        assert!(String::from_utf8_lossy(&result.stderr).contains("shorter than the reported duration"));
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn truncated_audio_does_not_replace_an_existing_subtitle() {
    let scratch = Scratch::new("truncated-audio");
    let speech = [(2, 4), (7, 9), (13, 16), (20, 22)];
    let cues = [(2000, 4000), (7000, 9000), (13000, 16000), (20000, 22000)];
    let mut wav = wav_with_speech(&speech, 28);
    wav.truncate(wav.len() - 101);
    let audio = scratch.path("truncated.wav");
    fs::write(&audio, wav).unwrap();
    let input = scratch.file("input.srt", &timed_srt(&cues));
    let output = scratch.file("out.srt", "existing subtitle");
    let result = rustcue(
        &[&audio, &input, &output],
        &["--json", "--force-audio", "--no-split", "-g"],
    );
    assert_eq!(
        result.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "existing subtitle");
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn incomplete_matroska_does_not_replace_an_existing_subtitle() {
    let scratch = Scratch::new("truncated-matroska");
    let audio = scratch.path("voice.wav");
    fs::write(&audio, wav_with_speech(&[(2, 4), (7, 9), (13, 16)], 28)).unwrap();
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    let media = scratch.path("complete.mkv");
    assert_success(
        &Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(audio)
            .args(["-c", "copy"])
            .arg(&media)
            .output()
            .unwrap(),
    );
    let mut data = fs::read(media).unwrap();
    data.truncate(data.len() * 3 / 4 + 1);
    let truncated = scratch.path("truncated.mkv");
    fs::write(&truncated, data).unwrap();
    let input = scratch.file("input.srt", &timed_srt(&[(2000, 4000), (7000, 9000), (13000, 16000)]));
    let output = scratch.file("out.srt", "existing subtitle");
    let result = rustcue(&[&truncated, &input, &output], &["--json", "--no-split", "-g"]);
    assert_eq!(
        result.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "existing subtitle");
}

#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn rejects_a_cue_ending_well_after_the_audio() {
    let scratch = Scratch::new("cue-past-audio");
    let speech = [(2, 4), (7, 9), (13, 16), (20, 24)];
    let audio = scratch.path("voice.wav");
    fs::write(&audio, wav_with_speech(&speech, 24)).unwrap();
    let input = scratch.file(
        "input.srt",
        &timed_srt(&[(2000, 4000), (7000, 9000), (13000, 16000), (20000, 28000)]),
    );
    let output = scratch.file("out.srt", "existing subtitle");
    let result = rustcue(
        &[&audio, &input, &output],
        &["--json", "--force-audio", "--no-split", "-g"],
    );
    assert_eq!(
        result.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "existing subtitle");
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

#[test]
fn invalid_option_values_are_usage_errors_in_plain_and_json_modes() {
    for flags in [
        vec!["--interval", "0"],
        vec!["--interval", "0", "--json"],
        vec!["--interval", "bad", "--json"],
        vec!["--split-penalty", "1001", "--json"],
    ] {
        let run = rustcue(
            &[
                Path::new("reference.srt"),
                Path::new("input.srt"),
                Path::new("output.srt"),
            ],
            &flags,
        );
        assert_eq!(run.status.code(), Some(2));
        if flags.contains(&"--json") {
            let value: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
            assert_eq!(value["exit_code"], 2);
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_overwrites_pinned_compressed_and_archive_cleared_files() {
    let directory = tempfile::tempdir().unwrap();
    let reference = directory.path().join("reference.srt");
    fs::write(
        &reference,
        "1\n00:00:02,000 --> 00:00:03,000\nA\n\n2\n00:00:05,000 --> 00:00:06,000\nB\n",
    )
    .unwrap();
    for (tool, argument) in [("attrib", "+P"), ("attrib", "-A"), ("compact", "/c")] {
        let target = directory.path().join(format!("{tool}{}.srt", argument.len()));
        fs::write(
            &target,
            "1\n00:00:01,000 --> 00:00:02,000\nA\n\n2\n00:00:04,000 --> 00:00:05,000\nB\n",
        )
        .unwrap();
        let prepared = Command::new(tool).arg(argument).arg(&target).output().unwrap();
        assert!(prepared.status.success(), "{tool} {argument} failed");

        let output = Command::new(env!("CARGO_BIN_EXE_rustcue"))
            .arg(&reference)
            .arg(&target)
            .arg(&target)
            .args(["--no-split", "-g"])
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "{tool} {argument}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fs::read_to_string(&target).unwrap().contains("00:00:02,000"));
    }
}
