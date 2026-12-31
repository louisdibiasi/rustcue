//! Synchronizing one file pair: opening the reference, aligning the cues and writing the
//! corrected file. Used by the single-file job and by folder mode for every pair.

mod fitting;
mod reference;
mod review;

use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use subparse::timetypes::*;
use subparse::{SubtitleFileInterface, SubtitleFormat};

use rustcue_core::{
    TimeDelta as AlgTimeDelta, TimeSpan as AlgTimeSpan, align_nosplit, align_with_threads, standard_scoring,
};

use rustcue::errors::{TopLevelErrorKind, subparse_error};
use rustcue::{
    InputFileHandler, NoProgressInfo, ProgressInfo, SubtitleFileHandler, VideoFileHandler, alg_delta_to_delta,
    alg_deltas_to_timing_deltas, folder, get_subtitle_delta_groups, line_filter, lowercase_extension,
    timing_to_alg_timepoint, timings_to_alg_timespans, video_decoder, write_data_to_file, write_new_data_to_file,
};

use crate::arguments::Arguments;
use crate::output::{LowConfidence, NewOutputFailure, json_result};

use fitting::{fit_media_timing, has_splits, has_supported_splits, robust_splits, speech_overlap};
pub(crate) use reference::emit_subtitle_diagnostics;
pub use reference::{MIN_SPEECH_MS, PreparedReference, prepare_reference_file, warn_about_guessed_encoding};
use review::{alignment_review, jump_warnings, leaves_gap_over_reference_speech, timing_jumps, verify_audio_timing};

pub fn sync_file(
    reference_file_path: &Path,
    incorrect_file_path: &Path,
    output_file_path: &Path,
    new_output: Option<&Path>,
    args: &Arguments,
) -> anyhow::Result<Option<serde_json::Value>> {
    let total_start = Instant::now();
    if incorrect_file_path.eq(OsStr::new("_")) {
        anyhow::ensure!(
            !args.json && !args.dry_run,
            "debug extraction does not support --json or --dry-run"
        );
        // DEBUG MODE FOR REFERENCE FILE WAS ACTIVATED
        let ref_file = prepare_reference_file(reference_file_path, args, None, false)?.file;

        logln!("input file path was given as '_'");
        logln!("the output file is a .srt file only containing timing information from the reference file");
        logln!("this can be used as a debugging tool");
        logln!();

        let lines: Vec<(subparse::timetypes::TimeSpan, String)> = ref_file
            .timespans()
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, time_span)| (time_span, format!("line {}", i)))
            .collect();

        let debug_file = subparse::SrtFile::create(lines)
            .map_err(|source| TopLevelErrorKind::FailedToInstantiateSubtitleFile.with_source(subparse_error(source)))?;

        let data = debug_file
            .to_data()
            .map_err(|source| TopLevelErrorKind::FailedToGenerateSubtitleData.with_source(subparse_error(source)))?;
        write_data_to_file(output_file_path, data)?;

        return Ok(None);
    }

    // Report input errors before starting potentially expensive audio extraction.
    let input = load_input(incorrect_file_path, output_file_path, args)?;
    let (reference, durations) = prepare_timed_reference(reference_file_path, args);
    finish_file(
        reference_file_path,
        &reference?,
        input,
        new_output,
        args,
        durations,
        total_start,
    )
    .map(|result| result.filter(|_| args.json))
}

pub(crate) struct LoadedInput<'a> {
    path: &'a Path,
    output: &'a Path,
    file: SubtitleFileHandler,
    warnings: Vec<String>,
    duration: Duration,
}

