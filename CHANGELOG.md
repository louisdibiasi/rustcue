# Changelog

## Unreleased

- Document a controlled accuracy baseline and its limitations; no alignment changes are claimed.
- Reduce the cost of checking embedded subtitles against sampled audio while retaining the existing acceptance rules.

## 0.4.0 (unreleased)

- Use a suitable embedded text subtitle as the default media reference, with an audio check and audio fallback. This changes the existing three-argument video behavior.
- Add `--list-tracks`, `--subtitle-track`, and `--force-audio`; report the selected reference in normal and JSON output. Folder jobs use the same selection rules.
- Document the selection limits and a controlled speed and accuracy comparison.

## 0.3.0

- Fix VobSub `.idx` output able to write negative timestamps: the negative-timing check ran on the corrected absolute times, but the written value also subtracts the file's `delay:` field, so a cue could stay non-negative in absolute time and still be written negative. The written value is now clamped to zero like the corrected times are, unless `--allow-negative-timestamps` is set.
- Add `--max-offset <seconds>`: an alignment that would move any cue by more than this is treated as low confidence. Single-file jobs warn, write nothing and exit with code 3; folder mode skips the file.
- Include frame-rate changes when checking the maximum cue movement.
- Warn when clamping an IDX timestamp after its delay changes the intended timing.
- Warn when the corrected timings leave a gap of the input over reference speech, so a constant fit over a cut in the timeline is flagged as low confidence.

## 0.2.0

- Speed up audio sample processing, framerate guessing and alignment, and process separate videos concurrently in folder mode.
- Add `--timings` to report time spent in processing stages.
- Add versioned JSON results for single-file integrations and a dry run for file and folder jobs.
- Send progress and diagnostics to stderr. Missing FFmpeg/FFprobe now returns exit code 4 for single-file jobs; JSON low-confidence results return 3 without writing.
- Add a core library example and release archive checksums.
- Add Intel and Apple Silicon macOS release builds; these remain unverified until the workflow runs.
- Add a reproducible synthetic speed, memory and cue-error comparison with raw results.
- Accept the legacy alass `--statistics-required-tag` and `-t` options as no-ops.

## 0.1.1

- Fix alignment score selection and split score calculation.
- Improve subtitle parsing, timestamp handling, text preservation and encoding detection.
- Improve folder matching and protect read-only subtitles during backup and replacement.
- Report failing FFmpeg and FFprobe commands, and warn when timing jumps reorder cues.
