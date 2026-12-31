use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::process::{ChildStdout, Command, Stdio};
use std::str::from_utf8;
use std::thread::JoinHandle;
use std::time::Instant;

use serde::{Deserialize, Deserializer};

use crate::define_error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecType {
    Audio,
    Video,
    Subtitle,
    Other(String),
}

impl<'de> Deserialize<'de> for CodecType {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        match &s[..] {
            "audio" => Ok(CodecType::Audio),
            "video" => Ok(CodecType::Video),
            "subtitle" => Ok(CodecType::Subtitle),
            s => Ok(CodecType::Other(s.to_owned())),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Stream {
    pub index: usize,
    pub channels: Option<usize>,
    /// `.mkv` does not store the duration in the streams; we have to use `format -> duration` instead
    pub duration: Option<String>,
    pub codec_type: CodecType,
    #[serde(default)]
    disposition: Disposition,
    #[serde(default)]
    tags: AudioTags,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Disposition {
    default: u8,
    comment: u8,
    visual_impaired: u8,
    descriptions: u8,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AudioTags {
    #[serde(alias = "TITLE")]
    title: Option<String>,
}

impl Stream {
    fn rank(&self) -> (bool, bool, Option<usize>, usize) {
        let disposition = &self.disposition;
        let ancillary = disposition.comment != 0
            || disposition.visual_impaired != 0
            || disposition.descriptions != 0
            || self.tags.title.as_deref().is_some_and(ancillary_title);
        (ancillary, disposition.default == 0, self.channels, self.index)
    }
}

fn ancillary_title(title: &str) -> bool {
    let words = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty());
    let mut previous = "";
    for word in words {
        let audio = word.eq_ignore_ascii_case("audio");
        let descriptive = word.eq_ignore_ascii_case("descriptive");
        if word.eq_ignore_ascii_case("commentary")
            || (audio && previous.eq_ignore_ascii_case("descriptive"))
            || (previous.eq_ignore_ascii_case("audio")
                && (descriptive
                    || word.eq_ignore_ascii_case("description")
                    || word.eq_ignore_ascii_case("descriptions")))
        {
            return true;
        }
        previous = word;
    }
    false
}

fn select_audio(streams: &[Stream], index: Option<usize>) -> Option<&Stream> {
    match index {
        Some(index) => streams.iter().find(|stream| stream.index == index),
        None => streams.iter().min_by_key(|stream| stream.rank()),
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Format {
    pub duration: Option<String>,
}

/// Metadata associated with a video.
#[derive(Debug, Clone, Deserialize)]
struct Metadata {
    streams: Vec<Stream>,
    format: Option<Format>,
}

/// What ffprobe reports about the audio of a file, for decoding it without starting ffprobe again.
#[derive(Debug)]
pub struct MediaProbe(Metadata);

impl MediaProbe {
    /// The `-show_entries` that `from_json` needs.
    pub const ENTRIES: [&'static str; 4] = [
        "format=duration",
        "stream=index,channels,duration,codec_type",
        "stream_disposition=default,comment,visual_impaired,descriptions",
        "stream_tags=title",
    ];

    /// Returns `None` if the output does not have the expected form. The decoder then has to run
    /// ffprobe itself, which also gives the exact error.
    pub fn from_json(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok().map(Self)
    }
}

define_error!(DecoderError, DecoderErrorKind);

#[derive(Debug)]
pub enum DecoderErrorKind {
    FailedToDecodeVideoStreamInfo,
    ExtractingMetadataFailed {
        cmd_path: PathBuf,
        file_path: PathBuf,
        args: Vec<OsString>,
    },
    NoAudioStream {
        path: PathBuf,
        index: Option<usize>,
        available: Vec<usize>,
    },
    InvalidInput(std::io::Error),
    FailedExtractingAudio {
        file_path: PathBuf,
        cmd_path: PathBuf,
        args: Vec<OsString>,
    },
    FailedSpawningSubprocess {
        path: PathBuf,
        args: Vec<OsString>,
    },
    WaitingForProcessFailed {
        cmd_path: PathBuf,
    },
    ProcessErrorCode {
        cmd_path: PathBuf,
        code: Option<i32>,
    },
    ProcessErrorMessage {
        msg: String,
    },
    DeserializingMetadataFailed {
        path: PathBuf,
    },
    ReadError,
    AudioSegmentProcessingFailed,
    IncompleteSample,
}

fn format_cmd(cmd_path: &Path, args: &[OsString]) -> String {
    let args_string: String = args
        .iter()
        .map(|x| format!("{}", x.to_string_lossy()))
        .collect::<Vec<String>>()
        .join(" ");
    format!("{} {}", cmd_path.display(), args_string)
}

impl fmt::Display for DecoderErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecoderErrorKind::FailedToDecodeVideoStreamInfo => write!(f, "failed to decode video stream info"),
            DecoderErrorKind::DeserializingMetadataFailed { path } => {
                write!(f, "failed to deserialize metadata of file '{}'", path.display())
            }
            DecoderErrorKind::NoAudioStream { path, index, available } => {
                if available.is_empty() {
                    write!(f, "no decodable audio streams in '{}'", path.display())
                } else {
                    write!(
                        f,
                        "stream {} in '{}' is not a decodable audio stream; available audio indices: {available:?}",
                        index.expect("an explicit index did not match"),
                        path.display()
                    )
                }
            }
            DecoderErrorKind::InvalidInput(error) => write!(f, "could not open media file: {error}"),
            DecoderErrorKind::FailedExtractingAudio {
                file_path,
                cmd_path,
                args,
            } => write!(
                f,
                "failed to extract audio from '{}' with '{}' ",
                file_path.display(),
                format_cmd(cmd_path, args)
            ),
            DecoderErrorKind::FailedSpawningSubprocess { path, args } => {
                write!(f, "failed to spawn subprocess '{}' ", format_cmd(path, args))
            }
            DecoderErrorKind::WaitingForProcessFailed { cmd_path } => {
                write!(f, "failed to check status of subprocess '{}'", cmd_path.display())
            }
            DecoderErrorKind::ProcessErrorCode { cmd_path, code } => write!(
                f,
                "process '{}' returned error code '{}'",
                cmd_path.display(),
                code.map(|x| x.to_string())
                    .unwrap_or_else(|| String::from("interrupted?"))
            ),
            DecoderErrorKind::ProcessErrorMessage { msg } => write!(f, "stderr: {}", msg),
            DecoderErrorKind::ExtractingMetadataFailed {
                file_path,
                cmd_path,
                args,
            } => write!(
                f,
                "failed to extract metadata from '{}' using command '{}'",
                file_path.display(),
                format_cmd(cmd_path, args)
            ),
            DecoderErrorKind::ReadError => write!(f, "error while reading stdout"),
            DecoderErrorKind::AudioSegmentProcessingFailed => write!(f, "processing audio segment failed"),
            DecoderErrorKind::IncompleteSample => write!(f, "FFmpeg returned an incomplete PCM sample"),
        }
    }
}

/// The path of one of the FFmpeg programs: from the environment if set, else looked up in PATH.
fn tool_path(variable: &str, legacy_variable: &str, program: &str) -> PathBuf {
    std::env::var_os(variable)
        .or_else(|| std::env::var_os(legacy_variable))
        .unwrap_or_else(|| OsString::from(program))
        .into()
}

fn ffmpeg_path() -> PathBuf {
    tool_path("RUSTCUE_FFMPEG_PATH", "ALASS_FFMPEG_PATH", "ffmpeg")
}

fn ffprobe_path() -> PathBuf {
    tool_path("RUSTCUE_FFPROBE_PATH", "ALASS_FFPROBE_PATH", "ffprobe")
}

#[derive(Debug, thiserror::Error)]
#[error(
    "cannot run {missing}. rustcue needs FFmpeg to read video and audio files. Install it with \
     'winget install Gyan.FFmpeg' (Windows), 'brew install ffmpeg' (macOS) or 'sudo apt install ffmpeg' \
     (Debian/Ubuntu) and open a new terminal, or set RUSTCUE_FFMPEG_PATH and RUSTCUE_FFPROBE_PATH to \
     the full paths of the two programs"
)]
pub struct MissingToolsError {
    missing: String,
}

