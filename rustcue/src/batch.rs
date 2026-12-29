//! Plan destinations before processing, then run every job from one queue. Jobs with the same
//! reference share one prepared copy of it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, anyhow, ensure};
use rustcue::{OrderedLog, buffer_diagnostics, run_ordered};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::arguments::Arguments;
use crate::output::{LowConfidence, NewOutputFailure, Payload, error_code, json_error};
use crate::single_file::{PreparedReference, finish_file, load_input, prepare_timed_reference, sync_file};

#[derive(Debug, thiserror::Error)]
#[error("invalid batch plan")]
pub struct InvalidPlan(#[source] anyhow::Error);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    jobs: Vec<FilePair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePair {
    reference: PathBuf,
    input: PathBuf,
    output: PathBuf,
}

struct PlannedFile {
    pair: FilePair,
    // Keep an invalid or unavailable destination as a per-file failure.
    destination: anyhow::Result<PathBuf>,
}

pub fn run_list(
    reference: &Path,
    inputs: Vec<PathBuf>,
    out_dir: &Path,
    batch: bool,
    args: &Arguments,
) -> anyhow::Result<(i32, Option<Payload>)> {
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

fn read_manifest(path: &Path) -> anyhow::Result<Vec<FilePair>> {
    let bytes = fs::read(path).with_context(|| format!("cannot read '{}'", path.display()))?;
    let mut manifest: Manifest = serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes))
        .with_context(|| format!("cannot parse '{}'", path.display()))?;
    ensure!(
        manifest.schema_version == 1,
        "unsupported manifest schema version {}",
        manifest.schema_version
    );
    ensure!(!manifest.jobs.is_empty(), "manifest must contain at least one job");
    let parent = parent_of(path);
    for (index, pair) in manifest.jobs.iter_mut().enumerate() {
        ensure!(
            pair.input != OsStr::new("_"),
            "job {}: '_' is reserved for reference extraction",
            index + 1
        );
        for field in [&mut pair.reference, &mut pair.input, &mut pair.output] {
            ensure!(
                !field.as_os_str().is_empty(),
                "job {}: paths must not be empty",
                index + 1
            );
            if !field.is_absolute() {
                ensure!(
                    !matches!(
                        field.components().next(),
                        Some(Component::Prefix(_) | Component::RootDir)
                    ),
                    "job {}: use an absolute path or a path relative to the manifest: '{}'",
                    index + 1,
                    field.display(),
                );
                *field = parent.join(&*field);
            }
        }
    }
    Ok(manifest.jobs)
}

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Equal for two paths that the usual filesystems of this system treat as the same name. Missing
/// an alias is safe, because publishing an output never replaces a file.
#[cfg(windows)]
fn path_key(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut key = Vec::new();
    for unit in char::decode_utf16(path.as_os_str().encode_wide()) {
        match unit {
            Ok(character) => key.extend_from_slice(simple_uppercase(character).encode_utf16(&mut [0; 2])),
            Err(unpaired) => key.push(unpaired.unpaired_surrogate()),
        }
    }
    key
}

#[cfg(target_os = "macos")]
fn path_key(path: &Path) -> std::ffi::OsString {
    match path.to_str() {
        Some(text) => text.chars().map(simple_uppercase).collect::<String>().into(),
        None => path.as_os_str().to_owned(),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn path_key(path: &Path) -> std::ffi::OsString {
    path.as_os_str().to_owned()
}

/// Filesystems compare names one character at a time, so `\u{df}` is not `SS` and a dotless `\u{131}` is not `I`.
#[cfg(any(windows, target_os = "macos"))]
fn simple_uppercase(character: char) -> char {
    let mut upper = character.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) if upper.to_lowercase().eq([character]) => upper,
        _ => character,
    }
}

fn output_name(path: &Path) -> anyhow::Result<&OsStr> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("expected an output filename: '{}'", path.display()))?;
    if cfg!(windows) {
        let text = name.to_string_lossy();
        let stem = text
            .split('.')
            .next()
            .unwrap()
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                });
        ensure!(
            !device
                && !text.ends_with([' ', '.'])
                && !text.contains([':', '<', '>', '"', '|', '?', '*'])
                && !text.chars().any(char::is_control),
            "invalid Windows output filename: '{}'",
            path.display()
        );
    }
    Ok(name)
}

