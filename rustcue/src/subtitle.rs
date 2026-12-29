//! Parses cue times and rewrites only their source ranges.

use std::ops::Range;

use anyhow::{Context, Result, anyhow, ensure};
use subparse::SubtitleFormat;
use subparse::timetypes::{TimePoint, TimeSpan};

use crate::srt_repair;
use crate::text_decoding::Decoded;

// Bound timeline arithmetic and reject corrupt timestamps before passing them to the aligner.
const MAX_TIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const MIN_FPS: f64 = 0.001;
pub const MAX_FPS: f64 = 1000.0;

struct Cue<'a> {
    start: Option<&'a str>,
    end: Option<&'a str>,
    times: (i64, i64),
    text: Option<&'a str>,
    style: &'a str,
    delay: i64,
}

impl<'a> Cue<'a> {
    fn new(start: &'a str, end: Option<&'a str>, times: (i64, i64), text: Option<&'a str>) -> Self {
        Self {
            start: Some(start),
            end,
            times,
            text,
            style: "",
            delay: 0,
        }
    }
}

struct Edit {
    range: Range<usize>,
    time: i64,
    delay: i64,
    cue: usize,
    is_start: bool,
}

pub(crate) struct TextSubtitle {
    source: Decoded,
    edits: Vec<Edit>,
    clock: Clock,
    pub(crate) diagnostics: Vec<SubtitleDiagnostic>,
    pub(crate) timespans: Vec<TimeSpan>,
    pub(crate) matches: Vec<bool>,
}

/// Timing-shaped SRT dialogue that may be a cue missing a separator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleDiagnostic {
    NumberedSrtTiming,
    UnnumberedSrtTiming,
}

struct ParsedCues {
    timespans: Vec<TimeSpan>,
    matches: Vec<bool>,
    edits: Vec<Edit>,
    diagnostics: Vec<SubtitleDiagnostic>,
}

impl TextSubtitle {
    pub(crate) fn parse(mut source: Decoded, format: SubtitleFormat, fps: f64) -> Result<Self> {
        let clock = match format {
            SubtitleFormat::SubRip => Clock::Srt,
            SubtitleFormat::SubStationAlpha => Clock::Ass,
            SubtitleFormat::VobSubIdx => Clock::Idx,
            SubtitleFormat::MicroDVD => {
                ensure!(
                    (MIN_FPS..=MAX_FPS).contains(&fps),
                    "MicroDVD frame rate must be between {MIN_FPS} and {MAX_FPS}"
                );
                Clock::Frames(fps)
            }
            _ => anyhow::bail!("image subtitles cannot be retimed directly; use their matching .idx file"),
        };
        let ParsedCues {
            timespans,
            matches,
            edits,
            diagnostics,
        } = match Self::read_cues(&source.text, format, clock) {
            Err(first_error) if matches!(clock, Clock::Srt) => {
                let repaired = srt_repair::repair(&source.text);
                let parsed = Self::read_cues(&repaired, format, clock).map_err(|_| first_error)?;
                source.use_repaired_text(repaired)?;
                parsed
            }
            result => result?,
        };
        Ok(Self {
            source,
            edits,
            clock,
            diagnostics,
            timespans,
            matches,
        })
    }

