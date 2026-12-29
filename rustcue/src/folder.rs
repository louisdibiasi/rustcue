//! Fixes all subtitles in a folder: pairs them with videos by name and replaces each subtitle file
//! only after a backup of it was made.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use subparse::timetypes::{TimePoint, TimeSpan};
#[cfg(not(windows))]
use tempfile::NamedTempFile;

use crate::{is_subtitle_path, lowercase_extension, read_file_to_bytes};

const VIDEO_EXTENSIONS: [&str; 18] = [
    "3gp", "avi", "divx", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogm", "ogv", "ts", "webm",
    "vob", "wmv",
];

/// ISO 639-1 codes.
const TWO_LETTER_LANGUAGES: &str = "aa ab ae af ak am an ar as av ay az ba be bg bh bi bm bn bo br bs ca ce ch co cr cs cu cv cy da de dv dz ee el en eo es et eu fa ff fi fj fo fr fy ga gd gl gn gu gv ha he hi ho hr ht hu hy hz ia id ie ig ii ik io is it iu ja jv ka kg ki kj kk kl km kn ko kr ks ku kv kw ky la lb lg li ln lo lt lu lv mg mh mi mk ml mn mr ms mt my na nb nd ne ng nl nn no nr nv ny oc oj om or os pa pi pl ps pt qu rm rn ro ru rw sa sc sd se sg sh si sk sl sm sn so sq sr ss st su sv sw ta te tg th ti tk tl tn to tr ts tt tw ty ug uk ur uz ve vi vo wa wo xh yi yo za zh zu";

/// ISO 639-2 codes and English names of the languages that subtitles are commonly made in.
const OTHER_LANGUAGES: &str = "afr alb sqi ara arm hye aze baq eus bel ben bos bul bur mya cat chi zho chs cht cze ces dan dut nld eng est fao fil fin fre fra geo kat ger deu glg gre ell guj heb hin hrv hun ice isl ind ita jpn kan kaz khm kor kur lao lat lav lit mac mkd mal mar may msa mon nep nob nor nno pan per fas pob pol por rum ron rus sin slo slk slv spa srp swa swe tam tel tha tgl tur ukr und urd uzb vie wel cym yue zul \
albanian arabic basque bengali bosnian bulgarian catalan chinese croatian czech danish dutch english estonian filipino finnish french galician german greek hebrew hindi hungarian icelandic indonesian italian japanese korean latvian lithuanian macedonian malay norwegian persian polish portuguese romanian russian serbian slovak slovenian spanish swedish tamil telugu thai turkish ukrainian urdu vietnamese";

/// Other words that subtitle files carry next to or instead of the language.
const SUBTITLE_KINDS: &str = "cc commentary default forced foreign full hi sdh signs songs";

/// Aligning generated speech twice still moved cues by up to 102 ms on the second pass.
pub const ALIGNMENT_NOISE_MS: i64 = 110;

/// A video and the subtitle files that belong to it.
#[derive(Debug, PartialEq, Eq)]
pub struct Pair {
    pub video: PathBuf,
    pub subtitles: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Skipped {
    pub subtitle: PathBuf,
    pub reason: String,
}

/// What to do with the files of a folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub pairs: Vec<Pair>,
    pub skipped: Vec<Skipped>,
}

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

/// Plans `folder` and, if `recursive`, every folder below it. Files are only paired with files of
/// the same folder. Links to folders are not followed, so a link cycle cannot loop.
pub fn plan_folder(folder: &Path, recursive: bool) -> anyhow::Result<Plan> {
    let mut plan_of_all = Plan::default();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let found = plan(&list_files(&folder)?);
        plan_of_all.pairs.extend(found.pairs);
        plan_of_all.skipped.extend(found.skipped);
        if recursive {
            // Reversed, so that the stack yields the subfolders in name order.
            pending.extend(list_subfolders(&folder)?.into_iter().rev());
        }
    }
    Ok(plan_of_all)
}

/// The folders directly inside `folder`, sorted by name.
fn list_subfolders(folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let read_error = || format!("failed to read folder '{}'", folder.display());
    let mut folders = Vec::new();
    for entry in fs::read_dir(folder).with_context(read_error)? {
        let entry = entry.with_context(read_error)?;
        if entry.file_type().with_context(read_error)?.is_dir() {
            folders.push(entry.path());
        }
    }
    folders.sort();
    Ok(folders)
}

