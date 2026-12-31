//! Command line arguments: the clap command definition, the parsed [`Arguments`] and the
//! [`Job`] that says which files to work on.

use clap::{Arg, ArgAction, Command, value_parser};
use encoding_rs::Encoding;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::result::Result;
use std::str::FromStr;

use rustcue::errors::{InputArgumentsError, InputArgumentsErrorKind};
use rustcue::{MAX_FPS, MIN_FPS, PKG_DESCRIPTION, PKG_NAME, PKG_VERSION};

pub const MAX_SPEED_OPTIMIZATION: f64 = 1000.0;
const MEDIA_HELP: &str = "Media references use a suitable embedded text subtitle by default, falling back to audio. --index selects audio; --force-audio restores audio-only selection. Low-confidence results exit 3 without writing; use --allow-low-confidence to write anyway. Folder mode skips low-confidence results. On Windows, replacement requires preserving the destination metadata. Timing jumps are reported for inspection. The '_' debug input extracts the selected reference; use --force-audio to see detected speech. Formats: SRT, ASS/SSA, VobSub IDX and MicroDVD SUB. Video and audio references require FFmpeg and FFprobe.";
const BATCH_HELP: &str = "Batch usage:\n  rustcue REF --out-dir DIR INPUT [INPUT...]\n  rustcue REF --batch --out-dir DIR INPUT [INPUT...]\n  rustcue REF --single INPUT OUTPUT\n  rustcue REF --single --out-dir DIR INPUT\n  rustcue --batch --manifest JOBS.json\n\nWith --out-dir, two or more inputs select batch mode. --batch forces batch mode and --single requires exactly one input. Outputs must be new when using --out-dir or --manifest. Batch supports --dry-run and ordered --json results.";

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

/// Does reading, parsing and nice error handling for an i64 clap parameter.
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