    fn read_cues(source: &str, format: SubtitleFormat, clock: Clock) -> Result<ParsedCues> {
        let cues = match clock {
            Clock::Srt => parse_srt(source)?,
            Clock::Ass => parse_ass(source)?,
            Clock::Idx => parse_idx(source)?,
            Clock::Frames(fps) => parse_microdvd(source, fps)?,
        };
        let mut timespans = Vec::with_capacity(cues.len());
        let mut texts = Vec::with_capacity(cues.len());
        let mut styles = Vec::with_capacity(cues.len());
        let mut edits = Vec::with_capacity(cues.len() * 2);
        let mut diagnostics = Vec::new();
        for (cue, entry) in cues.into_iter().enumerate() {
            if let (Clock::Srt, Some(dialogue)) = (clock, entry.text) {
                let mut previous_number = false;
                for line in lines(dialogue) {
                    if is_srt_timing_line(line) {
                        let issue = if previous_number {
                            SubtitleDiagnostic::NumberedSrtTiming
                        } else {
                            SubtitleDiagnostic::UnnumberedSrtTiming
                        };
                        if !diagnostics.contains(&issue) {
                            diagnostics.push(issue);
                        }
                    }
                    previous_number = line.trim().parse::<i64>().is_ok();
                }
            }
            let (start, end) = entry.times;
            let mut record = |token: &str, time, is_start| {
                let offset = token.as_ptr() as usize - source.as_ptr() as usize;
                edits.push(Edit {
                    range: offset..offset + token.len(),
                    time,
                    delay: entry.delay,
                    cue,
                    is_start,
                });
            };
            if let Some(token) = entry.start {
                record(token, start, true);
            }
            if let Some(token) = entry.end {
                record(token, end, false);
            }
            timespans.push(TimeSpan::new(
                TimePoint::from_msecs(start.min(end)),
                TimePoint::from_msecs(start.max(end)),
            ));
            texts.push(entry.text);
            styles.push(entry.style);
        }
        if matches!(clock, Clock::Ass) {
            // ASS column order is defined by Format:, including when End precedes Start.
            edits.sort_by_key(|edit| edit.range.start);
        }
        let matches = crate::line_filter::match_cues(format, &texts, &styles);
        Ok(ParsedCues {
            timespans,
            matches,
            edits,
            diagnostics,
        })
    }

    pub(crate) fn would_clamp_idx_timestamp(&self, corrected: &[TimeSpan]) -> bool {
        matches!(self.clock, Clock::Idx)
            && self.edits.iter().any(|edit| {
                corrected.get(edit.cue).is_some_and(|span| {
                    let time = span.start.msecs();
                    time != edit.time && i128::from(time) - i128::from(edit.delay) < 0
                })
            })
    }

    pub(crate) fn write(
        self,
        corrected: &[TimeSpan],
        allow_negative_timestamps: bool,
        measure_movement: bool,
    ) -> Result<(Vec<u8>, u128)> {
        ensure!(
            !self.diagnostics.contains(&SubtitleDiagnostic::NumberedSrtTiming)
                || self.edits.iter().all(|edit| {
                    let span = corrected[edit.cue];
                    (if edit.is_start { span.start } else { span.end }).msecs() == edit.time
                }),
            "SRT dialogue contains an ambiguous timing line; add a blank line if it begins a cue"
        );
        let mut replacements = Vec::new();
        let mut max_movement = 0;
        for edit in self.edits {
            let timespan = corrected[edit.cue];
            let time = if edit.is_start { timespan.start } else { timespan.end }.msecs();
            if time != edit.time {
                bounded(i128::from(time))?;
                let mut time = bounded(i128::from(time) - i128::from(edit.delay))?;
                // The delay is subtracted only here, when the timestamp is written (VobSub idx
                // keeps its `delay:` field), so a cue can sit at a non-negative absolute time and
                // still be written as negative. Clamp what is written, like cues before zero are
                // clamped before this is called. Only idx files carry a delay and only they have a
                // single start time, so clamping per written time keeps their duration.
                if !allow_negative_timestamps && time < 0 {
                    time = 0;
                }
                let mut replacement = String::new();
                let token = &self.source.text[edit.range.clone()];
                if matches!(self.clock, Clock::Ass)
                    && token
                        .rsplit(['.', ':'])
                        .next()
                        .is_some_and(|fraction| fraction.len() == 3)
                {
                    Clock::render_ass_millis(&mut replacement, time);
                } else {
                    self.clock.render(&mut replacement, time);
                }
                if measure_movement {
                    let actual = i128::from(self.clock.parse(&replacement)?) + i128::from(edit.delay);
                    max_movement = max_movement.max(actual.abs_diff(i128::from(edit.time)));
                }
                replacements.push((edit.range, replacement));
            }
        }
        Ok((self.source.replace_times(&replacements)?, max_movement))
    }
}

