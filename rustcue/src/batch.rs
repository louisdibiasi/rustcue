//! Plan destinations before processing and reuse one prepared reference within each group.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::arguments::Arguments;
use crate::output::{LowConfidence, NewOutputFailure, Payload, error_code, json_error};
use crate::single_file::{finish_file, load_input, prepare_timed_reference, sync_file};

#[derive(Debug, thiserror::Error)]
#[error("invalid batch plan: {0:#}")]
pub struct InvalidPlan(#[from] anyhow::Error);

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

fn path_key(path: &Path) -> OsString {
    if cfg!(any(windows, target_os = "macos")) {
        path.to_string_lossy().to_uppercase().into()
    } else {
        path.as_os_str().to_owned()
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
        let name = output_name(&pair.output)?;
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

fn run(plan: Vec<PlannedFile>, args: &Arguments) -> (i32, Option<Payload>) {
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

    let mut results = vec![Value::Null; plan.len()];
    // Group workers are bounded and process only subtitle references. Media already
    // uses subprocesses and interactive progress writes directly to the terminal.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let can_parallel = workers > 1
        && groups.len() > 1
        && indicatif::ProgressDrawTarget::stderr().is_hidden()
        && plan.iter().all(|job| rustcue::is_subtitle_path(&job.pair.reference));
    if can_parallel {
        for chunk in groups.chunks(workers) {
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for group in chunk {
                    let plan = &plan;
                    handles.push(scope.spawn(move || rustcue::buffer_diagnostics(|| run_group(group, plan, args))));
                }
                for handle in handles {
                    let (files, messages) = handle.join().expect("batch worker panicked");
                    let _ = io::stderr().lock().write_all(&messages);
                    for (index, file) in files {
                        results[index] = file;
                    }
                }
            });
        }
    } else {
        for group in &groups {
            for (index, file) in run_group(group, &plan, args) {
                results[index] = file;
            }
        }
    }
    summarize(results, args)
}

fn run_group(group: &[usize], plan: &[PlannedFile], args: &Arguments) -> Vec<(usize, Value)> {
    let mut results = Vec::with_capacity(group.len());
    let mut prepared = None;
    for &index in group {
        let job = &plan[index];
        let start = Instant::now();
        let result = catch_job(|| {
            let output = job.destination.as_ref().map_err(|error| anyhow!("{error:#}"))?;
            let pair = &job.pair;
            let input = load_input(&pair.input, &pair.output, args)?;
            let mut timings = Default::default();
            let reference = prepared.get_or_insert_with(|| {
                catch_job(|| {
                    let (reference, measured) = prepare_timed_reference(&pair.reference, args);
                    timings = measured;
                    reference
                })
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
        });
        let mut file = file_result(index, &job.pair, result, args);
        if file["reference"].is_null()
            && let Some(Ok(reference)) = &prepared
        {
            file["reference"] = reference.description.as_str().into();
            file["warnings"] = json!(reference.warnings_for(&job.pair.reference));
        }
        results.push((index, file));
    }
    results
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
