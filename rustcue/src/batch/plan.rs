//! Reads the list of jobs and checks every path before the first job starts.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, anyhow, ensure};
use serde::Deserialize;

use super::InvalidPlan;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    jobs: Vec<FilePair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePair {
    pub reference: PathBuf,
    pub input: PathBuf,
    pub output: PathBuf,
}

pub struct PlannedFile {
    pub pair: FilePair,
    // Keep an invalid or unavailable destination as a per-file failure.
    pub destination: anyhow::Result<PathBuf>,
}

pub fn read_manifest(path: &Path) -> anyhow::Result<Vec<FilePair>> {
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

pub fn preflight(pairs: Vec<FilePair>) -> Result<Vec<PlannedFile>, InvalidPlan> {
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