#[derive(Clone, Copy)]
enum Clock {
    Srt,
    Ass,
    Idx,
    Frames(f64),
}

impl Clock {
    fn render_ass_millis(output: &mut String, time: i64) {
        use std::fmt::Write;
        if time < 0 {
            output.push('-');
        }
        let time = time.abs();
        write!(
            output,
            "{}:{:02}:{:02}.{:03}",
            time / 3_600_000,
            time / 60_000 % 60,
            time / 1000 % 60,
            time % 1000
        )
        .unwrap();
    }
    fn parse(self, token: &str) -> Result<i64> {
        if let Self::Frames(fps) = self {
            let frames: i64 = token.parse().context("invalid frame number")?;
            return bounded((frames as f64 * 1000.0 / fps).round() as i128);
        }
        let separator = match self {
            Self::Srt => ',',
            Self::Ass if token.contains('.') => '.',
            _ => ':',
        };
        let (whole, fraction) = token.rsplit_once(separator).context("expected a timestamp")?;
        let mut parts = whole.split(':');
        let hours = parts.next().context("missing hours")?;
        let mins = parts.next().context("missing minutes")?;
        let secs = parts.next().context("missing seconds")?;
        ensure!(parts.next().is_none(), "invalid timestamp");
        let (negative, hours) = if let Some(rest) = hours.strip_prefix('-') {
            (true, rest)
        } else if let (Self::Idx, Some(rest)) = (self, hours.strip_prefix('+')) {
            (false, rest)
        } else {
            (false, hours)
        };
        let digits = |s: &str| -> Result<i128> {
            ensure!(
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()),
                "invalid timestamp number"
            );
            s.parse::<i64>().map(i128::from).context("invalid timestamp number")
        };
        let hours = digits(hours)?;
        let mins = digits(mins)?;
        let secs = digits(secs)?;
        ensure!(mins < 60 && secs < 60, "invalid timestamp");
        let fraction_value = digits(fraction)?;
        let fraction_ms = match self {
            Self::Ass => match fraction.len() {
                1 => fraction_value * 100,
                2 => fraction_value * 10,
                3 => fraction_value,
                _ => anyhow::bail!("invalid ASS/SSA fractional seconds"),
            },
            Self::Srt | Self::Idx => {
                ensure!(fraction.len() == 3, "expected 3 fractional digits in timestamp");
                fraction_value
            }
            Self::Frames(_) => unreachable!(),
        };
        let value = hours * 3_600_000 + mins * 60_000 + secs * 1000 + fraction_ms;
        bounded(if negative { -value } else { value })
    }

    fn render(self, output: &mut String, time: i64) {
        use std::fmt::Write;
        if let Self::Frames(fps) = self {
            let frames = (time as f64 * fps / 1000.0).round() as i64;
            write!(output, "{frames}").unwrap();
            return;
        }
        let negative = time < 0;
        let mut time = time.abs();
        if matches!(self, Self::Ass) {
            time = (time + 5) / 10 * 10;
        }
        if negative && time > 0 {
            output.push('-');
        }
        let (h, m, s, ms) = (time / 3_600_000, time / 60_000 % 60, time / 1000 % 60, time % 1000);
        match self {
            Self::Srt => write!(output, "{h:02}:{m:02}:{s:02},{ms:03}"),
            Self::Ass => write!(output, "{h}:{m:02}:{s:02}.{:02}", ms / 10),
            Self::Idx => write!(output, "{h:02}:{m:02}:{s:02}:{ms:03}"),
            Self::Frames(_) => unreachable!(),
        }
        .unwrap();
    }
}

fn bounded(time: i128) -> Result<i64> {
    ensure!(
        (-i128::from(MAX_TIME_MS)..=i128::from(MAX_TIME_MS)).contains(&time),
        "subtitle timestamp exceeds seven days"
    );
    Ok(time as i64)
}

pub(crate) fn strip_prefix_ascii_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

pub(crate) fn lines(source: &str) -> impl Iterator<Item = &str> {
    line_records(source).map(|(body, _)| body)
}