fn preflight(pairs: Vec<FilePair>) -> Result<Vec<PlannedFile>, InvalidPlan> {
    let mut parents = HashMap::new();
    let mut destinations = HashMap::new();
    let mut unresolved = HashSet::new();
    let mut existing = Vec::new();
    let mut plan = Vec::with_capacity(pairs.len());
    for (index, pair) in pairs.into_iter().enumerate() {
        let name = output_name(&pair.output).map_err(InvalidPlan)?;
        let parent_path = parent_of(&pair.output);
        let parent = parents
            .entry(parent_path.to_owned())
            .or_insert_with(|| parent_path.canonicalize());
        let destination = match parent.as_ref() {
            Ok(parent) => {
                let path = parent.join(name);
                if let Some(other) = destinations.insert(path_key(&path), index) {
                    return Err(InvalidPlan(anyhow!(
                        "jobs {} and {} have the same output: '{}'",
                        other + 1,
                        index + 1,
                        pair.output.display()
                    )));
                }
                match fs::symlink_metadata(&path) {
                    Ok(_) => {
                        existing.push(path);
                        Err(anyhow!("output already exists: '{}'", pair.output.display()))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path),
                    Err(error) => {
                        Err(error).with_context(|| format!("cannot check output '{}'", pair.output.display()))
                    }
                }
            }
            Err(error) => {
                if !unresolved.insert(path_key(&pair.output)) {
                    return Err(InvalidPlan(anyhow!("duplicate output: '{}'", pair.output.display())));
                }
                Err(anyhow!(
                    "cannot resolve output directory '{}': {error}",
                    parent_path.display()
                ))
            }
        };
        plan.push(PlannedFile { pair, destination });
    }

    // Check names even when a source doesn't exist yet. Also check existing entries by
    // identity so hard links and symlinks cannot disguise a conflicting destination.
    let mut existing_ids = HashMap::new();
    for path in &existing {
        if let Ok(identity) = rustcue::file_identity(path)
            && let Some(other) = existing_ids.insert(identity, path)
        {
            return Err(InvalidPlan(anyhow!(
                "outputs '{}' and '{}' refer to the same file",
                other.display(),
                path.display()
            )));
        }
    }
    let mut seen_sources = HashSet::new();
    for file in &plan {
        for source in [&file.pair.input, &file.pair.reference] {
            if !seen_sources.insert(source) {
                continue;
            }
            let matches_destination = |path: &Path| {
                let key = path_key(path);
                unresolved.contains(&key) || destinations.contains_key(&key)
            };
            let aliases_existing = !existing_ids.is_empty()
                && rustcue::file_identity(source).is_ok_and(|id| existing_ids.contains_key(&id));
            if aliases_existing || source_matches_output(source, matches_destination) {
                return Err(InvalidPlan(anyhow!(
                    "an output is also an input or reference: '{}'",
                    source.display()
                )));
            }
        }
    }
    Ok(plan)
}

fn source_matches_output(source: &Path, matches: impl Fn(&Path) -> bool) -> bool {
    let mut link = source.to_owned();
    // Follow final-component links explicitly: canonicalize alone misses a dangling
    // link whose target is a planned new output.
    for _ in 0..40 {
        if matches(&link)
            || link.file_name().is_some_and(|name| {
                parent_of(&link)
                    .canonicalize()
                    .is_ok_and(|parent| matches(&parent.join(name)))
            })
        {
            return true;
        }
        let Ok(target) = fs::read_link(&link) else {
            break;
        };
        link = parent_of(&link).join(target);
    }
    false
}

#[derive(Hash, PartialEq, Eq)]
enum ReferenceKey<Identity> {
    File(Identity),
    Path(PathBuf),
}

/// Memory grows with the workers: each one holds the score curves of one subtitle.
const MAX_SUBTITLE_WORKERS: usize = 8;

fn run(plan: Vec<PlannedFile>, args: &Arguments) -> (i32, Option<Payload>) {
    // Media references already keep FFmpeg subprocesses busy, so those batches stay serial.
    let subtitles_only = plan.iter().all(|job| rustcue::is_subtitle_path(&job.pair.reference));
    let workers = if subtitles_only {
        (crate::available_threads() / 2).min(MAX_SUBTITLE_WORKERS)
    } else {
        1
    };
    let workers = workers.min(plan.len());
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
    prepared: OnceLock<anyhow::Result<PreparedReference>>,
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
            run_job(
                index,
                &plan[index].pair,
                &plan[index].destination,
                &reference_of(group),
                args,
                buffered,
            )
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

fn run_job(
    index: usize,
    pair: &FilePair,
    destination: &anyhow::Result<PathBuf>,
    shared: &SharedReference,
    args: &Arguments,
    buffered: bool,
) -> FinishedJob {
    let start = Instant::now();
    let (input, before) = capture(buffered, || {
        catch_job(|| {
            let output = destination.as_ref().map_err(|error| anyhow!("{error:#}"))?;
            Ok((output, load_input(&pair.input, &pair.output, args)?))
        })
    });
    let used_reference = input.is_ok();
    let (result, after) = capture(buffered, || {
        let (output, input) = input?;
        catch_job(|| {
            let mut timings = Default::default();
            let reference = shared.prepared.get_or_init(|| {
                let (reference, messages) = capture(buffered, || {
                    catch_job(|| {
                        let (reference, measured) = prepare_timed_reference(&pair.reference, args);
                        timings = measured;
                        reference
                    })
                });
                let _ = shared.log.set(messages);
                reference
            });
            let reference = reference.as_ref().map_err(|error| {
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

    /// Two groups whose jobs alternate, with inputs that fail before and after the reference is
    /// needed. Logs and results must not show how many workers ran them.
    #[test]
    fn worker_count_changes_neither_results_nor_logs() {
        let reference = include_str!("../../test_data/rename-baseline/reference.srt");
        let shifted = include_str!("../../test_data/rename-baseline/offset.srt");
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