/// Reads `--max-offset` in seconds as whole milliseconds. `None` means no limit.
fn max_offset_ms(matches: &clap::ArgMatches) -> Result<Option<i64>, InputArgumentsError> {
    let Some(value) = matches.get_one::<String>("max-offset") else {
        return Ok(None);
    };
    let seconds: f64 = f64::from_str(value).map_err(|source| {
        InputArgumentsErrorKind::ArgumentParseError {
            argument_name: "max-offset".to_string(),
            value: value.to_string(),
        }
        .with_source(source)
    })?;
    if !seconds.is_finite() || seconds < 0. {
        return Err(InputArgumentsErrorKind::ExpectedNonNegativeNumber {
            argument_name: "max-offset".to_string(),
            value: seconds,
        }
        .into());
    }
    Ok(Some((seconds * 1000.0).round() as i64))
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
pub enum Job {
    SingleFile {
        reference: PathBuf,
        incorrect: PathBuf,
        output: PathBuf,
    },
    Folder(PathBuf),
    ListTracks(PathBuf),
    OutputDirectory {
        reference: PathBuf,
        inputs: Vec<PathBuf>,
        out_dir: PathBuf,
        batch: bool,
    },
    Manifest(PathBuf),
}

#[derive(Clone)]
pub struct Arguments {
    pub interval: i64,

    pub split_penalty: f64,

    pub sub_fps_inc: f64,
    pub sub_fps_ref: f64,

    pub allow_negative_timestamps: bool,

    /// having a value of `None` means autodetect encoding
    pub encoding_ref: Option<&'static Encoding>,
    pub encoding_inc: Option<&'static Encoding>,

    pub guess_fps_ratio: bool,
    pub no_split_mode: bool,
    pub match_all_lines: bool,
    pub speed_optimization: Option<f64>,

    pub audio_index: Option<usize>,
    pub force_audio: bool,
    pub allow_low_confidence: bool,
    pub subtitle_track: Option<usize>,
    pub json: bool,
    pub dry_run: bool,
    pub recursive: bool,
    pub timings: bool,

    /// Refuses alignments that move a cue further than this, in milliseconds.
    pub max_offset_ms: Option<i64>,

    /// How many threads one alignment may use. Not an option; the result does not depend on it.
    pub align_threads: usize,
    /// Whether a job may run a second FFmpeg process next to the one that decodes the audio.
    pub overlap_extraction: bool,
}

impl Arguments {
    /// The arguments for one of `workers` jobs that share the CPU.
    pub fn shared_by(&self, workers: usize) -> Self {
        Self {
            align_threads: (self.align_threads / workers.max(1)).max(1),
            overlap_extraction: self.overlap_extraction && workers <= 1,
            ..self.clone()
        }
    }
}

fn command(out_dir: bool, new_mode: bool) -> Command {
    let mut positional = vec!["reference-file", "incorrect-sub-file"];
    if !out_dir {
        positional.push("output-file-path");
    }
    let mut alternatives = vec!["folder", "list-tracks"];
    if new_mode {
        alternatives.push("manifest");
    }
    let input = Arg::new("incorrect-sub-file")
        .value_parser(value_parser!(PathBuf))
        .help("Subtitle file to fix")
        .required_unless_present_any(alternatives.clone());
    let mut cmd = Command::new(PKG_NAME.unwrap_or("rustcue"))
        .version(PKG_VERSION.unwrap_or("unknown (not compiled with cargo)"))
        .about(PKG_DESCRIPTION.unwrap_or("unknown (not compiled with cargo)"))
        .arg(
            Arg::new("reference-file")
                .value_parser(value_parser!(PathBuf))
                .help("Video, audio, or correctly timed subtitle file")
                .required_unless_present_any(alternatives.clone()),
        )
        .arg(if out_dir {
            input.num_args(1..).action(ArgAction::Append)
        } else {
            input
        });
    if !out_dir {
        cmd = cmd.arg(
            Arg::new("output-file-path")
                .value_parser(value_parser!(PathBuf))
                .help("Path for the corrected subtitle file")
                .required_unless_present_any(alternatives),
        );
    }
    if new_mode {
        cmd = cmd
            .arg(
                Arg::new("out-dir")
                    .long("out-dir")
                    .value_name("DIR")
                    .value_parser(value_parser!(PathBuf))
                    .conflicts_with_all(["folder", "list-tracks", "manifest"])
                    .help("Write corrected subtitles under their original names in an existing directory"),
            )
            .arg(
                Arg::new("batch")
                    .long("batch")
                    .action(ArgAction::SetTrue)
                    .conflicts_with_all(["single", "folder", "list-tracks"])
                    .help("Force batch mode with --out-dir or --manifest"),
            )
            .arg(
                Arg::new("single")
                    .long("single")
                    .action(ArgAction::SetTrue)
                    .conflicts_with_all(["manifest", "folder", "list-tracks"])
                    .help("Force single-file mode"),
            )
            .arg(
                Arg::new("manifest")
                    .long("manifest")
                    .value_name("JSON")
                    .value_parser(value_parser!(PathBuf))
                    .requires("batch")
                    .conflicts_with_all(["folder", "list-tracks"])
                    .conflicts_with_all(positional.clone())
                    .help("Read ordered reference, input and output triples from a JSON file"),
            );
    }
    cmd.after_help(format!("{BATCH_HELP}\n\n{MEDIA_HELP}"))
        .arg(Arg::new("folder")
            .short('f')
            .long("folder")
            .value_name("folder")
            .value_parser(value_parser!(PathBuf))
            .conflicts_with_all(positional.clone())
            .help(format!("Fixes all subtitles in a folder (add --recursive for its subfolders). A subtitle is compared with the video of the same name; a language may follow the name, as in movie.en.srt. The previous version of every changed file is kept as movie.en.srt.bak. A file is left alone if every cue start and end would move by at most {} ms", rustcue::folder::ALIGNMENT_NOISE_MS)))
        .arg(Arg::new("recursive").long("recursive").action(ArgAction::SetTrue).requires("folder")
            .conflicts_with_all(positional.clone()).conflicts_with("list-tracks")
            .help("With --folder, also fix the subtitles in its subfolders. Videos and subtitles are only paired within the same folder"))
        .arg(Arg::new("list-tracks").long("list-tracks").value_name("VIDEO")
            .value_parser(value_parser!(PathBuf)).conflicts_with("folder").conflicts_with_all(positional)
            .help("List embedded subtitle tracks and their absolute stream indices"))
        .arg(Arg::new("force-audio").long("force-audio").action(ArgAction::SetTrue).conflicts_with("subtitle-track")
            .help("Use audio instead of embedded subtitles. Requires an audio or video reference."))
        .arg(Arg::new("allow-low-confidence").long("allow-low-confidence").action(ArgAction::SetTrue).conflicts_with("folder")
            .help(if new_mode {
                "Write a low-confidence result anyway, including when --max-offset is exceeded"
            } else {
                "Write a low-confidence single-file result anyway, including when --max-offset is exceeded; existing output is replaced without a backup"
            }))
        .arg(Arg::new("subtitle-track").long("subtitle-track").value_name("STREAM").conflicts_with_all(["force-audio", "index"])
            .help("Use a specific embedded text subtitle by absolute FFprobe stream index"))
        .arg(Arg::new("json").long("json").action(ArgAction::SetTrue).conflicts_with("folder")
            .help(if new_mode {
                "Emit a versioned JSON result for one file, a batch, or a track list. Exit 1 if stdout delivery fails."
            } else {
                "Emit a versioned JSON result for a single file or track list. Exit 1 if stdout delivery fails."
            }))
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
        .arg(Arg::new("max-offset")
            .long("max-offset")
            .value_name("SECONDS")
            .allow_negative_numbers(true)
            .help("Flag results that would move any saved timestamp by more than this many seconds, including clamping and format rounding. Single-file jobs refuse with code 3. Folder mode skips the file."))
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
            .help("Use this absolute FFprobe stream index for audio. Automatic selection prefers main audio, then the default flag, fewer channels and lower indexes.")
            .long("index")
            .value_name("STREAM")
        )
}