pub(crate) fn line_records(source: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = source;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let line = &rest[..end];
        let tail = &rest[end..];
        let newline = if tail.starts_with("\r\n") {
            2
        } else {
            usize::from(!tail.is_empty())
        };
        rest = &tail[newline..];
        Some((line, &tail[..newline]))
    })
}

fn is_srt_timing_line(line: &str) -> bool {
    let timestamp = |token: &str| {
        let token = token.strip_prefix('-').unwrap_or(token);
        let Some((whole, fraction)) = token.split_once(',') else {
            return false;
        };
        let parts: Vec<_> = whole.split(':').collect();
        parts.len() == 3
            && parts
                .iter()
                .chain(std::iter::once(&fraction))
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    line.split_once("-->")
        .is_some_and(|(start, end)| timestamp(start.trim()) && end.split_whitespace().next().is_some_and(timestamp))
}

fn parse_srt(source: &str) -> Result<Vec<Cue<'_>>> {
    let mut cues = Vec::new();
    let mut lines = lines(source).enumerate().peekable();
    while let Some((number, line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        line.trim()
            .parse::<i64>()
            .with_context(|| format!("line {}: expected an SRT cue number", number + 1))?;
        let (number, timing) = lines.next().context("SRT cue number at the end has no timing")?;
        let parsed = (|| -> Result<_> {
            let (start, after_arrow) = timing.split_once("-->").context("expected '-->' between timestamps")?;
            let start = start.trim();
            let after_arrow = after_arrow.trim_start();
            let end = after_arrow.split_whitespace().next().context("missing end timestamp")?;
            let times = (Clock::Srt.parse(start)?, Clock::Srt.parse(end)?);
            let mut dialogue = lines.next_if(|(_, line)| !line.trim().is_empty()).map(|(_, text)| text);
            if let Some(first) = dialogue {
                let mut last = first;
                while let Some((_, text)) = lines.next_if(|(_, line)| !line.trim().is_empty()) {
                    last = text;
                }
                let from = first.as_ptr() as usize - source.as_ptr() as usize;
                let until = last.as_ptr() as usize - source.as_ptr() as usize + last.len();
                dialogue = Some(&source[from..until]);
            }
            Ok(Cue::new(start, Some(end), times, dialogue))
        })();
        cues.push(parsed.with_context(|| format!("line {}: invalid SRT timing", number + 1))?);
    }
    Ok(cues)
}

struct AssFields {
    count: usize,
    start: usize,
    end: usize,
    style: Option<usize>,
}

impl AssFields {
    fn parse(format: &str) -> Result<Self> {
        let fields: Vec<_> = format.split(',').map(str::trim).collect();
        let find = |name| -> Result<_> {
            let mut matching = fields
                .iter()
                .enumerate()
                .filter(|(_, field)| field.eq_ignore_ascii_case(name));
            let (index, _) = matching
                .next()
                .with_context(|| format!("missing {name} column in ASS Format"))?;
            ensure!(matching.next().is_none(), "duplicate {name} column in ASS Format");
            Ok(index)
        };
        ensure!(
            find("Text")? == fields.len() - 1,
            "Text must be the last column in ASS Format"
        );
        Ok(Self {
            count: fields.len(),
            start: find("Start")?,
            end: find("End")?,
            style: fields.iter().position(|f| f.eq_ignore_ascii_case("Style")),
        })
    }

    fn cue<'a>(&self, dialogue: &'a str) -> Result<Cue<'a>> {
        let fields: Vec<_> = dialogue.splitn(self.count, ',').collect();
        ensure!(fields.len() == self.count, "ASS dialogue does not match Format columns");
        let (start, end) = (fields[self.start].trim(), fields[self.end].trim());
        let mut cue = Cue::new(
            start,
            Some(end),
            (Clock::Ass.parse(start)?, Clock::Ass.parse(end)?),
            fields.last().copied(),
        );
        cue.style = self.style.map_or("", |index| fields[index].trim());
        Ok(cue)
    }
}

