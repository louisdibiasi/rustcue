use std::path::Path;
use std::process::Command;

use anyhow::{Context, bail};
use rustcue::{InputFileHandler, SubtitleFileHandler};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Probe {
    #[serde(default)]
    pub streams: Vec<Stream>,
    pub format: Option<Format>,
}
#[derive(Debug, Deserialize)]
pub struct Format {
    pub duration: Option<String>,
}
#[derive(Debug, Deserialize)]
pub struct Stream {
    pub index: usize,
    pub codec_type: Option<String>,
    pub codec_name: Option<String>,
    pub channels: Option<usize>,
    #[serde(default)]
    pub disposition: Disposition,
    #[serde(default)]
    pub tags: Tags,
}
#[derive(Debug, Default, Deserialize)]
pub struct Disposition {
    #[serde(default)]
    pub forced: u8,
    #[serde(default)]
    pub default: u8,
}
#[derive(Debug, Default, Deserialize)]
pub struct Tags {
    pub language: Option<String>,
    pub title: Option<String>,
}

fn tool(name: &str) -> std::ffi::OsString {
    let upper = name.to_uppercase();
    std::env::var_os(format!("RUSTCUE_{upper}_PATH"))
        .or_else(|| std::env::var_os(format!("ALASS_{upper}_PATH")))
        .unwrap_or_else(|| name.into())
}

pub fn probe(path: &Path) -> anyhow::Result<Probe> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
        .arg(path)
        .output()
        .context("could not start ffprobe")?;
    anyhow::ensure!(
        out.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).context("invalid ffprobe output")
}
fn is_text(stream: &Stream) -> bool {
    stream.codec_type.as_deref() == Some("subtitle")
        && matches!(
            stream.codec_name.as_deref(),
            Some("subrip" | "ass" | "ssa" | "mov_text" | "webvtt")
        )
}
pub fn list(path: &Path, json: bool) -> anyhow::Result<Option<serde_json::Value>> {
    let metadata = probe(path)?;
    let tracks: Vec<_> = metadata.streams.iter().filter(|s| s.codec_type.as_deref() == Some("subtitle")).map(|s| serde_json::json!({"index":s.index,"codec":s.codec_name,"language":s.tags.language,"title":s.tags.title,"forced":s.disposition.forced != 0,"default":s.disposition.default != 0,"supported":is_text(s)})).collect();
    if json {
        return Ok(Some(serde_json::json!({"schema_version":1,"tracks":tracks})));
    }
    for s in &tracks {
        println!("{}", s);
    }
    Ok(None)
}

