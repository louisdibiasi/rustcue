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

macro_rules! logln {
    ($($arg:tt)*) => {
        eprintln!($($arg)*);
    };
}

mod arguments;
mod audio_alignment;
mod console;
mod embedded;
mod output;
mod single_file;

use std::path::Path;
use std::time::Instant;

use rustcue::folder::{Correction, Outcome};
use rustcue::{SubtitleFileHandler, print_error_chain};

use crate::arguments::{Job, parse_args, print_usage};
use crate::output::{LowConfidence, json_error};
use crate::single_file::{prepare_reference_file, synchronize, warn_about_guessed_encoding};

// //////////////////////////////////////////////////////////////////////////////////////////////////

fn run() -> anyhow::Result<Option<serde_json::Value>> {
    let (job, args) = parse_args()?;
    match job {
        Job::SingleFile {
            reference,
            incorrect,
            output,
        } => single_file::sync_file(&reference, &incorrect, &output, &args),
        Job::Folder(folder) => sync_folder(&folder, &args).map(|()| None),
        Job::ListTracks(path) => embedded::list(&path, args.json),
    }
}

fn sync_folder(folder: &Path, args: &crate::arguments::Arguments) -> anyhow::Result<()> {
    let total_start = Instant::now();
    let plan = rustcue::folder::plan_folder(folder, args.recursive)?;

    let outcomes = rustcue::folder::sync_all_parallel(
        &plan,
        args.dry_run,
        std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
        |video| {
            logln!();
            prepare_reference_file(video, args, None, true)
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
                // Only a JSON job prints the result; other modes already warned on stderr.
                if json_mode {
                    println!("{}", low.0);
                }
                std::process::exit(3)
            }
            let code = if error
                .downcast_ref::<rustcue::video_decoder::MissingToolsError>()
                .is_some()
            {
                4
            } else if error.downcast_ref::<clap::Error>().is_some()
                || error.downcast_ref::<rustcue::errors::InputArgumentsError>().is_some()
                || error
                    .downcast_ref::<rustcue::errors::InputArgumentsErrorKind>()
                    .is_some()
            {
                2
            } else {
                1
            };
            if json_mode {
                println!("{}", json_error(&error, code));
            }
            print_error_chain(error);
            std::process::exit(code)
        }
    }
}
