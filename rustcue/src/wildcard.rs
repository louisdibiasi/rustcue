//! Expands `*` and `?` in input names. Only Windows needs this: other shells do it themselves, and
//! only there can neither character be part of a filename.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};

pub fn expand_all(inputs: impl Iterator<Item = PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    let mut expanded = Vec::new();
    for input in inputs {
        let pattern = input.file_name().map(|name| name.to_string_lossy().to_lowercase());
        match pattern.filter(|name| name.contains(['*', '?'])) {
            Some(pattern) => expanded.extend(matching_files(&input, &pattern)?),
            None => expanded.push(input),
        }
    }
    Ok(expanded)
}

/// The files that match the last component of `input`, sorted by name without regard to case.
fn matching_files(input: &Path, pattern: &str) -> anyhow::Result<Vec<PathBuf>> {
    let pattern: Vec<char> = pattern.chars().collect();
    let parent = input.parent().unwrap_or(Path::new(""));
    let folder = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let read_error = || format!("cannot look for '{}'", input.display());
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).with_context(read_error)? {
        let path = parent.join(entry.with_context(read_error)?.file_name());
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if matches(&pattern, &name.chars().collect::<Vec<_>>()) && path.is_file() {
            found.push((name, path));
        }
    }
    ensure!(!found.is_empty(), "no files match '{}'", input.display());
    found.sort();
    Ok(found.into_iter().map(|(_, path)| path).collect())
}

/// Whether the whole `name` matches. Only the last `*` is ever retried, so no pattern is exponential.
fn matches(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Where to resume after the last `*` if what follows it does not match here.
    let mut retry = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                retry = Some((p + 1, n));
                p += 1;
            }
            Some(&wanted) if wanted == '?' || wanted == name[n] => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((after_star, start)) = retry else { return false };
                retry = Some((after_star, start + 1));
                p = after_star;
                n = start + 1;
            }
        }
    }
    pattern[p..].iter().all(|&rest| rest == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_whole_names() {
        for (pattern, name, expected) in [
            ("*", "", true),
            ("*.srt", "a.srt", true),
            ("*.srt", "a.srt.bak", false),
            ("*.srt", ".srt", true),
            ("e?.srt", "e1.srt", true),
            ("e?.srt", "e.srt", false),
            ("e?.srt", "e10.srt", false),
            ("*ab*ab", "abaab", true),
            ("*ab*ab", "aab", false),
            ("a*b*c", "a-b-b-c", true),
            ("**x", "yyx", true),
            ("?\u{e4}*", "x\u{e4}", true),
        ] {
            let [pattern_chars, name_chars] = [pattern, name].map(|text| text.chars().collect::<Vec<_>>());
            assert_eq!(matches(&pattern_chars, &name_chars), expected, "{pattern} {name}");
        }
    }
}
