//! Pairs the videos of a folder with their subtitles by name.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::{is_subtitle_path, lowercase_extension};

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

pub(super) fn file_name(path: &Path) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
