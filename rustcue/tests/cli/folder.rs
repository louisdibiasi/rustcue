//! Folder mode.

use super::*;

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
