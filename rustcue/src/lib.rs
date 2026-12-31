use encoding_rs::Encoding;
use rustcue_core::{TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan};
use std::cmp::{max, min};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::result::Result;

use errors::*;

#[cfg(windows)]
mod console_interrupt;
pub mod errors;
mod file_output;
pub mod folder;
mod framerate;
pub mod line_filter;
mod ordered;
mod progress;
mod speech_detection;
mod srt_repair;
mod subtitle;
mod text_decoding;
pub mod video_decoder;
#[cfg(windows)]
mod windows_replace;

use subparse::timetypes::*;
use subparse::{SubtitleFormat, get_subtitle_format_err, parse_bytes};

#[cfg(windows)]
#[doc(hidden)]
pub use console_interrupt::{exit_if_console_interrupted, register_console_interrupt_handler, spawn_child};

#[cfg(not(windows))]
#[doc(hidden)]
pub fn spawn_child(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    command.spawn()
}
#[doc(hidden)]
pub use file_output::{file_identity, write_new_data_to_file};
pub use file_output::{read_file_to_bytes, write_data_to_file};
#[doc(hidden)]
pub use framerate::FpsReference;
pub use framerate::guess_fps_ratio;
#[doc(hidden)]
pub use ordered::{OrderedLog, run_ordered};
pub use progress::{NoProgressInfo, ProgressInfo, log_stderr, print_error_chain};
#[doc(hidden)]
pub use progress::{buffer_diagnostics, shows_progress, write_diagnostics, writes_progress_lines};
pub use subtitle::{MAX_FPS, MIN_FPS, SubtitleDiagnostic};

pub const PKG_VERSION: Option<&'static str> = option_env!("CARGO_PKG_VERSION");
pub const PKG_NAME: Option<&'static str> = option_env!("CARGO_PKG_NAME");
pub const PKG_DESCRIPTION: Option<&'static str> = option_env!("CARGO_PKG_DESCRIPTION");

/// The extension of `path` in lower case, so that `movie.SRT` is treated like `movie.srt`.
pub fn lowercase_extension(path: &Path) -> Option<OsString> {
    path.extension().map(OsStr::to_ascii_lowercase)
}

/// Whether the file is read as subtitles; anything else is read as a video or audio file.
pub fn is_subtitle_path(path: &Path) -> bool {
    lowercase_extension(path).is_some_and(|extension| {
        ["srt", "idx", "ass", "ssa", "sub"]
            .iter()
            .any(|known| extension == *known)
    })
}

pub fn timing_to_alg_timepoint(t: TimePoint, interval: i64) -> AlgTimePoint {
    assert!(interval > 0);
    AlgTimePoint::from(t.msecs().div_euclid(interval))
}

pub fn alg_delta_to_delta(t: AlgTimeDelta, interval: i64) -> TimeDelta {
    assert!(interval > 0);
    let time_int: i64 = t.into();
    TimeDelta::from_msecs(time_int * interval)
}

pub fn timings_to_alg_timespans(v: &[TimeSpan], interval: i64) -> Vec<AlgTimeSpan> {
    v.iter()
        .cloned()
        .map(|timespan| {
            AlgTimeSpan::new_safe(
                timing_to_alg_timepoint(timespan.start, interval),
                timing_to_alg_timepoint(timespan.end, interval),
            )
        })
        .collect()
}

pub fn alg_deltas_to_timing_deltas(v: &[AlgTimeDelta], interval: i64) -> Vec<TimeDelta> {
    v.iter().cloned().map(|x| alg_delta_to_delta(x, interval)).collect()
}

/// Groups consecutive timespans with the same delta together.
pub fn get_subtitle_delta_groups(mut v: Vec<(AlgTimeDelta, TimeSpan)>) -> Vec<(AlgTimeDelta, Vec<TimeSpan>)> {
    v.sort_by_key(|t| min((t.1).start, (t.1).end));

    let mut result: Vec<(AlgTimeDelta, Vec<TimeSpan>)> = Vec::new();

    for (delta, original_timespan) in v {
        let mut new_block = false;

        if let Some(last_tuple_ref) = result.last_mut() {
            if delta == last_tuple_ref.0 {
                last_tuple_ref.1.push(original_timespan);
            } else {
                new_block = true;
            }
        } else {
            new_block = true;
        }

        if new_block {
            result.push((delta, vec![original_timespan]));
        }
    }

    result
}

pub enum InputFileHandler {
    Subtitle(Box<SubtitleFileHandler>),
    Video(VideoFileHandler),
}

pub struct SubtitleFileHandler {
    file_format: subparse::SubtitleFormat,
    text: Option<subtitle::TextSubtitle>,
    subparse_timespans: Vec<subparse::timetypes::TimeSpan>,
    lines_to_match: Vec<bool>,
    guessed_encoding: Option<&'static str>,
}

