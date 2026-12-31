# Changelog

## Unreleased

- Audio references: place the cues around a cut better, refuse a fit if both speech detectors together prefer another cut or if it jumps every few cues, and name both possible places of an uncertain cue in a warning. Output can differ from 0.6.0 for audio references with timing jumps. See [the measurements](docs/accuracy.md).
- Run up to four batch jobs at once when they use different audio or video references. When stderr is redirected, decode the audio while the embedded subtitles are read. Results, messages and their order stay the same.
- Add a Linux ARM64 release build.
- Add `RUSTCUE_ALASS_PROGRESS=1` for alass-style progress lines on redirected stderr.
- Refuse batch outputs that alias another job's file, that end in a path separator, or that would be read through a name assigned during the run. A manifest is limited to 4 MiB and a batch to 10,000 jobs.
- Fix `?` wildcards skipping some non-ASCII names, and shared-reference errors naming another job's path.
- A terminal batch with several media references shows one overall progress bar instead of one per file.
- On Windows, Ctrl+C now removes staging files.
- On Windows, Ctrl+C no longer leaves an FFmpeg process behind that was just being started.

## 0.6.0

- Add batch mode: several subtitle files in one launch with `--out-dir`, or separate reference and subtitle pairs with `--manifest`. A shared reference is read once, outputs are never overwritten and one failure does not stop the others. `--batch` and `--single` choose the mode explicitly.
- Run batch and folder jobs in parallel, with results and logs in job order.
- Make alignment faster: long subtitle files use several threads, and release binaries are built with profile-guided optimisation.
- Inspect each media file once instead of twice when checking embedded subtitles.
- Expand wildcards in input names on Windows.
- On Linux and macOS, new output files follow the umask instead of being readable only by their owner.

## 0.5.2

- Preserve Windows owner, group, DACL, DOS flags and named data streams when replacing an existing subtitle. Refuse the replacement if the required metadata cannot be preserved.
- On Windows, a subtitle owned by another account is not overwritten when its owner cannot be preserved; write to a new output file instead. A rewritten file has its Archive attribute set, and does not keep a OneDrive pin or its own compression setting.
- Apply `--max-offset` to the timestamps that would actually be saved, including zero clamping, FPS scaling and format rounding.
- Preserve mixed line endings when repairing SRT separators. Report potentially missing cues in SRT dialogue on stderr and in JSON warnings.
- Exit with code 1 when a required stdout result cannot be delivered. A closed stderr pipe leaves the job's result and exit code intact.
- Require an audio or video reference for `--force-audio`. Automatic audio selection prefers main tracks, then the default flag, then fewer channels and the lowest stream index.
- Cap npm release archive downloads and local mirrors at 64 MiB. Verify SHA-256 with streaming reads and clean up partial downloads.

## 0.5.1

- Fix a missing blank line in an SRT file leaving the next cue at its old time without a warning.
- Fix folder mode being able to replace a file another program created at the backup name.
- Fix overlapping cues being reported as a gap and refused.
- Keep milliseconds when retiming ASS timestamps that have them.
- Limit how much FFprobe output is read.
- Exit with code 2, not 1, for an invalid option value.
- `rustcue-core`: reject time ranges too large to align instead of returning a wrong result. Add `try_align_nosplit`; `align` and `align_nosplit` panic on such a range.

## 0.5.0

- Add `--recursive` to folder mode. Videos and subtitles are paired within each folder, and links to folders are not followed.
- Fix subtitle-to-subtitle alignment being refused, or written with a wrong review, when lines such as sound descriptions were left out of matching.
- Fix the check for gaps over reference speech on cues that are out of time order and on overlapping reference cues.
- Stop FFmpeg when reading its audio fails.
- Add an npm wrapper that verifies the downloaded binary against digests shipped in the package, and complete the Scoop and WinGet manifests. Nothing is published yet.
- Set the crate license identifier to `GPL-3.0-or-later`, as the source headers already state.
- Split the single-file sync code into modules and remove unused code.

## 0.4.0

- Try embedded text subtitles for media references, check their timing against audio and fall back to audio when needed. Use `--force-audio` to request audio directly.
- Add `--list-tracks` and `--subtitle-track`. Report the selected reference in normal and JSON output. Folder jobs use the same reference selection rules.
- Refine the cue boundary around timing jumps and check proposed audio alignments against a second speech detector. Low-confidence results exit with code 3 before writing in single-file mode, for every reference type, and are skipped in folder mode. 0.3.0 wrote them in plain mode.
- Add `--allow-low-confidence` to write a flagged single-file result anyway, including one exceeding `--max-offset`. Dry runs still do not write.
- JSON results add a `reference` field, and `--list-tracks` emits a track listing when used with `--json`.
- Run both speech detectors during the same audio decode and share the detected spans across subtitles for the same media file in folder mode.
- Refuse audio when FFmpeg reports that the file ended early; warn on other decoding errors and on audio shorter than its reported duration. Report each timing jump for inspection. Fix track listing for media filenames that start with a dash and report missing FFmpeg or FFprobe consistently for track commands.
- Add a reproducible accuracy corpus built from public-domain narration and document its results and limits.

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