pub(crate) fn load_input<'a>(
    incorrect_file_path: &'a Path,
    output_file_path: &'a Path,
    args: &Arguments,
) -> anyhow::Result<LoadedInput<'a>> {
    let parse_inc_start = Instant::now();
    let inc_file = SubtitleFileHandler::open_sub_file(incorrect_file_path, args.encoding_inc, args.sub_fps_inc)?;
    let parse_inc_dur = parse_inc_start.elapsed();
    warn_about_guessed_encoding(incorrect_file_path, &inc_file, "encoding-inc");
    let input_warnings = emit_subtitle_diagnostics(&inc_file, incorrect_file_path, "input");
    anyhow::ensure!(
        inc_file.can_retime(),
        "cannot retime a binary VobSub .sub file; use its matching .idx file"
    );
    let output_file_format = inc_file.file_format();

    // this program internally stores the files in a non-destructable way (so
    // formatting is preserved) but has no abilty to convert between formats
    let output_extension = lowercase_extension(output_file_path);
    if !subparse::is_valid_extension_for_subtitle_format(output_extension.as_deref(), output_file_format) {
        return Err(TopLevelErrorKind::FileFormatMismatch {
            input_file_path: incorrect_file_path.to_path_buf(),
            output_file_path: output_file_path.to_path_buf(),
            input_file_format: inc_file.file_format(),
        }
        .into_error()
        .into());
    }

    Ok(LoadedInput {
        path: incorrect_file_path,
        output: output_file_path,
        file: inc_file,
        warnings: input_warnings,
        duration: parse_inc_dur,
    })
}

#[derive(Default)]
pub(crate) struct ReferenceTimings {
    prepare: Duration,
    decode: video_decoder::DecodeTimings,
}

pub(crate) fn prepare_timed_reference(
    path: &Path,
    args: &Arguments,
) -> (anyhow::Result<PreparedReference>, ReferenceTimings) {
    let mut timings = ReferenceTimings::default();
    let ref_start = Instant::now();
    let reference = prepare_reference_file(path, args, args.timings.then_some(&mut timings.decode), true);
    timings.prepare = ref_start.elapsed();
    (reference, timings)
}

pub(crate) fn finish_file(
    reference_file_path: &Path,
    ref_file: &PreparedReference,
    input: LoadedInput<'_>,
    new_output: Option<&Path>,
    args: &Arguments,
    reference_timings: ReferenceTimings,
    total_start: Instant,
) -> anyhow::Result<Option<serde_json::Value>> {
    let input_encoding = input.file.guessed_encoding();
    let mut synchronized = synchronize(reference_file_path, ref_file, input.path, input.file, args)?;
    let blocked = !args.allow_low_confidence && synchronized.review.is_some();
    let written = !args.dry_run && !blocked;
    let write_start = Instant::now();
    // Batch failures and refusals can also consume the per-file JSON payload.
    let result = (args.json || new_output.is_some() || blocked).then(|| {
        synchronized.warnings.extend(input.warnings);
        synchronized.warnings.extend(ref_file.warnings_for(reference_file_path));
        synchronized
            .warnings
            .extend(input_encoding.map(|encoding| format!("guessed input encoding: {encoding}")));
        if let InputFileHandler::Subtitle(subtitles) = &ref_file.file
            && let Some(encoding) = subtitles.guessed_encoding()
        {
            synchronized
                .warnings
                .push(format!("guessed reference encoding: {encoding}"));
        }
        json_result(&synchronized, args, input.output, written, &ref_file.description)
    });
    if written {
        if let Some(path) = new_output {
            if let Err(error) = write_new_data_to_file(path, synchronized.data) {
                return Err(NewOutputFailure {
                    error: error.into(),
                    result: result.expect("new output has a result"),
                }
                .into());
            }
        } else {
            write_data_to_file(input.output, synchronized.data)?;
        }
    }
    let write_dur = write_start.elapsed();
    if args.timings {
        let dt = reference_timings.decode;
        let fmt = |d: Duration| format!("{:.2}ms", d.as_secs_f64() * 1000.0);
        logln!(
            "timing: parse_inc={} ref_total={} ffprobe={} ffmpeg_read={} vad={} ffmpeg_wait={} fps_guess={} align={} align_retry={} retime={} write={} total={}",
            fmt(input.duration),
            fmt(reference_timings.prepare),
            fmt(dt.ffprobe),
            fmt(dt.ffmpeg_read),
            fmt(dt.decode_and_vad),
            fmt(dt.ffmpeg_wait),
            fmt(synchronized.timings.fps_guess),
            fmt(synchronized.timings.align),
            fmt(synchronized.timings.align_retry),
            fmt(synchronized.timings.retime),
            fmt(write_dur),
            fmt(total_start.elapsed()),
        );
    }
    if blocked {
        if !args.dry_run {
            logln!("output not written; use --allow-low-confidence to write it anyway");
        }
        return Err(LowConfidence(result.expect("refusal has a result")).into());
    }
    Ok(result)
}

