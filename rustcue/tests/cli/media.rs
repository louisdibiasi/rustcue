//! Audio and embedded subtitles as the reference. Most of these need FFmpeg.

use super::*;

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

/// Asking for progress lines makes rustcue decode without a second process next to it and run
/// batch jobs one by one. Apart from those lines, nothing may differ from a run without them.
#[test]
#[ignore = "needs ffmpeg and ffprobe; run with --include-ignored"]
fn running_processes_side_by_side_changes_no_result_or_message() {
    let scratch = Scratch::new("side-by-side");
    let root = &scratch.0;
    let speech: Vec<_> = (0..14).map(|n| (2 + n * 4, 4 + n * 4)).collect();
    let cues = |delay: i64| -> Vec<_> {
        let ms = |seconds: u32| i64::from(seconds) * 1000 + delay;
        speech.iter().map(|&(start, end)| (ms(start), ms(end))).collect()
    };
    fs::write(root.join("voice.wav"), wav_with_speech(&speech, 60)).unwrap();
    fs::write(root.join("quiet.wav"), wav_with_speech(&[], 60)).unwrap();
    fs::write(root.join("broken.mkv"), "not a video").unwrap();
    scratch.file("late.srt", &timed_srt(&cues(1000)));
    let ffmpeg = std::env::var_os("RUSTCUE_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into());
    for (name, audio, track) in [
        ("good", "voice.wav", cues(0)),
        ("wrong", "voice.wav", cues(2000)),
        ("sparse", "voice.wav", cues(0)[..3].to_vec()),
        ("quiet", "quiet.wav", cues(0)),
    ] {
        let track = scratch.file(&format!("{name}-track.srt"), &timed_srt(&track));
        let generated = Command::new(&ffmpeg)
            .current_dir(root)
            .args(["-v", "error", "-i", audio, "-i"])
            .arg(&track)
            .args(["-map", "0:a", "-map", "1:s", "-c", "copy"])
            .arg(format!("{name}.mkv"))
            .output()
            .unwrap();
        assert_success(&generated);
    }
    let mut cut = fs::read(root.join("good.mkv")).unwrap();
    cut.truncate(cut.len() / 2);
    fs::write(root.join("cut.mkv"), cut).unwrap();

    let media = [
        "good.mkv",
        "wrong.mkv",
        "cut.mkv",
        "quiet.mkv",
        "broken.mkv",
        "sparse.mkv",
        "voice.wav",
    ];
    let jobs: Vec<_> = media
        .iter()
        .map(|name| serde_json::json!({"reference": name, "input": "late.srt", "output": format!("{name}.srt")}))
        .collect();
    let manifest = serde_json::json!({"schema_version": 1, "jobs": jobs});
    fs::write(root.join("jobs.json"), manifest.to_string()).unwrap();

    let run = |args: &[&str], one_by_one: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustcue"));
        command
            .current_dir(root)
            .args(args)
            .args(["--json", "-g"])
            .env_remove("RUSTCUE_ALASS_PROGRESS")
            .stdin(Stdio::null());
        if one_by_one {
            command.env("RUSTCUE_ALASS_PROGRESS", "1");
        }
        let run = command.output().unwrap();
        let written: Vec<_> = media
            .iter()
            .map(|name| {
                let path = root.join(format!("{name}.srt"));
                let bytes = fs::read(&path).ok();
                let _ = fs::remove_file(path);
                bytes
            })
            .collect();
        let without_addresses = |line: &str| -> String {
            let words = line.split(' ').map(|word| {
                if word.starts_with("0x") || word.len() == 17 && word.ends_with(']') {
                    ""
                } else {
                    word
                }
            });
            words.collect::<Vec<_>>().join(" ")
        };
        let messages: Vec<_> = String::from_utf8(run.stderr)
            .unwrap()
            .lines()
            .filter(|line| super::reporting::alass_progress(line).is_none())
            .map(without_addresses)
            .collect();
        let result: serde_json::Value =
            serde_json::from_str(&without_addresses(&String::from_utf8(run.stdout).unwrap())).unwrap();
        (run.status.code(), result, messages, written)
    };
    for name in media {
        let args = [name, "late.srt", &format!("{name}.srt")];
        assert_eq!(run(&args, false), run(&args, true), "{name}");
    }
    let batch = ["--batch", "--manifest", "jobs.json"];
    let parallel = run(&batch, false);
    assert_eq!(parallel, run(&batch, true));
    let references: Vec<_> = (0..media.len())
        .map(|n| parallel.1["files"][n]["reference"].clone())
        .collect();
    assert_eq!(references[0], "embedded subtitle stream 1");
    assert_eq!((&references[1], &references[5]), (&"audio".into(), &"audio".into()));
    assert_eq!(parallel.0, Some(1));
}