/// The files directly inside `folder`, sorted by name.
pub fn list_files(folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let read_error = || format!("failed to read folder '{}'", folder.display());
    // The verbatim Windows path also works in the rename used by tempfile.
    let folder = folder.canonicalize().with_context(read_error)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).with_context(read_error)? {
        let entry = entry.with_context(read_error)?;
        if entry.file_type().with_context(read_error)?.is_file() {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

fn is_video_path(path: &Path) -> bool {
    lowercase_extension(path).is_some_and(|extension| VIDEO_EXTENSIONS.iter().any(|known| extension == *known))
}

fn lowercase_stem(path: &Path) -> Option<String> {
    path.file_stem()?.to_str().map(str::to_lowercase)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Whether `part` is a language ("en", "eng", "pt-br", "english") or a kind of subtitle ("forced").
fn is_language_or_kind(part: &str) -> bool {
    let listed = |list: &str, word: &str| list.split_whitespace().any(|known| known == word);
    let is_language = |word: &str| listed(TWO_LETTER_LANGUAGES, word) || listed(OTHER_LANGUAGES, word);

    match part.split_once(['-', '_']) {
        // a region or script such as BR, 419 or Hans
        Some((language, region)) => {
            is_language(language)
                && (2..=4).contains(&region.len())
                && region.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => is_language(part) || listed(SUBTITLE_KINDS, part),
    }
}

/// Finds the subtitle files that belong to each video.
///
/// A subtitle belongs to a video if its name without extension is the name of the video, optionally
/// followed by languages or kinds of subtitles ("Show.S01E01.en.forced.srt"). A subtitle that fits
/// several videos, or that has something else after the name of the video, is skipped.
pub fn plan(files: &[PathBuf]) -> Plan {
    let mut videos: Vec<(String, Pair)> = files
        .iter()
        .filter(|path| is_video_path(path))
        .filter_map(|video| {
            let pair = Pair {
                video: video.clone(),
                subtitles: Vec::new(),
            };
            Some((lowercase_stem(video)?, pair))
        })
        .collect();
    let mut skipped = Vec::new();

    for subtitle in files.iter().filter(|path| is_subtitle_path(path)) {
        let Some(stem) = lowercase_stem(subtitle) else {
            skipped.push(Skipped {
                subtitle: subtitle.clone(),
                reason: "file name is not valid Unicode".to_string(),
            });
            continue;
        };
        if is_vobsub_image_file(subtitle, &stem, files) {
            continue;
        }

        let mut candidates = Vec::new();
        let mut unknown_suffix = None;
        for (index, (video_stem, _)) in videos.iter().enumerate() {
            match stem.strip_prefix(video_stem.as_str()) {
                Some("") => candidates.push(index),
                Some(rest) if rest.starts_with('.') => {
                    if rest[1..].split('.').all(is_language_or_kind) {
                        candidates.push(index);
                    } else if unknown_suffix
                        .as_ref()
                        .is_none_or(|(_, best): &(usize, String)| rest.len() < best.len())
                    {
                        unknown_suffix = Some((index, rest.to_string()));
                    }
                }
                _ => {}
            }
        }

        let reason = match (candidates.as_slice(), unknown_suffix) {
            ([index], _) => {
                videos[*index].1.subtitles.push(subtitle.clone());
                continue;
            }
            ([], None) => "no video with this name".to_string(),
            ([], Some((index, suffix))) => format!(
                "unclear whether it belongs to '{}': '{suffix}' is not a known language",
                file_name(&videos[index].1.video)
            ),
            (several, _) => {
                let names: Vec<String> = several
                    .iter()
                    .map(|&index| format!("'{}'", file_name(&videos[index].1.video)))
                    .collect();
                format!("fits several videos: {}", names.join(", "))
            }
        };
        skipped.push(Skipped {
            subtitle: subtitle.clone(),
            reason,
        });
    }

    Plan {
        pairs: videos
            .into_iter()
            .map(|(_, pair)| pair)
            .filter(|pair| !pair.subtitles.is_empty())
            .collect(),
        skipped,
    }
}

/// VobSub subtitles are two files: the `.idx` file has the timing, the `.sub` file only images.
fn is_vobsub_image_file(subtitle: &Path, stem: &str, files: &[PathBuf]) -> bool {
    let has_extension = |path: &Path, wanted: &str| lowercase_extension(path).is_some_and(|found| found == wanted);
    has_extension(subtitle, "sub")
        && files
            .iter()
            .any(|other| has_extension(other, "idx") && lowercase_stem(other).as_deref() == Some(stem))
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

/// Process separate videos concurrently, retaining plan order in the returned outcomes.
pub fn sync_all_parallel<Reference>(
    plan: &Plan,
    dry_run: bool,
    jobs: usize,
    open_reference: impl Fn(&Path) -> anyhow::Result<Reference> + Sync,
    synchronize: impl Fn(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Correction> + Sync,
) -> Vec<(PathBuf, Outcome)> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let buffer_logs = jobs > 1 && plan.pairs.len() > 1 && indicatif::ProgressDrawTarget::stderr().is_hidden();
    let mut groups = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..jobs.max(1).min(plan.pairs.len()) {
            let next = &next;
            let open_reference = &open_reference;
            let synchronize = &synchronize;
            handles.push(scope.spawn(move || {
                let mut groups = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(pair) = plan.pairs.get(index) else { break };
                    let work = || sync_pair(pair, dry_run, open_reference, synchronize);
                    let (outcomes, messages) = if buffer_logs {
                        crate::buffer_diagnostics(work)
                    } else {
                        (work(), Vec::new())
                    };
                    groups.push((index, outcomes, messages));
                }
                groups
            }));
        }
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    groups.sort_by_key(|(index, _, _)| *index);
    groups
        .into_iter()
        .flat_map(|(_, outcomes, messages)| {
            if !messages.is_empty() {
                let _ = io::stderr().lock().write_all(&messages);
            }
            outcomes
        })
        .collect()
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

/// Replaces the content of a file and keeps the file itself as the backup. Returns the path of the
/// backup, or `None` if the file already has this content.
///
/// Another program may save the file at any moment. The original is therefore renamed to the backup
/// name instead of being overwritten, and the new content only takes a name that is free, so no
/// step can erase a version that rustcue has not read. Whenever this is interrupted, the complete
/// previous content exists in `path` or in the backup.
fn replace_keeping_backup(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<Option<PathBuf>> {
    if original == data {
        return Ok(None);
    }

    replace_file(path, original, data)
        .map(Some)
        .with_context(|| format!("failed to replace '{}'", path.display()))
}

fn replace_file(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(metadata.is_file(), "subtitle is no longer a regular file");
    anyhow::ensure!(!metadata.permissions().readonly(), "subtitle is read-only");
    #[cfg(windows)]
    {
        let destination = parent_folder(path)
            .canonicalize()?
            .join(path.file_name().context("missing subtitle name")?);
        let replacement = crate::windows_replace::Replacement::prepare(&destination, data, true)?;
        let backup = move_to_backup_using(&destination, original, |candidate| {
            replacement.back_up(&destination, candidate)
        })?;
        replacement
            .install(&destination, false)
            .map_err(|error| put_back(&backup, &destination, error.into()))?;
        Ok(path.with_file_name(backup.file_name().expect("backup filename")))
    }
    #[cfg(not(windows))]
    {
        let replacement = stage_file(parent_folder(path), data)?;
        replacement.as_file().set_permissions(metadata.permissions())?;
        replacement.as_file().sync_all()?;

        let backup = move_to_backup(path, original)?;
        install(replacement, path, &backup)?;
        Ok(backup)
    }
}

fn parent_folder(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Renames the file to a new backup name. If its content is not `original` it stays where it is.
#[cfg(any(not(windows), test))]
fn move_to_backup(path: &Path, original: &[u8]) -> anyhow::Result<PathBuf> {
    move_to_backup_with_hook(path, original, |_| {})
}

#[cfg(windows)]
use crate::windows_replace::move_noreplace;

#[cfg(not(windows))]
fn move_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    let mut source = tempfile::TempPath::try_from_path(source)?;
    source.disable_cleanup(true);
    source.persist_noclobber(destination).map_err(|error| error.error)
}

#[cfg(any(not(windows), test))]
fn move_to_backup_with_hook(path: &Path, original: &[u8], hook: impl Fn(&Path)) -> anyhow::Result<PathBuf> {
    move_to_backup_using(path, original, |candidate| {
        hook(candidate);
        move_noreplace(path, candidate)
    })
}

fn move_to_backup_using(
    path: &Path,
    original: &[u8],
    rename: impl Fn(&Path) -> io::Result<()>,
) -> anyhow::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(metadata.is_file(), "subtitle is no longer a regular file");
    anyhow::ensure!(!metadata.permissions().readonly(), "subtitle is read-only");
    anyhow::ensure!(
        read_file_to_bytes(path)? == original,
        "subtitle changed during synchronization"
    );
    let backup = 'choose: {
        for number in 1_u64.. {
            let suffix = if number == 1 {
                ".bak".to_string()
            } else {
                format!(".bak{number}")
            };
            let candidate = with_suffix(path, &suffix);
            match rename(&candidate) {
                Ok(()) => break 'choose candidate,
                Err(error) => {
                    if error.kind() != io::ErrorKind::AlreadyExists
                        && (error.raw_os_error().is_none() || candidate.symlink_metadata().is_err())
                    {
                        return Err(error.into());
                    }
                }
            }
        }
        unreachable!("ran out of backup file names")
    };
    let verified = (|| -> anyhow::Result<()> {
        #[cfg(unix)]
        fs::File::open(parent_folder(path))?.sync_all()?;
        anyhow::ensure!(
            fs::symlink_metadata(&backup)?.is_file(),
            "subtitle is no longer a regular file"
        );
        anyhow::ensure!(
            read_file_to_bytes(&backup)? == original,
            "subtitle changed before replacement"
        );
        Ok(())
    })();
    match verified {
        Ok(()) => Ok(backup),
        Err(error) => Err(put_back(&backup, path, error)),
    }
}

#[cfg(test)]
fn finish_failed_backup_rename(backup: &Path, rename_error: io::Error) -> anyhow::Error {
    match fs::remove_file(backup) {
        Ok(()) => rename_error.into(),
        Err(error) => anyhow::Error::from(rename_error).context(format!(
            "empty backup placeholder '{}' could not be removed ({error})",
            backup.display()
        )),
    }
}

/// Gives the new content its final name, unless another program has saved a file there.
#[cfg(not(windows))]
fn install(replacement: NamedTempFile, path: &Path, backup: &Path) -> anyhow::Result<()> {
    replacement
        .persist_noclobber(path)
        .map(drop)
        .map_err(|error| put_back(backup, path, error.error.into()))
}

/// Undoes the rename to the backup name after `error`. A file saved to `path` in the meantime stays,
/// and then so does the backup.
fn put_back(backup: &Path, path: &Path, error: anyhow::Error) -> anyhow::Error {
    let restored = move_noreplace(backup, path);
    match restored {
        Ok(()) => error,
        Err(_) if path.symlink_metadata().is_ok() => error.context(format!(
            "another program saved the subtitle at the same time; its version was kept and the one before it is in '{}'",
            backup.display()
        )),
        Err(restore_error) => error.context(format!(
            "the subtitle is now in '{}' and could not be renamed back ({restore_error})",
            backup.display()
        )),
    }
}

#[cfg(not(windows))]
fn stage_file(parent: &Path, data: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().prefix(".rustcue-").tempfile_in(parent)?;
    file.write_all(data)?;
    Ok(file)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        let mut name = OsString::from(path);
        name.push(suffix);
        return name.into();
    };
    // Leave room for the suffix on filesystems with a 255-unit filename limit.
    let mut length = suffix.len();
    let mut end = file_name.len();
    for (index, character) in file_name.char_indices() {
        length += if cfg!(windows) {
            character.len_utf16()
        } else {
            character.len_utf8()
        };
        if length > 255 {
            end = index;
            break;
        }
    }
    let mut name = OsString::from(&file_name[..end]);
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[cfg(windows)]
    #[test]
    fn backup_move_preserves_hidden_attributes() {
        use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
        }
        let scratch = Scratch::new();
        let path = scratch.path("hidden.srt");
        fs::write(&path, b"original").unwrap();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), 2) }, 0);
        let occupied = scratch.path("occupied.srt");
        fs::write(&occupied, b"other").unwrap();
        assert!(move_noreplace(&path, &occupied).is_err());
        assert_ne!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
        assert_eq!(fs::read(&occupied).unwrap(), b"other");
        let backup = move_to_backup(&path, b"original").unwrap();
        assert_ne!(fs::metadata(&backup).unwrap().file_attributes() & 2, 0);
        let _ = put_back(&backup, &path, anyhow!("test restore"));
        assert_ne!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
    }

    #[cfg(windows)]
    #[test]
    fn replacement_and_backup_keep_windows_metadata() {
        use std::os::windows::fs::MetadataExt;
        use std::process::Command;

        let scratch = Scratch::new();
        let path = scratch.path("movie.srt");
        for protected in [false, true] {
            fs::write(&path, "original").unwrap();
            let powershell = |file: &Path, script: &str| {
                let output = Command::new("powershell.exe")
                    .args(["-NoProfile", "-NonInteractive", "-Command", script])
                    .env("RUSTCUE_TEST_FILE", file)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                output.stdout
            };
            let descriptor = |file: &Path| {
                powershell(
                    file,
                    "$ErrorActionPreference='Stop'; [IO.File]::GetAccessControl($env:RUSTCUE_TEST_FILE).Sddl",
                )
            };
            if protected {
                powershell(
                    &path,
                    "$ErrorActionPreference='Stop'; $p=$env:RUSTCUE_TEST_FILE; $acl=[IO.File]::GetAccessControl($p); $acl.SetAccessRuleProtection($true,$false); $rule=New-Object System.Security.AccessControl.FileSystemAccessRule([System.Security.Principal.WindowsIdentity]::GetCurrent().User,'FullControl','Allow'); $acl.SetAccessRule($rule); [IO.File]::SetAccessControl($p,$acl)",
                );
            }
            powershell(
                &path,
                "$ErrorActionPreference='Stop'; [IO.File]::SetAttributes($env:RUSTCUE_TEST_FILE,'Hidden,System,NotContentIndexed')",
            );
            let streams: [(&str, &[u8]); 3] = [
                ("Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n"),
                ("binary", b"\xff\0\x80"),
                ("empty", b""),
            ];
            let stream = |file: &Path, name| format!("{}:{name}", file.display());
            for (name, payload) in streams {
                fs::write(stream(&path, name), payload).unwrap();
            }
            let expected_security = descriptor(&path);
            let expected_flags = fs::metadata(&path).unwrap().file_attributes();
            let backup = replace_file(&path, b"original", b"corrected").unwrap();
            for (file, primary) in [(&path, "corrected"), (&backup, "original")] {
                assert_eq!(fs::read_to_string(file).unwrap(), primary);
                assert_eq!(descriptor(file), expected_security);
                assert_eq!(fs::metadata(file).unwrap().file_attributes(), expected_flags);
                for (name, payload) in streams {
                    assert_eq!(fs::read(stream(file, name)).unwrap(), payload);
                }
            }
            fs::remove_file(&path).unwrap();
            fs::remove_file(&backup).unwrap();
        }
        assert!(scratch.names().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn named_stream_copy_failure_leaves_no_backup_or_stage() {
        let scratch = Scratch::new();
        let path = scratch.path("movie.srt");
        fs::write(&path, "original").unwrap();
        let stream = format!("{}:busy", path.display());
        let mut stream_writer = fs::File::create(&stream).unwrap();
        stream_writer.write_all(b"stream payload").unwrap();
        let error = replace_file(&path, b"original", b"corrected").unwrap_err();
        assert!(
            error.to_string().contains("cannot preserve Windows subtitle metadata"),
            "{error:#}"
        );
        assert_eq!(scratch.names(), ["movie.srt"]);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        drop(stream_writer);
        assert_eq!(fs::read(stream).unwrap(), b"stream payload");
    }

    type PlannedNames = (Vec<(String, Vec<String>)>, Vec<(String, String)>);

    fn plan_names(names: &[&str]) -> PlannedNames {
        let files: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        let Plan { pairs, skipped } = plan(&files);
        let pairs = pairs
            .iter()
            .map(|pair| {
                (
                    file_name(&pair.video),
                    pair.subtitles.iter().map(|s| file_name(s)).collect(),
                )
            })
            .collect();
        let skipped = skipped
            .into_iter()
            .map(|skipped| (file_name(&skipped.subtitle), skipped.reason))
            .collect();
        (pairs, skipped)
    }

    #[test]
    fn pairs_by_name_with_optional_language_suffixes() {
        let subtitles = [
            "Show.S01E01.srt",
            "Show.S01E01.en.srt",
            "Show.S01E01.pt-BR.srt",
            "Show.S01E01.eng.forced.ass",
            "show.s01e01.English.SRT",
            "Show.S01E01.zh-Hans.srt",
        ];
        let mut files = vec!["Show.S01E01.mkv", "Show.S01E02.MP4", "Show.S01E02.de.srt", "notes.txt"];
        files.extend(subtitles);

        let (pairs, skipped) = plan_names(&files);

        assert_eq!(
            pairs,
            [
                ("Show.S01E01.mkv".to_string(), subtitles.map(String::from).to_vec()),
                ("Show.S01E02.MP4".to_string(), vec!["Show.S01E02.de.srt".to_string()]),
            ]
        );
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn skips_unclear_pairs_with_a_reason() {
        for (names, subtitle, reason) in [
            (vec!["Movie.mkv", "Movie.mp4", "Movie.srt"], "Movie.srt", "fits several"),
            (
                vec!["Movie.mkv", "Movie.en.mkv", "Movie.en.srt"],
                "Movie.en.srt",
                "fits several",
            ),
            (
                vec!["Show.mkv", "Show.S01E01.srt"],
                "Show.S01E01.srt",
                "'.s01e01' is not",
            ),
            (vec!["Movie.mkv", "Movie.2.srt"], "Movie.2.srt", "'.2' is not"),
            (vec!["Movie.mkv", "Movie2.srt"], "Movie2.srt", "no video"),
            (vec!["Movie.mkv", "Movie..srt"], "Movie..srt", "'.' is not"),
        ] {
            let (pairs, skipped) = plan_names(&names);
            assert!(pairs.is_empty(), "{names:?}: {pairs:?}");
            assert_eq!(skipped.len(), 1, "{names:?}");
            assert_eq!(skipped[0].0, subtitle);
            assert!(skipped[0].1.contains(reason), "{names:?}: {}", skipped[0].1);
        }
    }

    #[test]
    fn names_the_closest_video_when_a_subtitle_has_an_unknown_suffix() {
        for names in [
            ["Show.2024.mkv", "Show.mkv", "Show.2024.Director.srt"],
            ["Show.mkv", "Show.2024.mkv", "Show.2024.Director.srt"],
        ] {
            let (pairs, skipped) = plan_names(&names);
            assert!(pairs.is_empty(), "{names:?}: {pairs:?}");
            assert_eq!(skipped.len(), 1, "{names:?}");
            assert!(
                skipped[0]
                    .1
                    .contains("'Show.2024.mkv': '.director' is not a known language"),
                "{names:?}: {}",
                skipped[0].1
            );
        }
    }

    #[test]
    fn a_numbered_sequel_does_not_make_the_exact_name_unclear() {
        let (pairs, skipped) = plan_names(&["Movie.mkv", "Movie.2.mkv", "Movie.2.srt"]);
        assert_eq!(pairs, [("Movie.2.mkv".to_string(), vec!["Movie.2.srt".to_string()])]);
        assert!(skipped.is_empty());
    }

    #[test]
    fn uses_only_the_idx_file_of_vobsub_subtitles() {
        let (pairs, skipped) = plan_names(&["A.mkv", "A.idx", "A.sub", "B.mkv", "B.sub"]);
        assert_eq!(
            pairs,
            [
                ("A.mkv".to_string(), vec!["A.idx".to_string()]),
                ("B.mkv".to_string(), vec!["B.sub".to_string()])
            ]
        );
        assert!(skipped.is_empty());
    }

    #[test]
    fn only_changes_beyond_the_accuracy_of_alignment_are_worth_a_new_file() {
        let span = |start, end| TimeSpan::new(TimePoint::from_msecs(start), TimePoint::from_msecs(end));
        let before = [span(1000, 2000), span(5000, 6000)];

        assert!(is_already_in_sync(&before, &before));
        assert!(is_already_in_sync(&before, &[span(1110, 2110), span(4890, 5890)]));
        assert!(!is_already_in_sync(&before, &[span(1000, 2000), span(5111, 6111)]));
        assert!(!is_already_in_sync(&before, &[span(1000, 2000), span(5000, 5889)]));
    }

    /// A scratch directory that is removed when the test ends.
    struct Scratch(tempfile::TempDir);

    impl Scratch {
        fn new() -> Scratch {
            Scratch(tempfile::tempdir().unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        fn names(&self) -> Vec<String> {
            list_files(self.0.path())
                .unwrap()
                .iter()
                .map(|path| file_name(path))
                .collect()
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }
    }

    #[test]
    fn parallel_folder_keeps_order_and_backups_and_decodes_each_video_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let scratch = Scratch::new();
        for name in ["a.mkv", "a.en.srt", "a.fr.srt", "b.mkv", "b.srt"] {
            fs::write(scratch.path(name), "original").unwrap();
        }
        let plan = plan(&list_files(scratch.0.path()).unwrap());
        let opens = AtomicUsize::new(0);
        let outcomes = sync_all_parallel(
            &plan,
            false,
            2,
            |_| {
                opens.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            |_, _, _, _| Ok(Correction::Apply(b"corrected".to_vec())),
        );
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert_eq!(
            outcomes.iter().map(|(path, _)| file_name(path)).collect::<Vec<_>>(),
            ["a.en.srt", "a.fr.srt", "b.srt"]
        );
        for (path, outcome) in outcomes {
            let Outcome::Synced { backup } = outcome else {
                panic!("expected sync")
            };
            assert_eq!(fs::read(path).unwrap(), b"corrected");
            assert_eq!(fs::read(backup).unwrap(), b"original");
        }
    }

    #[test]
    fn parallel_folder_preserves_a_concurrent_edit() {
        let scratch = Scratch::new();
        for name in ["a.mkv", "a.srt", "b.mkv", "b.srt"] {
            fs::write(scratch.path(name), "original").unwrap();
        }
        let plan = plan(&list_files(scratch.0.path()).unwrap());
        let barrier = std::sync::Barrier::new(2);
        let outcomes = sync_all_parallel(
            &plan,
            false,
            2,
            |_| Ok(()),
            |_, _, subtitle, _| {
                barrier.wait();
                if file_name(subtitle) == "a.srt" {
                    fs::write(subtitle, "edited")?;
                }
                Ok(Correction::Apply(b"corrected".to_vec()))
            },
        );
        assert!(matches!(outcomes[0].1, Outcome::Failed(_)));
        assert_eq!(scratch.read("a.srt"), "edited");
        let Outcome::Synced { backup } = &outcomes[1].1 else {
            panic!("expected sync")
        };
        assert_eq!(fs::read(backup).unwrap(), b"original");
        assert_eq!(scratch.read("b.srt"), "corrected");
    }

    #[test]
    fn backup_collision_after_selection_preserves_other_file() {
        let scratch = Scratch::new();
        let path = scratch.path("race.srt");
        fs::write(&path, b"original").unwrap();
        let occupied = scratch.path("race.srt.bak");
        let result = move_to_backup_with_hook(&path, b"original", |candidate| {
            if candidate == occupied {
                fs::write(candidate, b"other program").unwrap();
            }
        });
        assert_eq!(fs::read(&occupied).unwrap(), b"other program");
        let backup = result.unwrap();
        assert_ne!(backup, occupied);
        assert_eq!(fs::read(backup).unwrap(), b"original");
    }

    #[test]
    fn never_overwrites_a_backup() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();

        assert_eq!(
            replace_keeping_backup(&path, b"original", b"first").unwrap(),
            Some(scratch.path("a.srt.bak"))
        );
        assert_eq!(replace_keeping_backup(&path, b"first", b"first").unwrap(), None);
        assert_eq!(
            replace_keeping_backup(&path, b"first", b"second").unwrap(),
            Some(scratch.path("a.srt.bak2"))
        );

        assert_eq!(scratch.names(), ["a.srt", "a.srt.bak", "a.srt.bak2"]);
        assert_eq!(scratch.read("a.srt"), "second");
        assert_eq!(scratch.read("a.srt.bak"), "original");
        assert_eq!(scratch.read("a.srt.bak2"), "first");
    }

    #[test]
    fn replaces_subtitle_with_a_long_path_and_maximum_filename() {
        let scratch = Scratch::new();
        let folder = scratch.path(&"a".repeat(90)).join("b".repeat(90)).join("c".repeat(90));
        fs::create_dir_all(&folder).unwrap();
        let stem = "d".repeat(251);
        let subtitle = folder.join(format!("{stem}.srt"));
        fs::write(folder.join(format!("{stem}.mkv")), "media").unwrap();
        fs::write(&subtitle, "original").unwrap();
        let plan = plan(&list_files(&folder).unwrap());
        let outcomes = sync_all(
            &plan,
            |_| Ok(()),
            |_, _, _, _| Ok(Correction::Apply(b"corrected".to_vec())),
        );
        let [(_, Outcome::Synced { backup })] = outcomes.as_slice() else {
            panic!("unexpected folder outcomes: {outcomes:?}");
        };
        assert_eq!(fs::read(backup).unwrap(), b"original");
        assert_eq!(fs::read(subtitle).unwrap(), b"corrected");
    }

    #[test]
    fn refuses_to_replace_a_subtitle_changed_during_alignment() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "edited").unwrap();

        let error = replace_keeping_backup(&path, b"original", b"new").unwrap_err();

        assert!(format!("{error:#}").contains("subtitle changed during synchronization"));
        assert_eq!(scratch.names(), ["a.srt"]);
        assert_eq!(scratch.read("a.srt"), "edited");
    }

    /// Another program saves the file, by renaming a new version over it, once the backup shows up.
    #[test]
    fn never_loses_an_edit_that_is_saved_during_replacement() {
        const ROUNDS: usize = 50;
        for round in 0..ROUNDS {
            let scratch = Scratch::new();
            let path = scratch.path("a.srt");
            fs::write(&path, "original").unwrap();
            let edit = scratch.path("edit.tmp");
            fs::write(&edit, "edited").unwrap();

            let editor = std::thread::spawn({
                let (path, backup) = (path.clone(), scratch.path("a.srt.bak"));
                let deadline = Instant::now() + Duration::from_secs(10);
                move || {
                    while !backup.exists() && Instant::now() < deadline {
                        std::hint::spin_loop();
                    }
                    // Windows refuses the rename while the file is open elsewhere.
                    while fs::rename(&edit, &path).is_err() && Instant::now() < deadline {
                        std::hint::spin_loop();
                    }
                }
            });
            let result = replace_keeping_backup(&path, b"original", b"synced");
            editor.join().unwrap();

            let contents: Vec<String> = scratch.names().iter().map(|name| scratch.read(name)).collect();
            assert!(
                contents.iter().any(|content| content == "edited"),
                "round {round}: the edit is gone, result {result:?}, files {:?}",
                scratch.names()
            );
        }
    }

    #[test]
    fn keeps_a_version_saved_while_the_original_is_the_backup() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        #[cfg(not(windows))]
        let replacement = stage_file(scratch.0.path(), b"synced").unwrap();
        #[cfg(windows)]
        let destination = scratch.0.path().canonicalize().unwrap().join("a.srt");
        #[cfg(windows)]
        let replacement = crate::windows_replace::Replacement::prepare(&destination, b"synced", true).unwrap();

        let backup = move_to_backup(&path, b"original").unwrap();
        fs::write(&path, "edited").unwrap();
        #[cfg(not(windows))]
        let error = install(replacement, &path, &backup).unwrap_err();
        #[cfg(windows)]
        let error = replacement
            .install(&destination, false)
            .map_err(|error| put_back(&backup, &path, error.into()))
            .unwrap_err();

        assert!(format!("{error:#}").contains("another program saved"), "{error:#}");
        assert_eq!(scratch.names(), ["a.srt", "a.srt.bak"]);
        assert_eq!(scratch.read("a.srt"), "edited");
        assert_eq!(scratch.read("a.srt.bak"), "original");
    }

    #[test]
    fn move_to_backup_refuses_a_read_only_subtitle() {
        let scratch = Scratch::new();
        let path = scratch.path("readonly.srt");
        fs::write(&path, b"original").unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let result = move_to_backup(&path, b"original");
        let existing = result.as_ref().ok().unwrap_or(&path);
        fs::set_permissions(existing, original_permissions).unwrap();
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("subtitle is read-only"), "{error:#}");
        assert_eq!(scratch.read("readonly.srt"), "original");
    }

    #[test]
    fn preserves_rename_error_when_backup_placeholder_cannot_be_removed() {
        let scratch = Scratch::new();
        let placeholder = scratch.path("a.srt.bak");
        fs::create_dir(&placeholder).unwrap();
        let error = finish_failed_backup_rename(
            &placeholder,
            io::Error::new(io::ErrorKind::PermissionDenied, "original rename failure"),
        );
        let chain = format!("{error:#}");
        assert!(chain.contains("original rename failure"), "{chain}");
        assert!(chain.contains("a.srt.bak"), "{chain}");
        assert!(placeholder.is_dir());
    }

    #[test]
    fn puts_the_original_back_when_the_new_file_cannot_be_installed() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        let backup = move_to_backup(&path, b"original").unwrap();

        let error = put_back(&backup, &path, anyhow!("disk failure"));

        assert_eq!(format!("{error:#}"), "disk failure");
        assert_eq!(scratch.names(), ["a.srt"]);
        assert_eq!(scratch.read("a.srt"), "original");
    }

    #[cfg(windows)]
    #[test]
    fn refuses_to_replace_a_read_only_subtitle() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        let set_read_only = |read_only| {
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_readonly(read_only);
            fs::set_permissions(&path, permissions).unwrap();
        };
        set_read_only(true);

        let result = replace_keeping_backup(&path, b"original", b"new");
        set_read_only(false);

        assert!(result.is_err());
        assert_eq!(scratch.names(), ["a.srt"]);
        assert_eq!(scratch.read("a.srt"), "original");
    }

    #[cfg(windows)]
    #[test]
    fn leaves_only_the_original_when_replacement_is_denied() {
        use std::os::windows::fs::OpenOptionsExt;

        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        // FILE_SHARE_READ permits checking the contents but denies replacing the file.
        let _reader = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();

        assert!(replace_keeping_backup(&path, b"original", b"new").is_err());
        assert_eq!(scratch.names(), ["a.srt"]);
        assert_eq!(scratch.read("a.srt"), "original");
    }

    #[test]
    fn continues_after_skips_errors_and_panics() {
        let scratch = Scratch::new();
        for name in [
            "a.mkv", "a.en.srt", "a.de.srt", "a.fr.srt", "a.es.srt", "b.mkv", "b.srt", "c.mkv", "c.srt",
        ] {
            fs::write(scratch.path(name), "original").unwrap();
        }

        let outcomes = sync_all(
            &plan(&list_files(scratch.0.path()).unwrap()),
            |video| match file_name(video).as_str() {
                "b.mkv" => Err(anyhow!("no audio")),
                name => Ok(name.to_string()),
            },
            |_, reference, subtitle, _| match file_name(subtitle).as_str() {
                "a.de.srt" => Err(anyhow!("broken file")),
                "a.en.srt" => panic!("expected in this test"),
                "a.es.srt" => Ok(Correction::NeedsReview("weak overlap")),
                _ => Ok(Correction::Apply(format!("synced to {reference}").into_bytes())),
            },
        );

        let failed: Vec<(String, String)> = outcomes
            .iter()
            .filter_map(|(path, outcome)| match outcome {
                Outcome::Failed(error) => Some((file_name(path), format!("{error:#}"))),
                _ => None,
            })
            .collect();
        let failed: Vec<(&str, &str)> = failed.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(
            failed,
            [
                ("a.de.srt", "broken file"),
                ("a.en.srt", "internal error, this is a bug in rustcue"),
                ("b.srt", "no audio"),
            ]
        );
        assert!(outcomes.iter().any(|(path, outcome)| {
            file_name(path) == "a.es.srt" && matches!(outcome, Outcome::NeedsReview("weak overlap"))
        }));
        for untouched in ["a.de.srt", "a.en.srt", "a.es.srt", "b.srt"] {
            assert_eq!(scratch.read(untouched), "original");
            assert!(!scratch.names().contains(&format!("{untouched}.bak")));
        }
        for (synced, content) in [("a.fr.srt", "synced to a.mkv"), ("c.srt", "synced to c.mkv")] {
            assert_eq!(scratch.read(synced), content);
            assert_eq!(scratch.read(&format!("{synced}.bak")), "original");
        }
    }
}