#[derive(Default)]
pub(crate) struct SyncTimings {
    pub fps_guess: Duration,
    pub align: Duration,
    pub align_retry: Duration,
    pub retime: Duration,
}

pub struct Synchronized {
    /// The content of the incorrect file with corrected timing.
    pub data: Vec<u8>,
    /// Whether the correction is too small to matter.
    pub was_in_sync: bool,
    pub review: Option<&'static str>,
    pub fps_scale: f64,
    pub offsets_ms: Vec<i64>,
    pub split_count: usize,
    pub warnings: Vec<String>,
    pub timings: SyncTimings,
}

pub fn synchronize(
    reference_file_path: &Path,
    reference: &PreparedReference,
    incorrect_file_path: &Path,
    inc_file: SubtitleFileHandler,
    args: &Arguments,
) -> anyhow::Result<Synchronized> {
    let ref_file = &reference.file;
    let output_file_format = inc_file.file_format();
    anyhow::ensure!(
        inc_file.timespans().iter().any(|span| span.start < span.end),
        "subtitle '{}' has no cues with usable timing",
        incorrect_file_path.display()
    );

    let inc_mask = if args.match_all_lines {
        vec![true; inc_file.timespans().len()]
    } else {
        inc_file.lines_to_match().to_vec()
    };
    let matched = reference.matched(args);
    for (name, mask) in [("reference", &matched.mask), ("incorrect", &inc_mask)] {
        let ignored = mask.iter().filter(|&&matched| !matched).count();
        if ignored > 0 {
            logln!(
                "info: ignoring {} of {} lines of the {} file while matching (lyrics, sound descriptions, signs); pass '--match-all-lines' to use them",
                ignored,
                mask.len(),
                name
            );
            logln!();
        }
    }

    let inc_matched_timespans = line_filter::select(inc_file.timespans(), &inc_mask);
    let inc_aligner_timespans: Vec<AlgTimeSpan> = timings_to_alg_timespans(&inc_matched_timespans, args.interval);
    let ref_aligner_timespans = matched.spans.spans();
    anyhow::ensure!(
        [inc_aligner_timespans.as_slice(), ref_aligner_timespans]
            .into_iter()
            .all(|spans| spans.iter().any(|span| span.start < span.end)),
        "no usable cue durations for matching; check the input or use a smaller --interval"
    );

    let mut sync_timings = SyncTimings::default();
    let [a, b, c] = [25., 24., 23.976];
    let ratios = [a / b, a / c, b / a, b / c, c / a, c / b];
    let desc = ["25/24", "25/23.976", "24/25", "24/23.976", "23.976/25", "23.976/24"];
    let mut ratio_index = None;
    if args.guess_fps_ratio {
        let fps_start = Instant::now();
        (ratio_index, _) = matched.spans.guess(
            &inc_aligner_timespans,
            &ratios,
            ProgressInfo::new(1, Some("Guessing framerate ratio...".to_string())),
        );
        sync_timings.fps_guess = fps_start.elapsed();
    }
    let scaled_timespans: Option<Vec<_>> = ratio_index.map(|index| {
        inc_aligner_timespans
            .iter()
            .map(|span| span.scaled(ratios[index]))
            .collect()
    });
    let input = scaled_timespans.as_deref().unwrap_or(&inc_aligner_timespans);
    let audio_end = match ref_file {
        InputFileHandler::Video(video) => video.audio_end().map(|end| timing_to_alg_timepoint(end, args.interval)),
        InputFileHandler::Subtitle(_) => None,
    };

    let align_start_msg = format!(
        "synchronizing '{}' to reference file '{}'...",
        incorrect_file_path.display(),
        reference_file_path.display()
    );

    let align_start = Instant::now();
    let mut alg_deltas = if args.no_split_mode {
        let (offset, _) = align_nosplit(
            ref_aligner_timespans,
            input,
            standard_scoring,
            ProgressInfo::new(1, Some(align_start_msg)),
        );
        vec![offset; input.len()]
    } else if matches!(ref_file, InputFileHandler::Video(_)) {
        let (deltas, score) = fit_media_timing(
            ref_aligner_timespans,
            input,
            audio_end,
            args,
            ProgressInfo::new(1, Some(align_start_msg)),
        );
        if ratio_index.is_some() && has_splits(&deltas) {
            // The rate guess assumes one global offset. A timing jump can look like drift
            // under that assumption, so also test the original rate with splits allowed.
            let (original_deltas, original_score) = fit_media_timing(
                ref_aligner_timespans,
                &inc_aligner_timespans,
                audio_end,
                args,
                NoProgressInfo {},
            );
            // Compare the actual speech covered as well as the search scores. The latter can
            // favor a simpler result even when that result leaves more dialogue unsupported.
            if original_score >= score
                && has_supported_splits(&inc_aligner_timespans, &original_deltas)
                && speech_overlap(ref_aligner_timespans, &inc_aligner_timespans, &original_deltas)
                    >= speech_overlap(ref_aligner_timespans, input, &deltas)
            {
                ratio_index = None;
                original_deltas
            } else {
                deltas
            }
        } else {
            deltas
        }
    } else {
        align_with_threads(
            ref_aligner_timespans,
            input,
            args.split_penalty,
            args.speed_optimization,
            standard_scoring,
            ProgressInfo::new(1, Some(align_start_msg)),
            args.align_threads,
        )
        .0
    };
    let fps_scaling_factor = ratio_index.map_or(1., |index| ratios[index]);
    let final_input = if ratio_index.is_some() {
        input
    } else {
        &inc_aligner_timespans
    };
    let refine_splits = |speech: &[AlgTimeSpan], seed: &[AlgTimeDelta]| {
        robust_splits(speech, final_input, args.interval, args.split_penalty, seed)
    };
    if matches!(ref_file, InputFileHandler::Video(_)) && !args.no_split_mode {
        alg_deltas = refine_splits(ref_aligner_timespans, &alg_deltas);
    }
    sync_timings.align = align_start.elapsed();
    let all_spans: Vec<AlgTimeSpan> = timings_to_alg_timespans(inc_file.timespans(), args.interval)
        .into_iter()
        .map(|span| span.scaled(fps_scaling_factor))
        .collect();
    let reorders_cues = |deltas: &[AlgTimeDelta]| {
        has_splits(deltas) && {
            let spread = line_filter::spread_to_all_lines(deltas, inc_file.timespans(), &inc_mask);
            timing_jumps(&all_spans, &spread, args.interval).rewind_ms > 0
        }
    };
    if matches!(ref_file, InputFileHandler::Video(_)) && reorders_cues(&alg_deltas) {
        let retry_start = Instant::now();
        // Long, nearly continuous speech spans can conceal a bad cut boundary. Retry with a
        // stricter detector when the proposed cut sends cues backward.
        let alternate = VideoFileHandler::open_probed_with_mode(
            reference_file_path,
            args.audio_index,
            ProgressInfo::new(
                500,
                Some("Checking speech around ambiguous timing jumps...".to_string()),
            ),
            webrtc_vad::VadMode::Aggressive,
            None,
            reference.probe.as_ref(),
        );
        if let Ok(mut alternate) = alternate {
            alternate.filter_with_min_span_length_ms(MIN_SPEECH_MS);
            let speech = timings_to_alg_timespans(alternate.timespans(), args.interval);
            if speech.iter().any(|span| span.start() < span.end()) {
                let (retry, _) = fit_media_timing(&speech, final_input, audio_end, args, NoProgressInfo {});
                let retry = refine_splits(&speech, &retry);
                let initial_overlap = speech_overlap(ref_aligner_timespans, final_input, &alg_deltas).as_i64();
                let retry_overlap = speech_overlap(ref_aligner_timespans, final_input, &retry).as_i64();
                if retry_overlap * 10 >= initial_overlap * 9
                    && alignment_review(&speech, final_input, &retry, args.interval).is_none()
                    && alignment_review(ref_aligner_timespans, final_input, &retry, args.interval).is_none()
                    && !reorders_cues(&retry)
                {
                    alg_deltas = retry;
                }
            }
        }
        sync_timings.align_retry = retry_start.elapsed();
    }
    if args.guess_fps_ratio {
        logln!(
            "info: 'reference file FPS/input file FPS' ratio is {}",
            ratio_index.map_or("1", |index| desc[index])
        );
        logln!();
    }
    let matched_deltas = alg_deltas;
    let alg_deltas = line_filter::spread_to_all_lines(&matched_deltas, inc_file.timespans(), &inc_mask);
    let offsets_ms: Vec<i64> = alg_deltas.iter().map(|delta| delta.as_i64() * args.interval).collect();
    let split_count = offsets_ms.windows(2).filter(|pair| pair[0] != pair[1]).count();
    let deltas = alg_deltas_to_timing_deltas(&alg_deltas, args.interval);
    let mut corrected_timespans: Vec<_> = inc_file
        .timespans()
        .iter()
        .zip(&deltas)
        .map(|(&span, &delta)| {
            TimeSpan::new(
                TimePoint::from_msecs((span.start.msecs() as f64 * fps_scaling_factor) as i64),
                TimePoint::from_msecs((span.end.msecs() as f64 * fps_scaling_factor) as i64),
            ) + delta
        })
        .collect();
    let mut disputed = Vec::new();
    let (fit_review, fallback_review, audio_review) =
        if let (InputFileHandler::Video(video), Some(audio)) = (ref_file, &reference.review_audio) {
            let fit = (timing_jumps(&all_spans, &alg_deltas, args.interval).rewind_ms > 0)
                .then_some("timing jumps put cues out of order")
                .or_else(|| {
                    let review = verify_audio_timing(
                        audio,
                        video.timespans(),
                        inc_file.timespans(),
                        &corrected_timespans,
                        &inc_mask,
                        &offsets_ms,
                    );
                    disputed = review.disputed;
                    review.reason
                });
            (fit, None, true)
        } else {
            let fit = alignment_review(ref_aligner_timespans, final_input, &matched_deltas, args.interval)
                .or_else(|| reorders_cues(&matched_deltas).then_some("timing jumps put cues out of order"));
            let fallback = fit.is_none()
                && leaves_gap_over_reference_speech(ref_aligner_timespans, &all_spans, &alg_deltas, args.interval);
            (
                fit,
                fallback.then_some("the corrected timings leave a gap over reference speech"),
                false,
            )
        };

    // group subtitles lines which have the same offset
    let shift_groups: Vec<(AlgTimeDelta, Vec<TimeSpan>)> = get_subtitle_delta_groups(
        alg_deltas
            .iter()
            .cloned()
            .zip(inc_file.timespans().iter().cloned())
            .collect(),
    );

    for (shift_group_delta, shift_group_lines) in shift_groups {
        // computes the first and last timestamp for all lines with that delta
        // -> that way we can provide the user with an information like
        //     "100 subtitles with 10min length"
        let min = shift_group_lines
            .iter()
            .map(|subline| subline.start)
            .min()
            .expect("a subtitle group should have at least one subtitle line");
        let max = shift_group_lines
            .iter()
            .map(|subline| subline.start)
            .max()
            .expect("a subtitle group should have at least one subtitle line");

        logln!(
            "shifted block of {} subtitles with length {} by {}",
            shift_group_lines.len(),
            max - min,
            alg_delta_to_delta(shift_group_delta, args.interval)
        );
    }

    logln!();

    let mut warnings = Vec::new();
    let starts = |spans: &[TimeSpan]| spans.iter().map(|span| span.start.msecs()).collect::<Vec<_>>();
    let jumps = jump_warnings(
        &starts(inc_file.timespans()),
        &offsets_ms,
        &starts(&corrected_timespans),
    );
    for warning in jumps.into_iter().chain(disputed) {
        logln!("warn: {warning}");
        warnings.push(warning);
    }
    if corrected_timespans.iter().any(|ts| ts.start.is_negative()) {
        warnings.push("some subtitles have negative timestamps".to_string());
        logln!("warn: some subtitles now have negative timings, which can cause invalid subtitle files");
        if args.allow_negative_timestamps {
            logln!(
                "warn: negative timestamps will be written to file, because you passed '-n' or '--allow-negative-timestamps'",
            );
        } else {
            logln!(
                "warn: cues that start before zero will move to zero and keep their duration; pass --allow-negative-timestamps to keep their times",
            );

            for corrected_timespan in &mut corrected_timespans {
                if corrected_timespan.start.is_negative() {
                    let offset = subparse::timetypes::TimePoint::from_secs(0) - corrected_timespan.start;
                    corrected_timespan.start += offset;
                    corrected_timespan.end += offset;
                }
            }
        }
        logln!();
    }

    // .idx only has start timepoints (the subtitle is shown until the next subtitle starts) - so retiming with gaps might
    // produce errors
    if output_file_format == SubtitleFormat::VobSubIdx {
        warnings.push("IDX output has timing format restrictions".to_string());
        logln!("warn: writing to an '.idx' file can lead to unexpected results due to restrictions of this format");
    }

    if !args.allow_negative_timestamps && inc_file.would_clamp_idx_timestamp(&corrected_timespans) {
        let warning = "IDX timestamps were clamped after subtracting the delay; output timing may be incorrect";
        warnings.push(warning.to_string());
        logln!("warn: {warning}");
    }

    let was_in_sync = folder::is_already_in_sync(inc_file.timespans(), &corrected_timespans);

    let retime_start = Instant::now();
    // incorrect file -> correct file
    let (data, max_movement) = inc_file
        .retime_with_movement(
            &corrected_timespans,
            args.allow_negative_timestamps,
            args.max_offset_ms.is_some(),
        )
        .map_err(|source| TopLevelErrorKind::FailedToGenerateSubtitleData.with_source(source))?;
    sync_timings.retime = retime_start.elapsed();

    let max_offset_review = args
        .max_offset_ms
        .filter(|&limit| max_movement > limit as u128)
        .map(|_| "the serialized timestamps would move a cue by more than --max-offset seconds");
    let review = if audio_review {
        max_offset_review.or(fit_review)
    } else {
        fit_review.or(max_offset_review).or(fallback_review)
    };
    if let Some(reason) = review {
        logln!(
            "warn: low confidence alignment for '{}': {reason}. Check the result. Try a correctly timed subtitle reference, or use --no-split -g if only a constant delay is expected.",
            incorrect_file_path.display(),
        );
        warnings.push(reason.to_string());
    }
    if let Some(reason) = max_offset_review.filter(|reason| Some(*reason) != review) {
        logln!("warn: {reason}");
        warnings.push(reason.to_string());
    }

    Ok(Synchronized {
        data,
        was_in_sync,
        review,
        fps_scale: fps_scaling_factor,
        offsets_ms,
        split_count,
        warnings,
        timings: sync_timings,
    })
}
