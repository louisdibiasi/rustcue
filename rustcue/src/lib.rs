use encoding_rs::Encoding;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use rustcue_core::{TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan};
use std::borrow::Cow;
use std::cmp::{max, min};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::result::Result;
use std::sync::OnceLock;

use errors::*;

pub mod errors;
pub mod folder;
pub mod line_filter;
mod ordered;
mod speech_detection;
mod srt_repair;
mod subtitle;
mod text_decoding;
pub mod video_decoder;
#[cfg(windows)]
mod windows_replace;

use subparse::timetypes::*;
use subparse::{SubtitleFormat, get_subtitle_format_err, parse_bytes};

pub use ordered::log_stderr;
#[doc(hidden)]
pub use ordered::{OrderedLog, buffer_diagnostics, run_ordered};
pub use subtitle::{MAX_FPS, MIN_FPS, SubtitleDiagnostic};

pub const PKG_VERSION: Option<&'static str> = option_env!("CARGO_PKG_VERSION");
pub const PKG_NAME: Option<&'static str> = option_env!("CARGO_PKG_NAME");
pub const PKG_DESCRIPTION: Option<&'static str> = option_env!("CARGO_PKG_DESCRIPTION");

pub struct NoProgressInfo {}

impl rustcue_core::ProgressHandler for NoProgressInfo {
    fn init(&mut self, _steps: i64) {}
    fn inc(&mut self) {}
    fn finish(&mut self) {}
}

impl video_decoder::ProgressHandler for NoProgressInfo {
    fn init(&mut self, _steps: i64) {}
    fn inc(&mut self) {}
    fn finish(&mut self) {}
}

pub struct ProgressInfo {
    init_msg: Option<String>,
    prescaler: i64,
    counter: i64,
    progress_bar: Option<ProgressBar>,
}

impl ProgressInfo {
    pub fn new(prescaler: i64, init_msg: Option<String>) -> ProgressInfo {
        ProgressInfo {
            init_msg,
            prescaler,
            counter: 0,
            progress_bar: None,
        }
    }
}

impl ProgressInfo {
    fn init(&mut self, steps: i64) {
        if let Some(init_msg) = &self.init_msg {
            log_stderr(format_args!("{init_msg}"));
        }
        let target = ProgressDrawTarget::stderr();
        // A buffered job runs next to others, so it must not draw on the shared terminal.
        if target.is_hidden() || ordered::is_buffering_diagnostics() {
            return;
        }
        let style = ProgressStyle::with_template("{pos} / {len} [{wide_bar}] {percent}% {per_sec} {eta}")
            .expect("valid progress template");
        self.progress_bar =
            Some(ProgressBar::with_draw_target(Some((steps / self.prescaler) as u64), target).with_style(style));
    }

    fn inc(&mut self) {
        if let Some(bar) = &self.progress_bar {
            self.counter += 1;
            if self.counter == self.prescaler {
                bar.inc(1);
                self.counter = 0;
            }
        }
    }

    fn finish(&mut self) {
        if let Some(bar) = &self.progress_bar {
            bar.finish();
        }
    }
}

impl rustcue_core::ProgressHandler for ProgressInfo {
    fn init(&mut self, steps: i64) {
        self.init(steps)
    }
    fn inc(&mut self) {
        self.inc()
    }
    fn finish(&mut self) {
        self.finish()
    }
}

impl video_decoder::ProgressHandler for ProgressInfo {
    fn init(&mut self, steps: i64) {
        self.init(steps)
    }
    fn inc(&mut self) {
        self.inc()
    }
    fn finish(&mut self) {
        self.finish()
    }
}