fn parse_ass(source: &str) -> Result<Vec<Cue<'_>>> {
    let mut in_events = false;
    let mut fields = None;
    let mut cues = Vec::new();
    for (index, line) in lines(source).enumerate() {
        let line = line.trim_start();
        let parsed = (|| -> Result<()> {
            if line.starts_with('[') && line.trim_end().ends_with(']') {
                in_events = line.trim_end().eq_ignore_ascii_case("[Events]");
                fields = None;
            } else if in_events {
                if let Some(format) = strip_prefix_ascii_ci(line, "Format:") {
                    fields = Some(AssFields::parse(format)?);
                } else if let Some(dialogue) = strip_prefix_ascii_ci(line, "Dialogue:") {
                    cues.push(
                        fields
                            .as_ref()
                            .context("expected Format before Dialogue in [Events]")?
                            .cue(dialogue)?,
                    );
                }
            }
            Ok(())
        })();
        parsed.with_context(|| format!("invalid ASS/SSA event on line {}", index + 1))?;
    }
    Ok(cues)
}

fn parse_idx(source: &str) -> Result<Vec<Cue<'_>>> {
    let mut cues: Vec<Cue<'_>> = Vec::new();
    let mut previous: Option<usize> = None;
    let mut delay = 0;
    for (index, line) in lines(source).map(str::trim).enumerate() {
        let parsed = (|| -> Result<()> {
            if line.starts_with("id:") {
                previous = None;
                delay = 0;
            } else if let Some(value) = line.strip_prefix("delay:") {
                delay = Clock::Idx.parse(value.trim())?;
            } else if let Some(value) = line.strip_prefix("timestamp:") {
                let token = value.trim_start().split([',', ' ', '\t']).next().unwrap_or_default();
                let start = bounded(i128::from(Clock::Idx.parse(token)?) + i128::from(delay))?;
                if let Some(prev) = previous {
                    cues[prev].times.1 = start.max(cues[prev].times.0);
                }
                previous = Some(cues.len());
                let mut cue = Cue::new(token, None, (start, start + 60_000), None);
                cue.delay = delay;
                cues.push(cue);
            }
            Ok(())
        })();
        parsed.with_context(|| format!("invalid VobSub index on line {}", index + 1))?;
    }
    Ok(cues)
}

fn frame_token(line: &str) -> Result<(&str, &str)> {
    line.strip_prefix('{')
        .and_then(|s| s.split_once('}'))
        .ok_or_else(|| anyhow!("expected a frame number in braces"))
}

