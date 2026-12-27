use encoding_rs::Encoding;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use rustcue_core::{TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan};
use std::cmp::{max, min};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::result::Result;

use errors::*;

pub mod errors;
pub mod folder;
pub mod line_filter;
mod srt_repair;
mod text_decoding;
pub mod video_decoder;

use subparse::timetypes::*;
use subparse::{SubtitleFile, SubtitleFormat, get_subtitle_format_err, parse_bytes, parse_str};

pub const PKG_VERSION: Option<&'static str> = option_env!("CARGO_PKG_VERSION");
pub const PKG_NAME: Option<&'static str> = option_env!("CARGO_PKG_NAME");
pub const PKG_DESCRIPTION: Option<&'static str> = option_env!("CARGO_PKG_DESCRIPTION");

/*#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum VideoFileFormat {
    /// we don't need to differentiate between video file formats in current code
    NotImplemented,
}*/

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
            init_msg: init_msg,
            prescaler,
            counter: 0,
            progress_bar: None,
        }
    }
}

impl ProgressInfo {
    fn init(&mut self, steps: i64) {
        if let Some(init_msg) = &self.init_msg {
            println!("{}", init_msg);
        }
        let style = ProgressStyle::with_template("{pos} / {len} [{wide_bar}] {percent}% {per_sec} {eta}")
            .expect("valid progress template");
        self.progress_bar = Some(
            ProgressBar::with_draw_target(Some((steps / self.prescaler) as u64), ProgressDrawTarget::stdout())
                .with_style(style),
        );
    }

    fn inc(&mut self) {
        self.counter = self.counter + 1;
        if self.counter == self.prescaler {
            self.progress_bar.as_ref().unwrap().inc(1);
            self.counter = 0;
        }
    }

