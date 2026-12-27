//! Finds the subtitle lines that are not speech: song lyrics, sound descriptions and ASS signs.
//!
//! The file to compare with often lacks them (a video's voice detection, or subtitles made for
//! viewers who can hear), so they are left out while matching. They stay in the output and are
//! moved along with their neighbours.

use subparse::SubtitleFormat;
use subparse::timetypes::TimeSpan;

const NOTES: [char; 4] = ['♩', '♪', '♫', '♬'];

const BRACKETS: [(char, char); 6] = [
    ('[', ']'),
    ('(', ')'),
    ('（', '）'),
    ('［', '］'),
    ('【', '】'),
    ('〔', '〕'),
];

/// Words in an ASS style name that mark signs and songs, compared without regard to case.
const SIGN_AND_SONG_STYLES: [&str; 9] = [
    "sign", "signs", "song", "songs", "karaoke", "kara", "lyrics", "opening", "ending",
];

/// Short forms for "opening" and "ending". They must be in capitals, as "Ed" is also a name.
const SHORT_SONG_STYLES: [&str; 2] = ["OP", "ED"];

/// ASS override tags that place a line at a chosen point of the picture.
const POSITIONING_TAGS: [&str; 2] = ["\\pos(", "\\move("];

/// Brackets can also hold spoken lines. Sound descriptions come between dialogue, so a longer run of
/// lines that are all bracketed is taken as speech. Without this a whole scene could be left out, and
/// its lines would be moved along with those of another scene.
const MAX_SOUND_DESCRIPTIONS_IN_A_ROW: usize = 3;

/// Returns for every subtitle line whether it takes part in matching. If no line would be left,
/// all of them do.
///
/// `styles` holds the ASS style name of each line and is empty for other formats.
pub fn lines_to_match(format: SubtitleFormat, texts: &[Option<String>], styles: &[String]) -> Vec<bool> {
    let texts: Vec<_> = texts.iter().map(Option::as_deref).collect();
    let styles: Vec<_> = styles.iter().map(String::as_str).collect();
    match_cues(format, &texts, &styles)
}

pub(crate) fn match_cues(format: SubtitleFormat, texts: &[Option<&str>], styles: &[&str]) -> Vec<bool> {
    let kinds: Vec<LineKind> = texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            if styles.get(i).is_some_and(|style| is_sign_or_song_style(style)) {
                LineKind::SignOrSong
            } else {
                text.map_or(LineKind::Speech, |text| line_kind(format, text))
            }
        })
        .collect();
    let mask: Vec<bool> = kinds
        .chunk_by(|a, b| a == b)
        .flat_map(|run| {
            let is_speech = match run[0] {
                LineKind::Speech => true,
                LineKind::Bracketed => run.len() > MAX_SOUND_DESCRIPTIONS_IN_A_ROW,
                LineKind::SignOrSong => false,
            };
            std::iter::repeat_n(is_speech, run.len())
        })
        .collect();

    if mask.contains(&true) {
        mask
    } else {
        vec![true; texts.len()]
    }
}

/// The items for which `mask` is set.
pub fn select<T: Copy>(items: &[T], mask: &[bool]) -> Vec<T> {
    items
        .iter()
        .zip(mask)
        .filter_map(|(item, &keep)| keep.then_some(*item))
        .collect()
}

/// Turns the offsets of the matched lines into offsets for all lines: a line that was left out
/// gets the offset of the matched line closest to it in time.
pub fn spread_to_all_lines<D: Copy>(matched_offsets: &[D], timespans: &[TimeSpan], mask: &[bool]) -> Vec<D> {
    let matched: Vec<(TimeSpan, D)> = select(timespans, mask)
        .into_iter()
        .zip(matched_offsets.iter().copied())
        .collect();
    let mut next_matched = matched.iter();

    timespans
        .iter()
        .zip(mask)
        .map(|(timespan, &is_matched)| {
            let neighbour = if is_matched {
                next_matched.next()
            } else {
                matched.iter().min_by_key(|(other, _)| distance(*timespan, *other))
            };
            neighbour.expect("there is an offset for every matched line").1
        })
        .collect()
}