impl SubtitleFileHandler {
    pub fn open_sub_file(
        file_path: &Path,
        sub_encoding: Option<&'static Encoding>,
        sub_fps: f64,
    ) -> Result<SubtitleFileHandler, InputSubtitleError> {
        let sub_data = read_file_to_bytes(file_path).map_err(|source| {
            InputSubtitleErrorKind::ReadingSubtitleFileFailed(file_path.to_path_buf()).with_source(source)
        })?;
        Self::parse_sub_file(file_path, &sub_data, sub_encoding, sub_fps)
    }

    pub fn parse_sub_file(
        file_path: &Path,
        sub_data: &[u8],
        sub_encoding: Option<&'static Encoding>,
        sub_fps: f64,
    ) -> Result<SubtitleFileHandler, InputSubtitleError> {
        let extension = lowercase_extension(file_path);
        let file_format = get_subtitle_format_err(extension.as_deref(), sub_data).map_err(|source| {
            InputSubtitleErrorKind::UnknownSubtitleFormat(file_path.to_path_buf()).with_source(subparse_error(source))
        })?;

        let parse_error =
            |source| InputSubtitleErrorKind::ParsingSubtitleFailed(file_path.to_path_buf()).with_source(source);
        if file_format == SubtitleFormat::VobSubSub {
            let parsed = parse_bytes(file_format, sub_data, sub_encoding, sub_fps)
                .map_err(|error| parse_error(subparse_error(error)))?;
            let subparse_timespans: Vec<_> = parsed
                .get_subtitle_entries()
                .map_err(|error| parse_error(subparse_error(error)))?
                .into_iter()
                .map(|entry| {
                    TimeSpan::new(
                        min(entry.timespan.start, entry.timespan.end),
                        max(entry.timespan.start, entry.timespan.end),
                    )
                })
                .collect();
            return Ok(Self {
                file_format,
                text: None,
                lines_to_match: vec![true; subparse_timespans.len()],
                subparse_timespans,
                guessed_encoding: None,
            });
        }
        let decoded =
            text_decoding::decode(sub_data, sub_encoding).map_err(|error| parse_error(subparse_error(error)))?;
        let guessed_encoding = decoded.guessed_encoding;
        let mut text = subtitle::TextSubtitle::parse(decoded, file_format, sub_fps).map_err(parse_error)?;
        Ok(Self {
            file_format,
            subparse_timespans: std::mem::take(&mut text.timespans),
            lines_to_match: std::mem::take(&mut text.matches),
            guessed_encoding,
            text: Some(text),
        })
    }

    pub fn file_format(&self) -> subparse::SubtitleFormat {
        self.file_format
    }

    pub fn timespans(&self) -> &[subparse::timetypes::TimeSpan] {
        self.subparse_timespans.as_slice()
    }

    /// For every line, whether it takes part in matching.
    pub fn lines_to_match(&self) -> &[bool] {
        &self.lines_to_match
    }

    /// The encoding the file was read with, if it was guessed and may be wrong.
    pub fn guessed_encoding(&self) -> Option<&'static str> {
        self.guessed_encoding
    }

    /// Diagnostics for the parsed subtitle representation.
    pub fn diagnostics(&self) -> &[SubtitleDiagnostic] {
        self.text.as_ref().map_or(&[], |text| text.diagnostics.as_slice())
    }

    pub fn can_retime(&self) -> bool {
        self.text.is_some()
    }

    pub fn would_clamp_idx_timestamp(&self, corrected: &[TimeSpan]) -> bool {
        self.text
            .as_ref()
            .is_some_and(|text| text.would_clamp_idx_timestamp(corrected))
    }

    pub fn retime(self, corrected: &[TimeSpan], allow_negative_timestamps: bool) -> anyhow::Result<Vec<u8>> {
        self.retime_with_movement(corrected, allow_negative_timestamps, false)
            .map(|(data, _)| data)
    }

    /// Optionally measure the largest movement of a serialized timestamp in milliseconds.
    pub fn retime_with_movement(
        self,
        corrected: &[TimeSpan],
        allow_negative_timestamps: bool,
        measure_movement: bool,
    ) -> anyhow::Result<(Vec<u8>, u128)> {
        use anyhow::Context;
        anyhow::ensure!(
            corrected.len() == self.subparse_timespans.len(),
            "incorrect number of corrected subtitle cues"
        );
        self.text
            .context("cannot retime a binary VobSub .sub file; use its matching .idx file")?
            .write(corrected, allow_negative_timestamps, measure_movement)
    }
}

pub struct VideoFileHandler {
    subparse_timespans: Vec<subparse::timetypes::TimeSpan>,
    audio_end: Option<TimePoint>,
}

