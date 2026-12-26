//! Fixes all subtitles in a folder: pairs them with videos by name and replaces each subtitle file
//! only after a backup of it was made.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use tempfile::NamedTempFile;

use crate::{is_subtitle_path, lowercase_extension, read_file_to_bytes};

const VIDEO_EXTENSIONS: [&str; 17] = [
    "3gp", "avi", "divx", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogm", "ogv", "ts", "webm",
    "wmv",
];

/// ISO 639-1 codes.
const TWO_LETTER_LANGUAGES: &str = "aa ab ae af ak am an ar as av ay az ba be bg bh bi bm bn bo br bs ca ce ch co cr cs cu cv cy da de dv dz ee el en eo es et eu fa ff fi fj fo fr fy ga gd gl gn gu gv ha he hi ho hr ht hu hy hz ia id ie ig ii ik io is it iu ja jv ka kg ki kj kk kl km kn ko kr ks ku kv kw ky la lb lg li ln lo lt lu lv mg mh mi mk ml mn mr ms mt my na nb nd ne ng nl nn no nr nv ny oc oj om or os pa pi pl ps pt qu rm rn ro ru rw sa sc sd se sg sh si sk sl sm sn so sq sr ss st su sv sw ta te tg th ti tk tl tn to tr ts tt tw ty ug uk ur uz ve vi vo wa wo xh yi yo za zh zu";

/// ISO 639-2 codes and English names of the languages that subtitles are commonly made in.
const OTHER_LANGUAGES: &str = "afr alb sqi ara arm hye aze baq eus bel ben bos bul bur mya cat chi zho chs cht cze ces dan dut nld eng est fao fil fin fre fra geo kat ger deu glg gre ell guj heb hin hrv hun ice isl ind ita jpn kan kaz khm kor kur lao lat lav lit mac mkd mal mar may msa mon nep nob nor nno pan per fas pob pol por rum ron rus sin slo slk slv spa srp swa swe tam tel tha tgl tur ukr und urd uzb vie wel cym yue zul \
albanian arabic basque bengali bosnian bulgarian catalan chinese croatian czech danish dutch english estonian filipino finnish french galician german greek hebrew hindi hungarian icelandic indonesian italian japanese korean latvian lithuanian macedonian malay norwegian persian polish portuguese romanian russian serbian slovak slovenian spanish swedish tamil telugu thai turkish ukrainian urdu vietnamese";

/// Other words that subtitle files carry next to or instead of the language.
const SUBTITLE_KINDS: &str = "cc commentary default forced foreign full hi sdh signs songs";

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
    /// The subtitle file was not touched.
    Failed(anyhow::Error),
}

/// The files directly inside `folder`, sorted by name.
pub fn list_files(folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let read_error = || format!("failed to read folder '{}'", folder.display());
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
                    } else {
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
/// `open_reference` reads a video, `synchronize` returns the new content for a subtitle file.
pub fn sync_all<Reference>(
    plan: &Plan,
    mut open_reference: impl FnMut(&Path) -> anyhow::Result<Reference>,
    mut synchronize: impl FnMut(&Path, &Reference, &Path, &[u8]) -> anyhow::Result<Vec<u8>>,
) -> Vec<(PathBuf, Outcome)> {
    let mut outcomes = Vec::new();
    for Pair { video, subtitles } in &plan.pairs {
        let reference = without_panic(|| open_reference(video)).map_err(|error| format!("{error:#}"));
        for subtitle in subtitles {
            let outcome = match &reference {
                Err(message) => Err(anyhow!("{message}")),
                Ok(reference) => (|| {
                    let original = read_file_to_bytes(subtitle)?;
                    let data = without_panic(|| synchronize(video, reference, subtitle, &original))?;
                    replace_keeping_backup(subtitle, &original, &data)
                })(),
            };
            let outcome = match outcome {
                Ok(Some(backup)) => Outcome::Synced { backup },
                Ok(None) => Outcome::Unchanged,
                Err(error) => Outcome::Failed(error),
            };
            outcomes.push((subtitle.clone(), outcome));
        }
    }
    outcomes
}

fn without_panic<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("internal error, this is a bug in rustcue")))
}

