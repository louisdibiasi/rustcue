# Changelog

## Unreleased

- Speed up audio sample processing, framerate guessing and alignment, and process separate videos concurrently in folder mode.
- Add `--timings` to report time spent in processing stages.

## 0.2.0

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