impl MissingToolsError {
    pub fn launch(program: &str, path: &std::ffi::OsStr, error: std::io::Error) -> Self {
        Self {
            missing: format!("{program} ('{}': {error})", Path::new(path).display()),
        }
    }
}

/// Checks that ffmpeg and ffprobe can be started, to explain why a file could not be read.
pub fn check_tools() -> Result<(), MissingToolsError> {
    let missing: Vec<String> = [("ffmpeg", ffmpeg_path()), ("ffprobe", ffprobe_path())]
        .into_iter()
        .filter_map(|(program, path)| {
            let mut command = Command::new(&path);
            command
                .arg("-version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let status = crate::spawn_child(&mut command).and_then(|mut child| child.wait());
            match status {
                Ok(status) if status.success() => None,
                Ok(status) => Some(format!("{program} ('{}': exited with {status})", path.display())),
                Err(error) => Some(format!("{program} ('{}': {error})", path.display())),
            }
        })
        .collect();

    if missing.is_empty() {
        Ok(())
    } else {
        Err(MissingToolsError {
            missing: missing.join(" or "),
        })
    }
}

pub struct VideoDecoderFFmpegBinary {}

static PROGRESS_PRESCALER: i64 = 200;

/// How much audio is read from ffmpeg at a time. Keep it small: on Windows a very large buffer
/// makes every pipe read slow.
const STDOUT_BUFFER_BYTES: usize = 64 * 1024;

/// How much of ffmpeg's error output is kept for the error message.
const STDERR_KEPT_BYTES: u64 = 64 * 1024;

/// Reads a subprocess pipe to its end on another thread and returns the first part of it. A
/// process blocks once a pipe is full, so ffmpeg would otherwise stop writing audio.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        pipe.by_ref().take(STDERR_KEPT_BYTES).read_to_end(&mut kept)?;
        std::io::copy(&mut pipe, &mut std::io::sink())?;
        Ok(kept)
    })
}