pub fn read_file_to_bytes(path: &Path) -> std::result::Result<Vec<u8>, FileOperationError> {
    const MAX_SUBTITLE_BYTES: u64 = 64 * 1024 * 1024;
    let file = File::open(path).map_err(|source| {
        FileOperationErrorKind::FileOpen {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    let read_error = |source| {
        FileOperationErrorKind::FileRead {
            path: path.to_path_buf(),
        }
        .with_source(source)
    };
    let meta = file.metadata().map_err(read_error)?;
    let size_error = || std::io::Error::other("subtitle exceeds the 64 MiB size limit");
    if !meta.is_file() {
        return Err(read_error(std::io::Error::other("expected a regular subtitle file")));
    }
    if meta.len() > MAX_SUBTITLE_BYTES {
        return Err(read_error(size_error()));
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_SUBTITLE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(read_error)?;
    if data.len() as u64 > MAX_SUBTITLE_BYTES {
        return Err(read_error(size_error()));
    }
    Ok(data)
}

pub fn write_data_to_file(path: &Path, d: Vec<u8>) -> std::result::Result<(), FileOperationError> {
    stage_output(path, d, true)
}

/// Publishes a new subtitle without replacing any existing directory entry.
#[doc(hidden)]
pub fn write_new_data_to_file(path: &Path, data: Vec<u8>) -> std::result::Result<(), FileOperationError> {
    stage_output(path, data, false)
}

fn stage_output(path: &Path, d: Vec<u8>, replace: bool) -> std::result::Result<(), FileOperationError> {
    let write_error = |source| {
        FileOperationErrorKind::FileWrite {
            path: path.to_path_buf(),
        }
        .with_source(source)
    };
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize().map_err(write_error)?;
    let name = path
        .file_name()
        .ok_or_else(|| write_error(std::io::Error::other("expected an output filename")))?;
    let output = parent.join(name);
    let existing = match std::fs::symlink_metadata(&output) {
        Ok(_) if !replace => return Err(write_error(std::io::ErrorKind::AlreadyExists.into())),
        Ok(meta) if meta.is_file() && !meta.permissions().readonly() => Some(meta.permissions()),
        Ok(_) => {
            return Err(write_error(std::io::Error::other(
                "output must be a writable, regular file",
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(write_error(error)),
    };
    #[cfg(windows)]
    if existing.is_some() {
        return windows_replace::Replacement::prepare(&output, &d, false)
            .and_then(|staged| staged.install(&output, true))
            .map_err(write_error);
    }
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    if existing.is_none() {
        use std::os::unix::fs::PermissionsExt;
        // The umask reduces this, as for any new file. A replacement stays private until it
        // has the permissions of the file it replaces.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(parent).map_err(write_error)?;
    file.write_all(&d).map_err(write_error)?;
    if let Some(permissions) = existing {
        file.as_file().set_permissions(permissions).map_err(write_error)?;
    }
    file.as_file().sync_all().map_err(write_error)?;
    publish_output(file, &output, replace).map_err(write_error)
}

fn publish_output(file: tempfile::NamedTempFile, output: &Path, replace: bool) -> std::io::Result<()> {
    // An existing Windows destination must go through metadata-preserving replacement.
    let result = if replace && cfg!(not(windows)) {
        file.persist(output)
    } else {
        file.persist_noclobber(output)
    };
    result.map(drop).map_err(|error| error.error)
}

#[doc(hidden)]
pub fn file_identity(path: &Path) -> std::io::Result<impl Eq + std::hash::Hash + use<>> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let file = File::options().access_mode(0).open(path)?;
        windows_replace::identity(&file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(any(unix, windows)))]
    path.canonicalize()
}

#[test]
fn batch_publication_does_not_replace_a_file_created_while_staging() {
    let scratch = tempfile::tempdir().unwrap();
    let mut stage = tempfile::NamedTempFile::new_in(scratch.path()).unwrap();
    stage.write_all(b"corrected").unwrap();
    let output = scratch.path().join("movie.srt");
    std::fs::write(&output, b"concurrent save").unwrap();
    assert_eq!(
        publish_output(stage, &output, false).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&output).unwrap(), b"concurrent save");
}

#[cfg(all(windows, test))]
#[test]
fn new_output_does_not_overwrite_a_file_created_while_staging() {
    let scratch = tempfile::tempdir().unwrap();
    let mut stage = tempfile::NamedTempFile::new_in(scratch.path()).unwrap();
    stage.write_all(b"corrected").unwrap();
    let output = scratch.path().join("movie.srt");
    std::fs::write(&output, b"concurrent save").unwrap();
    let error = publish_output(stage, &output, true).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&output).unwrap(), b"concurrent save");
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 1);
}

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

pub fn guess_fps_ratio(
    ref_spans: &[AlgTimeSpan],
    in_spans: &[AlgTimeSpan],
    ratios: &[f64],
    interval: i64,
    progress_handler: impl rustcue_core::ProgressHandler,
) -> (Option<usize>, AlgTimeDelta) {
    FpsReference::new(Cow::Borrowed(ref_spans), interval).guess(in_spans, ratios, progress_handler)
}

/// Reference geometry reused across FPS guesses with the same interval.
#[doc(hidden)]
pub struct FpsReference<'a> {
    spans: Cow<'a, [AlgTimeSpan]>,
    interval: i64,
    prepared: OnceLock<Vec<AlgTimeSpan>>,
    starts: OnceLock<Vec<AlgTimeSpan>>,
}

impl<'a> FpsReference<'a> {
    pub fn new(spans: Cow<'a, [AlgTimeSpan]>, interval: i64) -> Self {
        Self {
            spans,
            interval,
            prepared: OnceLock::new(),
            starts: OnceLock::new(),
        }
    }

    pub fn spans(&self) -> &[AlgTimeSpan] {
        &self.spans
    }

    pub fn guess(
        &self,
        in_spans: &[AlgTimeSpan],
        ratios: &[f64],
        mut progress_handler: impl rustcue_core::ProgressHandler,
    ) -> (Option<usize>, AlgTimeDelta) {
        let ref_spans = self.spans();
        let interval = self.interval;
        let ref_prepared = self
            .prepared
            .get_or_init(|| rustcue_core::prepare_spans(ref_spans))
            .as_slice();
        let overlap_prepared = |reference: &[AlgTimeSpan], input: &[AlgTimeSpan]| {
            rustcue_core::align_nosplit_prepared(reference, input, rustcue_core::overlap_scoring)
        };
        let count = ref_spans.len().min(in_spans.len());
        let score_for = |ticks| {
            let duration = AlgTimeDelta::from_i64(ticks);
            rustcue_core::overlap_scoring(duration, duration) * count as f64
        };

        progress_handler.init(ratios.len() as i64 + 1);
        let ((delta, score), scores) = std::thread::scope(|scope| {
            let base_handle = scope.spawn(move || overlap_prepared(ref_prepared, in_spans));
            let ratio_handles: Vec<_> = ratios
                .iter()
                .map(|&ratio| {
                    scope.spawn(move || {
                        let stretched: Vec<_> = in_spans.iter().map(|ts| ts.scaled(ratio)).collect();
                        overlap_prepared(ref_prepared, &stretched)
                    })
                })
                .collect();
            let base = base_handle.join().expect("fps baseline worker panicked");
            let scores: Vec<_> = ratio_handles
                .into_iter()
                .map(|h| h.join().expect("fps ratio worker panicked"))
                .collect();
            (base, scores)
        });
        for _ in 0..=ratios.len() {
            progress_handler.inc();
        }
        progress_handler.finish();

        let (mut best_ratio, mut best_delta, mut best_score) = (None, delta, score);
        for (i, &(shift, candidate)) in scores.iter().enumerate() {
            if candidate > best_score {
                (best_ratio, best_delta, best_score) = (Some(i), shift, candidate);
            }
        }

        // A stretch can add overlap just by lengthening cues. Allow for that and for rounding.
        let margin = (best_score * 0.005).max(score_for(1));
        let full_cue_win = best_score - score > margin;
        let mut selected = if full_cue_win {
            (best_ratio, best_delta)
        } else {
            (None, delta)
        };

        // Full cues can fit within longer speech spans at several different rates. Compare their
        // starts in fixed-length windows so scaling alone cannot increase the overlap.
        if count < 3 || interval > 10 {
            return selected;
        }
        let width = 80 / interval;
        let min_win = score_for((10 + interval - 1) / interval);
        let min_overlap = best_score - margin.max(min_win);
        let candidates: Vec<_> = scores
            .iter()
            .enumerate()
            .filter(|&(_, &(_, candidate))| candidate >= min_overlap)
            .collect();
        if candidates.len() <= usize::from(full_cue_win) {
            return selected;
        }

        let ceiling = score_for(width);
        let starts = |spans: &[AlgTimeSpan], ratio: f64| -> Vec<_> {
            spans
                .iter()
                .map(|span| {
                    let start = span.scaled(ratio).start;
                    AlgTimeSpan::new(start, start + AlgTimeDelta::from_i64(width))
                })
                .collect()
        };
        let ref_starts = self
            .starts
            .get_or_init(|| rustcue_core::prepare_spans(&starts(ref_spans, 1.)))
            .as_slice();
        let start_score = |ratio| overlap_prepared(ref_starts, &starts(in_spans, ratio)).1;
        let baseline_ratio = selected.0.map_or(1., |i| ratios[i]);
        let (baseline_start_score, candidate_scores) = std::thread::scope(|scope| {
            let base_handle = scope.spawn(move || start_score(baseline_ratio));
            let handles: Vec<_> = candidates
                .iter()
                .map(|&(i, _)| scope.spawn(move || start_score(ratios[i])))
                .collect();
            let base = base_handle.join().expect("fps start baseline worker panicked");
            let list: Vec<_> = handles
                .into_iter()
                .map(|h| h.join().expect("fps start ratio worker panicked"))
                .collect();
            (base, list)
        });
        let mut best = baseline_start_score + min_win;
        for (&(i, &(shift, _)), candidate) in candidates.iter().zip(candidate_scores) {
            if best >= ceiling {
                break;
            }
            if candidate > best && candidate >= ceiling - min_win {
                best = candidate;
                selected = (Some(i), shift);
            }
        }
        selected
    }
}

pub fn print_error_chain(error: anyhow::Error) {
    log_stderr(format_args!("error: {error}"));
    for cause in error.chain().skip(1) {
        log_stderr(format_args!("caused by: {cause}"));
    }
    if error.backtrace().status() == std::backtrace::BacktraceStatus::Captured {
        log_stderr(format_args!("stack trace: {}", error.backtrace()));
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