fn extract(path: &Path, index: usize) -> anyhow::Result<SubtitleFileHandler> {
    let out = Command::new(tool("ffmpeg"))
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", &format!("0:{index}"), "-f", "srt", "-"])
        .output()
        .context("could not start ffmpeg")?;
    anyhow::ensure!(
        out.status.success(),
        "cannot extract subtitle stream {index}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    anyhow::ensure!(out.stdout.len() <= 64 * 1024 * 1024, "embedded subtitle exceeds 64 MiB");
    SubtitleFileHandler::parse_sub_file(Path::new("embedded.srt"), &out.stdout, Some(encoding_rs::UTF_8), 30.)
        .map_err(Into::into)
}

fn reasonable(sub: &SubtitleFileHandler, duration: f64) -> bool {
    let spans: Vec<_> = sub
        .timespans()
        .iter()
        .zip(sub.lines_to_match())
        .filter(|(s, usable)| **usable && s.end > s.start)
        .map(|(s, _)| s)
        .collect();
    if spans.len() < 10 || duration <= 0. {
        return false;
    }
    let first = spans.iter().map(|s| s.start.msecs()).min().unwrap();
    let last = spans.iter().map(|s| s.end.msecs()).max().unwrap();
    (last - first) as f64 >= duration * 1000. * 0.5 && first >= -1000 && last as f64 <= duration * 1000. + 5000.
}

// Merge expanded cue intervals once; containment is equivalent to checking every
// cue, including overlapping and out-of-order cues.
fn cue_intervals(sub: &SubtitleFileHandler) -> Vec<(i64, i64)> {
    let mut intervals: Vec<_> = sub.timespans().iter().zip(sub.lines_to_match())
        .filter(|(_, usable)| **usable)
        .map(|(span, _)| (span.start.msecs() - 250, span.end.msecs() + 250))
        .filter(|(start, end)| start <= end)
        .collect();
    intervals.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (start, end) in intervals {
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn contains_time(intervals: &[(i64, i64)], time: i64) -> bool {
    let index = intervals.partition_point(|(start, _)| *start <= time);
    index > 0 && time <= intervals[index - 1].1
}

// Check short windows distributed through the media, so a badly shifted track can be
// rejected without decoding the entire audio. Ambiguous samples fall back to audio.
fn agrees_with_audio(path: &Path, sub: &SubtitleFileHandler, metadata: &Probe, duration: f64) -> anyhow::Result<bool> {
    use webrtc_vad::{SampleRate, Vad, VadMode};
    let audio = metadata
        .streams
        .iter()
        .filter(|s| s.codec_type.as_deref() == Some("audio"))
        .min_by_key(|s| s.channels.unwrap_or(usize::MAX))
        .context("no audio stream for validation")?;
    let mut voiced = 0usize;
    let mut scores = [0usize; 17];
    let intervals = cue_intervals(sub);
    for fraction in [0.15, 0.5, 0.85] {
        let start = (duration * fraction - 10.).max(0.);
        let out = Command::new(tool("ffmpeg"))
            .args(["-nostdin", "-v", "error", "-ss", &format!("{start:.3}"), "-i"])
            .arg(path)
            .args([
                "-map",
                &format!("0:{}", audio.index),
                "-t",
                "20",
                "-ac",
                "1",
                "-ar",
                "8000",
                "-f",
                "s16le",
                "-",
            ])
            .output()
            .context("cannot sample audio")?;
        anyhow::ensure!(out.status.success(), "audio sample failed");
        let mut vad = Vad::new_with_rate_and_mode(SampleRate::Rate8kHz, VadMode::Quality);
        for (i, frame) in out.stdout.as_chunks::<160>().0.iter().enumerate() {
            let samples: Vec<i16> = frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|v| i16::from_le_bytes([v[0], v[1]]))
                .collect();
            if vad.is_voice_segment(&samples).unwrap_or(false) {
                voiced += 1;
                let t = (start * 1000.) as i64 + i as i64 * 10;
                for (index, score) in scores.iter_mut().enumerate() {
                    let offset = (index as i64 - 8) * 500;
                    if contains_time(&intervals, t - offset) {
                        *score += 1;
                    }
                }
            }
        }
    }
    let near = *scores[7..=9].iter().max().unwrap();
    let far = scores[..5].iter().chain(&scores[12..]).copied().max().unwrap();
    Ok(voiced >= 200 && near * 2 >= voiced && near * 10 >= far * 9)
}

pub fn choose(path: &Path, selected: Option<usize>) -> anyhow::Result<Option<(InputFileHandler, usize)>> {
    let metadata = probe(path)?;
    let duration = metadata
        .format
        .as_ref()
        .and_then(|f| f.duration.as_ref())
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite())
        .unwrap_or(0.);
    let mut candidates: Vec<_> = metadata.streams.iter().filter(|s| is_text(s)).collect();
    candidates.sort_by_key(|s| (s.disposition.default == 0, s.index));
    if let Some(index) = selected {
        let stream = candidates
            .iter()
            .find(|s| s.index == index)
            .context("selected stream is missing or is not a supported text subtitle")?;
        let sub = extract(path, stream.index)?;
        anyhow::ensure!(
            sub.timespans().iter().any(|s| s.start < s.end),
            "selected subtitle track has no usable cues"
        );
        return Ok(Some((InputFileHandler::Subtitle(Box::new(sub)), index)));
    }
    for stream in candidates {
        let title = stream.tags.title.as_deref().unwrap_or("").to_lowercase();
        if stream.disposition.forced != 0 || ["forced", "signs", "sign only"].iter().any(|s| title.contains(s)) {
            continue;
        }
        let Ok(sub) = extract(path, stream.index) else {
            continue;
        };
        if reasonable(&sub, duration) && agrees_with_audio(path, &sub, &metadata, duration).unwrap_or(false) {
            return Ok(Some((InputFileHandler::Subtitle(Box::new(sub)), stream.index)));
        }
    }
    if selected.is_some() {
        bail!("selected track could not be used");
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_lookup_matches_cue_scan_for_overlaps_and_shifts() {
        let input = b"1\n00:00:05,000 --> 00:00:07,000\nOne\n\n2\n00:00:01,000 --> 00:00:03,000\nTwo\n\n3\n00:00:02,500 --> 00:00:05,100\nThree\n\n4\n00:00:10,000 --> 00:00:11,000\nFour\n\n";
        let sub = SubtitleFileHandler::parse_sub_file(Path::new("test.srt"), input, Some(encoding_rs::UTF_8), 30.).unwrap();
        let intervals = cue_intervals(&sub);
        for time in -5000..16000 {
            for offset in (-4000..=4000).step_by(500) {
                let expected = sub.timespans().iter().zip(sub.lines_to_match()).any(|(s, yes)| {
                    *yes && time >= s.start.msecs() + offset - 250 && time <= s.end.msecs() + offset + 250
                });
                assert_eq!(contains_time(&intervals, time - offset), expected, "time={time}, offset={offset}");
            }
        }
    }
}