/// Kills and reaps ffmpeg when its output is being abandoned. Failures are ignored because
/// the caller is already returning the more useful error.
fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn decode_pcm<'a>(mut bytes: &[u8], samples: &'a mut [i16], leftover: &mut Option<u8>) -> &'a [i16] {
    let mut first_sample = 0;
    if let (Some(prev), Some((&first, rest))) = (*leftover, bytes.split_first()) {
        samples[0] = i16::from_le_bytes([prev, first]);
        bytes = rest;
        first_sample = 1;
        *leftover = None;
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    let decoded = &mut samples[..first_sample + pairs.len()];
    for (sample, &pair) in decoded[first_sample..].iter_mut().zip(pairs) {
        *sample = i16::from_le_bytes(pair);
    }
    if let Some(&tail) = remainder.first() {
        *leftover = Some(tail);
    }
    decoded
}

impl VideoDecoderFFmpegBinary {
    /// Samples are pushed in 8kHz mono/single-channel format.
    pub fn decode<T>(
        file_path: impl AsRef<Path>,
        audio_index: Option<usize>,
        receiver: impl super::AudioReceiver<Output = T>,
        progress_handler: impl super::ProgressHandler,
    ) -> Result<T, DecoderError> {
        Self::decode_with_timings(file_path, audio_index, receiver, progress_handler, None)
    }

    /// Like `decode`, optionally recording per-stage timings.
    pub fn decode_with_timings<T>(
        file_path: impl AsRef<Path>,
        audio_index: Option<usize>,
        receiver: impl super::AudioReceiver<Output = T>,
        progress_handler: impl super::ProgressHandler,
        timings: Option<&mut super::DecodeTimings>,
    ) -> Result<T, DecoderError> {
        Self::decode_probed(file_path, audio_index, receiver, progress_handler, timings, None)
    }

