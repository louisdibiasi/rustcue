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
    pub(crate) timespans: Vec<TimeSpan>,
    pub(crate) matches: Vec<bool>,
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
        let (timespans, matches, edits) = match Self::read_cues(&source.text, format, clock) {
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
            timespans,
            matches,
        })
    }

    fn read_cues(source: &str, format: SubtitleFormat, clock: Clock) -> Result<(Vec<TimeSpan>, Vec<bool>, Vec<Edit>)> {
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
        for (cue, entry) in cues.into_iter().enumerate() {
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
        Ok((timespans, matches, edits))
    }

    pub(crate) fn write(self, corrected: &[TimeSpan]) -> Result<Vec<u8>> {
        let mut replacements = Vec::new();
        for edit in self.edits {
            let timespan = corrected[edit.cue];
            let time = if edit.is_start { timespan.start } else { timespan.end }.msecs();
            if time != edit.time {
                bounded(i128::from(time))?;
                let time = bounded(i128::from(time) - i128::from(edit.delay))?;
                let mut replacement = String::new();
                self.clock.render(&mut replacement, time);
                replacements.push((edit.range, replacement));
            }
        }
        self.source.replace_times(&replacements)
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
    fn parse(self, token: &str) -> Result<i64> {
        if let Self::Frames(fps) = self {
            let frames: i64 = token.parse().context("invalid frame number")?;
            return bounded((frames as f64 * 1000.0 / fps) as i128);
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
        let whole_negative = hours.starts_with('-') && [mins, secs, fraction].iter().all(|part| !part.starts_with('-'));
        let hours = if whole_negative { &hours[1..] } else { hours };
        let number = |s: &str| s.parse::<i64>().map(i128::from).context("invalid timestamp number");
        let fraction_scale = if matches!(self, Self::Ass) { 10 } else { 1 };
        let value = number(hours)? * 3_600_000
            + number(mins)? * 60_000
            + number(secs)? * 1000
            + number(fraction)? * fraction_scale;
        bounded(if whole_negative { -value } else { value })
    }

    fn render(self, output: &mut String, time: i64) {
        use std::fmt::Write;
        if let Self::Frames(fps) = self {
            let frames = (time as f64 * fps / 1000.0).round() as i64;
            write!(output, "{frames}").unwrap();
            return;
        }
        if time < 0 {
            output.push('-');
        }
        let time = time.abs();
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

fn lines(source: &str) -> impl Iterator<Item = &str> {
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
        Some(line)
    })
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
            let mut matching = fields.iter().enumerate().filter(|(_, field)| **field == name);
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
            style: fields.iter().position(|&f| f == "Style"),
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
                in_events = line.trim_end() == "[Events]";
                fields = None;
            } else if in_events {
                if let Some(format) = line.strip_prefix("Format:") {
                    fields = Some(AssFields::parse(format)?);
                } else if let Some(dialogue) = line.strip_prefix("Dialogue:") {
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
        let is_fps_header = first
            && matches!((start, end), ("1", "1") | ("0", "0"))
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
