use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::process::{ChildStdout, Command, Output, Stdio};
use std::str::from_utf8;
use std::thread::JoinHandle;

use byteorder::ByteOrder;
use serde::{Deserialize, Deserializer};

use crate::define_error;

#[derive(Debug, PartialEq, Eq)]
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

#[derive(Debug, Deserialize)]
struct Stream {
    pub index: usize,
    pub channels: Option<usize>,
    /// `.mkv` does not store the duration in the streams; we have to use `format -> duration` instead
    pub duration: Option<String>,
    pub codec_type: CodecType,
}

#[derive(Debug, Deserialize)]
struct Format {
    pub duration: Option<String>,
}

/// Metadata associated with a video.
#[derive(Debug, Deserialize)]
struct Metadata {
    streams: Vec<Stream>,
    format: Option<Format>,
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

/// Checks that ffmpeg and ffprobe can be started, to explain why a file could not be read.
pub fn check_tools() -> Result<(), MissingToolsError> {
    let missing: Vec<String> = [("ffmpeg", ffmpeg_path()), ("ffprobe", ffprobe_path())]
        .into_iter()
        .filter_map(|(program, path)| {
            let status = Command::new(&path)
                .arg("-version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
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

impl VideoDecoderFFmpegBinary {
    /// Samples are pushed in 8kHz mono/single-channel format.
    pub fn decode<T>(
        file_path: impl AsRef<Path>,
        audio_index: Option<usize>,
        receiver: impl super::AudioReceiver<Output = T>,
        mut progress_handler: impl super::ProgressHandler,
    ) -> Result<T, DecoderError> {
        let file_path_buf = file_path
            .as_ref()
            .canonicalize()
            .map_err(DecoderErrorKind::InvalidInput)?;
        if !file_path_buf.is_file() {
            return Err(DecoderErrorKind::InvalidInput(std::io::Error::other("expected a regular media file")).into());
        }

        let args = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-show_entries"),
            OsString::from("format=duration:stream=index,channels,duration,codec_type"),
            OsString::from("-of"),
            OsString::from("json"),
            OsString::from(&file_path_buf),
        ];

        let ffprobe_path = ffprobe_path();

        let metadata: Metadata =
            Self::get_metadata(file_path_buf.clone(), ffprobe_path.clone(), &args).map_err(|source| {
                DecoderErrorKind::ExtractingMetadataFailed {
                    file_path: file_path_buf.clone(),
                    cmd_path: ffprobe_path.clone(),
                    args,
                }
                .with_source(source)
            })?;

        let audio_streams: Vec<_> = metadata
            .streams
            .into_iter()
            .filter(|s| s.codec_type == CodecType::Audio && s.channels.is_some_and(|channels| channels > 0))
            .collect();

        let best_stream_opt = match audio_index {
            None => audio_streams.iter().min_by_key(|s| s.channels),
            Some(ai) => audio_streams.iter().find(|s| s.index == ai),
        };

        let best_stream = best_stream_opt.ok_or_else(|| DecoderErrorKind::NoAudioStream {
            path: file_path.as_ref().into(),
            index: audio_index,
            available: audio_streams.iter().map(|s| s.index).collect(),
        })?;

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

        Self::extract_audio_stream(receiver, progress_handler, ffmpeg_path.clone(), &args).map_err(|source| {
            DecoderErrorKind::FailedExtractingAudio {
                file_path: file_path_buf.clone(),
                cmd_path: ffmpeg_path.clone(),
                args,
            }
            .with_source(source)
        })
    }

    fn extract_audio_stream<T>(
        mut receiver: impl super::AudioReceiver<Output = T>,
        mut progress_handler: impl super::ProgressHandler,
        ffmpeg_path: PathBuf,
        args: &[OsString],
    ) -> Result<T, DecoderError> {
        let mut ffmpeg_process: Child = Command::new(ffmpeg_path.clone())
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|source| {
                DecoderErrorKind::FailedSpawningSubprocess {
                    path: ffmpeg_path.clone(),
                    args: args.to_vec(),
                }
                .with_source(source)
            })?;

        let mut stdout: ChildStdout = ffmpeg_process.stdout.take().unwrap();
        let stderr_reader = drain(ffmpeg_process.stderr.take().expect("stderr is piped"));

        enum ParserState {
            Start,
            SingleByte(u8),
        }

        let mut data: Vec<u8> = std::vec::from_elem(0, STDOUT_BUFFER_BYTES);
        let mut parser_state: ParserState = ParserState::Start;
        let mut progress_prescaler_counter = 0;

        loop {
            let read_bytes = stdout
                .read(&mut data)
                .map_err(|source| DecoderErrorKind::ReadError.with_source(source))?;

            if read_bytes == 0 {
                match ffmpeg_process
                    .wait()
                    .map_err(|source| {
                        DecoderErrorKind::WaitingForProcessFailed {
                            cmd_path: ffmpeg_path.clone(),
                        }
                        .with_source(source)
                    })?
                    .code()
                {
                    Some(0) => {
                        if matches!(parser_state, ParserState::SingleByte(_)) {
                            return Err(DecoderErrorKind::IncompleteSample.into());
                        }
                        progress_handler.finish();
                        return receiver
                            .finish()
                            .map_err(|source| DecoderErrorKind::AudioSegmentProcessingFailed.with_source(source));
                    }
                    code @ Some(_) | code @ None => {
                        let error_code_err: DecoderErrorKind = DecoderErrorKind::ProcessErrorCode {
                            cmd_path: ffmpeg_path,
                            code,
                        };

                        let stderr_data = stderr_reader
                            .join()
                            .expect("reading stderr does not panic")
                            .map_err(|source| DecoderErrorKind::ReadError.with_source(source))?;

                        let stderr_str: String = String::from_utf8_lossy(&stderr_data).into();

                        if stderr_str.is_empty() {
                            return Err(error_code_err.into());
                        } else {
                            return Err(error_code_err
                                .with_source(DecoderErrorKind::ProcessErrorMessage { msg: stderr_str }.into_error()));
                        }
                    }
                }
            }

            for &byte in &data[0..read_bytes] {
                match parser_state {
                    ParserState::Start => parser_state = ParserState::SingleByte(byte),
                    ParserState::SingleByte(last_byte) => {
                        let two_bytes = [last_byte, byte];
                        let sample = byteorder::LittleEndian::read_i16(&two_bytes);
                        receiver
                            .push_samples(&[sample])
                            .map_err(|source| DecoderErrorKind::AudioSegmentProcessingFailed.with_source(source))?;

                        if progress_prescaler_counter == PROGRESS_PRESCALER {
                            progress_handler.inc();
                            progress_prescaler_counter = 0;
                        }

                        progress_prescaler_counter += 1;
                        parser_state = ParserState::Start;
                    }
                }
            }
        }
    }

    fn get_metadata(file_path: PathBuf, ffprobe_path: PathBuf, args: &[OsString]) -> Result<Metadata, DecoderError> {
        let ffprobe_process: Output = Command::new(ffprobe_path.clone())
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
            .map_err(|source| {
                DecoderErrorKind::FailedSpawningSubprocess {
                    path: ffprobe_path.clone(),
                    args: args.to_vec(),
                }
                .with_source(source)
            })?;

        if !ffprobe_process.status.success() {
            let stderr: String = String::from_utf8_lossy(&ffprobe_process.stderr)
                .to_string()
                .trim_end()
                .to_string();

            let err = DecoderErrorKind::ProcessErrorCode {
                cmd_path: ffprobe_path.clone(),
                code: ffprobe_process.status.code(),
            };

            if stderr.is_empty() {
                return Err(DecoderError::from(err));
            } else {
                return Err(err.with_source(DecoderErrorKind::ProcessErrorMessage { msg: stderr }.into_error()));
            }
        }

        let stdout = from_utf8(&ffprobe_process.stdout)
            .map_err(|source| DecoderErrorKind::FailedToDecodeVideoStreamInfo.with_source(source))?;

        let metadata: Metadata = serde_json::from_str(stdout)
            .map_err(|source| DecoderErrorKind::DeserializingMetadataFailed { path: file_path }.with_source(source))?;

        Ok(metadata)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::Duration;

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
                std::env::current_exe().unwrap(),
                &args,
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
    fn reads_metadata_when_a_stream_has_no_codec_long_name() {
        let json = r#"{"streams":[{"index":0,"codec_type":"data"},{"index":1,"channels":2,"codec_type":"audio"}]}"#;

        let metadata: Metadata = serde_json::from_str(json).unwrap();

        assert_eq!(metadata.streams.len(), 2);
    }
}
