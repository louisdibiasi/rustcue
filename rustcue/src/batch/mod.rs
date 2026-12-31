//! Plan destinations before processing, then run every job from one queue. Jobs with the same
//! reference share one prepared copy of it.

mod plan;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::anyhow;
use rustcue::{OrderedLog, buffer_diagnostics, run_ordered};
use serde_json::{Value, json};

use crate::arguments::Arguments;
use crate::output::{LowConfidence, NewOutputFailure, Payload, error_code, json_error};
use crate::single_file::{PreparedReference, finish_file, load_input, prepare_timed_reference, sync_file};

use plan::{FilePair, PlannedFile, preflight, read_manifest};

#[derive(Debug, thiserror::Error)]
#[error("invalid batch plan")]
pub struct InvalidPlan(#[source] anyhow::Error);

pub(crate) const MAX_BATCH_JOBS: usize = 10_000;

pub(crate) fn check_job_count(count: usize) -> anyhow::Result<()> {
    anyhow::ensure!(count <= MAX_BATCH_JOBS, "batch exceeds the {MAX_BATCH_JOBS}-job limit");
    Ok(())
}

pub fn run_list(
    reference: &Path,
    inputs: Vec<PathBuf>,
    out_dir: &Path,
    batch: bool,
    args: &Arguments,
) -> anyhow::Result<(i32, Option<Payload>)> {
    check_job_count(inputs.len()).map_err(InvalidPlan)?;
    if !out_dir.is_dir() {
        return Err(InvalidPlan(anyhow!("output directory '{}' must already exist", out_dir.display())).into());
    }
    let pairs = inputs.into_iter().map(|input| FilePair {
        output: out_dir.join(input.file_name().unwrap()),
        reference: reference.to_owned(),
        input,
    });
    let plan = preflight(pairs.collect())?;
    if batch {
        Ok(run(plan, args))
    } else {
        let file = plan.into_iter().next().unwrap();
        let pair = file.pair;
        let result = sync_file(
            &pair.reference,
            &pair.input,
            &pair.output,
            Some(&file.destination?),
            args,
        )?;
        Ok((0, result.map(Payload::Json)))
    }
}

pub fn run_manifest(path: &Path, args: &Arguments) -> anyhow::Result<(i32, Option<Payload>)> {
    let pairs = read_manifest(path).map_err(InvalidPlan)?;
    Ok(run(preflight(pairs)?, args))
}

#[derive(Hash, PartialEq, Eq)]
enum ReferenceKey<Identity> {
    File(Identity),
    Path(PathBuf),
}

/// Memory grows with the workers: each one holds the score curves of one subtitle.
const MAX_SUBTITLE_WORKERS: usize = 8;

/// A Windows short name such as `LONGNA~1.SRT` can turn out to be a second name of the output that
/// another job creates. Which of the two is written then depends on which comes first.
fn may_be_short_name(path: &Path) -> bool {
    cfg!(windows)
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains('~'))
}

/// How many jobs run at once. Each one can keep an FFmpeg process busy, so media batches use no
/// more workers than folder mode, and only one for jobs that wait for the same reference anyway.
fn worker_count(plan: &[PlannedFile], threads: usize, writes_progress_lines: bool) -> usize {
    if plan.iter().any(|job| may_be_short_name(&job.pair.output)) {
        return 1;
    }
    if plan.iter().all(|job| rustcue::is_subtitle_path(&job.pair.reference)) {
        return (threads / 2).min(MAX_SUBTITLE_WORKERS).min(plan.len());
    }
    if writes_progress_lines {
        // Parallel jobs hold back their log, and with it the progress that was asked for.
        return 1;
    }
    threads
        .min(crate::MAX_MEDIA_WORKERS)
        .min(group_by_reference(plan).len())
}

fn run(plan: Vec<PlannedFile>, args: &Arguments) -> (i32, Option<Payload>) {
    let workers = worker_count(&plan, crate::available_threads(), rustcue::writes_progress_lines());
    let results = run_jobs(&plan, &args.shared_by(workers), workers);
    summarize(results, args)
}