impl VideoFileHandler {
    pub fn from_cache(timespans: Vec<subparse::timetypes::TimeSpan>) -> VideoFileHandler {
        VideoFileHandler {
            subparse_timespans: timespans,
            audio_end: None,
        }
    }

    pub fn open_video_file(
        file_path: &Path,
        audio_index: Option<usize>,
        video_decode_progress: impl video_decoder::ProgressHandler,
    ) -> Result<VideoFileHandler, InputVideoError> {
        Self::open_video_file_with_mode(
            file_path,
            audio_index,
            video_decode_progress,
            webrtc_vad::VadMode::Quality,
        )
    }

    pub fn open_video_file_with_mode(
        file_path: &Path,
        audio_index: Option<usize>,
        video_decode_progress: impl video_decoder::ProgressHandler,
        mode: webrtc_vad::VadMode,
    ) -> Result<VideoFileHandler, InputVideoError> {
        Self::open_video_file_with_mode_and_timings(file_path, audio_index, video_decode_progress, mode, None)
    }

    pub fn open_video_file_with_mode_and_timings(
        file_path: &Path,
        audio_index: Option<usize>,
        video_decode_progress: impl video_decoder::ProgressHandler,
        mode: webrtc_vad::VadMode,
        timings: Option<&mut video_decoder::DecodeTimings>,
    ) -> Result<VideoFileHandler, InputVideoError> {
        Self::open_probed_with_mode(file_path, audio_index, video_decode_progress, mode, timings, None)
    }

    /// As `open_video_file_with_mode_and_timings`, reusing what ffprobe already reported.
    #[doc(hidden)]
    pub fn open_probed_with_mode(
        file_path: &Path,
        audio_index: Option<usize>,
        progress: impl video_decoder::ProgressHandler,
        mode: webrtc_vad::VadMode,
        timings: Option<&mut video_decoder::DecodeTimings>,
        probe: Option<&video_decoder::MediaProbe>,
    ) -> Result<VideoFileHandler, InputVideoError> {
        let detector = video_decoder::ChunkedAudioReceiver::new(80, speech_detection::WebRtc::new(mode));
        Self::decode_frames(file_path, audio_index, progress, timings, probe, detector).map(Self::from_frames)
    }

    /// Run both speech detectors over the same decoded audio stream.
    pub fn open_video_file_with_review(
        file_path: &Path,
        audio_index: Option<usize>,
        progress: impl video_decoder::ProgressHandler,
        timings: Option<&mut video_decoder::DecodeTimings>,
    ) -> Result<(Self, Self), InputVideoError> {
        Self::open_probed_with_review(file_path, audio_index, progress, timings, None)
    }

    /// As `open_video_file_with_review`, reusing what ffprobe already reported.
    #[doc(hidden)]
    pub fn open_probed_with_review(
        file_path: &Path,
        audio_index: Option<usize>,
        progress: impl video_decoder::ProgressHandler,
        timings: Option<&mut video_decoder::DecodeTimings>,
        probe: Option<&video_decoder::MediaProbe>,
    ) -> Result<(Self, Self), InputVideoError> {
        let detector = video_decoder::ChunkedAudioReceiver::new(80, speech_detection::AlignmentAndReview::new());
        let (alignment_frames, review_frames) =
            Self::decode_frames(file_path, audio_index, progress, timings, probe, detector)?;
        Ok((Self::from_frames(alignment_frames), Self::from_frames(review_frames)))
    }

    fn decode_frames<T>(
        file_path: &Path,
        audio_index: Option<usize>,
        progress: impl video_decoder::ProgressHandler,
        timings: Option<&mut video_decoder::DecodeTimings>,
        probe: Option<&video_decoder::MediaProbe>,
        detector: impl video_decoder::AudioReceiver<Output = T, Error = InputVideoError>,
    ) -> Result<T, InputVideoError> {
        video_decoder::VideoDecoder::decode_probed(file_path, audio_index, detector, progress, timings, probe).map_err(
            |source| {
                InputVideoErrorKind::FailedToDecode {
                    path: file_path.to_path_buf(),
                }
                .with_source(source)
            },
        )
    }

    fn from_frames(vad_buffer: Vec<bool>) -> Self {
        let audio_end = Some(TimePoint::from_msecs(vad_buffer.len() as i64 * 10));
        let mut voice_segments: Vec<(i64, i64)> = Vec::new();
        let mut voice_segment_start: i64 = 0;

        let mut last_segment_end: i64 = 0;
        let mut already_saved_span = true;

        for (i, is_voice_segment) in vad_buffer.into_iter().chain(std::iter::once(false)).enumerate() {
            let i = i as i64;

            if is_voice_segment {
                last_segment_end = i;
                if already_saved_span {
                    voice_segment_start = i;
                    already_saved_span = false;
                }
            } else {
                if !already_saved_span {
                    voice_segments.push((voice_segment_start, last_segment_end));
                    already_saved_span = true;
                }
            }
        }

        let subparse_timespans: Vec<subparse::timetypes::TimeSpan> = voice_segments
            .into_iter()
            .map(|(start, end)| {
                subparse::timetypes::TimeSpan::new(
                    subparse::timetypes::TimePoint::from_msecs(start * 10),
                    subparse::timetypes::TimePoint::from_msecs(end * 10),
                )
            })
            .collect();

        VideoFileHandler {
            subparse_timespans,
            audio_end,
        }
    }