fn parse_microdvd(source: &str, fps: f64) -> Result<Vec<Cue<'_>>> {
    let mut cues = Vec::new();
    let mut first = true;
    for (index, line) in lines(source).enumerate().filter(|(_, line)| !line.trim().is_empty()) {
        let (start, tail) =
            frame_token(line.trim_start()).with_context(|| format!("invalid MicroDVD cue on line {}", index + 1))?;
        let (end, text) = frame_token(tail).with_context(|| format!("invalid MicroDVD cue on line {}", index + 1))?;
        fn header_frame(s: &str) -> Option<&str> {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.trim_start_matches('0'))
        }
        let is_fps_header = first
            && matches!(
                (header_frame(start), header_frame(end)),
                (Some(""), Some("")) | (Some("1"), Some("1"))
            )
            && text
                .trim()
                .parse::<f64>()
                .is_ok_and(|rate| (MIN_FPS..=MAX_FPS).contains(&rate));
        first = false;
        if is_fps_header {
            continue;
        }
        let clock = Clock::Frames(fps);
        let times = (|| -> Result<_> { Ok((clock.parse(start)?, clock.parse(end)?)) })();
        let times = times.with_context(|| format!("invalid MicroDVD frames on line {}", index + 1))?;
        // Match each displayed line, but only the first line owns the shared frame numbers.
        let mut lines = text.split('|');
        cues.push(Cue::new(start, Some(end), times, lines.next()));
        for line in lines {
            let mut cue = Cue::new(start, None, times, Some(line));
            cue.start = None;
            cues.push(cue);
        }
    }
    Ok(cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ass_millisecond_tokens_keep_precision_when_retimed() {
        let input =
            "[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.001,0:00:01.002,Default,Hi\n";
        let decoded = crate::text_decoding::decode(input.as_bytes(), None).unwrap();
        let subtitle = TextSubtitle::parse(decoded, SubtitleFormat::SubStationAlpha, 25.0).unwrap();
        let corrected = [TimeSpan::new(TimePoint::from_msecs(1002), TimePoint::from_msecs(1003))];
        let output = String::from_utf8(subtitle.write(&corrected, false, false).unwrap().0).unwrap();
        assert!(output.contains("0:00:01.002,0:00:01.003"), "{output}");
    }

    #[test]
    fn timestamp_shaped_dialogue_without_number_can_be_retimed() {
        let input = "1\n00:00:01,000 --> 00:00:02,000\nA clock:\n00:01:00,000 --> 00:02:00,000\n";
        let decoded = crate::text_decoding::decode(input.as_bytes(), None).unwrap();
        let subtitle = TextSubtitle::parse(decoded, SubtitleFormat::SubRip, 25.0).unwrap();
        let corrected = [TimeSpan::new(TimePoint::from_msecs(2000), TimePoint::from_msecs(3000))];
        let output = String::from_utf8(subtitle.write(&corrected, false, false).unwrap().0).unwrap();
        assert!(output.contains("00:00:02,000 --> 00:00:03,000\nA clock:\n00:01:00,000 --> 00:02:00,000"));
    }

    #[test]
    fn measures_serialized_movement_in_each_formats_time_base() {
        let cases = [
            (
                SubtitleFormat::MicroDVD,
                "{24}{48}A\n",
                (1021, 2021),
                false,
                "{25}{49}",
                42,
            ),
            (
                SubtitleFormat::SubStationAlpha,
                "[Events]\nFormat: End, Start, Text\nDialogue: 0:00:01.00,-0:00:00.01,A\n",
                (-15, 1000),
                true,
                "0:00:01.00,-0:00:00.02",
                10,
            ),
            (
                SubtitleFormat::VobSubIdx,
                "# VobSub index file, v7\nid: en, index: 0\ndelay: +00:00:01:000\ntimestamp: 00:00:00:200, filepos: 000000000\n",
                (500, 5000),
                false,
                "timestamp: 00:00:00:000",
                200,
            ),
        ];
        for (format, source, (start, end), allow_negative, token, expected) in cases {
            let decoded = crate::text_decoding::decode(source.as_bytes(), None).unwrap();
            let subtitle = TextSubtitle::parse(decoded, format, 24.0).unwrap();
            let corrected = [TimeSpan::new(TimePoint::from_msecs(start), TimePoint::from_msecs(end))];
            let (data, movement) = subtitle.write(&corrected, allow_negative, true).unwrap();
            let text = String::from_utf8(data).unwrap();
            assert!(text.contains(token), "{text}");
            assert_eq!(movement, expected, "{text}");
        }
    }

    #[test]
    fn repaired_srt_distinguishes_separated_cues_from_both_dialogue_ambiguities() {
        let source = "1\n00:00:01,000 --> 00:00:02,000\nA\n\nB\n3\n00:00:03,000 --> 00:00:04,000\n00:00:04,000 --> 00:00:05,000\n\n00:00:07,000 --> 00:00:08,000\nC";
        let decoded = crate::text_decoding::decode(source.as_bytes(), None).unwrap();
        let subtitle = TextSubtitle::parse(decoded, SubtitleFormat::SubRip, 24.0).unwrap();
        assert_eq!(
            subtitle.diagnostics,
            [
                SubtitleDiagnostic::NumberedSrtTiming,
                SubtitleDiagnostic::UnnumberedSrtTiming
            ]
        );
        assert_eq!(subtitle.timespans.len(), 2);
        assert_eq!(subtitle.timespans[1].start.msecs(), 7000);

        let clean = "1\n00:00:01,000 --> 00:00:02,000\nA --> B\n\n00:00:07,000 --> 00:00:08,000\nC";
        let decoded = crate::text_decoding::decode(clean.as_bytes(), None).unwrap();
        let subtitle = TextSubtitle::parse(decoded, SubtitleFormat::SubRip, 24.0).unwrap();
        assert!(subtitle.diagnostics.is_empty());
        assert_eq!(subtitle.timespans.len(), 2);
    }

    #[test]
    fn rejects_signed_subfields_and_out_of_range_timestamp_parts() {
        for bad in [
            "00:-01:00,000",
            "00:00:-05,000",
            "00:00:05,-500",
            "--01:00:00,000",
            "00:+01:00,000",
            "00:00:01,+500",
            "+00:00:01,000",
            "00:60:00,000",
            "00:00:60,000",
            "00:00:01,5",
            "00:00:01,50",
            "00:00:01,1234",
        ] {
            assert!(Clock::Srt.parse(bad).is_err(), "{bad} should be rejected");
        }
        assert!(Clock::Idx.parse("00:00:01:5").is_err());
        assert!(Clock::Idx.parse("00:00:01:1234").is_err());
        assert!(Clock::Ass.parse("0:00:01.1234").is_err());
        assert!(Clock::Ass.parse("0:00:01.").is_err());
    }

    #[test]
    fn parses_ass_fractions_and_idx_plus_delay() {
        assert_eq!(Clock::Ass.parse("0:00:01.5").unwrap(), 1500);
        assert_eq!(Clock::Ass.parse("0:00:01.50").unwrap(), 1500);
        assert_eq!(Clock::Ass.parse("0:00:01.500").unwrap(), 1500);
        assert_eq!(Clock::Ass.parse("0:00:01:50").unwrap(), 1500);
        assert_eq!(Clock::Idx.parse("+00:00:01:500").unwrap(), 1500);
        assert_eq!(Clock::Idx.parse("-00:00:01:500").unwrap(), -1500);
        assert_eq!(Clock::Srt.parse("-00:00:01,250").unwrap(), -1250);
    }

    #[test]
    fn parses_ass_headers_and_columns_case_insensitively() {
        let source = "[events]\nformat: layer, start, end, style, text\ndialogue: 0,0:00:01.00,0:00:02.00,Signs,Hi\n";
        let cues = parse_ass(source).unwrap();

        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].times, (1000, 2000));
        assert_eq!(cues[0].style, "Signs");
        assert_eq!(cues[0].text, Some("Hi"));
    }

    #[test]
    fn rounds_microdvd_frame_times_and_ass_centiseconds() {
        assert_eq!(Clock::Frames(24.0).parse("1").unwrap(), 42);
        assert_eq!(Clock::Frames(24.0).parse("-1").unwrap(), -42);

        let render = |clock: Clock, ms: i64| {
            let mut out = String::new();
            clock.render(&mut out, ms);
            out
        };
        assert_eq!(render(Clock::Ass, 1999), "0:00:02.00");
        assert_eq!(render(Clock::Ass, 1994), "0:00:01.99");
        assert_eq!(render(Clock::Ass, 3_599_999), "1:00:00.00");
        assert_eq!(render(Clock::Ass, -4), "0:00:00.00");
        assert_eq!(render(Clock::Ass, -5), "-0:00:00.01");
        assert_eq!(render(Clock::Srt, 1999), "00:00:01,999");
    }

    #[test]
    fn skips_zero_padded_microdvd_fps_header_only_when_frames_match() {
        for header in ["{001}{001}25.000", "{000}{000}23.976"] {
            let input = format!("{header}\n{{25}}{{50}}Hi\n");
            let cues = parse_microdvd(&input, 25.0).unwrap();
            assert_eq!(cues.len(), 1);
            assert_eq!(cues[0].text, Some("Hi"));
        }
        let mismatched = parse_microdvd("{0}{1}25.000\n{25}{50}Hi\n", 25.0).unwrap();
        assert_eq!(mismatched.len(), 2);
    }
}
