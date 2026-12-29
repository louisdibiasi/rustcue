//! Fixes all subtitles in a folder: pairs them with videos by name and replaces each subtitle file
//! only after a backup of it was made.

mod plan;
mod replace;
#[cfg(test)]
mod tests;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use subparse::timetypes::{TimePoint, TimeSpan};

use crate::ordered::{OrderedLog, run_ordered};
use crate::progress::buffer_diagnostics;
use crate::read_file_to_bytes;

pub use plan::{Pair, Plan, Skipped, list_files, plan, plan_folder};
use replace::replace_keeping_backup;

/// Aligning generated speech twice still moved cues by up to 102 ms on the second pass.
pub const ALIGNMENT_NOISE_MS: i64 = 110;

#[derive(Debug)]
pub enum Outcome {
    /// The subtitle file was replaced; the previous content is in `backup`.
    Synced { backup: PathBuf },
    /// The subtitle file already had the right timing and was not touched.
    Unchanged,
    /// A dry run would replace the subtitle.
    WouldSync,
    /// The proposed timing needs review. The file was not touched.
    NeedsReview(&'static str),
    /// The subtitle file was not touched.
    Failed(anyhow::Error),
}

pub enum Correction {
    Apply(Vec<u8>),
    NeedsReview(&'static str),
}

/// Fixes every subtitle in the plan. An error, or even a panic, only affects the file it happens in.
///
/// `open_reference` reads a video, `synchronize` decides whether to write new content.
pub fn sync_all<Reference>(
    plan: &Plan,
    mut open_reference: impl FnMut(&Path) -> anyhow::Result<Reference>,
    mut synchronize: impl FnMut(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Correction>,
) -> Vec<(PathBuf, Outcome)> {
    sync_all_with_dry_run(plan, false, &mut open_reference, &mut synchronize)
}

/// As `sync_all`, but a dry run never writes subtitle or backup files.
pub fn sync_all_with_dry_run<Reference>(
    plan: &Plan,
    dry_run: bool,
    mut open_reference: impl FnMut(&Path) -> anyhow::Result<Reference>,
    mut synchronize: impl FnMut(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Correction>,
) -> Vec<(PathBuf, Outcome)> {
    let mut outcomes = Vec::new();
    for pair in &plan.pairs {
        outcomes.extend(sync_pair(pair, dry_run, &mut open_reference, &mut synchronize));
    }
    outcomes
}

fn sync_pair<Reference>(
    Pair { video, subtitles }: &Pair,
    dry_run: bool,
    mut open_reference: impl FnMut(&Path) -> anyhow::Result<Reference>,
    mut synchronize: impl FnMut(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Correction>,
) -> Vec<(PathBuf, Outcome)> {
    let mut outcomes = Vec::new();
    let reference = without_panic(|| open_reference(video)).map_err(|error| format!("{error:#}"));
    for subtitle in subtitles {
        let outcome = match &reference {
            Err(message) => Err(anyhow!("{message}")),
            Ok(reference) => (|| {
                let original = read_file_to_bytes(subtitle)?;
                match without_panic(|| synchronize(video, reference, subtitle, &original))? {
                    Correction::Apply(data) if dry_run => Ok(if data == original {
                        Outcome::Unchanged
                    } else {
                        Outcome::WouldSync
                    }),
                    Correction::Apply(data) => Ok(match replace_keeping_backup(subtitle, &original, &data)? {
                        Some(backup) => Outcome::Synced { backup },
                        None => Outcome::Unchanged,
                    }),
                    Correction::NeedsReview(reason) => Ok(Outcome::NeedsReview(reason)),
                }
            })(),
        };
        outcomes.push((subtitle.clone(), outcome.unwrap_or_else(Outcome::Failed)));
    }
    outcomes
}

/// Process separate videos concurrently, retaining plan order in the returned outcomes. The log of
/// each video is written as soon as every video before it is done.
pub fn sync_all_parallel<Reference>(
    plan: &Plan,
    dry_run: bool,
    jobs: usize,
    open_reference: impl Fn(&Path) -> anyhow::Result<Reference> + Sync,
    synchronize: impl Fn(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Correction> + Sync,
) -> Vec<(PathBuf, Outcome)> {
    let is_parallel = jobs.min(plan.pairs.len()) > 1;
    let log = OrderedLog::new(is_parallel.then_some(plan.pairs.len()));
    let mut outcomes = Vec::new();
    run_ordered(
        plan.pairs.len(),
        jobs,
        |index| {
            let work = || sync_pair(&plan.pairs[index], dry_run, &open_reference, &synchronize);
            if is_parallel {
                buffer_diagnostics(work)
            } else {
                (work(), Vec::new())
            }
        },
        |_, (found, messages)| {
            log.write(&messages);
            log.item_done();
            outcomes.extend(found);
        },
    );
    outcomes
}

/// Whether moving the cues from `before` to `after` would change no start or end time by more than
/// `ALIGNMENT_NOISE_MS`.
pub fn is_already_in_sync(before: &[TimeSpan], after: &[TimeSpan]) -> bool {
    let is_close = |a: TimePoint, b: TimePoint| a.msecs().abs_diff(b.msecs()) <= ALIGNMENT_NOISE_MS as u64;
    before.len() == after.len()
        && before
            .iter()
            .zip(after)
            .all(|(old, new)| is_close(old.start, new.start) && is_close(old.end, new.end))
}

fn without_panic<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("internal error, this is a bug in rustcue")))
}