    pub fn filter_with_min_span_length_ms(&mut self, min_vad_span_length_ms: i64) {
        self.subparse_timespans = self
            .subparse_timespans
            .iter()
            .filter(|ts| ts.len() >= TimeDelta::from_msecs(min_vad_span_length_ms))
            .cloned()
            .collect();
    }

    pub fn timespans(&self) -> &[subparse::timetypes::TimeSpan] {
        self.subparse_timespans.as_slice()
    }

    pub fn audio_end(&self) -> Option<TimePoint> {
        self.audio_end
    }
}

impl InputFileHandler {
    pub fn open(
        file_path: &Path,
        audio_index: Option<usize>,
        sub_encoding: Option<&'static Encoding>,
        sub_fps: f64,
        video_decode_progress: impl video_decoder::ProgressHandler,
    ) -> Result<InputFileHandler, InputFileError> {
        Self::open_with_timings(
            file_path,
            audio_index,
            sub_encoding,
            sub_fps,
            video_decode_progress,
            None,
        )
    }

    pub fn open_with_timings(
        file_path: &Path,
        audio_index: Option<usize>,
        sub_encoding: Option<&'static Encoding>,
        sub_fps: f64,
        video_decode_progress: impl video_decoder::ProgressHandler,
        timings: Option<&mut video_decoder::DecodeTimings>,
    ) -> Result<InputFileHandler, InputFileError> {
        if is_subtitle_path(file_path) {
            return SubtitleFileHandler::open_sub_file(file_path, sub_encoding, sub_fps)
                .map(|handler| InputFileHandler::Subtitle(Box::new(handler)))
                .map_err(|source| InputFileErrorKind::SubtitleFile(file_path.to_path_buf()).with_source(source));
        }

        VideoFileHandler::open_video_file_with_mode_and_timings(
            file_path,
            audio_index,
            video_decode_progress,
            webrtc_vad::VadMode::Quality,
            timings,
        )
        .map(InputFileHandler::Video)
        .map_err(|source| InputFileErrorKind::VideoFile(file_path.to_path_buf()).with_source(source))
    }

    pub fn timespans(&self) -> &[subparse::timetypes::TimeSpan] {
        match self {
            InputFileHandler::Video(video_handler) => video_handler.timespans(),
            InputFileHandler::Subtitle(sub_handler) => sub_handler.timespans(),
        }
    }

    /// For every time span, whether it takes part in matching. Video files have only speech.
    pub fn lines_to_match(&self) -> Vec<bool> {
        match self {
            InputFileHandler::Video(video_handler) => vec![true; video_handler.timespans().len()],
            InputFileHandler::Subtitle(sub_handler) => sub_handler.lines_to_match().to_vec(),
        }
    }

    pub fn filter_video_with_min_span_length_ms(&mut self, min_vad_span_length_ms: i64) {
        if let InputFileHandler::Video(video_handler) = self {
            video_handler.filter_with_min_span_length_ms(min_vad_span_length_ms);
        }
    }
}

#[cfg(test)]
mod accuracy_regression_tests {
    use super::*;
    #[test]
    fn timing_to_alg_timepoint_uses_uniform_buckets_across_zero() {
        assert_eq!(
            timing_to_alg_timepoint(TimePoint::from_msecs(-15), 10),
            AlgTimePoint::from(-2)
        );
        assert_eq!(
            timing_to_alg_timepoint(TimePoint::from_msecs(-9), 10),
            AlgTimePoint::from(-1)
        );
        assert_eq!(
            timing_to_alg_timepoint(TimePoint::from_msecs(0), 10),
            AlgTimePoint::from(0)
        );
        assert_eq!(
            timing_to_alg_timepoint(TimePoint::from_msecs(9), 10),
            AlgTimePoint::from(0)
        );
        assert_eq!(
            timing_to_alg_timepoint(TimePoint::from_msecs(10), 10),
            AlgTimePoint::from(1)
        );

        let span = TimeSpan::new(TimePoint::from_msecs(-9), TimePoint::from_msecs(9));
        let alg = timings_to_alg_timespans(&[span], 10)[0];
        assert!(alg.start() < alg.end());
    }
}
