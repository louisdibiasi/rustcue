//! End-to-end tests that run the `rustcue` binary. The helpers are here, the tests in the modules.

mod folder;
mod formats;
mod media;
mod reporting;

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

const TWO_CUE_REFERENCE: &str = "1\n00:00:01,000 --> 00:00:02,000\nA\n\n2\n00:00:03,000 --> 00:00:04,000\nB\n\n";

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
