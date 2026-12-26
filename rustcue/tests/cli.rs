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
fn output_matches_the_rename_baseline() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("baseline");

    let cases: [(&str, &str, &[&str]); 3] = [
        ("offset", "offset", &["--no-split"]),
        ("split", "split", &[]),
        ("split", "split.no-split", &["--no-split"]),
    ];

    for (input, expected, flags) in cases {
        let output_path = scratch.path(&format!("{expected}.srt"));
        let output = rustcue(
            &[
                &data.join("reference.srt"),
                &data.join(format!("{input}.srt")),
                &output_path,
            ],
            flags,
        );

        assert_success(&output);
        assert_eq!(
            fs::read(&output_path).unwrap(),
            fs::read(data.join(format!("{expected}.before.srt"))).unwrap(),
            "{expected} differs from the baseline"
        );
    }
}

const TWO_CUE_REFERENCE: &str = "1\n00:00:01,000 --> 00:00:02,000\nA\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n\n";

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
            format!("{FIRST}A\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n<i>end</i>\n\n"),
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
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(fs::read_to_string(&output_path).unwrap(), repaired, "{name}");
    }
}

/// Runs rustcue on two copies of the reference and expects it to fail with a normal error message.
fn expect_argument_error(name: &str, flag: &str, expected: &str) {
    let scratch = Scratch::new(name);
    let reference = scratch.file("reference.srt", TWO_CUE_REFERENCE);

    let output = rustcue(&[&reference, &reference, &scratch.path("output.srt")], &[flag]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(1),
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
fn says_which_ffmpeg_tool_is_missing() {
    let scratch = Scratch::new("tools");
    let subtitle = scratch.file("input.srt", TWO_CUE_REFERENCE);
    let missing = scratch.path("no-such-program");
    let present = Path::new(env!("CARGO_BIN_EXE_rustcue"));

    for (ffmpeg, ffprobe, expected) in [
        (present, missing.as_path(), "cannot run ffprobe ("),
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

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{stdout}");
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