    /// Like `decode_with_timings`, but only starts ffprobe if `probe` is `None`.
    pub(crate) fn decode_probed<T>(
        file_path: impl AsRef<Path>,
        audio_index: Option<usize>,
        receiver: impl super::AudioReceiver<Output = T>,
        mut progress_handler: impl super::ProgressHandler,
        mut timings: Option<&mut super::DecodeTimings>,
        probe: Option<&MediaProbe>,
    ) -> Result<T, DecoderError> {
        let file_path_buf = file_path
            .as_ref()
            .canonicalize()
            .map_err(DecoderErrorKind::InvalidInput)?;
        if !file_path_buf.is_file() {
            return Err(DecoderErrorKind::InvalidInput(std::io::Error::other("expected a regular media file")).into());
        }

        let metadata = match probe {
            Some(probe) => probe.0.clone(),
            None => Self::probe(&file_path_buf, timings.as_deref_mut())?,
        };

        let audio_streams: Vec<_> = metadata
            .streams
            .into_iter()
            .filter(|s| s.codec_type == CodecType::Audio && s.channels.is_some_and(|channels| channels > 0))
            .collect();

        let best_stream = select_audio(&audio_streams, audio_index).ok_or_else(|| DecoderErrorKind::NoAudioStream {
            path: file_path.as_ref().into(),
            index: audio_index,
            available: audio_streams.iter().map(|s| s.index).collect(),
        })?;

        crate::log_stderr(format_args!("selected audio stream {}", best_stream.index));
        let ffmpeg_path = ffmpeg_path();

        let args: Vec<OsString> = vec![
            // only print errors
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-nostdin"),
            // Keep the selected track on the same timeline as the video.
            OsString::from("-copyts"),
            OsString::from("-start_at_zero"),
            // input file
            OsString::from("-i"),
            OsString::from(&file_path_buf),
            // select stream
            OsString::from("-map"),
            format!("0:{}", best_stream.index).into(),
            OsString::from("-af"),
            OsString::from("aresample=async=1:first_pts=0"),
            // audio codec: 16-bit signed little endian
            OsString::from("-acodec"),
            OsString::from("pcm_s16le"),
            // resample to 8khz
            OsString::from("-ar"),
            OsString::from("8000"),
            // resample to single channel
            OsString::from("-ac"),
            OsString::from("1"),
            // output 16-bit signed little endian stream directly (no wav, etc.)
            OsString::from("-f"),
            OsString::from("s16le"),
            // output to stdout pipe
            OsString::from("-"),
        ];

        let parse_duration = |value: &str| value.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0);
        let duration = best_stream
            .duration
            .as_deref()
            .and_then(parse_duration)
            .or_else(|| metadata.format.as_ref()?.duration.as_deref().and_then(parse_duration));
        let num_samples = duration.map_or(0, |duration| (duration * 8000.0) as i64 / PROGRESS_PRESCALER);

        progress_handler.init(num_samples);

