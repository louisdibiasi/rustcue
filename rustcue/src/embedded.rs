use std::io::{Read, copy, sink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context;
use rustcue::video_decoder::MediaProbe;
use rustcue::{SubtitleFileHandler, VideoFileHandler, timings_to_alg_timespans};
use serde::Deserialize;

const MAX_AUTOMATIC_TRACKS: usize = 16;
const MAX_PROBE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SUBTITLE_BYTES: u64 = 64 * 1024 * 1024;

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

fn local_media_path(path: &Path) -> anyhow::Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("cannot open '{}'", path.display()))?;
    anyhow::ensure!(path.is_file(), "expected a regular media file: '{}'", path.display());
    Ok(path)
}

fn read_tool_output(tool_name: &str, command: &mut Command, limit: u64) -> anyhow::Result<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = rustcue::spawn_child(command)
        .map_err(|error| rustcue::video_decoder::MissingToolsError::launch(tool_name, command.get_program(), error))?;
    let mut stdout = child.stdout.take().expect("stdout was piped");
    let mut stderr = child.stderr.take().expect("stderr was piped");
    let (data, status, errors) = std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut errors = Vec::new();
            stderr.by_ref().take(64 * 1024).read_to_end(&mut errors)?;
            copy(&mut stderr, &mut sink())?;
            Ok::<_, std::io::Error>(errors)
        });
        let mut data = Vec::new();
        let read = stdout.by_ref().take(limit + 1).read_to_end(&mut data);
        drop(stdout);
        if read.is_err() || data.len() as u64 > limit {
            let _ = child.kill();
        }
        let status = child.wait();
        let errors = reader.join().expect("stderr reader does not panic");
        read?;
        Ok::<_, std::io::Error>((data, status?, errors?))
    })?;
    anyhow::ensure!(
        data.len() as u64 <= limit,
        "{tool_name} output exceeds {} MiB",
        limit / (1024 * 1024)
    );
    anyhow::ensure!(
        status.success(),
        "{tool_name} failed ({status}): {}",
        String::from_utf8_lossy(&errors)
    );
    let diagnostic = String::from_utf8_lossy(&errors);
    anyhow::ensure!(
        diagnostic.trim().is_empty(),
        "{tool_name} reported an error: {diagnostic}"
    );
    Ok(data)
}

/// A media file and what one run of ffprobe reported about it.
pub struct Media {
    path: PathBuf,
    probe: Probe,
    /// For decoding the audio of this file. `None` if the decoder should run ffprobe itself.
    pub audio: Option<MediaProbe>,
}

pub fn probe(path: &Path) -> anyhow::Result<Media> {
    let path = local_media_path(path)?;
    let subtitle_entries = [
        "stream=codec_name",
        "stream_disposition=forced",
        "stream_tags=language,title",
    ];
    let entries = [&MediaProbe::ENTRIES[..], &subtitle_entries].concat().join(":");
    let out = read_tool_output(
        "ffprobe",
        Command::new(tool("ffprobe"))
            .args(["-v", "error", "-show_entries", &entries, "-of", "json"])
            .arg(&path),
        MAX_PROBE_BYTES,
    )?;
    Ok(Media {
        path,
        probe: serde_json::from_slice(&out).context("invalid ffprobe output")?,
        audio: MediaProbe::from_json(&out),
    })
}
fn is_text(stream: &Stream) -> bool {
    stream.codec_type.as_deref() == Some("subtitle")
        && matches!(
            stream.codec_name.as_deref(),
            Some("subrip" | "ass" | "ssa" | "mov_text" | "webvtt")
        )
}
pub fn list(path: &Path, json: bool) -> anyhow::Result<Option<crate::output::Payload>> {
    use crate::output::Payload;
    let metadata = probe(path)?.probe;
    let tracks: Vec<_> = metadata.streams.iter().filter(|s| s.codec_type.as_deref() == Some("subtitle")).map(|s| serde_json::json!({"index":s.index,"codec":s.codec_name,"language":s.tags.language,"title":s.tags.title,"forced":s.disposition.forced != 0,"default":s.disposition.default != 0,"supported":is_text(s)})).collect();
    if json {
        return Ok(Some(Payload::Json(
            serde_json::json!({"schema_version":1,"tracks":tracks}),
        )));
    }
    Ok(Some(Payload::Text(
        tracks.iter().map(|track| format!("{track}\n")).collect(),
    )))
}

