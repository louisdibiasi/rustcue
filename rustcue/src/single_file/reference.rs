//! Opening and validating the reference file for a single-file or folder sync.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use rustcue::errors::InputFileErrorKind;
use rustcue::video_decoder::MediaProbe;
use rustcue::{
    FpsReference, InputFileHandler, ProgressInfo, SubtitleDiagnostic, SubtitleFileHandler, VideoFileHandler,
    buffer_diagnostics, is_subtitle_path, line_filter, timings_to_alg_timespans, video_decoder, write_diagnostics,
};

use crate::arguments::Arguments;

pub const MIN_SPEECH_MS: i64 = 500;

pub struct PreparedReference {
    pub(super) file: InputFileHandler,
    pub(crate) description: String,
    pub(super) review_audio: Option<VideoFileHandler>,
    /// What ffprobe reported, if decoding the audio again can reuse it.
    pub(super) probe: Option<MediaProbe>,
    path: PathBuf,
    warnings: Vec<String>,
    matched: OnceLock<MatchedReference>,
}

pub(super) struct MatchedReference {
    pub mask: Vec<bool>,
    pub spans: FpsReference<'static>,
}

impl PreparedReference {
    pub(super) fn matched(&self, args: &Arguments) -> &MatchedReference {
        self.matched.get_or_init(|| {
            let mask = if args.match_all_lines {
                vec![true; self.file.timespans().len()]
            } else {
                self.file.lines_to_match()
            };
            let spans = line_filter::select(self.file.timespans(), &mask);
            let spans = FpsReference::new(
                Cow::Owned(timings_to_alg_timespans(&spans, args.interval)),
                args.interval,
            );
            MatchedReference { mask, spans }
        })
    }

    pub(crate) fn warnings_for(&self, path: &Path) -> Vec<String> {
        match &self.file {
            InputFileHandler::Subtitle(file) if path.as_os_str() != self.path.as_os_str() => {
                subtitle_diagnostics(file, path, "reference").collect()
            }
            _ => self.warnings.clone(),
        }
    }
}

