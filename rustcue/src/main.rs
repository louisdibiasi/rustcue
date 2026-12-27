// This file is part of the Rust library and binary `alass`.
//
// Copyright (C) 2017 kaegi
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.

// Alg* stands for algorithm (the internal alass algorithm types)

mod console;

use clap::{Arg, ArgAction, Command, value_parser};
use encoding_rs::Encoding;
use rustcue_core::{
    TimeDelta as AlgTimeDelta, TimePoint as AlgTimePoint, TimeSpan as AlgTimeSpan, align, align_nosplit,
    get_timeline_overlap, standard_scoring,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::result::Result;
use std::str::FromStr;
use std::time::{Duration, Instant};
macro_rules! logln {
    ($($arg:tt)*) => {
        eprintln!($($arg)*);
    };
}

use subparse::timetypes::*;
use subparse::{SubtitleFileInterface, SubtitleFormat};

use rustcue::errors::*;
use rustcue::folder::{Correction, Outcome};
use rustcue::*;

const MAX_SPEED_OPTIMIZATION: f64 = 1000.0;
const MIN_SPEECH_MS: i64 = 500;

/// Does reading, parsing and nice error handling for a f64 clap parameter.
fn unpack_clap_number_f64(
    matches: &clap::ArgMatches,
    parameter_name: &'static str,
) -> Result<f64, InputArgumentsError> {
    let value = matches.get_one::<String>(parameter_name).unwrap();
    f64::from_str(value).map_err(|source| {
        InputArgumentsErrorKind::ArgumentParseError {
            argument_name: parameter_name.to_string(),
            value: value.to_string(),
        }
        .with_source(source)
    })
}

/// Does reading, parsing and nice error handling for a f64 clap parameter.
fn unpack_clap_number_i64(
    matches: &clap::ArgMatches,
    parameter_name: &'static str,
) -> Result<i64, InputArgumentsError> {
    let value = matches.get_one::<String>(parameter_name).unwrap();
    i64::from_str(value).map_err(|source| {
        InputArgumentsErrorKind::ArgumentParseError {
            argument_name: parameter_name.to_string(),
            value: value.to_string(),
        }
        .with_source(source)
    })
}

fn unpack_optional_clap_number_usize(
    matches: &clap::ArgMatches,
    parameter_name: &'static str,
) -> Result<Option<usize>, InputArgumentsError> {
    match matches.get_one::<String>(parameter_name) {
        None => Ok(None),
        Some(parameter_value_str) => usize::from_str(parameter_value_str)
            .map_err(|source| {
                InputArgumentsErrorKind::ArgumentParseError {
                    argument_name: parameter_name.to_string(),
                    value: parameter_value_str.to_string(),
                }
                .with_source(source)
            })
            .map(Some),
    }
}

/// Returns `None` for automatic detection.
fn get_encoding(
    matches: &clap::ArgMatches,
    parameter_name: &'static str,
) -> Result<Option<&'static Encoding>, InputArgumentsError> {
    match matches.get_one::<String>(parameter_name).map(String::as_str) {
        None => Ok(None),
        Some(label) if label.trim().eq_ignore_ascii_case("auto") => Ok(None),
        Some(label) => Encoding::for_label_no_replacement(label.as_bytes())
            .map(Some)
            .ok_or_else(|| {
                InputArgumentsErrorKind::UnknownEncoding {
                    argument_name: parameter_name.to_string(),
                    value: label.to_string(),
                }
                .into()
            }),
    }
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

/// Which files to work on.
enum Job {
    SingleFile {
        reference: PathBuf,
        incorrect: PathBuf,
        output: PathBuf,
    },
    Folder(PathBuf),
}

struct Arguments {
    interval: i64,

    split_penalty: f64,

    sub_fps_inc: f64,
    sub_fps_ref: f64,

    allow_negative_timestamps: bool,

    /// having a value of `None` means autodetect encoding
    encoding_ref: Option<&'static Encoding>,
    encoding_inc: Option<&'static Encoding>,

    guess_fps_ratio: bool,
    no_split_mode: bool,
    match_all_lines: bool,
    speed_optimization: Option<f64>,

    audio_index: Option<usize>,
    json: bool,
    dry_run: bool,
    timings: bool,
}

fn command() -> Command {
    Command::new(PKG_NAME.unwrap_or("rustcue"))
        .version(PKG_VERSION.unwrap_or("unknown (not compiled with cargo)"))
        .about(PKG_DESCRIPTION.unwrap_or("unknown (not compiled with cargo)"))
        .arg(Arg::new("reference-file")
            .value_parser(value_parser!(PathBuf))
            .help("Video, audio, or correctly timed subtitle file")
            .required_unless_present("folder"))
        .arg(Arg::new("incorrect-sub-file")
            .value_parser(value_parser!(PathBuf))
            .help("Subtitle file to fix")
            .required_unless_present("folder"))
        .arg(Arg::new("output-file-path")
            .value_parser(value_parser!(PathBuf))
            .help("Path for the corrected subtitle file")
            .required_unless_present("folder"))
        .arg(Arg::new("folder")
            .short('f')
            .long("folder")
            .value_name("folder")
            .value_parser(value_parser!(PathBuf))
            .conflicts_with_all(["reference-file", "incorrect-sub-file", "output-file-path"])
            .help(format!("Fixes all subtitles in a folder (not in its subfolders). A subtitle is compared with the video of the same name; a language may follow the name, as in movie.en.srt. The previous version of every changed file is kept as movie.en.srt.bak. A file is left alone if every cue start and end would move by at most {} ms", folder::ALIGNMENT_NOISE_MS)))
        .arg(Arg::new("json").long("json").action(ArgAction::SetTrue).conflicts_with("folder")
            .help("Emit a versioned JSON result for a single file"))
        .arg(Arg::new("dry-run").long("dry-run").action(ArgAction::SetTrue)
            .help("Calculate corrections without writing files"))
        .arg(Arg::new("timings").long("timings").action(ArgAction::SetTrue)
            .help("Print stage timings to stderr"))
        .arg(Arg::new("split-penalty")
            .short('p')
            .long("split-penalty")
            .value_name("0-1000")
            .help("Higher values discourage timing jumps. Use 1 to 20 for typical adjustments. Use --no-split to force one offset.")
            .allow_negative_numbers(true)
            .default_value("7"))
        .arg(Arg::new("interval")
            .short('i')
            .long("interval")
            .value_name("MS")
            .help("Positive alignment time step in milliseconds. Larger steps trade precision for speed.")
            .allow_negative_numbers(true)
            .default_value("1"))
        .arg(Arg::new("allow-negative-timestamps")
            .short('n')
            .long("allow-negative-timestamps")
            .action(ArgAction::SetTrue)
            .help("Keep negative cue times. By default, cues that start before zero move to zero and keep their duration."))
        .arg(Arg::new("sub-fps-ref")
            .long("sub-fps-ref")
            .value_name("FPS")
            .allow_negative_numbers(true)
            .default_value("30")
            .help("Specifies the frames-per-second for the accompanying video of MicroDVD `.sub` files (MicroDVD `.sub` files store timing information as frame numbers). Only affects the reference subtitle file."))
        .arg(Arg::new("sub-fps-inc")
            .long("sub-fps-inc")
            .value_name("FPS")
            .allow_negative_numbers(true)
            .default_value("30")
            .help("Specifies the frames-per-second for the accompanying video of MicroDVD `.sub` files (MicroDVD `.sub` files store timing information as frame numbers). Only affects the incorrect subtitle file."))
        .arg(Arg::new("encoding-ref")
            .long("encoding-ref")
            .value_name("encoding")
            .help("Charset encoding of the reference subtitle file.")
            .default_value("auto"))
        .arg(Arg::new("encoding-inc")
            .long("encoding-inc")
            .value_name("encoding")
            .help("Charset encoding of the incorrect subtitle file.")
            .default_value("auto"))
        .arg(Arg::new("speed-optimization")
            .long("speed-optimization")
            .short('O')
            .value_name("NUMBER")
            .default_value("1")
            .help("Trade accuracy for speed (0–1000). Set to 0 for the full search.")
            .allow_negative_numbers(true)
            )
        // alass 874f02d accepts this legacy option but does not use it.
        .arg(Arg::new("statistics-required-tag")
            .short('t')
            .long("statistics-required-tag")
            .value_name("TAG")
            .hide(true))
        .arg(Arg::new("no-split")
            .help("Apply one offset to all cues. Use for a uniform delay or when missing speech causes incorrect splits.")
            .short('l')
            .long("no-split")
            .action(ArgAction::SetTrue)
        )
        .arg(Arg::new("disable-fps-guessing")
            .help("Skip framerate detection and correction")
            .short('g')
            .long("disable-fps-guessing")
            .action(ArgAction::SetTrue)
            .alias("disable-framerate-guessing")
        )
        .arg(Arg::new("match-all-lines")
            .help("Include lyrics, sound descriptions and ASS signs when matching cues")
            .long("match-all-lines")
            .action(ArgAction::SetTrue)
        )
        .arg(Arg::new("index")
            .help("Use this absolute FFprobe stream index for audio. By default, use the track with the fewest channels.")
            .long("index")
            .value_name("STREAM")
        )
        .after_help("Formats: SRT, ASS/SSA, VobSub IDX and MicroDVD SUB. The output uses the source format and encoding. Video and audio references require FFmpeg and FFprobe.")
}

/// Shown instead of an error about missing arguments.
fn print_usage() {
    println!("rustcue fixes the timing of subtitles by comparing them with a video or with correct subtitles.");
    println!();
    println!("Run it from a terminal:");
    println!();
    println!("    rustcue <video or correct subtitle file> <subtitle file to fix> <output file>");
    println!();
    println!("Example:");
    println!();
    println!("    rustcue movie.mkv movie.srt movie.fixed.srt");
    println!();
    println!("Fix all subtitles in a folder, with backups:");
    println!();
    println!("    rustcue --folder \"D:\\Shows\\Season 1\"");
    println!();
    println!("{}", command().render_help());
}

fn parse_args() -> anyhow::Result<(Job, Arguments)> {
    let matches = match command().try_get_matches() {
        Ok(matches) => matches,
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            error.exit()
        }
        Err(error) => return Err(error.into()),
    };

    let job = match matches.get_one::<PathBuf>("folder") {
        Some(folder) => Job::Folder(folder.clone()),
        None => Job::SingleFile {
            reference: matches.get_one::<PathBuf>("reference-file").unwrap().clone(),
            incorrect: matches.get_one::<PathBuf>("incorrect-sub-file").unwrap().clone(),
            output: matches.get_one::<PathBuf>("output-file-path").unwrap().clone(),
        },
    };

    let interval: i64 = unpack_clap_number_i64(&matches, "interval")?;
    if interval < 1 {
        return Err(InputArgumentsErrorKind::ExpectedPositiveNumber {
            argument_name: "interval".to_string(),
            value: interval,
        }
        .into());
    }

    let split_penalty: f64 = unpack_clap_number_f64(&matches, "split-penalty")?;
    if !(0.0..=1000.0).contains(&split_penalty) {
        return Err(InputArgumentsErrorKind::ValueNotInRange {
            argument_name: "split-penalty".to_string(),
            value: split_penalty,
            min: 0.0,
            max: 1000.0,
        }
        .into());
    }

    let speed_optimization: f64 = unpack_clap_number_f64(&matches, "speed-optimization")?;
    if speed_optimization.is_sign_negative() && speed_optimization != 0.0 {
        return Err(InputArgumentsErrorKind::ExpectedNonNegativeNumber {
            argument_name: "speed-optimization".to_string(),
            value: speed_optimization,
        }
        .into());
    }
    if !(0.0..=MAX_SPEED_OPTIMIZATION).contains(&speed_optimization) {
        return Err(InputArgumentsErrorKind::ValueNotInRange {
            argument_name: "speed-optimization".into(),
            value: speed_optimization,
            min: 0.0,
            max: MAX_SPEED_OPTIMIZATION,
        }
        .into());
    }
    let microdvd_fps = |option| -> Result<f64, InputArgumentsError> {
        let fps = unpack_clap_number_f64(&matches, option)?;
        if (MIN_FPS..=MAX_FPS).contains(&fps) {
            Ok(fps)
        } else {
            Err(InputArgumentsErrorKind::ValueNotInRange {
                argument_name: option.into(),
                value: fps,
                min: MIN_FPS,
                max: MAX_FPS,
            }
            .into())
        }
    };

    let no_split_mode: bool = matches.get_flag("no-split");

    let args = Arguments {
        interval,
        split_penalty,
        sub_fps_ref: microdvd_fps("sub-fps-ref")?,
        sub_fps_inc: microdvd_fps("sub-fps-inc")?,
        allow_negative_timestamps: matches.get_flag("allow-negative-timestamps"),
        encoding_ref: get_encoding(&matches, "encoding-ref")?,
        encoding_inc: get_encoding(&matches, "encoding-inc")?,
        no_split_mode,
        match_all_lines: matches.get_flag("match-all-lines"),
        guess_fps_ratio: !matches.get_flag("disable-fps-guessing"),
        speed_optimization: if speed_optimization <= 0. {
            None
        } else {
            Some(speed_optimization)
        },
        audio_index: unpack_optional_clap_number_usize(&matches, "index")?,
        json: matches.get_flag("json"),
        dry_run: matches.get_flag("dry-run"),
        timings: matches.get_flag("timings"),
    };
    Ok((job, args))
}

