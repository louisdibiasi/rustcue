# Integrations

rustcue accepts a reference, an input subtitle and an output path as separate arguments. Audio/video references need FFmpeg and FFprobe; subtitle references do not. Paths and tools must be accessible to the calling process.

These commands were exercised with the repository's `test_data/rename-baseline` fixtures from the workspace root:

```text
rustcue test_data/rename-baseline/reference.srt test_data/rename-baseline/offset.srt output.srt --json --dry-run --no-split -g
```

Use `--dry-run` to calculate without writing. It also works with `--folder`, reporting files that would change without creating backups. Preview cannot guarantee later writes will succeed. `--json` supports single-file jobs and `--list-tracks` only, and cannot be combined with `--folder` or the `_` debug extraction mode. Normal operation and progress go to stderr; stdout contains one JSON object with `--json` (help and version are exceptions). A process killed or failing before startup may produce no JSON.

## JSON schema 1

`schema_version` is the integer 1. A successful calculation has `reference` (a descriptive string: subtitle file, audio, audio stream number, or embedded subtitle stream number) and `status` `done` or `low_confidence`, `dry_run`, `written`, `output_path`, `backup_path` (always null for single-file jobs), `fps_scale`, `offsets_ms`, `split_count`, `confidence` (`low` or `not_flagged`), and `warnings` (strings). Offsets are the algorithm's per-cue offsets in input cue order, in milliseconds, applied after FPS scaling and before any zero clamping. `split_count` counts changes between successive cue offsets. A non-flagged result is not a guarantee of accuracy. Paths are converted to Unicode with replacement for invalid sequences.

Single-file jobs refuse to write low-confidence alignments for every reference type. `--allow-low-confidence` permits a write, including when `--max-offset` is exceeded; JSON retains `low_confidence` and the warning, and a dry run never writes. Folder jobs skip low-confidence results. A single-file write can replace an existing output without a backup. Folder mode backs up each changed subtitle. Every timing jump is reported on stderr and in JSON warnings; it does not itself block a write. Recoverable decode errors are reported on stderr. Warnings also describe low confidence, guessed encoding, negative timing and IDX restrictions.

A handled error contains `schema_version`, `status: "error"`, `exit_code`, and `error`. Code 0 means completed, 1 means an input, processing or write failure, 2 means a command-line syntax error, and 3 means a low-confidence single-file result was refused. Code 4 means a required FFmpeg or FFprobe executable could not run for a single-file media reference or `--list-tracks`. Folder jobs return 1 for failures, including missing tools, and 0 for skipped low-confidence files. Human progress goes to stderr. Clap help and version exit 0. Check the process code even if JSON cannot be parsed.

`--max-offset` measures the movement of each timestamp that would be saved. It includes FPS scaling, zero clamping, format rounding and IDX delay. The `offsets_ms` field still describes the fitted alignment. SRT warnings label the input or selected reference when timing-shaped dialogue may contain missing cues.

If stdout cannot deliver a required result, rustcue exits 1. A file write may already have completed. In that case rustcue reports the completed write on stderr when available. A closed stderr pipe leaves the operation's result intact.

On Windows, replacement preserves the destination's owner, group, DACL, supported DOS flags and named data streams. Folder mode also keeps the original file as its backup. Rustcue refuses replacement if it cannot preserve required metadata or encounters unsupported file attributes such as encryption. Windows rename sets Archive, so rustcue also refuses to replace an existing file whose Archive flag is cleared. SACL auditing and hardlink identity are outside the preservation contract. Rustcue checks destination identity before replacing it. A concurrent program can still change the destination name between that check and the single-file rename, especially on filesystems that require closing the destination handle first.

## Calling from a media server

Bazarr documents separate `{{episode}}` and `{{subtitles}}` arguments and captures command output. ffsubsync documents separate paths, stderr diagnostics, and process-style results. This informed the CLI contract, but **Bazarr itself has not been tested with rustcue**. Run it where the service can access the binary, media, subtitle and FFmpeg; validate paths and backup policy before integrating. Sources: [Bazarr settings](https://wiki.bazarr.media/Additional-Configuration/Settings/Subtitles/), [ffsubsync CLI](https://subsync.readthedocs.io/en/latest/cli.html), [ffsubsync library](https://ffsubsync.readthedocs.io/en/latest/library.html).

### alass callers

The following source snapshots were inspected: [AutoSubSync](https://github.com/denizsafak/AutoSubSync/tree/5d973a6), [SubSyncr](https://github.com/jessielw/SubSyncr/tree/500983d), [subsyncarr](https://github.com/johnpc/subsyncarr/tree/1aaf3bf), [arrsubsync](https://github.com/sitolam/arrsubsync/tree/41e3f77) and [Bazarr+](https://github.com/LavX/bazarr/tree/f753c3e). All invoke three positional paths. Bazarr+ may add `-g`; subsyncarr uses no options. arrsubsync adds `--no-split` or `--split-penalty`, `--speed-optimization`, and sometimes `--encoding-inc`. SubSyncr adds encodings, a penalty or `--no-split`, and optional `--disable-fps-guessing`, `--speed-optimization 0`, `--interval`, and `--allow-negative-timestamps`. AutoSubSync adds encodings and configurable penalty, interval and speed options; its extra arguments are user-defined. Representative subtitle-reference calls are covered by the CLI test `alass_callers_options_and_shift_report_work`; these applications themselves have not been run against rustcue.

The callers treat nonzero exit as failure; rustcue's code 4 for missing FFmpeg is different from alass but is still nonzero. rustcue respects the alass FFmpeg environment variables unless the corresponding `RUSTCUE_` variable overrides them. Progress and shift reports go to stderr rather than alass's stdout. These callers capture or merge stderr, but other scripts that parse stdout will break. arrsubsync uses shift text to decide whether to replace a subtitle, and SubSyncr parses shift and FPS text; their parsers need direct end-to-end validation. In particular, SubSyncr's numeric FPS regex reads only the first number of a ratio such as `25/24`; alass itself also prints that form. Do not rely on the reported FPS value in that case.

## Rust library

The workspace example `cargo run --locked --offline -p rustcue-core --example offset` uses `align_nosplit` on millisecond spans and prints a -2000 ms offset. See `rustcue-core/examples/offset.rs`. Core only aligns timing spans: callers supply parsed data and handle encoding, confidence, output and media decoding themselves. The API has not been independently reviewed for stability and its name/ownership on crates.io has not been verified; it is not ready to publish without those checks. Nothing was published.
