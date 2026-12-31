//! Options, errors, JSON results and replacing an existing output.

use super::*;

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

/// The percentage in a line that AutoSubSync's matcher for alass progress accepts:
/// `^\s*\d+\s*/\s*\d+\s+\[[=>\- ]+\]\s*(\d{1,3}(?:\.\d+)?)\s*%.*$`
pub(crate) fn alass_progress(line: &str) -> Option<u32> {
    let (counts, rest) = line.split_once('[')?;
    let (bar, percent) = rest.split_once(']')?;
    let (position, total) = counts.trim_end().split_once('/')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    (is_number(position.trim())
        && is_number(total.trim())
        && !bar.is_empty()
        && bar.chars().all(|c| "=>- ".contains(c)))
    .then(|| percent.trim().strip_suffix('%')?.parse().ok())?
}

#[test]
fn opt_in_progress_lines_change_nothing_else() {
    let scratch = Scratch::new("alass-progress");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let run = |flags: &[&str], opt_in: bool| {
        let output = scratch.path("fixed.srt");
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustcue"));
        command
            .args([&data.join("reference.srt"), &data.join("offset.srt"), &output])
            .arg("-g")
            .args(flags)
            .env("TERM", "dumb")
            .env_remove("RUSTCUE_ALASS_PROGRESS")
            .stdin(Stdio::null());
        if opt_in {
            command.env("RUSTCUE_ALASS_PROGRESS", "1");
        }
        let result = command.output().unwrap();
        assert_success(&result);
        (
            result.stdout,
            String::from_utf8(result.stderr).unwrap(),
            fs::read(output).unwrap(),
        )
    };
    for flags in [&[][..], &["--json"]] {
        let (stdout, stderr, subtitle) = run(flags, false);
        let with_progress = run(flags, true);
        let percentages: Vec<_> = with_progress.1.lines().filter_map(alass_progress).collect();
        assert!((3..=11).contains(&percentages.len()), "{percentages:?}");
        assert!(percentages.is_sorted_by(|a, b| a < b), "{percentages:?}");
        assert_eq!((percentages[0], percentages.last()), (0, Some(&100)));
        let other_lines: String = with_progress
            .1
            .split_inclusive('\n')
            .filter(|line| alass_progress(line.trim_end()).is_none())
            .collect();
        assert_eq!(
            (with_progress.0, other_lines, with_progress.2),
            (stdout, stderr, subtitle)
        );
    }
}