/// The jobs that share a reference, as indexes into the plan.
fn group_by_reference(plan: &[PlannedFile]) -> Vec<Vec<usize>> {
    // Different extensions can select different parsers even for the same file identity.
    let mut indices = HashMap::new();
    let mut keys = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, job) in plan.iter().enumerate() {
        let path = &job.pair.reference;
        let group_index = *indices.entry(path).or_insert_with(|| {
            let key = rustcue::file_identity(path).map_or_else(
                |_| ReferenceKey::Path(path.canonicalize().unwrap_or_else(|_| path.clone())),
                ReferenceKey::File,
            );
            *keys
                .entry((key, rustcue::lowercase_extension(path)))
                .or_insert_with(|| {
                    let index = groups.len();
                    groups.push(Vec::new());
                    index
                })
        });
        groups[group_index].push(index);
    }
    groups
}

/// A reference that the first job to need it prepares for its whole group.
#[derive(Default)]
struct SharedReference {
    prepared: OnceLock<Result<PreparedReference, (PathBuf, anyhow::Error)>>,
    /// What preparing it logged. Written with the first job of the plan that uses the reference,
    /// whichever job prepared it.
    log: OnceLock<Vec<u8>>,
}

struct FinishedJob {
    file: Value,
    used_reference: bool,
    /// The log up to the point where the job needs the reference, and the log after it.
    logs: [Vec<u8>; 2],
}

/// Results in plan order. Results and logs do not depend on the number of workers.
fn run_jobs(plan: &[PlannedFile], args: &Arguments, workers: usize) -> Vec<Value> {
    let queue: Vec<(usize, usize, bool)> = group_by_reference(plan)
        .iter()
        .enumerate()
        .flat_map(|(group, jobs)| {
            let last = jobs.len() - 1;
            jobs.iter()
                .enumerate()
                .map(move |(position, &job)| (group, job, position == last))
                .collect::<Vec<_>>()
        })
        .collect();
    let group_count = queue.last().map_or(0, |(group, ..)| group + 1);
    let references: Vec<_> = (0..group_count)
        .map(|_| Mutex::new(Some(Arc::new(SharedReference::default()))))
        .collect();
    let reference_of = |group: usize| {
        let slot = references[group].lock().expect("no panic while holding the lock");
        slot.clone().expect("dropped after the last job of its group")
    };

    let buffered = workers > 1;
    let log = OrderedLog::new(buffered.then_some(queue.len()));
    let mut results = vec![Value::Null; plan.len()];
    let mut group_in_use = None;
    run_ordered(
        queue.len(),
        workers,
        |position| {
            let (group, index, _) = queue[position];
            run_job(index, &plan[index], &reference_of(group), args, buffered)
        },
        |position,
         FinishedJob {
             mut file,
             used_reference,
             logs,
         }| {
            let (group, index, is_last) = queue[position];
            let reference = reference_of(group);
            log.write(&logs[0]);
            if used_reference && group_in_use != Some(group) {
                group_in_use = Some(group);
                log.write(reference.log.get().map_or(&[], Vec::as_slice));
            }
            log.write(&logs[1]);
            log.item_done();
            if file["reference"].is_null()
                && group_in_use == Some(group)
                && let Some(Ok(prepared)) = reference.prepared.get()
            {
                file["reference"] = prepared.description.as_str().into();
                file["warnings"] = json!(prepared.warnings_for(&plan[index].pair.reference));
            }
            results[index] = file;
            if is_last {
                references[group]
                    .lock()
                    .expect("no panic while holding the lock")
                    .take();
            }
        },
    );
    results
}

fn run_job(index: usize, job: &PlannedFile, shared: &SharedReference, args: &Arguments, buffered: bool) -> FinishedJob {
    let pair = &job.pair;
    let start = Instant::now();
    let (input, before) = capture(buffered, || {
        catch_job(|| {
            let output = job.destination.as_ref().map_err(|error| anyhow!("{error:#}"))?;
            anyhow::ensure!(
                !job.input_missing,
                "input '{}' did not exist before the batch",
                pair.input.display()
            );
            Ok((output, load_input(&pair.input, &pair.output, args)?))
        })
    });
    let used_reference = input.is_ok();
    let (result, after) = capture(buffered, || {
        let (output, input) = input?;
        catch_job(|| {
            anyhow::ensure!(
                !job.reference_missing,
                "reference '{}' did not exist before the batch",
                pair.reference.display()
            );
            let mut timings = Default::default();
            let mut prepare = || {
                catch_job(|| {
                    let (reference, measured) = prepare_timed_reference(&pair.reference, args);
                    timings = measured;
                    reference
                })
            };
            let reference = shared.prepared.get_or_init(|| {
                let (reference, messages) = capture(buffered, &mut prepare);
                let _ = shared.log.set(messages);
                reference.map_err(|error| (pair.reference.clone(), error))
            });
            let retried;
            let reference = match reference {
                Ok(prepared) => Ok(prepared),
                Err((path, error)) if path.as_os_str() == pair.reference.as_os_str() => Err(error),
                // The cached error can name the path used to prepare it. Try this alias
                // itself so the error or success reflects the path supplied by this job.
                Err(_) => {
                    retried = prepare();
                    retried.as_ref()
                }
            };
            let reference = reference.map_err(|error| {
                if error_code(error) == 4 {
                    // Keep the typed missing-tool error in the cache for the other jobs.
                    return MissingReferenceTools(format!("{error:#}")).into();
                }
                anyhow!("{error:#}")
            })?;
            finish_file(&pair.reference, reference, input, Some(output), args, timings, start)
                .map(|result| result.expect("batch job has a result"))
        })
    });
    FinishedJob {
        file: file_result(index, pair, result, args),
        used_reference,
        logs: [before, after],
    }
}