        Self::extract_audio_stream(receiver, progress_handler, &ffmpeg_path, &args, timings, duration).map_err(
            |source| {
                DecoderErrorKind::FailedExtractingAudio {
                    file_path: file_path_buf.clone(),
                    cmd_path: ffmpeg_path.clone(),
                    args,
                }
                .with_source(source)
            },
        )
    }

    fn extract_audio_stream<T>(
        mut receiver: impl super::AudioReceiver<Output = T>,
        mut progress_handler: impl super::ProgressHandler,
        ffmpeg_path: &Path,
        args: &[OsString],
        mut timings: Option<&mut super::DecodeTimings>,
        duration: Option<f64>,
    ) -> Result<T, DecoderError> {
        let mut command = Command::new(ffmpeg_path);
        command
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        let mut ffmpeg_process: Child = crate::spawn_child(&mut command).map_err(|source| {
            DecoderErrorKind::FailedSpawningSubprocess {
                path: ffmpeg_path.to_path_buf(),
                args: args.to_vec(),
            }
            .with_source(source)
        })?;

        let mut stdout: ChildStdout = ffmpeg_process.stdout.take().unwrap();
        let stderr_reader = drain(ffmpeg_process.stderr.take().expect("stderr is piped"));

        let track_timings = timings.is_some();
        let mut data: Vec<u8> = vec![0u8; STDOUT_BUFFER_BYTES];
        let mut sample_buffer = vec![0; STDOUT_BUFFER_BYTES / 2 + 1];
        let mut leftover: Option<u8> = None;
        let mut total_samples: i64 = 0;
        let mut reported_steps: i64 = 0;

        loop {
            let read_start = track_timings.then(Instant::now);
            let read_bytes = stdout.read(&mut data).map_err(|source| {
                stop_child(&mut ffmpeg_process);
                DecoderErrorKind::ReadError.with_source(source)
            })?;
            if let (Some(t), Some(start)) = (timings.as_deref_mut(), read_start) {
                t.ffmpeg_read += start.elapsed();
            }

            if read_bytes == 0 {
                break;
            }

            let vad_start = track_timings.then(Instant::now);
            let samples = decode_pcm(&data[..read_bytes], &mut sample_buffer, &mut leftover);

            if !samples.is_empty() {
                receiver.push_samples(samples).map_err(|source| {
                    stop_child(&mut ffmpeg_process);
                    DecoderErrorKind::AudioSegmentProcessingFailed.with_source(source)
                })?;
                total_samples += samples.len() as i64;
                let steps = total_samples / PROGRESS_PRESCALER;
                while reported_steps < steps {
                    progress_handler.inc();
                    reported_steps += 1;
                }
            }
            if let (Some(t), Some(start)) = (timings.as_deref_mut(), vad_start) {
                t.decode_and_vad += start.elapsed();
            }
        }

        let wait_start = track_timings.then(Instant::now);
        let exit_code = ffmpeg_process
            .wait()
            .map_err(|source| {
                DecoderErrorKind::WaitingForProcessFailed {
                    cmd_path: ffmpeg_path.to_path_buf(),
                }
                .with_source(source)
            })?
            .code();
        if let (Some(t), Some(start)) = (timings, wait_start) {
            t.ffmpeg_wait += start.elapsed();
        }
        let stderr_data = stderr_reader
            .join()
            .expect("reading stderr does not panic")
            .map_err(|source| DecoderErrorKind::ReadError.with_source(source))?;
        let stderr_str = String::from_utf8_lossy(&stderr_data);
        match exit_code {
            Some(0) => {
                let diagnostic = stderr_str.to_ascii_lowercase();
                // FFmpeg exits 0 on a cut-off file; only these messages say the data ended early.
                if ["file ended prematurely", "partial file", "invalid pcm packet"]
                    .iter()
                    .any(|message| diagnostic.contains(message))
                {
                    return Err(DecoderErrorKind::ProcessErrorMessage {
                        msg: stderr_str.into_owned(),
                    }
                    .into());
                }
                if !diagnostic.trim().is_empty() {
                    crate::log_stderr(format_args!("warn: audio decode reported errors; check the result"));
                }
                // Not an error: a track may end before its video, and durations can be estimates.
                let decoded = total_samples as f64 / 8000.0;
                if let Some(expected) = duration.filter(|expected| decoded < expected - 1.0) {
                    crate::log_stderr(format_args!(
                        "warn: decoded audio ({decoded:.0}s) is shorter than the reported duration ({expected:.0}s); \
                         if the file is incomplete, check the result"
                    ));
                }
                if leftover.is_some() {
                    return Err(DecoderErrorKind::IncompleteSample.into());
                }
                progress_handler.finish();
                receiver
                    .finish()
                    .map_err(|source| DecoderErrorKind::AudioSegmentProcessingFailed.with_source(source))
            }
            code @ Some(_) | code @ None => {
                let error_code_err: DecoderErrorKind = DecoderErrorKind::ProcessErrorCode {
                    cmd_path: ffmpeg_path.to_path_buf(),
                    code,
                };

                if stderr_str.is_empty() {
                    Err(error_code_err.into())
                } else {
                    Err(error_code_err.with_source(
                        DecoderErrorKind::ProcessErrorMessage {
                            msg: stderr_str.into_owned(),
                        }
                        .into_error(),
                    ))
                }
            }
        }
    }

    fn probe(file_path: &Path, timings: Option<&mut super::DecodeTimings>) -> Result<Metadata, DecoderError> {
        let args = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-show_entries"),
            OsString::from(MediaProbe::ENTRIES.join(":")),
            OsString::from("-of"),
            OsString::from("json"),
            OsString::from(file_path),
        ];
        let ffprobe_path = ffprobe_path();
        let start = Instant::now();
        let metadata = Self::get_metadata(file_path, &ffprobe_path, &args).map_err(|source| {
            DecoderErrorKind::ExtractingMetadataFailed {
                file_path: file_path.to_path_buf(),
                cmd_path: ffprobe_path.clone(),
                args,
            }
            .with_source(source)
        })?;
        if let Some(timings) = timings {
            timings.ffprobe += start.elapsed();
        }
        Ok(metadata)
    }

    fn get_metadata(file_path: &Path, ffprobe_path: &Path, args: &[OsString]) -> Result<Metadata, DecoderError> {
        let mut command = Command::new(ffprobe_path);
        command
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = crate::spawn_child(&mut command).map_err(|source| {
            DecoderErrorKind::FailedSpawningSubprocess {
                path: ffprobe_path.to_path_buf(),
                args: args.to_vec(),
            }
            .with_source(source)
        })?;
        const MAX_PROBE_BYTES: u64 = 8 * 1024 * 1024;
        let mut stdout = child.stdout.take().expect("stdout was piped");
        let mut stderr = child.stderr.take().expect("stderr was piped");
        let (data, status, errors) = std::thread::scope(|scope| {
            let reader = scope.spawn(move || {
                let mut errors = Vec::new();
                stderr.by_ref().take(64 * 1024).read_to_end(&mut errors)?;
                io::copy(&mut stderr, &mut io::sink())?;
                Ok::<_, io::Error>(errors)
            });
            let mut data = Vec::new();
            let read = stdout.by_ref().take(MAX_PROBE_BYTES + 1).read_to_end(&mut data);
            drop(stdout);
            if read.is_err() || data.len() as u64 > MAX_PROBE_BYTES {
                let _ = child.kill();
            }
            let status = child.wait();
            let errors = reader.join().expect("stderr reader does not panic");
            read?;
            Ok::<_, io::Error>((data, status?, errors?))
        })
        .map_err(|source| DecoderErrorKind::ReadError.with_source(source))?;
        if data.len() as u64 > MAX_PROBE_BYTES {
            return Err(DecoderErrorKind::ProcessErrorMessage {
                msg: "ffprobe output exceeds 8 MiB".into(),
            }
            .into_error());
        }

        if !status.success() {
            let stderr: String = String::from_utf8_lossy(&errors).to_string().trim_end().to_string();

            let err = DecoderErrorKind::ProcessErrorCode {
                cmd_path: ffprobe_path.to_path_buf(),
                code: status.code(),
            };

            if stderr.is_empty() {
                return Err(DecoderError::from(err));
            } else {
                return Err(err.with_source(DecoderErrorKind::ProcessErrorMessage { msg: stderr }.into_error()));
            }
        }

        let stdout =
            from_utf8(&data).map_err(|source| DecoderErrorKind::FailedToDecodeVideoStreamInfo.with_source(source))?;

        let metadata: Metadata = serde_json::from_str(stdout).map_err(|source| {
            DecoderErrorKind::DeserializingMetadataFailed {
                path: file_path.to_path_buf(),
            }
            .with_source(source)
        })?;

        Ok(metadata)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn pcm_conversion_keeps_signed_samples_across_odd_reads() {
        let bytes = [0xff, 0xff, 0, 0x80, 0x34, 0x12, 0xff, 0x7f, 0, 0, 0x35];
        for chunk_size in 1..=bytes.len() {
            let mut samples = [0; 6];
            let mut leftover = None;
            let mut decoded = Vec::new();
            for chunk in bytes.chunks(chunk_size) {
                decoded.extend_from_slice(decode_pcm(chunk, &mut samples, &mut leftover));
            }
            assert_eq!(decoded, [-1, i16::MIN, 0x1234, i16::MAX, 0], "chunk size {chunk_size}");
            assert_eq!(leftover, Some(0x35));
        }
    }

    #[test]
    fn ancillary_titles_use_ascii_word_boundaries() {
        for title in [
            "COMMENTARY",
            "Audio---Description",
            "Descriptive AUDIO",
            "áCommentary",
            "Audio descriptions",
        ] {
            assert!(ancillary_title(title), "{title}");
        }
        for title in [
            "Noncommentary",
            "audio2 description",
            "descriptive sampled audio",
            "audio descripción",
            "",
        ] {
            assert!(!ancillary_title(title), "{title}");
        }
    }

    /// Returns the number of samples received.
    struct CountingReceiver(usize);

    impl crate::video_decoder::AudioReceiver for CountingReceiver {
        type Output = usize;
        type Error = std::io::Error;

        fn push_samples(&mut self, samples: &[i16]) -> Result<(), std::io::Error> {
            self.0 += samples.len();
            Ok(())
        }

        fn finish(self) -> Result<usize, std::io::Error> {
            Ok(self.0)
        }
    }

    /// Runs this test binary in the role of ffmpeg.
    fn extract_from_test_binary(args: &[&str]) -> Result<usize, DecoderError> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            sender.send(VideoDecoderFFmpegBinary::extract_audio_stream(
                CountingReceiver(0),
                crate::NoProgressInfo {},
                &std::env::current_exe().unwrap(),
                &args,
                None,
                None,
            ))
        });
        receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("reading the audio hung")
    }

    /// Not a test: the fake ffmpeg of `drains_stderr_while_reading_audio`. It writes far more than
    /// a pipe holds to stderr before it writes any audio.
    #[test]
    #[ignore = "run as a child process"]
    fn noisy_fake_ffmpeg() {
        std::io::stderr().write_all(&vec![b'w'; 4 << 20]).unwrap();
        std::io::stdout().write_all(&[0; 1_000_000]).unwrap();
    }

    #[test]
    fn drains_stderr_while_reading_audio() {
        let samples = extract_from_test_binary(&[
            "--exact",
            "video_decoder::ffmpeg_binary::tests::noisy_fake_ffmpeg",
            "--ignored",
            "--nocapture",
        ])
        .unwrap();

        assert!(samples >= 500_000, "{samples}");
    }

    #[test]
    fn reports_what_ffmpeg_wrote_to_stderr_when_it_fails() {
        let error = extract_from_test_binary(&["--no-such-option"]).unwrap_err();

        let chain = format!("{:#}", anyhow::Error::new(error));
        assert!(chain.contains("no-such-option"), "{chain}");
    }

    #[test]
    #[ignore = "run as a child process"]
    fn oversized_fake_ffprobe() {
        let stderr = std::env::args().any(|arg| arg == "stderr-test");
        let block = [b'x'; 16384];
        for _ in 0..600 {
            if stderr {
                if std::io::stderr().write_all(&block).is_err() {
                    break;
                }
            } else if std::io::stdout().write_all(&block).is_err() {
                break;
            }
        }
        if stderr {
            std::process::exit(1);
        }
    }

    #[test]
    fn ffprobe_output_is_bounded() {
        let exe = std::env::current_exe().unwrap();
        for stderr in [false, true] {
            let mut args: Vec<OsString> = [
                "--exact",
                "video_decoder::ffmpeg_binary::tests::oversized_fake_ffprobe",
                "--ignored",
                "--nocapture",
            ]
            .into_iter()
            .map(Into::into)
            .collect();
            if stderr {
                args.extend(["--skip".into(), "stderr-test".into()]);
            }
            let error = VideoDecoderFFmpegBinary::get_metadata(Path::new("media"), &exe, &args).unwrap_err();
            let message = format!("{:#}", anyhow::Error::new(error));
            if stderr {
                assert!(message.len() < 70_000, "stderr was not bounded");
            } else {
                assert!(message.contains("output exceeds"), "{message}");
            }
        }
    }

    #[test]
    fn ranks_default_main_and_ancillary_audio_and_honors_explicit_index() {
        let metadata: Metadata = serde_json::from_str(
            r#"{"streams":[
            {"index":8,"codec_type":"audio","channels":1,"disposition":{"comment":1,"default":1}},
            {"index":7,"codec_type":"audio","channels":1,"tags":{"TITLE":"English Audio-Description"}},
            {"index":6,"codec_type":"audio","channels":1},
            {"index":5,"codec_type":"audio","channels":2,"disposition":{"default":1}},
            {"index":4,"codec_type":"audio","channels":1}
        ]}"#,
        )
        .unwrap();
        let streams = &metadata.streams;
        let selected = |slice, index| select_audio(slice, index).map(|stream| stream.index);
        assert_eq!(selected(streams, None), Some(5));
        assert_eq!(selected(&streams[..3], None), Some(6));
        assert_eq!(selected(&streams[..2], None), Some(8));
        assert_eq!(selected(&streams[..2], Some(7)), Some(7));
        assert_eq!(selected(streams, Some(8)), Some(8));
        assert_eq!(selected(streams, Some(0)), None);
        assert_eq!(selected(&streams[2..], Some(6)), Some(6));
        assert!(streams[4].rank() < streams[2].rank());
        assert!(!ancillary_title("English original audio"));
    }

    #[test]
    fn reads_metadata_when_a_stream_has_no_codec_long_name() {
        let json = r#"{"streams":[{"index":0,"codec_type":"data"},{"index":1,"channels":2,"codec_type":"audio"}]}"#;

        let metadata: Metadata = serde_json::from_str(json).unwrap();

        assert_eq!(metadata.streams.len(), 2);
    }

    /// Stands in for an ffmpeg that is still working when the caller gives up: it writes some
    /// audio, waits, then records that it survived. The marker path arrives as a `--skip` value.
    #[test]
    #[ignore = "run as a child process"]
    fn slow_fake_ffmpeg() {
        let Some(marker) = std::env::args().skip_while(|arg| arg != "--skip").nth(1) else {
            return; // not started by the test below
        };
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(&[0; 8192]);
        let _ = stdout.flush();
        std::thread::sleep(Duration::from_secs(2));
        std::fs::write(marker, "still running").unwrap();
    }

    struct FailingReceiver;

    impl crate::video_decoder::AudioReceiver for FailingReceiver {
        type Output = ();
        type Error = std::io::Error;

        fn push_samples(&mut self, _samples: &[i16]) -> Result<(), std::io::Error> {
            Err(std::io::Error::other("receiver failed"))
        }

        fn finish(self) -> Result<(), std::io::Error> {
            Ok(())
        }
    }

    #[test]
    fn stops_ffmpeg_when_the_receiver_fails() {
        let marker = std::env::temp_dir().join(format!("rustcue-orphan-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let args: Vec<OsString> = [
            "--exact".into(),
            "video_decoder::ffmpeg_binary::tests::slow_fake_ffmpeg".into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--skip".into(),
            OsString::from(&marker),
        ]
        .into();

        let error = VideoDecoderFFmpegBinary::extract_audio_stream(
            FailingReceiver,
            crate::NoProgressInfo {},
            &std::env::current_exe().unwrap(),
            &args,
            None,
            None,
        )
        .unwrap_err();
        std::thread::sleep(Duration::from_secs(4));

        assert!(!marker.exists(), "ffmpeg kept running after the error: {error:?}");
    }
}