pub fn prepare_reference_file(
    path: &Path,
    args: &Arguments,
    mut decode_timings: Option<&mut video_decoder::DecodeTimings>,
    verify_audio: bool,
) -> anyhow::Result<PreparedReference> {
    let subtitle_reference = is_subtitle_path(path);
    anyhow::ensure!(
        !args.force_audio || !subtitle_reference,
        "--force-audio requires a video or audio reference"
    );
    anyhow::ensure!(
        args.audio_index.is_none() || !subtitle_reference,
        "--index selects an audio stream and requires a video or audio reference"
    );
    anyhow::ensure!(
        args.subtitle_track.is_none() || !subtitle_reference,
        "--subtitle-track requires a media reference"
    );
    let extract_audio = |timings, probe: Option<&MediaProbe>| {
        let progress = ProgressInfo::new(
            500,
            Some(format!("extracting audio from reference file '{}'...", path.display())),
        );
        VideoFileHandler::open_probed_with_review(path, args.audio_index, progress, timings, probe)
    };
    let mut decoded_audio = None;
    let mut waiting_audio = None;
    let mut probe = None;
    if !subtitle_reference && !args.force_audio && args.audio_index.is_none() {
        let start = Instant::now();
        let selected = crate::embedded::probe(path).and_then(|media| {
            if let Some(timings) = &mut decode_timings {
                timings.ffprobe += start.elapsed();
            }
            // Every outcome without a selected track needs the audio: to check a subtitle track or
            // to replace it. Start decoding while FFmpeg reads the subtitles from the same file.
            // Its log is held back until the audio is needed, so progress could not be shown.
            let decode_ahead = verify_audio
                && args.overlap_extraction
                && args.subtitle_track.is_none()
                && crate::embedded::has_automatic_candidate(&media)
                && !rustcue::shows_progress();
            let selected = std::thread::scope(|scope| {
                let mut ahead = decode_ahead.then(|| {
                    let (timings, probe) = (decode_timings.take(), media.audio.as_ref());
                    scope.spawn(move || buffer_diagnostics(|| extract_audio(timings, probe)))
                });
                let selected = crate::embedded::choose(&media, args.subtitle_track, |subtitle| {
                    let decode = || match ahead.take() {
                        Some(ahead) => log_waiting(finish_thread(ahead)),
                        None => extract_audio(decode_timings.take(), media.audio.as_ref()),
                    };
                    let (alignment, review) = decoded_audio.get_or_insert_with(decode).as_ref().ok()?;
                    Some(crate::embedded::agrees_with_audio(subtitle, alignment, review))
                });
                waiting_audio = ahead.map(finish_thread);
                selected
            });
            probe = media.audio;
            selected
        });
        match selected {
            Ok(Some((subtitles, index))) => {
                let description = format!("embedded subtitle stream {index}");
                logln!("reference: {description} ({})", path.display());
                return Ok(PreparedReference {
                    warnings: emit_subtitle_diagnostics(&subtitles, path, "reference"),
                    file: InputFileHandler::Subtitle(Box::new(subtitles)),
                    description,
                    review_audio: None,
                    probe: None,
                    path: path.to_path_buf(),
                    matched: OnceLock::new(),
                });
            }
            Err(error) if args.subtitle_track.is_some() => return Err(error),
            Err(error) => {
                logln!("warning: embedded subtitle selection failed: {error:#}; using audio");
            }
            Ok(None) => (),
        }
        if let Some(audio) = waiting_audio {
            decoded_audio = Some(log_waiting(audio));
        }
    }
    let (mut ref_file, review_audio) = if let Some(audio) = decoded_audio {
        audio
            .map(|(alignment, review)| (InputFileHandler::Video(alignment), verify_audio.then_some(review)))
            .map_err(|source| InputFileErrorKind::VideoFile(path.to_path_buf()).with_source(source))
    } else if verify_audio && !subtitle_reference {
        // Keep both detectors independent and share one PCM stream and one frame boundary.
        extract_audio(decode_timings, probe.as_ref())
            .map(|(alignment, review)| (InputFileHandler::Video(alignment), Some(review)))
            .map_err(|source| InputFileErrorKind::VideoFile(path.to_path_buf()).with_source(source))
    } else {
        InputFileHandler::open_with_timings(
            path,
            args.audio_index,
            args.encoding_ref,
            args.sub_fps_ref,
            ProgressInfo::new(
                500,
                Some(format!("extracting audio from reference file '{}'...", path.display())),
            ),
            decode_timings,
        )
        .map(|file| (file, None))
    }
    .map_err(|error| {
        // Checked only now, because starting both tools takes longer than reading a short file.
        let missing_tools = (!subtitle_reference).then(video_decoder::check_tools);
        match missing_tools {
            Some(Err(missing)) => missing.into(),
            _ => anyhow::Error::from(error),
        }
    })?;

    let warnings = if let InputFileHandler::Subtitle(subtitles) = &ref_file {
        warn_about_guessed_encoding(path, subtitles, "encoding-ref");
        emit_subtitle_diagnostics(subtitles, path, "reference")
    } else {
        Vec::new()
    };
    ref_file.filter_video_with_min_span_length_ms(MIN_SPEECH_MS);
    match &ref_file {
        InputFileHandler::Subtitle(_) => anyhow::ensure!(
            ref_file.timespans().iter().any(|span| span.start < span.end),
            "reference subtitle '{}' has no cues with usable timing",
            path.display()
        ),
        InputFileHandler::Video(_) => anyhow::ensure!(
            !ref_file.timespans().is_empty(),
            "no speech detected in the selected audio track of '{}'. For multi-track media, try --index",
            path.display()
        ),
    }

    let description = if subtitle_reference {
        "subtitle file".to_string()
    } else if let Some(index) = args.audio_index {
        format!("audio stream {index}")
    } else {
        "audio".to_string()
    };
    logln!("reference: {description} ({})", path.display());
    Ok(PreparedReference {
        file: ref_file,
        description,
        warnings,
        review_audio,
        probe,
        path: path.to_path_buf(),
        matched: OnceLock::new(),
    })
}

fn finish_thread<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn log_waiting<T>((result, messages): (T, Vec<u8>)) -> T {
    write_diagnostics(&messages);
    result
}

/// A wrong guess often goes unnoticed, because most encodings accept any text.
pub fn warn_about_guessed_encoding(path: &Path, subtitles: &SubtitleFileHandler, parameter_name: &str) {
    if let Some(encoding) = subtitles.guessed_encoding() {
        logln!(
            "warn: guessed that the encoding of '{}' is {encoding}; if letters are wrong in the output, pass the right one, for example '--{parameter_name} windows-1251'",
            path.display()
        );
        logln!();
    }
}

pub(crate) fn emit_subtitle_diagnostics(subtitles: &SubtitleFileHandler, path: &Path, role: &str) -> Vec<String> {
    subtitle_diagnostics(subtitles, path, role)
        .inspect(|warning| {
            logln!("warn: {warning}");
        })
        .collect()
}

fn subtitle_diagnostics<'a>(
    subtitles: &'a SubtitleFileHandler,
    path: &'a Path,
    role: &'a str,
) -> impl Iterator<Item = String> + 'a {
    subtitles.diagnostics().iter().map(move |issue| {
        let message = match issue {
            SubtitleDiagnostic::NumberedSrtTiming if role == "reference" => {
                "contains a timing line that could start a numbered cue missing from the reference timing."
            }
            SubtitleDiagnostic::NumberedSrtTiming => {
                "contains an ambiguous timing line after a number. Add a blank line if it begins a cue."
            }
            SubtitleDiagnostic::UnnumberedSrtTiming if role == "reference" => {
                "contains a timing line that could start an unnumbered cue missing from the reference timing."
            }
            SubtitleDiagnostic::UnnumberedSrtTiming => {
                "contains a timing line that could start an unnumbered cue. Check that all cues were retimed."
            }
        };
        format!("{role} SRT dialogue {message} ({})", path.display())
    })
}