/// Shown instead of an error about missing arguments.
pub fn usage() -> String {
    format!(
        "rustcue fixes the timing of subtitles by comparing them with a video or with correct subtitles.

Run it from a terminal:

    rustcue <video or correct subtitle file> <subtitle file to fix> <output file>

Example:

    rustcue movie.mkv movie.srt movie.fixed.srt

Fix all subtitles in a folder, with backups:

    rustcue --folder \"D:\\Shows\\Season 1\"

Fix several subtitles with one reference, into a folder that exists:

    rustcue movie.mkv --out-dir fixed movie.en.srt movie.fr.srt

{}\n",
        command(false, false).render_help()
    )
}

pub fn parse_args(argv: Vec<OsString>) -> anyhow::Result<(Job, Arguments)> {
    // Select the positional grammar before parsing, while leaving legacy Clap diagnostics intact.
    let mut out_dir = false;
    let mut new_mode = false;
    for arg in argv.iter().skip(1).take_while(|arg| *arg != "--") {
        let name = arg.as_encoded_bytes().split(|&byte| byte == b'=').next().unwrap();
        out_dir |= name == b"--out-dir";
        new_mode |= matches!(name, b"--batch" | b"--single" | b"--manifest" | b"--out-dir");
    }
    let mut cmd = command(out_dir, new_mode);
    let matches = cmd.try_get_matches_from_mut(argv).map_err(|mut error| {
        use clap::error::{ContextKind, ContextValue, ErrorKind};
        if error.kind() == ErrorKind::UnknownArgument
            && matches!(error.get(ContextKind::InvalidArg), Some(ContextValue::String(arg)) if !arg.starts_with('-'))
        {
            error.insert(
                ContextKind::Suggested,
                ContextValue::StyledStrs(vec![
                    "for several subtitles, use: rustcue REF --out-dir DIR INPUT [INPUT...]".into(),
                ]),
            );
        }
        error
    })?;

    let usage_error = |message| clap::Error::raw(clap::error::ErrorKind::ArgumentConflict, message);
    let job = if let Some(path) = matches.get_one::<PathBuf>("list-tracks") {
        Job::ListTracks(path.clone())
    } else if let Some(folder) = matches.get_one::<PathBuf>("folder") {
        Job::Folder(folder.clone())
    } else if new_mode && let Some(path) = matches.get_one::<PathBuf>("manifest") {
        Job::Manifest(path.clone())
    } else {
        let reference = matches.get_one::<PathBuf>("reference-file").unwrap().clone();
        if out_dir {
            let inputs = matches.get_many::<PathBuf>("incorrect-sub-file").unwrap().cloned();
            // Windows shells pass wildcards on to the program.
            #[cfg(windows)]
            let inputs = crate::wildcard::expand_all(inputs)
                .map_err(|error| clap::Error::raw(clap::error::ErrorKind::ValueValidation, format!("{error:#}\n")))?;
            #[cfg(not(windows))]
            let inputs: Vec<_> = inputs.take(crate::batch::MAX_BATCH_JOBS + 1).collect();
            if matches.get_flag("single") && inputs.len() != 1 {
                return Err(usage_error("--single requires exactly one input").into());
            }
            if inputs
                .iter()
                .any(|input| input == OsStr::new("_") || input.file_name().is_none())
            {
                return Err(
                    usage_error("--out-dir requires subtitle filenames; use REF _ OUTPUT for extraction").into(),
                );
            }
            Job::OutputDirectory {
                reference,
                batch: matches.get_flag("batch") || inputs.len() > 1,
                inputs,
                out_dir: matches.get_one::<PathBuf>("out-dir").unwrap().clone(),
            }
        } else {
            if new_mode && matches.get_flag("batch") {
                return Err(usage_error("--batch requires --out-dir or --manifest").into());
            }
            Job::SingleFile {
                reference,
                incorrect: matches.get_one::<PathBuf>("incorrect-sub-file").unwrap().clone(),
                output: matches.get_one::<PathBuf>("output-file-path").unwrap().clone(),
            }
        }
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
        force_audio: matches.get_flag("force-audio"),
        allow_low_confidence: matches.get_flag("allow-low-confidence"),
        subtitle_track: unpack_optional_clap_number_usize(&matches, "subtitle-track")?,
        json: matches.get_flag("json"),
        dry_run: matches.get_flag("dry-run"),
        recursive: matches.get_flag("recursive"),
        timings: matches.get_flag("timings"),
        max_offset_ms: max_offset_ms(&matches)?,
        align_threads: crate::available_threads(),
        overlap_extraction: true,
    };
    Ok((job, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_auto_encoding_label_in_any_case() {
        for label in ["auto", "AUTO", "Auto", " auto "] {
            let flag = format!("--encoding-inc={label}");
            let matches = command(false, false)
                .try_get_matches_from(["rustcue", "--folder", ".", flag.as_str()])
                .unwrap();
            assert!(get_encoding(&matches, "encoding-inc").unwrap().is_none(), "{label}");
        }
        let matches = command(false, false)
            .try_get_matches_from(["rustcue", "--folder", ".", "--encoding-inc=klingon"])
            .unwrap();
        assert!(get_encoding(&matches, "encoding-inc").is_err());
    }

    #[test]
    fn converts_max_offset_seconds_to_milliseconds() {
        let with_flag = |flag: &str| {
            command(false, false)
                .try_get_matches_from(["rustcue", "--folder", ".", format!("--max-offset={flag}").as_str()])
                .unwrap()
        };
        assert_eq!(max_offset_ms(&with_flag("0.5")).unwrap(), Some(500));
        assert_eq!(max_offset_ms(&with_flag("1.2")).unwrap(), Some(1200));
        assert_eq!(max_offset_ms(&with_flag("0")).unwrap(), Some(0));
        assert!(max_offset_ms(&with_flag("-1")).is_err());
        assert!(max_offset_ms(&with_flag("nan")).is_err());
        assert!(max_offset_ms(&with_flag("inf")).is_err());
        assert!(max_offset_ms(&with_flag("soon")).is_err());
        let without_flag = command(false, false)
            .try_get_matches_from(["rustcue", "--folder", "."])
            .unwrap();
        assert_eq!(max_offset_ms(&without_flag).unwrap(), None);
    }
}