/// The time between two lines, then between their starts to choose among overlapping ones.
fn distance(a: TimeSpan, b: TimeSpan) -> (i128, u128) {
    let a_start = i128::from(a.start.msecs());
    let a_end = i128::from(a.end.msecs());
    let b_start = i128::from(b.start.msecs());
    let b_end = i128::from(b.end.msecs());
    let gap = a_start.max(b_start) - a_end.min(b_end);
    (gap.max(0), a_start.abs_diff(b_start))
}

/// The ASS style name of every `Dialogue:` line, in file order.
pub fn ass_styles(content: &str) -> Vec<String> {
    let mut in_events = false;
    let mut field_count = 0;
    let mut style_field = None;
    let mut styles = Vec::new();

    for line in crate::subtitle::lines(content).map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            field_count = 0;
            style_field = None;
        } else if !in_events {
            continue;
        } else if let Some(format) = crate::subtitle::strip_prefix_ascii_ci(line, "Format:") {
            let fields: Vec<&str> = format.split(',').map(str::trim).collect();
            field_count = fields.len();
            style_field = fields.iter().position(|field| field.eq_ignore_ascii_case("Style"));
        } else if let Some(dialogue) = crate::subtitle::strip_prefix_ascii_ci(line, "Dialogue:") {
            let style = style_field.and_then(|i| dialogue.splitn(field_count, ',').nth(i));
            styles.push(style.unwrap_or_default().trim().to_string());
        }
    }

    styles
}

fn is_sign_or_song_style(style: &str) -> bool {
    words(style).iter().any(|word| {
        SHORT_SONG_STYLES.contains(&word.as_str()) || SIGN_AND_SONG_STYLES.contains(&word.to_lowercase().as_str())
    })
}

/// Splits `OP-Romaji`, `OPRomaji` and `opRomaji2` into their words.
fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words = vec![String::new()];

    for (i, &c) in chars.iter().enumerate() {
        let previous = i.checked_sub(1).map(|i| chars[i]);
        let starts_word = c.is_uppercase()
            && previous.is_some_and(|previous| {
                previous.is_lowercase()
                    || (previous.is_uppercase() && chars.get(i + 1).is_some_and(|next| next.is_lowercase()))
            });
        if !c.is_alphabetic() || starts_word {
            words.push(String::new());
        }
        if c.is_alphabetic() {
            words.last_mut().expect("never empty").push(c);
        }
    }

    words.retain(|word| !word.is_empty());
    words
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Speech,
    /// Nothing but bracketed text, usually a sound description.
    Bracketed,
    /// Song lyrics or an ASS sign.
    SignOrSong,
}

fn line_kind(format: SubtitleFormat, text: &str) -> LineKind {
    if format == SubtitleFormat::SubStationAlpha && has_positioning_tag(text) {
        return LineKind::SignOrSong;
    }
    let plain = plain_text(format, text);
    if !is_lyrics_or_bracketed(&plain) {
        LineKind::Speech
    } else if plain.contains(NOTES) {
        LineKind::SignOrSong
    } else {
        LineKind::Bracketed
    }
}

fn is_lyrics_or_bracketed(plain: &str) -> bool {
    let lines: Vec<&str> = crate::subtitle::lines(plain)
        .map(|line| line.trim_matches(is_blank))
        .filter(|line| !line.is_empty())
        .collect();
    let (Some(first), Some(last)) = (lines.first(), lines.last()) else {
        return false;
    };

    // The line as a whole: a bracketed description or lyrics that run over several rows.
    let whole = lines.join(" ");
    if is_only_bracketed(&whole) || (starts_with_note(first) && ends_with_note(last)) {
        return true;
    }

    // Or every row on its own.
    lines
        .iter()
        .all(|line| is_only_bracketed(line) || starts_with_note(line) || ends_with_note(line))
}

fn has_positioning_tag(text: &str) -> bool {
    text.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .any(|(tags, _)| {
            let lower = tags.to_ascii_lowercase();
            POSITIONING_TAGS.iter().any(|&tag| lower.contains(tag))
        })
}