fn prepare_reference_file(
    path: &Path,
    args: &Arguments,
    decode_timings: Option<&mut video_decoder::DecodeTimings>,
) -> anyhow::Result<InputFileHandler> {
    anyhow::ensure!(
        args.audio_index.is_none() || !is_subtitle_path(path),
        "--index selects an audio stream and requires a video or audio reference"
    );
    let mut ref_file = InputFileHandler::open_with_timings(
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

    Ok(ref_file)
}

/// A wrong guess often goes unnoticed, because most encodings accept any text.
fn warn_about_guessed_encoding(path: &Path, subtitles: &SubtitleFileHandler, parameter_name: &str) {
    if let Some(encoding) = subtitles.guessed_encoding() {
        logln!(
            "warn: guessed that the encoding of '{}' is {encoding}; if letters are wrong in the output, pass the right one, for example '--{parameter_name} windows-1251'",
            path.display()
        );
        logln!();
    }
}

// //////////////////////////////////////////////////////////////////////////////////////////////////

fn run() -> anyhow::Result<Option<serde_json::Value>> {
    let (job, args) = parse_args()?;
    match job {
        Job::SingleFile {
            reference,
            incorrect,
            output,
        } => sync_file(&reference, &incorrect, &output, &args),
        Job::Folder(folder) => sync_folder(&folder, &args).map(|()| None),
    }
}

fn sync_folder(folder: &Path, args: &Arguments) -> anyhow::Result<()> {
    let total_start = Instant::now();
    let plan = folder::plan(&folder::list_files(folder)?);

    let outcomes = folder::sync_all_parallel(
        &plan,
        args.dry_run,
        std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
        |video| {
            logln!();
            prepare_reference_file(video, args, None)
        },
        |video, reference, subtitle, original| {
            logln!();
            let inc_file =
                SubtitleFileHandler::parse_sub_file(subtitle, original, args.encoding_inc, args.sub_fps_inc)?;
            warn_about_guessed_encoding(subtitle, &inc_file, "encoding-inc");
            let synchronized = synchronize(video, reference, subtitle, inc_file, args)?;
            Ok(if let Some(reason) = synchronized.review {
                Correction::NeedsReview(reason)
            } else if synchronized.was_in_sync {
                Correction::Apply(original.to_vec())
            } else {
                Correction::Apply(synchronized.data)
            })
        },
    );

    logln!();
    logln!("Results:");
    let (mut synced, mut unchanged, mut failed) = (0, 0, 0);
    let mut skipped_count = plan.skipped.len();
    for (subtitle, outcome) in &outcomes {
        match outcome {
            Outcome::Synced { backup } => {
                synced += 1;
                logln!("  synced    {} (backup: {})", subtitle.display(), backup.display());
            }
            Outcome::WouldSync => {
                synced += 1;
                logln!("  would sync {}", subtitle.display());
            }
            Outcome::Unchanged => {
                unchanged += 1;
                logln!("  unchanged {}", subtitle.display());
            }
            Outcome::NeedsReview(reason) => {
                skipped_count += 1;
                logln!("  skipped   {}: low confidence ({reason})", subtitle.display());
            }
            Outcome::Failed(error) => {
                failed += 1;
                logln!("  failed    {}: {error:#}", subtitle.display());
            }
        }
    }
    for skipped in &plan.skipped {
        logln!("  skipped   {}: {}", skipped.subtitle.display(), skipped.reason);
    }
    logln!();
    if args.dry_run {
        logln!("{synced} would sync, {unchanged} unchanged, {failed} failed, {skipped_count} skipped");
    } else {
        logln!("{synced} synced, {unchanged} unchanged, {failed} failed, {skipped_count} skipped");
    }
    logln!();

    anyhow::ensure!(failed == 0, "{failed} of {} subtitle files failed", outcomes.len());
    if args.timings {
        logln!(
            "timing: folder_total={:.2}ms pairs={} subtitles={}",
            total_start.elapsed().as_secs_f64() * 1000.0,
            plan.pairs.len(),
            outcomes.len()
        );
    }
    Ok(())
}

fn sync_file(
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
        let ref_file = prepare_reference_file(reference_file_path, args, None)?;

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
    let ref_file = prepare_reference_file(reference_file_path, args, decode_timings.as_mut())?;
    let ref_total_dur = ref_start.elapsed();
    let reference_encoding = match &ref_file {
        InputFileHandler::Subtitle(subtitles) => subtitles
            .guessed_encoding()
            .map(|encoding| format!("guessed reference encoding: {encoding}")),
        InputFileHandler::Video(_) => None,
    };
    let mut synchronized = synchronize(reference_file_path, &ref_file, incorrect_file_path, inc_file, args)?;
    synchronized.warnings.extend(input_encoding);
    synchronized.warnings.extend(reference_encoding);
    let write_start = Instant::now();
    let written = !args.dry_run && !(args.json && synchronized.review.is_some());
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
    let result = serde_json::json!({
        "schema_version": 1,
        "status": if synchronized.review.is_some() { "low_confidence" } else { "done" },
        "dry_run": args.dry_run,
        "output_path": output_file_path.to_string_lossy(),
        "backup_path": null,
        "written": written,
        "fps_scale": synchronized.fps_scale,
        "offsets_ms": synchronized.offsets_ms,
        "split_count": synchronized.split_count,
        "confidence": if synchronized.review.is_some() { "low" } else { "not_flagged" },
        "warnings": synchronized.warnings,
    });
    if synchronized.review.is_some() && args.json {
        return Err(LowConfidence(result).into());
    }
    Ok(args.json.then_some(result))
}

#[derive(Debug, thiserror::Error)]
#[error("low confidence alignment")]
struct LowConfidence(serde_json::Value);

#[derive(Default)]
struct SyncTimings {
    fps_guess: Duration,
    align: Duration,
    align_retry: Duration,
    retime: Duration,
}

struct Synchronized {
    /// The content of the incorrect file with corrected timing.
    data: Vec<u8>,
    /// Whether the correction is too small to matter.
    was_in_sync: bool,
    review: Option<&'static str>,
    fps_scale: f64,
    offsets_ms: Vec<i64>,
    split_count: usize,
    warnings: Vec<String>,
    timings: SyncTimings,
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

fn synchronize(
    reference_file_path: &Path,
    ref_file: &InputFileHandler,
    incorrect_file_path: &Path,
    inc_file: SubtitleFileHandler,
    args: &Arguments,
) -> anyhow::Result<Synchronized> {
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
    sync_timings.align = align_start.elapsed();
    let fps_scaling_factor = ratio_index.map_or(1., |index| ratios[index]);
    let final_input = if ratio_index.is_some() {
        input
    } else {
        &inc_aligner_timespans
    };
    let all_input = has_splits(&alg_deltas).then(|| {
        timings_to_alg_timespans(inc_file.timespans(), args.interval)
            .into_iter()
            .map(|span| span.scaled(fps_scaling_factor))
            .collect::<Vec<_>>()
    });
    let reorders_cues = |deltas: &[AlgTimeDelta]| {
        all_input.as_ref().is_some_and(|spans| {
            let spread = line_filter::spread_to_all_lines(deltas, inc_file.timespans(), &inc_mask);
            timing_jumps(spans, &spread, args.interval).rewind_ms > 0
        })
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
    let review = alignment_review(&ref_aligner_timespans, final_input, &alg_deltas, args.interval)
        .or_else(|| reorders_cues(&alg_deltas).then_some("timing jumps put cues out of order"));
    if let Some(reason) = review {
        eprintln!(
            "warn: low confidence alignment for '{}': {reason}. Check the result. Try a correctly timed subtitle reference, or use --no-split -g if only a constant delay is expected.",
            incorrect_file_path.display(),
        );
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

    fn scaled_timespan(ts: TimeSpan, fps_scaling_factor: f64) -> TimeSpan {
        TimeSpan::new(
            TimePoint::from_msecs((ts.start.msecs() as f64 * fps_scaling_factor) as i64),
            TimePoint::from_msecs((ts.end.msecs() as f64 * fps_scaling_factor) as i64),
        )
    }

    let mut corrected_timespans: Vec<subparse::timetypes::TimeSpan> = inc_file
        .timespans()
        .iter()
        .zip(deltas.iter())
        .map(|(&timespan, &delta)| scaled_timespan(timespan, fps_scaling_factor) + delta)
        .collect();

    let mut warnings = Vec::new();
    if let Some(reason) = review {
        warnings.push(reason.to_string());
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

    let was_in_sync = folder::is_already_in_sync(inc_file.timespans(), &corrected_timespans);

    let retime_start = Instant::now();
    // incorrect file -> correct file
    let data = inc_file
        .retime(&corrected_timespans)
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

// //////////////////////////////////////////////////////////////////////////////////////////////////

fn main() {
    if std::env::args_os().len() <= 1 {
        print_usage();
        console::wait_if_double_clicked();
        std::process::exit(2);
    }

    let json_mode = std::env::args_os().any(|arg| arg == "--json");
    match run() {
        Ok(result) => {
            if let Some(result) = result {
                println!("{result}");
            }
            std::process::exit(0)
        }
        Err(error) => {
            if let Some(low) = error.downcast_ref::<LowConfidence>() {
                println!("{}", low.0);
                std::process::exit(3)
            }
            let code = if error.downcast_ref::<video_decoder::MissingToolsError>().is_some() {
                4
            } else if error.downcast_ref::<clap::Error>().is_some() {
                2
            } else {
                1
            };
            if json_mode {
                println!(
                    "{}",
                    serde_json::json!({"schema_version": 1, "status": "error", "error": format!("{error:#}"), "exit_code": code})
                );
            }
            print_error_chain(error);
            std::process::exit(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_auto_encoding_label_in_any_case() {
        for label in ["auto", "AUTO", "Auto", " auto "] {
            let flag = format!("--encoding-inc={label}");
            let matches = command()
                .try_get_matches_from(["rustcue", "--folder", ".", flag.as_str()])
                .unwrap();
            assert!(get_encoding(&matches, "encoding-inc").unwrap().is_none(), "{label}");
        }
        let matches = command()
            .try_get_matches_from(["rustcue", "--folder", ".", "--encoding-inc=klingon"])
            .unwrap();
        assert!(get_encoding(&matches, "encoding-inc").is_err());
    }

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
}