fn extract(path: &Path, index: usize) -> anyhow::Result<SubtitleFileHandler> {
    let out = read_tool_output(
        "ffmpeg",
        Command::new(tool("ffmpeg"))
            .args(["-nostdin", "-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(["-map", &format!("0:{index}"), "-f", "srt", "-"]),
        MAX_SUBTITLE_BYTES,
    )
    .with_context(|| format!("cannot extract subtitle stream {index}"))?;
    SubtitleFileHandler::parse_sub_file(Path::new("embedded.srt"), &out, Some(encoding_rs::UTF_8), 30.)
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

pub fn agrees_with_audio(sub: &SubtitleFileHandler, alignment: &VideoFileHandler, audio: &VideoFileHandler) -> bool {
    use rustcue_core::{TimeDelta, TimeSpan, get_timeline_overlap};

    let spans: Vec<_> = sub
        .timespans()
        .iter()
        .zip(sub.lines_to_match())
        .filter_map(|(&span, &usable)| (usable && span.start < span.end).then_some(span))
        .collect();
    if let Some(end) = audio.audio_end()
        && spans.iter().any(|span| (span.end - end).msecs() > 1000)
    {
        return false;
    }
    let mut cues = timings_to_alg_timespans(&spans, 1);
    cues.sort_unstable_by_key(|span| (span.start(), span.end()));
    let speech = timings_to_alg_timespans(alignment.timespans(), 1);
    let voiced = get_timeline_overlap(&speech, &speech).as_i64();
    if voiced < 2000 {
        return false;
    }
    let padding = TimeDelta::from_i64(250);
    let padded: Vec<_> = cues
        .iter()
        .map(|cue| TimeSpan::new(cue.start() - padding, cue.end() + padding))
        .collect();
    let close = [-500, 0, 500].into_iter().any(|shift| {
        let shifted: Vec<_> = padded.iter().map(|&cue| cue + TimeDelta::from_i64(shift)).collect();
        2 * get_timeline_overlap(&speech, &shifted).as_i64() >= voiced
    });
    if !close {
        return false;
    }
    crate::audio_alignment::embedded_timing_matches(&timings_to_alg_timespans(audio.timespans(), 1), &cues)
}

fn automatic_candidate(stream: &Stream) -> bool {
    let title = stream.tags.title.as_deref().unwrap_or("").to_lowercase();
    is_text(stream)
        && stream.disposition.forced == 0
        && !["forced", "signs", "sign only"].iter().any(|s| title.contains(s))
}

/// Whether `choose` will read a subtitle track without being told which one.
pub fn has_automatic_candidate(media: &Media) -> bool {
    media.probe.streams.iter().any(automatic_candidate)
}

pub fn choose(
    Media {
        path, probe: metadata, ..
    }: &Media,
    selected: Option<usize>,
    mut verify: impl FnMut(&SubtitleFileHandler) -> Option<bool>,
) -> anyhow::Result<Option<(SubtitleFileHandler, usize)>> {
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
        return Ok(Some((sub, index)));
    }
    let eligible = candidates.into_iter().filter(|stream| automatic_candidate(stream));
    for stream in eligible.take(MAX_AUTOMATIC_TRACKS) {
        let sub = match extract(path, stream.index) {
            Ok(sub) => sub,
            Err(error) if error.is::<rustcue::video_decoder::MissingToolsError>() => return Err(error),
            Err(error) => {
                logln!(
                    "warn: could not extract embedded subtitle stream {}: {error:#}",
                    stream.index
                );
                continue;
            }
        };
        if reasonable(&sub, duration) {
            match verify(&sub) {
                Some(true) => return Ok(Some((sub, stream.index))),
                Some(false) => (),
                None => break, // No verifiable audio for any of the candidates.
            }
        }
    }
    Ok(None)
}