/// The text without `{...}` and `<...>` tags, one row per line.
fn plain_text(format: SubtitleFormat, text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    let mut can_close_brace = true;
    let mut can_close_tag = true;

    while let Some(c) = rest.chars().next() {
        let closing = match c {
            '{' if can_close_brace => Some(('}', &mut can_close_brace)),
            '<' if can_close_tag && rest[1..].starts_with(|next: char| next.is_ascii_alphabetic() || next == '/') => {
                Some(('>', &mut can_close_tag))
            }
            _ => None,
        };
        if let Some((delimiter, can_close)) = closing {
            if let Some(end) = rest.find(delimiter) {
                rest = &rest[end + 1..];
                continue;
            }
            *can_close = false;
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }

    let plain = plain.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
    if format == SubtitleFormat::MicroDVD {
        plain.replace('|', "\n")
    } else {
        plain
    }
}

fn is_blank(c: char) -> bool {
    c.is_whitespace() || crate::srt_repair::INVISIBLE.contains(&c)
}

fn starts_with_note(line: &str) -> bool {
    line.trim_start_matches(|c: char| is_blank(c) || is_dash(c))
        .starts_with(NOTES)
}

fn ends_with_note(line: &str) -> bool {
    line.trim_end_matches(is_blank).ends_with(NOTES)
}

fn is_dash(c: char) -> bool {
    matches!(c, '-' | '–' | '—')
}

/// Whether there is nothing but bracketed text, apart from dashes, notes and spaces.
fn is_only_bracketed(line: &str) -> bool {
    let mut open: Vec<char> = Vec::new();
    let mut found_brackets = false;

    for c in line.chars() {
        if let Some(&(_, closing)) = BRACKETS.iter().find(|(opening, _)| *opening == c) {
            open.push(closing);
            found_brackets = true;
        } else if BRACKETS.iter().any(|(_, closing)| *closing == c) {
            if open.pop() != Some(c) {
                return false;
            }
        } else if open.is_empty() && !(is_blank(c) || is_dash(c) || NOTES.contains(&c) || "~～".contains(c)) {
            return false;
        }
    }

    found_brackets && open.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use subparse::timetypes::TimePoint;

    fn ignored(text: &str) -> bool {
        line_kind(SubtitleFormat::SubRip, text) != LineKind::Speech
    }

    #[test]
    fn recognises_lyrics_and_sound_descriptions() {
        for text in [
            "♪ Happy birthday ♪",
            "♪♪～",
            "♪ Is this the real life\nIs this just\nfantasy ♪",
            "<i>♫ la la</i>",
            "- ♪ la la",
            "[door slams]",
            "(man speaking\nindistinctly)",
            "（ドアの音）",
            "- [sighs]\n- (LAUGHS)",
            "<font size=\"15\">[music]</font>",
            "[music] ♪",
            "{\\i1}[thunder]{\\i0}\\N♪ oh ♪",
            "\u{feff}[door slams]\u{200b}",
            "\u{200b}♪ la la ♪\u{feff}",
        ] {
            assert!(ignored(text), "{text:?} should be ignored");
        }
    }

    #[test]
    fn keeps_anything_with_spoken_words() {
        for text in [
            "Where were you?",
            "[sighs] Where were you?",
            "(John)\nWhere were you?",
            "JOHN: (whispers)",
            "[phone] hello [beep]",
            "♪ la la ♪\n- Turn it off!",
            "♪ la la ♪\r- Turn it off!",
            "- Turn it off!\r♪ la la ♪",
            "{\\an8}Up here.",
            "a < b (maybe)",
            "[unfinished",
            "",
        ] {
            assert!(!ignored(text), "{text:?} should be kept");
        }
    }

    #[test]
    fn positioning_tags_only_count_in_ass_files() {
        for text in ["{\\an8\\pos(1,2)}Bakery", "{\\POS(1,2)}Bakery", "{\\Move(0,0,1,1)}Sign"] {
            assert_eq!(line_kind(SubtitleFormat::SubStationAlpha, text), LineKind::SignOrSong);
            assert_eq!(line_kind(SubtitleFormat::SubRip, text), LineKind::Speech);
        }
    }

    #[test]
    fn ignores_notes_hidden_inside_override_tags() {
        assert_eq!(line_kind(SubtitleFormat::SubRip, "{♪}[a]"), LineKind::Bracketed);
    }

    #[test]
    fn recognises_sign_and_song_style_names() {
        for style in [
            "Signs",
            "sign_2",
            "OP",
            "OPRomaji",
            "ED-English",
            "Song",
            "EndingKara",
            "TVSigns",
        ] {
            assert!(is_sign_or_song_style(style), "{style}");
        }
        for style in [
            "Default",
            "Main",
            "Ed",
            "Edward",
            "Design",
            "Top",
            "Operator",
            "Flashback",
        ] {
            assert!(!is_sign_or_song_style(style), "{style}");
        }
    }

    #[test]
    fn reads_the_style_of_each_dialogue_line() {
        let content = "[V4+ Styles]\nFormat: Name\n[Events]\nFormat: Layer, Start, End, Style, Text\n\
                       Comment: 0,a,b,Signs,x\nDialogue: 0,a,b,Default,one, two\nDialogue: 0,a,b, Signs ,three\n";

        assert_eq!(ass_styles(content), ["Default", "Signs"]);
    }

    #[test]
    fn reads_ass_styles_with_bare_cr_line_endings() {
        let content = "[Events]\rFormat: Layer, Start, End, Style, Text\rDialogue: 0,a,b,Signs,x\r";

        assert_eq!(ass_styles(content), ["Signs"]);
    }

    #[test]
    fn reads_ass_styles_case_insensitively() {
        let content = "[events]\nformat: layer, start, end, style, text\ndialogue: 0,a,b,Signs,x\n";

        assert_eq!(ass_styles(content), ["Signs"]);
    }

    #[test]
    fn resets_ass_style_columns_between_sections() {
        let content = "[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,a,b,Signs,x\n\
                       [Events]\nDialogue: 0,a,b,Default,y\n";

        assert_eq!(ass_styles(content), ["Signs", ""]);
    }

    #[test]
    fn matches_all_lines_if_none_would_be_left() {
        let texts = vec![Some("♪".to_string()), Some("[x]".to_string())];

        assert_eq!(lines_to_match(SubtitleFormat::SubRip, &texts, &[]), [true, true]);
    }

    #[test]
    fn a_long_run_of_bracketed_lines_is_dialogue() {
        let mask = |texts: &[&str]| {
            let texts: Vec<Option<String>> = texts.iter().map(|text| Some(text.to_string())).collect();
            lines_to_match(SubtitleFormat::SubRip, &texts, &[])
        };

        assert_eq!(mask(&["Hi", "(a)", "(b)", "(c)", "(d)"]), [true; 5]);
        assert_eq!(mask(&["Hi", "(a)", "(b)", "(c)"]), [true, false, false, false]);
        assert_eq!(
            mask(&["(a)", "(b)", "Hi", "(c)", "(d)"]),
            [false, false, true, false, false]
        );
        // Lyrics stay ignored however many there are.
        assert_eq!(
            mask(&["Hi", "♪ a", "♪ b", "♪ c", "♪ d"]),
            [true, false, false, false, false]
        );
    }

    #[test]
    fn gives_an_ignored_line_the_offset_of_the_closest_matched_line() {
        let span = |start, end| TimeSpan::new(TimePoint::from_secs(start), TimePoint::from_secs(end));
        // Not in time order, as ASS files often are.
        let timespans = [span(10, 12), span(100, 102), span(13, 14), span(90, 91), span(101, 103)];
        let mask = [true, true, false, false, false];

        assert_eq!(spread_to_all_lines(&[1, 2], &timespans, &mask), [1, 2, 1, 2, 2]);
    }

    #[test]
    fn does_not_overflow_when_spreading_extreme_timespans() {
        let timespans = [
            TimeSpan::new(TimePoint::from_msecs(i64::MIN), TimePoint::from_msecs(0)),
            TimeSpan::new(TimePoint::from_msecs(1), TimePoint::from_msecs(2)),
        ];
        let mask = [true, false];

        assert_eq!(spread_to_all_lines(&[7], &timespans, &mask), [7, 7]);
    }
}
