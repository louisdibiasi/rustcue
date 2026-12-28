//! Opening and validating the reference file for a single-file or folder sync.

use std::path::Path;

use rustcue::errors::InputFileErrorKind;
use rustcue::{
    InputFileHandler, ProgressInfo, SubtitleFileHandler, VideoFileHandler, is_subtitle_path, video_decoder,
};

use crate::arguments::Arguments;

pub const MIN_SPEECH_MS: i64 = 500;

pub struct PreparedReference {
    pub(super) file: InputFileHandler,
    pub(super) description: String,
    pub(super) review_audio: Option<VideoFileHandler>,
}

pub fn prepare_reference_file(
    path: &Path,
    args: &Arguments,
    mut decode_timings: Option<&mut video_decoder::DecodeTimings>,
    verify_audio: bool,
) -> anyhow::Result<PreparedReference> {
    anyhow::ensure!(
        args.audio_index.is_none() || !is_subtitle_path(path),
        "--index selects an audio stream and requires a video or audio reference"
    );
    anyhow::ensure!(
        args.subtitle_track.is_none() || !is_subtitle_path(path),
        "--subtitle-track requires a media reference"
    );
    let extract_audio = |timings| {
        let progress = ProgressInfo::new(
            500,
            Some(format!("extracting audio from reference file '{}'...", path.display())),
        );
        VideoFileHandler::open_video_file_with_review(path, args.audio_index, progress, timings)
    };
    let mut decoded_audio = None;
    if !is_subtitle_path(path) && !args.force_audio && args.audio_index.is_none() {
        let selected = crate::embedded::choose(path, args.subtitle_track, |subtitle| {
            let (alignment, review) = decoded_audio
                .get_or_insert_with(|| extract_audio(decode_timings.take()))
                .as_ref()
                .ok()?;
            Some(crate::embedded::agrees_with_audio(subtitle, alignment, review))
        });
        match selected {
            Ok(Some((subtitles, index))) => {
                let description = format!("embedded subtitle stream {index}");
                logln!("reference: {description} ({})", path.display());
                return Ok(PreparedReference {
                    file: InputFileHandler::Subtitle(Box::new(subtitles)),
                    description,
                    review_audio: None,
                });
            }
            Err(error) if args.subtitle_track.is_some() => return Err(error),
            Err(error) => {
                logln!("warning: embedded subtitle selection failed: {error:#}; using audio");
            }
            Ok(None) => (),
        }
    }
    let (mut ref_file, review_audio) = if let Some(audio) = decoded_audio {
        audio
            .map(|(alignment, review)| (InputFileHandler::Video(alignment), verify_audio.then_some(review)))
            .map_err(|source| InputFileErrorKind::VideoFile(path.to_path_buf()).with_source(source))
    } else if verify_audio && !is_subtitle_path(path) {
        // Keep both detectors independent and share one PCM stream and one frame boundary.
        extract_audio(decode_timings)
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
        let missing_tools = (!is_subtitle_path(path)).then(video_decoder::check_tools);
        match missing_tools {
            Some(Err(missing)) => missing.into(),
            _ => anyhow::Error::from(error),
        }
    })?;

    if let InputFileHandler::Subtitle(subtitles) = &ref_file {
        warn_about_guessed_encoding(path, subtitles, "encoding-ref");
    }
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

    let description = if is_subtitle_path(path) {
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
        review_audio,
    })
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