    fn finish(&mut self) {
        self.progress_bar.as_ref().unwrap().finish();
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
    let mut file = File::open(path).map_err(|source| {
        FileOperationErrorKind::FileOpen {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    let mut v = Vec::new();
    file.read_to_end(&mut v).map_err(|source| {
        FileOperationErrorKind::FileRead {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    Ok(v)
}

pub fn write_data_to_file(path: &Path, d: Vec<u8>) -> std::result::Result<(), FileOperationError> {
    let mut file = File::create(path).map_err(|source| {
        FileOperationErrorKind::FileOpen {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    file.write_all(&d).map_err(|source| {
        FileOperationErrorKind::FileWrite {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    Ok(())
}

/// The extension of `path` in lower case, so that `movie.SRT` is treated like `movie.srt`.
pub fn lowercase_extension(path: &Path) -> Option<OsString> {
    path.extension().map(OsStr::to_ascii_lowercase)
}

/// Whether the file is read as subtitles; anything else is read as a video or audio file.
pub fn is_subtitle_path(path: &Path) -> bool {
    lowercase_extension(path).is_some_and(|extension| {
        ["srt", "vob", "idx", "ass", "ssa", "sub"]
            .iter()
            .any(|known| extension == *known)
    })
}

pub fn timing_to_alg_timepoint(t: TimePoint, interval: i64) -> AlgTimePoint {
    assert!(interval > 0);
    AlgTimePoint::from(t.msecs() / interval)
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
    Subtitle(SubtitleFileHandler),
    Video(VideoFileHandler),
}

pub struct SubtitleFileHandler {
    file_format: subparse::SubtitleFormat,
    subtitle_file: SubtitleFile,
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
        let sub_data = read_file_to_bytes(file_path.as_ref()).map_err(|source| {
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

        let mut styles = Vec::new();
        let mut guessed_encoding = None;
        let parse_result = match file_format {
            // the only format that is not text
            SubtitleFormat::VobSubSub => parse_bytes(file_format, sub_data, sub_encoding, sub_fps),
            _ => text_decoding::decode(sub_data, sub_encoding).and_then(|decoded| {
                let content = decoded.text;
                guessed_encoding = decoded.guessed_encoding;
                if file_format == SubtitleFormat::SubStationAlpha {
                    styles = line_filter::ass_styles(&content);
                }
                match parse_str(file_format, &content, sub_fps) {
                    Err(_) if file_format == SubtitleFormat::SubRip => {
                        parse_str(file_format, &srt_repair::repair(&content), sub_fps)
                    }
                    result => result,
                }
            }),
        };
        let parsed_subtitle_data: SubtitleFile = parse_result.map_err(|source| {
            InputSubtitleErrorKind::ParsingSubtitleFailed(file_path.to_path_buf()).with_source(subparse_error(source))
        })?;

        let (subparse_timespans, texts): (Vec<subparse::timetypes::TimeSpan>, Vec<Option<String>>) =
            parsed_subtitle_data
                .get_subtitle_entries()
                .map_err(|source| {
                    InputSubtitleErrorKind::RetreivingSubtitleLinesFailed(file_path.to_path_buf())
                        .with_source(subparse_error(source))
                })?
                .into_iter()
                .map(|subentry| {
                    let timespan = subentry.timespan;
                    let ordered = TimeSpan::new(min(timespan.start, timespan.end), max(timespan.start, timespan.end));
                    (ordered, subentry.line)
                })
                .unzip();
        let lines_to_match = line_filter::lines_to_match(file_format, &texts, &styles);

        Ok(SubtitleFileHandler {
            file_format: file_format,
            subparse_timespans,
            lines_to_match,
            guessed_encoding,
            subtitle_file: parsed_subtitle_data,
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

    pub fn into_subtitle_file(self) -> subparse::SubtitleFile {
        self.subtitle_file
    }
}

pub struct VideoFileHandler {
    //video_file_format: VideoFileFormat,
    subparse_timespans: Vec<subparse::timetypes::TimeSpan>,
    //aligner_timespans: Vec<rustcue_core::TimeSpan>,
}

impl VideoFileHandler {
    pub fn from_cache(timespans: Vec<subparse::timetypes::TimeSpan>) -> VideoFileHandler {
        VideoFileHandler {
            subparse_timespans: timespans,
        }
    }

    pub fn open_video_file(
        file_path: &Path,
        audio_index: Option<usize>,
        video_decode_progress: impl video_decoder::ProgressHandler,
    ) -> Result<VideoFileHandler, InputVideoError> {
        //video_decoder::VideoDecoder::decode(file_path, );
        use webrtc_vad::*;

        struct WebRtcFvad {
            fvad: Vad,
            vad_buffer: Vec<bool>,
        }

        impl video_decoder::AudioReceiver for WebRtcFvad {
            type Output = Vec<bool>;
            type Error = InputVideoError;

            fn push_samples(&mut self, samples: &[i16]) -> Result<(), InputVideoError> {
                // the chunked audio receiver should only provide 10ms of 8000kHz -> 80 samples
                assert!(samples.len() == 80);

                let is_voice = self
                    .fvad
                    .is_voice_segment(samples)
                    .map_err(|_| InputVideoErrorKind::VadAnalysisFailed)?;

                self.vad_buffer.push(is_voice);

                Ok(())
            }

            fn finish(self) -> Result<Vec<bool>, InputVideoError> {
                Ok(self.vad_buffer)
            }
        }

        let vad_processor = WebRtcFvad {
            fvad: Vad::new_with_rate(SampleRate::Rate8kHz),
            vad_buffer: Vec::new(),
        };

        let chunk_processor = video_decoder::ChunkedAudioReceiver::new(80, vad_processor);

        let vad_buffer =
            video_decoder::VideoDecoder::decode(file_path, audio_index, chunk_processor, video_decode_progress)
                .map_err(|source| {
                    InputVideoErrorKind::FailedToDecode {
                        path: PathBuf::from(file_path),
                    }
                    .with_source(source)
                })?;

        let mut voice_segments: Vec<(i64, i64)> = Vec::new();
        let mut voice_segment_start: i64 = 0;

        let combine_with_distance_lower_than = 0 / 10;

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
                // not a voice segment
                if i - last_segment_end >= combine_with_distance_lower_than && !already_saved_span {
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

        Ok(VideoFileHandler {
            //video_file_format: VideoFileFormat::NotImplemented,
            subparse_timespans,
        })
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
}

impl InputFileHandler {
    pub fn open(
        file_path: &Path,
        audio_index: Option<usize>,
        sub_encoding: Option<&'static Encoding>,
        sub_fps: f64,
        video_decode_progress: impl video_decoder::ProgressHandler,
    ) -> Result<InputFileHandler, InputFileError> {
        if is_subtitle_path(file_path) {
            return Ok(SubtitleFileHandler::open_sub_file(file_path, sub_encoding, sub_fps)
                .map(|v| InputFileHandler::Subtitle(v))
                .map_err(|source| InputFileErrorKind::SubtitleFile(file_path.to_path_buf()).with_source(source))?);
        }

        return Ok(
            VideoFileHandler::open_video_file(file_path, audio_index, video_decode_progress)
                .map(|v| InputFileHandler::Video(v))
                .map_err(|source| InputFileErrorKind::VideoFile(file_path.to_path_buf()).with_source(source))?,
        );
    }

    pub fn into_subtitle_file(self) -> Option<SubtitleFile> {
        match self {
            InputFileHandler::Video(_) => None,
            InputFileHandler::Subtitle(sub_handler) => Some(sub_handler.subtitle_file),
        }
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
    mut progress_handler: impl rustcue_core::ProgressHandler,
) -> (Option<usize>, AlgTimeDelta) {
    let overlap = |reference: &[AlgTimeSpan], input: &[AlgTimeSpan]| {
        rustcue_core::align_nosplit(
            reference,
            input,
            rustcue_core::overlap_scoring,
            rustcue_core::NoProgressHandler,
        )
    };
    let count = ref_spans.len().min(in_spans.len());
    let score_for = |ticks| {
        let duration = AlgTimeDelta::from_i64(ticks);
        rustcue_core::overlap_scoring(duration, duration) * count as f64
    };

    progress_handler.init(ratios.len() as i64 + 1);
    let (delta, score) = overlap(ref_spans, in_spans);
    progress_handler.inc();
    let mut scores = Vec::with_capacity(ratios.len());
    let (mut best_ratio, mut best_delta, mut best_score) = (None, delta, score);
    for (i, &ratio) in ratios.iter().enumerate() {
        let stretched: Vec<_> = in_spans.iter().map(|ts| ts.scaled(ratio)).collect();
        let (shift, candidate) = overlap(ref_spans, &stretched);
        scores.push((shift, candidate));
        if candidate > best_score {
            (best_ratio, best_delta, best_score) = (Some(i), shift, candidate);
        }
        progress_handler.inc();
    }
    progress_handler.finish();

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
    let candidates = scores
        .iter()
        .enumerate()
        .filter(|&(_, &(_, candidate))| candidate >= min_overlap);
    if candidates.clone().count() <= usize::from(full_cue_win) {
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
    let ref_starts = starts(ref_spans, 1.);
    let start_score = |ratio| overlap(&ref_starts, &starts(in_spans, ratio)).1;
    let baseline_ratio = selected.0.map_or(1., |i| ratios[i]);
    let mut best = start_score(baseline_ratio) + min_win;
    for (i, &(shift, _)) in candidates {
        if best >= ceiling {
            break;
        }
        let candidate = start_score(ratios[i]);
        if candidate > best && candidate >= ceiling - min_win {
            best = candidate;
            selected = (Some(i), shift);
        }
    }
    selected
}

pub fn print_error_chain(error: anyhow::Error) {
    let show_bt_opt = std::env::vars()
        .find(|(key, _)| key == "RUST_BACKTRACE")
        .map(|(_, value)| value);
    let show_bt = show_bt_opt != None && show_bt_opt != Some("0".to_string());

    println!("error: {}", error);
    if show_bt {
        println!("stack trace: {}", error.backtrace());
    }

    for cause in error.chain().skip(1) {
        println!("caused by: {}", cause);
    }

    if !show_bt {
        println!("");
        println!("not: run with environment variable 'RUST_BACKTRACE=1' for detailed stack traces");
    }
}