fn capture<T>(buffered: bool, work: impl FnOnce() -> T) -> (T, Vec<u8>) {
    if buffered {
        buffer_diagnostics(work)
    } else {
        (work(), Vec::new())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct MissingReferenceTools(String);

fn catch_job<T>(job: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(job)).unwrap_or_else(|panic| {
        let reason = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("unknown cause");
        Err(anyhow!("subtitle job panicked: {reason}"))
    })
}

fn file_result(index: usize, pair: &FilePair, result: anyhow::Result<Value>, args: &Arguments) -> Value {
    let (mut file, status, code) = match result {
        Ok(file) => (file, if args.dry_run { "dry_run" } else { "written" }, 0),
        Err(error) => match error.downcast::<LowConfidence>() {
            Ok(low) => (low.0, "needs_review", 3),
            Err(error) => match error.downcast::<NewOutputFailure>() {
                Ok(failure) => {
                    let mut file = failure.result;
                    file["written"] = false.into();
                    file["error"] = format!("{:#}", failure.error).into();
                    (file, "error", 1)
                }
                Err(error) => {
                    let code = if error.is::<MissingReferenceTools>() { 4 } else { 1 };
                    let mut file = json_error(&error, code);
                    file["written"] = false.into();
                    file["warnings"] = json!([]);
                    (file, "error", code)
                }
            },
        },
    };
    file.as_object_mut().unwrap().remove("schema_version");
    file["index"] = index.into();
    file["status"] = status.into();
    file["exit_code"] = code.into();
    file["reference_path"] = pair.reference.to_string_lossy().into();
    file["input_path"] = pair.input.to_string_lossy().into();
    file["output_path"] = pair.output.to_string_lossy().into();
    file
}

fn summarize(files: Vec<Value>, args: &Arguments) -> (i32, Option<Payload>) {
    let mut counts = [("written", 0), ("dry_run", 0), ("needs_review", 0), ("error", 0)];
    let mut code = 0;
    logln!();
    logln!("Batch results:");
    for file in &files {
        let status = file["status"].as_str().unwrap();
        counts.iter_mut().find(|(key, _)| *key == status).unwrap().1 += 1;
        let file_code = file["exit_code"].as_i64().unwrap() as i32;
        code = match (code, file_code) {
            (4, _) | (_, 4) => 4,
            (1, _) | (_, 1) => 1,
            (3, _) | (_, 3) => 3,
            _ => 0,
        };
        let index = file["index"].as_u64().unwrap() + 1;
        let input = file["input_path"].as_str().unwrap();
        let output = file["output_path"].as_str().unwrap();
        let detail = file["error"].as_str().unwrap_or(status);
        logln!("  {index}. {input} -> {output}: {detail}");
    }
    let [(_, written), (_, dry_run), (_, needs_review), (_, errors)] = counts;
    logln!("{written} written, {dry_run} dry run, {needs_review} need review, {errors} failed");
    let result = args.json.then(|| Payload::Json(json!({
        "schema_version": 1,
        "status": "batch",
        "dry_run": args.dry_run,
        "written": written > 0,
        "exit_code": code,
        "summary": { "total": files.len(), "written": written, "dry_run": dry_run, "needs_review": needs_review, "error": errors },
        "files": files,
    })));
    (code, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn plan_for(root: &Path, references: &[&str]) -> Vec<PlannedFile> {
        fs::write(root.join("in.srt"), "").unwrap();
        let pairs = references.iter().enumerate().map(|(index, reference)| {
            fs::write(root.join(reference), "").unwrap();
            FilePair {
                reference: root.join(reference),
                input: root.join("in.srt"),
                output: root.join(format!("out{index}.srt")),
            }
        });
        preflight(pairs.collect()).unwrap()
    }

    #[test]
    fn media_batches_run_one_job_per_reference_up_to_a_limit() {
        let scratch = tempfile::tempdir().unwrap();
        let workers =
            |references: &[&str], threads, lines| worker_count(&plan_for(scratch.path(), references), threads, lines);
        let media = ["a.mkv", "b.mkv", "c.mkv", "d.mkv", "e.mkv", "f.mkv"];
        assert_eq!(workers(&media, 24, false), 4);
        assert_eq!(workers(&media, 2, false), 2);
        assert_eq!(workers(&media[..3], 24, false), 3);
        assert_eq!(workers(&["a.mkv"; 5], 24, false), 1);
        assert_eq!(workers(&["a.mkv", "a.mkv", "b.srt"], 24, false), 2);
        assert_eq!(workers(&media, 24, true), 1);
        assert_eq!(workers(&["a.srt"; 5], 24, true), 5);

        let mut plan = plan_for(scratch.path(), &media);
        plan[3].pair.output = scratch.path().join("LONGNA~1.SRT");
        assert_eq!(worker_count(&plan, 24, false), if cfg!(windows) { 1 } else { 4 });
    }

    /// Two groups whose jobs alternate, with inputs that fail before and after the reference is
    /// needed. Logs and results must not show how many workers ran them.
    #[test]
    fn worker_count_changes_neither_results_nor_logs() {
        let reference = include_str!("../../../test_data/rename-baseline/reference.srt");
        let shifted = include_str!("../../../test_data/rename-baseline/offset.srt");
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        fs::create_dir(root.join("out")).unwrap();
        for (name, contents) in [
            ("one.srt", reference),
            ("two.srt", reference),
            ("broken.srt", "not a subtitle"),
            ("in.srt", shifted),
            ("empty.srt", "1\n00:00:01,000 --> 00:00:01,000\nA\n"),
            ("out/taken.srt", "keep"),
        ] {
            fs::write(root.join(name), contents).unwrap();
        }
        fs::write(
            root.join("latin.srt"),
            shifted
                .replace('e', "\u{e9}")
                .chars()
                .map(|c| c as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let jobs: Vec<_> = [
            ("one.srt", "missing.srt", "0"),
            ("two.srt", "in.srt", "taken"),
            ("one.srt", "latin.srt", "2"),
            ("broken.srt", "in.srt", "3"),
            ("two.srt", "empty.srt", "4"),
            ("one.srt", "missing.srt", "5"),
            ("two.srt", "in.srt", "6"),
            ("one.srt", "in.srt", "7"),
            ("broken.srt", "latin.srt", "8"),
            ("one.srt", "empty.srt", "9"),
        ]
        .into_iter()
        .map(|(reference, input, output)| {
            (
                root.join(reference),
                root.join(input),
                root.join(format!("out/{output}.srt")),
            )
        })
        .collect();
        let argv = ["rustcue", "a", "b", "c", "--json"].map(Into::into).to_vec();
        let (_, args) = crate::arguments::parse_args(argv).unwrap();
        let run = |workers| {
            let pairs = jobs.iter().map(|(reference, input, output)| FilePair {
                reference: reference.clone(),
                input: input.clone(),
                output: output.clone(),
            });
            let plan = preflight(pairs.collect()).unwrap();
            let (files, log) = buffer_diagnostics(|| run_jobs(&plan, &args, workers));
            let written: Vec<_> = jobs.iter().map(|(_, _, output)| fs::read(output).ok()).collect();
            for (index, (_, _, output)) in jobs.iter().enumerate() {
                if index != 1 && output.exists() {
                    fs::remove_file(output).unwrap();
                }
            }
            (files, String::from_utf8(log).unwrap(), written)
        };
        let serial = run(1);
        assert_eq!(
            serial.0.iter().filter(|file| file["status"] == "written").count(),
            3,
            "{:#?}",
            serial.0
        );
        // A failure after an earlier job of the group used the reference still names it.
        assert_eq!(serial.0[0]["reference"], Value::Null);
        assert_eq!(serial.0[5]["reference"], "subtitle file");
        assert_eq!(serial.1.matches("reference: subtitle file").count(), 2, "{}", serial.1);
        for _ in 0..5 {
            assert_eq!(run(8), serial);
        }
    }
}
