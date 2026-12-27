# Changelog

## 0.2.0

- Add versioned JSON results for single-file integrations and a dry run for file and folder jobs.
- Send progress and diagnostics to stderr. Missing FFmpeg/FFprobe now returns exit code 4 for single-file jobs; JSON low-confidence results return 3 without writing.
- Add a core library example and release archive checksums.

## 0.1.1

- Fix alignment score selection and split score calculation.
- Improve subtitle parsing, timestamp handling, text preservation and encoding detection.
- Improve folder matching and protect read-only subtitles during backup and replacement.
- Report failing FFmpeg and FFprobe commands, and warn when timing jumps reorder cues.
