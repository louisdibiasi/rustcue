//! Synchronizing one file pair: opening the reference, aligning the cues and writing the
//! corrected file. Used by the single-file job and by folder mode for every pair.

use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use subparse::timetypes::*;
use subparse::{SubtitleFileInterface, SubtitleFormat};

use rustcue_core::{
    TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan, align, align_nosplit,
    get_timeline_overlap, standard_scoring,
};

use rustcue::errors::{InputFileErrorKind, TopLevelErrorKind, subparse_error};
use rustcue::{
    InputFileHandler, NoProgressInfo, ProgressInfo, SubtitleFileHandler, VideoFileHandler, alg_delta_to_delta,
    alg_deltas_to_timing_deltas, folder, get_subtitle_delta_groups, guess_fps_ratio, is_subtitle_path, line_filter,
    lowercase_extension, timing_to_alg_timepoint, timings_to_alg_timespans, video_decoder, write_data_to_file,
};

use crate::arguments::Arguments;
use crate::audio_alignment::{review_audio, robust_splits};
use crate::output::{LowConfidence, json_result};

pub const MIN_SPEECH_MS: i64 = 500;

pub struct PreparedReference {
    file: InputFileHandler,
    description: String,
    review_audio: Option<VideoFileHandler>,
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

pub fn sync_file(
    reference_file_path: &Path,
    incorrect_file_path: &Path,
    output_file_path: &Path,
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

    // open incorrect file before reference file before so that incorrect-file-not-found-errors are not displayed after the long audio extraction
    let parse_inc_start = Instant::now();
    let inc_file = SubtitleFileHandler::open_sub_file(incorrect_file_path, args.encoding_inc, args.sub_fps_inc)?;
    let parse_inc_dur = parse_inc_start.elapsed();
    warn_about_guessed_encoding(incorrect_file_path, &inc_file, "encoding-inc");
    let input_encoding = inc_file
        .guessed_encoding()
        .map(|encoding| format!("guessed input encoding: {encoding}"));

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

    let mut decode_timings = args.timings.then(video_decoder::DecodeTimings::default);
    let ref_start = Instant::now();
    let ref_file = prepare_reference_file(reference_file_path, args, decode_timings.as_mut(), true)?;
    let ref_total_dur = ref_start.elapsed();
    let reference_encoding = match &ref_file.file {
        InputFileHandler::Subtitle(subtitles) => subtitles
            .guessed_encoding()
            .map(|encoding| format!("guessed reference encoding: {encoding}")),
        InputFileHandler::Video(_) => None,
    };
    let mut synchronized = synchronize(reference_file_path, &ref_file, incorrect_file_path, inc_file, args)?;
    synchronized.warnings.extend(input_encoding);
    synchronized.warnings.extend(reference_encoding);
    let write_start = Instant::now();
    let blocked = !args.allow_low_confidence && synchronized.review.is_some();
    let written = !args.dry_run && !blocked;
    let result = json_result(&synchronized, args, output_file_path, written, &ref_file.description);
    if written {
        write_data_to_file(output_file_path, synchronized.data)?;
    }
    let write_dur = write_start.elapsed();
    if args.timings {
        let dt = decode_timings.unwrap_or_default();
        let fmt = |d: Duration| format!("{:.2}ms", d.as_secs_f64() * 1000.0);
        logln!(
            "timing: parse_inc={} ref_total={} ffprobe={} ffmpeg_read={} vad={} ffmpeg_wait={} fps_guess={} align={} align_retry={} retime={} write={} total={}",
            fmt(parse_inc_dur),
            fmt(ref_total_dur),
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
            eprintln!("output not written; use --allow-low-confidence to write it anyway");
        }
        return Err(LowConfidence(result).into());
    }
    Ok(args.json.then_some(result))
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

#[derive(Default)]
struct TimingJumps {
    count: usize,
    largest_ms: i64,
    rewind_ms: i64,
}

fn timing_jumps(input: &[AlgTimeSpan], deltas: &[AlgTimeDelta], interval: i64) -> TimingJumps {
    if !has_splits(deltas) {
        return TimingJumps::default();
    }
    let mut starts: Vec<_> = input
        .iter()
        .zip(deltas.iter().copied())
        .map(|(span, delta)| (span.start(), span.end(), delta))
        .collect();
    starts.sort_by_key(|&(start, end, _)| (start, end));
    let mut jumps = TimingJumps::default();
    for pair in starts.windows(2) {
        let [(before, _, first), (after, _, second)] = [pair[0], pair[1]];
        let change_ms = (second - first).as_i64().abs() * interval;
        if change_ms > 0 {
            jumps.rewind_ms = jumps
                .rewind_ms
                .max(((before + first) - (after + second)).as_i64() * interval);
        }
        if change_ms >= 500 {
            jumps.count += 1;
            jumps.largest_ms = jumps.largest_ms.max(change_ms);
        }
    }
    jumps
}

/// Where the correction changes noticeably, as positions in the corrected file. Audio cannot
/// place a cut to the exact cue, so the user is asked to look; this is not a low-confidence result.
fn jump_warnings(input_starts: &[i64], offsets_ms: &[i64], corrected_starts: &[i64]) -> Vec<String> {
    const MIN_JUMP_MS: i64 = 500;
    let mut order: Vec<_> = (0..offsets_ms.len()).collect();
    order.sort_by_key(|&index| input_starts[index]);
    order
        .windows(2)
        .filter(|pair| (offsets_ms[pair[1]] - offsets_ms[pair[0]]).abs() >= MIN_JUMP_MS)
        .map(|pair| {
            let seconds = corrected_starts[pair[1]].max(0) / 1000;
            format!(
                "timing changes at {:02}:{:02}:{:02}; check nearby cues",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        })
        .collect()
}

fn alignment_review(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    deltas: &[AlgTimeDelta],
    interval: i64,
) -> Option<&'static str> {
    let shifted: Vec<_> = input.iter().zip(deltas).map(|(&span, &delta)| span + delta).collect();
    // A small lead-in can be normal. A cue far before the start of the reference is
    // stronger evidence of a bad fit, even when repeated speech makes overlap look good.
    if shifted.iter().any(|span| span.start().as_i64() * interval < -1000) {
        return Some("the fit moves cues more than one second before the start of the reference");
    }
    let duration = get_timeline_overlap(&shifted, &shifted).as_i64();
    let overlap = get_timeline_overlap(reference, &shifted).as_i64();
    if 2 * overlap < duration {
        return Some("less than half of the matched cue time overlaps the reference");
    }
    let last_reference = reference.iter().map(|span| span.end()).max()?;
    let last_cue = shifted.iter().map(|span| span.start()).max()?;
    if (last_cue - last_reference).as_i64() * interval >= 5000 {
        return Some("the last cues extend beyond the detected speech or reference cues");
    }
    let jumps = timing_jumps(input, deltas, interval);
    if jumps.rewind_ms > 0 {
        return Some("timing jumps put cues out of order");
    }
    if jumps.largest_ms >= 10_000 || jumps.count >= 4 {
        return Some("the proposed timing has large or frequent jumps");
    }
    None
}

/// A corrected-file gap of at least three seconds that sits over reference speech is a
/// hole the alignment did not explain: the timeline has a cut or the file is wrong. A
/// gap the reference is also silent over is normal (scene breaks, pauses between lines).
/// Judge it on all lines of the file, so ignored lines (lyrics, sound descriptions) do
/// not fake a hole between matched cues.
fn leaves_gap_over_reference_speech(
    reference: &[AlgTimeSpan],
    spans: &[AlgTimeSpan],
    deltas: &[AlgTimeDelta],
    interval: i64,
) -> bool {
    const GAP_FLOOR_MS: i64 = 3000;
    spans.windows(2).zip(deltas.windows(2)).any(|(pair, delta_pair)| {
        let before = pair[0];
        let after = pair[1];
        // The gap as it appears in the corrected file.
        let gap_start = (before + delta_pair[0]).end();
        let gap_end = (after + delta_pair[1]).start();
        if (gap_end - gap_start).as_i64() * interval < GAP_FLOOR_MS {
            return false;
        }
        let covered_ms: i64 = reference
            .iter()
            .map(|span| {
                let start = span.start().max(gap_start);
                let end = span.end().min(gap_end);
                (end - start).as_i64().max(0) * interval
            })
            .sum();
        covered_ms > GAP_FLOOR_MS
    })
}

fn fit_media_timing(
    reference: &[AlgTimeSpan],
    input: &[AlgTimeSpan],
    audio_end: Option<AlgTimePoint>,
    args: &Arguments,
    progress: impl rustcue_core::ProgressHandler,
) -> (Vec<AlgTimeDelta>, f64) {
    let ((deltas, split_score), (offset, fixed_score)) = std::thread::scope(|scope| {
        let nosplit_handle = scope.spawn(|| align_nosplit(reference, input, standard_scoring, NoProgressInfo {}));
        let split_res = align(
            reference,
            input,
            args.split_penalty,
            args.speed_optimization,
            standard_scoring,
            progress,
        );
        let nosplit_res = nosplit_handle.join().expect("align_nosplit worker panicked");
        (split_res, nosplit_res)
    });
    let jumps = timing_jumps(input, &deltas, args.interval);
    let first = input.iter().zip(&deltas).min_by_key(|(span, _)| span.start());
    let last = input.iter().map(|span| span.end() + offset).max();
    let last_speech = reference.iter().map(|span| span.end()).max();
    // With no speech left to match, a large rewind can reuse audio already matched earlier.
    // Keep the exact single offset when it agrees with the first block and places cues past
    // the last detected speech but still within the audio. The confidence check flags that tail.
    if jumps.largest_ms >= 10_000
        && first.is_some_and(|(_, &delta)| (delta - offset).as_i64().abs() * args.interval <= 1000)
        && last
            .zip(last_speech)
            .is_some_and(|(cue, speech)| (cue - speech).as_i64() * args.interval >= 5000)
        && last
            .zip(audio_end)
            .is_some_and(|(cue, end)| (cue - end).as_i64() * args.interval <= 1000)
    {
        let fixed = vec![offset; input.len()];
        if speech_overlap(reference, input, &fixed).as_i64() * 100
            >= speech_overlap(reference, input, &deltas).as_i64() * 85
        {
            return (fixed, fixed_score);
        }
    }
    // The split search approximates the score curve, even when it returns a single offset.
    // Only replace its result if the exact offset also covers more detected speech.
    if !has_splits(&deltas) || fixed_score >= split_score {
        let fixed = vec![offset; input.len()];
        if speech_overlap(reference, input, &fixed) > speech_overlap(reference, input, &deltas) {
            return (fixed, fixed_score);
        }
    }
    (deltas, split_score)
}

fn has_splits(deltas: &[AlgTimeDelta]) -> bool {
    deltas.windows(2).any(|pair| pair[0] != pair[1])
}

fn speech_overlap(reference: &[AlgTimeSpan], input: &[AlgTimeSpan], deltas: &[AlgTimeDelta]) -> AlgTimeDelta {
    let shifted: Vec<_> = input.iter().zip(deltas).map(|(&span, &delta)| span + delta).collect();
    get_timeline_overlap(reference, &shifted)
}

fn has_supported_splits(input: &[AlgTimeSpan], deltas: &[AlgTimeDelta]) -> bool {
    let mut timed_offsets: Vec<_> = input
        .iter()
        .zip(deltas)
        .filter(|(span, _)| span.start() < span.end())
        .collect();
    timed_offsets.sort_by_key(|(span, _)| span.start());
    timed_offsets.dedup_by_key(|(span, _)| span.start());
    let mut blocks = timed_offsets.chunk_by(|a, b| a.1 == b.1).peekable();
    // A rate change affects the whole timeline. Require repeated cues in each block before
    // treating the jumps in a competing fit as evidence against it.
    blocks.next().is_some_and(|block| block.len() >= 3)
        && blocks.peek().is_some()
        && blocks.all(|block| block.len() >= 3)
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

    let (inc_mask, ref_mask) = if args.match_all_lines {
        (
            vec![true; inc_file.timespans().len()],
            vec![true; ref_file.timespans().len()],
        )
    } else {
        (inc_file.lines_to_match().to_vec(), ref_file.lines_to_match())
    };
    for (name, mask) in [("reference", &ref_mask), ("incorrect", &inc_mask)] {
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
    let ref_matched_timespans = line_filter::select(ref_file.timespans(), &ref_mask);
    let inc_aligner_timespans: Vec<AlgTimeSpan> = timings_to_alg_timespans(&inc_matched_timespans, args.interval);
    let ref_aligner_timespans: Vec<AlgTimeSpan> = timings_to_alg_timespans(&ref_matched_timespans, args.interval);
    anyhow::ensure!(
        [&inc_aligner_timespans, &ref_aligner_timespans]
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
        (ratio_index, _) = guess_fps_ratio(
            &ref_aligner_timespans,
            &inc_aligner_timespans,
            &ratios,
            args.interval,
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
            &ref_aligner_timespans,
            input,
            standard_scoring,
            ProgressInfo::new(1, Some(align_start_msg)),
        );
        vec![offset; input.len()]
    } else if matches!(ref_file, InputFileHandler::Video(_)) {
        let (deltas, score) = fit_media_timing(
            &ref_aligner_timespans,
            input,
            audio_end,
            args,
            ProgressInfo::new(1, Some(align_start_msg)),
        );
        if ratio_index.is_some() && has_splits(&deltas) {
            // The rate guess assumes one global offset. A timing jump can look like drift
            // under that assumption, so also test the original rate with splits allowed.
            let (original_deltas, original_score) = fit_media_timing(
                &ref_aligner_timespans,
                &inc_aligner_timespans,
                audio_end,
                args,
                NoProgressInfo {},
            );
            // Compare the actual speech covered as well as the search scores. The latter can
            // favor a simpler result even when that result leaves more dialogue unsupported.
            if original_score >= score
                && has_supported_splits(&inc_aligner_timespans, &original_deltas)
                && speech_overlap(&ref_aligner_timespans, &inc_aligner_timespans, &original_deltas)
                    >= speech_overlap(&ref_aligner_timespans, input, &deltas)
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
        align(
            &ref_aligner_timespans,
            input,
            args.split_penalty,
            args.speed_optimization,
            standard_scoring,
            ProgressInfo::new(1, Some(align_start_msg)),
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
        alg_deltas = refine_splits(&ref_aligner_timespans, &alg_deltas);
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
        let alternate = VideoFileHandler::open_video_file_with_mode(
            reference_file_path,
            args.audio_index,
            ProgressInfo::new(
                500,
                Some("Checking speech around ambiguous timing jumps...".to_string()),
            ),
            webrtc_vad::VadMode::Aggressive,
        );
        if let Ok(mut alternate) = alternate {
            alternate.filter_with_min_span_length_ms(MIN_SPEECH_MS);
            let speech = timings_to_alg_timespans(alternate.timespans(), args.interval);
            if speech.iter().any(|span| span.start() < span.end()) {
                let (retry, _) = fit_media_timing(&speech, final_input, audio_end, args, NoProgressInfo {});
                let retry = refine_splits(&speech, &retry);
                let initial_overlap = speech_overlap(&ref_aligner_timespans, final_input, &alg_deltas).as_i64();
                let retry_overlap = speech_overlap(&ref_aligner_timespans, final_input, &retry).as_i64();
                if retry_overlap * 10 >= initial_overlap * 9
                    && alignment_review(&speech, final_input, &retry, args.interval).is_none()
                    && alignment_review(&ref_aligner_timespans, final_input, &retry, args.interval).is_none()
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
    let alg_deltas = line_filter::spread_to_all_lines(&alg_deltas, inc_file.timespans(), &inc_mask);
    let offsets_ms: Vec<i64> = alg_deltas.iter().map(|delta| delta.as_i64() * args.interval).collect();
    let split_count = offsets_ms.windows(2).filter(|pair| pair[0] != pair[1]).count();
    let deltas = alg_deltas_to_timing_deltas(&alg_deltas, args.interval);
    let max_offset_exceeded = args.max_offset_ms.is_some_and(|limit| {
        inc_file.timespans().iter().zip(&offsets_ms).any(|(span, offset)| {
            [span.start.msecs(), span.end.msecs()].into_iter().any(|original| {
                let scaled = (original as f64 * fps_scaling_factor) as i64;
                (i128::from(scaled) + i128::from(*offset) - i128::from(original)).unsigned_abs() > limit as u128
            })
        })
    });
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
    let max_offset_review =
        max_offset_exceeded.then_some("the alignment would move a cue by more than --max-offset seconds");
    let review = if let (InputFileHandler::Video(video), Some(audio)) = (ref_file, &reference.review_audio) {
        max_offset_review
            .or_else(|| {
                (timing_jumps(&all_spans, &alg_deltas, args.interval).rewind_ms > 0)
                    .then_some("timing jumps put cues out of order")
            })
            .or_else(|| {
                verify_audio_timing(
                    audio,
                    video.timespans(),
                    inc_file.timespans(),
                    &corrected_timespans,
                    &inc_mask,
                    &offsets_ms,
                )
            })
    } else {
        alignment_review(&ref_aligner_timespans, final_input, &alg_deltas, args.interval)
            .or_else(|| reorders_cues(&alg_deltas).then_some("timing jumps put cues out of order"))
            .or(max_offset_review)
            .or_else(|| {
                leaves_gap_over_reference_speech(&ref_aligner_timespans, &all_spans, &alg_deltas, args.interval)
                    .then_some("the corrected timings leave a gap over reference speech")
            })
    };
    if let Some(reason) = review {
        eprintln!(
            "warn: low confidence alignment for '{}': {reason}. Check the result. Try a correctly timed subtitle reference, or use --no-split -g if only a constant delay is expected.",
            incorrect_file_path.display(),
        );
    }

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
    if let Some(reason) = review {
        warnings.push(reason.to_string());
    }
    let starts = |spans: &[TimeSpan]| spans.iter().map(|span| span.start.msecs()).collect::<Vec<_>>();
    for warning in jump_warnings(
        &starts(inc_file.timespans()),
        &offsets_ms,
        &starts(&corrected_timespans),
    ) {
        eprintln!("warn: {warning}");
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
    let data = inc_file
        .retime(&corrected_timespans, args.allow_negative_timestamps)
        .map_err(|source| TopLevelErrorKind::FailedToGenerateSubtitleData.with_source(source))?;
    sync_timings.retime = retime_start.elapsed();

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

fn verify_audio_timing(
    audio: &VideoFileHandler,
    reference_speech: &[TimeSpan],
    input: &[TimeSpan],
    proposed: &[TimeSpan],
    matched: &[bool],
    offsets_ms: &[i64],
) -> Option<&'static str> {
    if proposed.iter().any(|span| span.start.msecs() < -1000) {
        return Some("the fit moves cues more than one second before the start of the reference");
    }
    if let Some(end) = audio.audio_end()
        && proposed.iter().any(|span| (span.end - end).msecs() > 1000)
    {
        return Some("the corrected cues extend beyond the audio");
    }
    let mut ordered: Vec<_> = proposed
        .iter()
        .enumerate()
        .filter(|&(index, span)| matched[index] && span.start < span.end)
        .collect();
    ordered.sort_by_key(|&(index, _)| (input[index].start, input[index].end));
    // Preserve the warning for a subtitle tail with no detected speech, even if the
    // rest of the fit has enough supported cues to pass the independent audio check.
    if let Some(end) = reference_speech.iter().map(|span| span.end).max()
        && ordered.iter().any(|&(_, span)| (span.start - end).msecs() >= 5000)
    {
        return Some("the last cues extend beyond the detected speech or reference cues");
    }
    let cues: Vec<_> = ordered
        .into_iter()
        .map(|(index, span)| {
            (
                AlgTimeSpan::new(span.start.msecs().into(), span.end.msecs().into()),
                AlgTimeDelta::from_i64(offsets_ms[index]),
            )
        })
        .collect();
    review_audio(&timings_to_alg_timespans(audio.timespans(), 1), &cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_for_cues_that_would_be_clamped_well_before_zero() {
        let span = |a, b| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let reference = [span(0_i64, 6000_i64)];
        let input = [span(100, 3200), span(3100, 4000), span(5500, 6500)];

        assert!(alignment_review(&reference, &input, &[AlgTimeDelta::from_i64(-1500); 3], 1).is_some());
        assert!(alignment_review(&reference, &input, &[AlgTimeDelta::from_i64(-500); 3], 1).is_none());
    }
    #[test]
    fn flags_sub_500ms_split_that_reorders_cues() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let reference = [span(0, 5000)];
        let input = [span(1000, 1150), span(1200, 2200)];
        let deltas = [AlgTimeDelta::zero(), AlgTimeDelta::from_i64(-400)];
        assert_eq!(timing_jumps(&input, &deltas, 1).rewind_ms, 200);
        assert!(alignment_review(&reference, &input, &deltas, 1).is_some());

        let unsplit = [AlgTimeDelta::zero(), AlgTimeDelta::zero()];
        assert_eq!(timing_jumps(&input, &unsplit, 1).rewind_ms, 0);
    }

    #[test]
    fn timing_jumps_is_deterministic_when_cues_share_a_start_time() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let input_a = [span(1000, 2000), span(1000, 3000)];
        let deltas_a = [AlgTimeDelta::from_i64(600), AlgTimeDelta::zero()];
        let input_b = [input_a[1], input_a[0]];
        let deltas_b = [deltas_a[1], deltas_a[0]];

        let ja = timing_jumps(&input_a, &deltas_a, 1);
        let jb = timing_jumps(&input_b, &deltas_b, 1);
        assert_eq!(
            (ja.count, ja.largest_ms, ja.rewind_ms),
            (jb.count, jb.largest_ms, jb.rewind_ms)
        );
        assert_eq!(ja.rewind_ms, 600);
    }

    #[test]
    fn reports_only_noticeable_jumps_in_timeline_order() {
        // Cues 0 and 2 precede cue 1 in time, although the file lists cue 1 between them.
        let input_starts = [1000, 60_000, 2000, 70_000];
        let offsets = [0, 5000, 100, 5000];
        let corrected_starts = [1000, 65_000, 2100, 75_000];
        assert_eq!(
            jump_warnings(&input_starts, &offsets, &corrected_starts),
            ["timing changes at 00:01:05; check nearby cues"]
        );
    }

    #[test]
    fn flags_a_corrected_file_gap_left_over_reference_speech() {
        let span = |a: i64, b: i64| AlgTimeSpan::new(AlgTimePoint::from(a), AlgTimePoint::from(b));
        let delta = |v: i64| AlgTimeDelta::from_i64(v);
        // Continuous reference speech and a 4 s hole in the file, left by a constant shift.
        let reference = [span(0, 10000)];
        let input = [span(0, 1000), span(5000, 6000)];
        let constant = [delta(0), delta(0)];
        assert!(leaves_gap_over_reference_speech(&reference, &input, &constant, 1));
        // The same hole over reference silence is a normal pause.
        let silent_reference = [span(0, 1000), span(9000, 10000)];
        assert!(!leaves_gap_over_reference_speech(
            &silent_reference,
            &input,
            &constant,
            1
        ));
        // A fit that closes the hole leaves nothing to flag, even over speech.
        let closed = [delta(0), delta(-4000)];
        assert!(!leaves_gap_over_reference_speech(&reference, &input, &closed, 1));
        // A gap below the floor is not evidence of anything.
        let small_gap = [span(0, 1000), span(3500, 4500)];
        assert!(!leaves_gap_over_reference_speech(&reference, &small_gap, &constant, 1));
    }
}