/// Replaces the content of a file after copying it to a new backup file. Returns the path of the
/// backup, or `None` if the file already has this content.
///
/// All data is on disk under a temporary name before it gets its final name, so whenever this is
/// interrupted the complete previous content exists in `path` or in the backup.
fn replace_keeping_backup(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<Option<PathBuf>> {
    if original == data {
        return Ok(None);
    }

    replace_file(path, original, data)
        .map(Some)
        .with_context(|| format!("failed to replace '{}'", path.display()))
}

fn replace_file(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(metadata.is_file(), "subtitle is no longer a regular file");

    let replacement = stage_file(parent, data)?;
    replacement.as_file().set_permissions(metadata.permissions())?;
    replacement.as_file().sync_all()?;
    let backup_file = stage_file(parent, original)?;
    backup_file.as_file().sync_all()?;

    anyhow::ensure!(
        read_file_to_bytes(path)? == original,
        "subtitle changed during synchronization"
    );
    let backup = persist_backup(path, backup_file)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    anyhow::ensure!(
        read_file_to_bytes(path)? == original,
        "subtitle changed before replacement"
    );
    // Keep the backup if the final rename fails. The original has not been renamed or truncated.
    replacement.persist(path).map_err(|error| error.error)?;
    Ok(backup)
}

fn stage_file(parent: &Path, data: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().prefix(".rustcue-").tempfile_in(parent)?;
    file.write_all(data)?;
    Ok(file)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    PathBuf::from(name)
}

/// "movie.srt.bak", or "movie.srt.bak2" and so on if there are backups already.
fn persist_backup(path: &Path, mut file: NamedTempFile) -> io::Result<PathBuf> {
    for number in 1_u64.. {
        let suffix = if number == 1 {
            ".bak".to_string()
        } else {
            format!(".bak{number}")
        };
        let candidate = with_suffix(path, &suffix);
        match file.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(error)
                if error.error.kind() == io::ErrorKind::AlreadyExists || candidate.symlink_metadata().is_ok() =>
            {
                file = error.file;
            }
            Err(error) => return Err(error.error),
        }
    }
    unreachable!("ran out of backup file names")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_names(names: &[&str]) -> (Vec<(String, Vec<String>)>, Vec<(String, String)>) {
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
    fn refuses_to_replace_a_subtitle_changed_during_alignment() {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "edited").unwrap();

        let error = replace_keeping_backup(&path, b"original", b"new").unwrap_err();

        assert!(format!("{error:#}").contains("subtitle changed during synchronization"));
        assert_eq!(scratch.names(), ["a.srt"]);
        assert_eq!(scratch.read("a.srt"), "edited");
    }

    #[cfg(windows)]
    #[test]
    fn leaves_the_original_and_its_backup_when_replacement_is_denied() {
        use std::os::windows::fs::OpenOptionsExt;

        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        // FILE_SHARE_READ permits checking the contents but denies replacing the file.
        let _reader = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();

        assert!(replace_keeping_backup(&path, b"original", b"new").is_err());
        assert_eq!(scratch.names(), ["a.srt", "a.srt.bak"]);
        assert_eq!(scratch.read("a.srt"), "original");
        assert_eq!(scratch.read("a.srt.bak"), "original");
    }

    #[test]
    fn continues_after_errors_and_panics() {
        let scratch = Scratch::new();
        for name in [
            "a.mkv", "a.en.srt", "a.de.srt", "a.fr.srt", "b.mkv", "b.srt", "c.mkv", "c.srt",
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
                _ => Ok(format!("synced to {reference}").into_bytes()),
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
        for untouched in ["a.de.srt", "a.en.srt", "b.srt"] {
            assert_eq!(scratch.read(untouched), "original");
            assert!(!scratch.names().contains(&format!("{untouched}.bak")));
        }
        for (synced, content) in [("a.fr.srt", "synced to a.mkv"), ("c.srt", "synced to c.mkv")] {
            assert_eq!(scratch.read(synced), content);
            assert_eq!(scratch.read(&format!("{synced}.bak")), "original");
        }
    }
}
