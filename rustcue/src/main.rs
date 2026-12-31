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
    () => {
        rustcue::log_stderr(format_args!(""));
    };
    ($($arg:tt)*) => {
        rustcue::log_stderr(format_args!($($arg)*));
    };
}

mod arguments;
mod audio_alignment;
mod batch;
mod embedded;
mod output;
mod single_file;
#[cfg(windows)]
mod wildcard;

use std::ffi::OsString;
use std::path::Path;
use std::time::Instant;

use rustcue::folder::{Correction, Outcome};
use rustcue::{SubtitleFileHandler, print_error_chain};

use crate::arguments::{Job, parse_args, usage};
use crate::output::{LowConfidence, Payload, error_code, json_error};
use crate::single_file::{prepare_reference_file, synchronize, warn_about_guessed_encoding};

// //////////////////////////////////////////////////////////////////////////////////////////////////

fn run(argv: Vec<OsString>) -> anyhow::Result<(i32, Option<Payload>)> {
    let (job, args) = parse_args(argv)?;
    match job {
        Job::SingleFile {
            reference,
            incorrect,
            output,
        } => single_file::sync_file(&reference, &incorrect, &output, None, &args)
            .map(|result| (0, result.map(Payload::Json))),
        Job::Folder(folder) => sync_folder(&folder, &args).map(|()| (0, None)),
        Job::ListTracks(path) => embedded::list(&path, args.json).map(|payload| (0, payload)),
        Job::OutputDirectory {
            reference,
            inputs,
            out_dir,
            batch,
        } => batch::run_list(&reference, inputs, &out_dir, batch, &args),
        Job::Manifest(path) => batch::run_manifest(&path, &args),
    }
}

/// Each worker of a folder or batch job with media can keep one FFmpeg process busy.
const MAX_MEDIA_WORKERS: usize = 4;

fn available_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

fn sync_folder(folder: &Path, args: &crate::arguments::Arguments) -> anyhow::Result<()> {
    let total_start = Instant::now();
    let plan = rustcue::folder::plan_folder(folder, args.recursive)?;

    let workers = available_threads().min(MAX_MEDIA_WORKERS);
    let job_args = args.shared_by(workers.min(plan.pairs.len()));
    let outcomes = rustcue::folder::sync_all_parallel(
        &plan,
        args.dry_run,
        workers,
        |video| {
            logln!();
            prepare_reference_file(video, &job_args, None, true)
        },
        |video, reference, subtitle, original| {
            logln!();
            let inc_file =
                SubtitleFileHandler::parse_sub_file(subtitle, original, args.encoding_inc, args.sub_fps_inc)?;
            warn_about_guessed_encoding(subtitle, &inc_file, "encoding-inc");
            single_file::emit_subtitle_diagnostics(&inc_file, subtitle, "input");
            let synchronized = synchronize(video, reference, subtitle, inc_file, &job_args)?;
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

fn exit_result(argv: Vec<OsString>) -> (i32, Option<Payload>) {
    let json_mode = argv.iter().any(|arg| arg == "--json");
    let error = match run(argv) {
        Ok(result) => return result,
        Err(error) => error,
    };
    if let Some(low) = error.downcast_ref::<LowConfidence>() {
        return (3, json_mode.then(|| Payload::Json(low.0.clone())));
    }
    if let Some(clap_error) = error.downcast_ref::<clap::Error>()
        && matches!(
            clap_error.kind(),
            clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
        )
    {
        return (0, Some(Payload::Text(clap_error.to_string())));
    }
    let code = error_code(&error);
    let payload = json_mode.then(|| Payload::Json(json_error(&error, code)));
    print_error_chain(error);
    (code, payload)
}

/// Waits for Enter if rustcue has a console window of its own, which would otherwise close before
/// anything can be read. Returns at once when run from a terminal or a script.
#[cfg(windows)]
fn wait_if_double_clicked() {
    use std::io::{IsTerminal, Write};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(process_list: *mut u32, process_count: u32) -> u32;
    }

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return;
    }

    let mut process_ids = [0_u32; 1];
    // SAFETY: the pointer is valid for writes of the one value that `process_count` allows.
    let attached_processes = unsafe { GetConsoleProcessList(process_ids.as_mut_ptr(), 1) };

    // A shell that started rustcue is attached to the same console, so the count is higher then.
    if attached_processes == 1 {
        let _ = writeln!(std::io::stdout().lock(), "\nPress Enter to close this window.");
        // The window is about to close either way, so a read error needs no handling.
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(not(windows))]
fn wait_if_double_clicked() {}

fn main() -> std::process::ExitCode {
    let argv: Vec<_> = std::env::args_os().collect();
    let no_args = argv.len() <= 1;
    #[cfg(windows)]
    if !no_args {
        rustcue::register_console_interrupt_handler();
    }
    let (code, payload) = if no_args {
        (2, Some(Payload::Text(usage())))
    } else {
        exit_result(argv)
    };
    #[cfg(windows)]
    rustcue::exit_if_console_interrupted();
    if let Some(payload) = payload
        && let Err(error) = payload.deliver(std::io::stdout().lock())
    {
        if payload.written() {
            logln!("error: output was written before stdout result delivery failed: {error}");
        } else {
            logln!("error: could not deliver result to stdout: {error}");
        }
        return std::process::ExitCode::FAILURE;
    }
    if no_args {
        wait_if_double_clicked();
    }
    std::process::ExitCode::from(code as u8)
}
