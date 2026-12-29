# Integrations

rustcue accepts a reference, an input subtitle and an output path as separate arguments. Audio/video references need FFmpeg and FFprobe; subtitle references do not. Paths and tools must be accessible to the calling process.

These commands were exercised with the repository's `test_data/rename-baseline` fixtures from the workspace root:

```text
rustcue test_data/rename-baseline/reference.srt test_data/rename-baseline/offset.srt output.srt --json --dry-run --no-split -g
```

Use `--dry-run` to calculate without writing. It also works with `--folder`, reporting files that would change without creating backups. Preview cannot guarantee later writes will succeed. `--json` supports single-file jobs, batch jobs and `--list-tracks`. It is unavailable with `--folder` and the `_` extraction mode. Progress goes to stderr. With `--json`, stdout contains one JSON object, except when you ask for help or the version. A process killed or failing before startup may produce no JSON.

## JSON schema 1

`schema_version` is the integer 1. A successful calculation has `reference` (a descriptive string: subtitle file, audio, audio stream number, or embedded subtitle stream number) and `status` `done` or `low_confidence`, `dry_run`, `written`, `output_path`, `backup_path` (always null for single-file jobs), `fps_scale`, `offsets_ms`, `split_count`, `confidence` (`low` or `not_flagged`), and `warnings` (strings). Offsets are the algorithm's per-cue offsets in input cue order, in milliseconds, applied after FPS scaling and before any zero clamping. `split_count` counts changes between successive cue offsets. A non-flagged result is not a guarantee of accuracy. Paths are converted to Unicode with replacement for invalid sequences.

Single-file jobs refuse to write low-confidence alignments for every reference type. `--allow-low-confidence` permits a write, including when `--max-offset` is exceeded; JSON retains `low_confidence` and the warning, and a dry run never writes. Folder jobs skip low-confidence results. A single-file write can replace an existing output without a backup. Folder mode backs up each changed subtitle. Every timing jump is reported on stderr and in JSON warnings; it does not itself block a write. Recoverable decode errors are reported on stderr. Warnings also describe low confidence, guessed encoding, negative timing and IDX restrictions.

A handled error contains `schema_version`, `status: "error"`, `exit_code`, and `error`. Code 0 means completed, 1 means an input, processing or write failure, 2 means a command-line syntax error, and 3 means a low-confidence single-file result was refused. Code 4 means a required FFmpeg or FFprobe executable could not run for a single-file media reference or `--list-tracks`. Folder jobs return 1 for failures, including missing tools, and 0 for skipped low-confidence files. Human progress goes to stderr. Clap help and version exit 0. Check the process code even if JSON cannot be parsed.

`--max-offset` measures the movement of each timestamp that would be saved. It includes FPS scaling, zero clamping, format rounding and IDX delay. The `offsets_ms` field still describes the fitted alignment. SRT warnings label the input or selected reference when timing-shaped dialogue may contain missing cues.

If stdout cannot deliver a required result, rustcue exits 1. A file write may already have completed. In that case rustcue reports the completed write on stderr when available. A closed stderr pipe leaves the operation's result intact.

On Windows, replacement preserves the destination's owner, group, DACL, supported DOS flags and named data streams. Folder mode also keeps the original file as its backup. Rustcue refuses replacement if it cannot preserve required metadata or encounters unsupported file attributes such as encryption. Windows rename sets Archive, so rustcue also refuses to replace an existing file whose Archive flag is cleared. SACL auditing and hardlink identity are outside the preservation contract. Rustcue checks destination identity before replacing it. A concurrent program can still change the destination name between that check and the single-file rename, especially on filesystems that require closing the destination handle first.

## Batch jobs

```text
rustcue REF --out-dir DIR INPUT [INPUT...] [options]
rustcue REF --batch --out-dir DIR INPUT [INPUT...]
rustcue REF --single --out-dir DIR INPUT
rustcue REF --single INPUT OUTPUT
rustcue --batch --manifest jobs.json [options]
```

`--out-dir` uses each input's basename and extension. Create the destination directory before running the command. One input selects the single-file schema, and two or more inputs select the batch schema. `--batch` forces batch even for one input. `--single` requires one input and accepts the three-positional form. Quote paths containing spaces and put `--` before input names starting with a hyphen. On Windows, rustcue expands `*` and `?` in the last part of an input path and sorts the matches by name. Other shells expand wildcards themselves.

A UTF-8 manifest has `schema_version: 1` and a nonempty ordered `jobs` array. Relative paths are resolved from the manifest's directory. Options such as `--max-offset`, `--subtitle-track`, and `--dry-run` apply to every job.

```json
{
  "schema_version": 1,
  "jobs": [
    {"reference": "episode-1.mkv", "input": "episode-1.en.srt", "output": "fixed/episode-1.en.srt"},
    {"reference": "episode-2.mkv", "input": "episode-2.en.srt", "output": "fixed/episode-2.en.srt"}
  ]
}
```

Outputs must be new with `--out-dir` or `--manifest`. Duplicate destinations and destinations that alias an input or reference invalidate the plan before any alignment or write. Existing destinations and per-file I/O errors fail those jobs. rustcue publishes each successful output without replacing any file that appears at its destination during the run. Batch prepares a shared reference once. When every reference is a subtitle file, up to eight jobs run at the same time (at most half of the CPU threads); batches with a media reference run one job at a time. Diagnostics are grouped by reference and appear as soon as every earlier job is done. The final per-file results follow input or manifest order. Batch and output-directory modes are incompatible with `--folder`, `--list-tracks`, and reference extraction.

Batch JSON has `schema_version: 1`, `status: "batch"`, `dry_run`, `written` (true if any file was written), `exit_code`, `summary`, and `files`. The summary counts `total`, `written`, `dry_run`, `needs_review`, and `error`. Each file has a zero-based `index`, `reference_path`, `input_path`, `output_path`, `status`, `exit_code`, `written`, and `warnings`. Completed calculations include the single-file correction fields. Runtime failures include `error`. A low-confidence override keeps the low confidence and warnings. A dry run keeps the per-file refusal codes and writes no files.

The batch exit code is 0 if every job completed. For mixed results it uses precedence 4 (missing FFmpeg or FFprobe), 1 (runtime failure), then 3 (low-confidence refusal). The CLI returns 2 for invalid syntax or plans and uses the standard error object with `--json`. A stdout delivery failure returns 1, even when files were written.

## Calling from a media server

Bazarr documents separate `{{episode}}` and `{{subtitles}}` arguments and captures command output. ffsubsync documents separate paths, stderr diagnostics, and process-style results. This informed the CLI contract, but **Bazarr itself has not been tested with rustcue**. Run it where the service can access the binary, media, subtitle and FFmpeg; validate paths and backup policy before integrating. Sources: [Bazarr settings](https://wiki.bazarr.media/Additional-Configuration/Settings/Subtitles/), [ffsubsync CLI](https://subsync.readthedocs.io/en/latest/cli.html), [ffsubsync library](https://ffsubsync.readthedocs.io/en/latest/library.html).

### alass callers

The following source snapshots were inspected: [AutoSubSync](https://github.com/denizsafak/AutoSubSync/tree/5d973a6), [SubSyncr](https://github.com/jessielw/SubSyncr/tree/500983d), [subsyncarr](https://github.com/johnpc/subsyncarr/tree/1aaf3bf), [arrsubsync](https://github.com/sitolam/arrsubsync/tree/41e3f77) and [Bazarr+](https://github.com/LavX/bazarr/tree/f753c3e). All invoke three positional paths. Bazarr+ may add `-g`; subsyncarr uses no options. arrsubsync adds `--no-split` or `--split-penalty`, `--speed-optimization`, and sometimes `--encoding-inc`. SubSyncr adds encodings, a penalty or `--no-split`, and optional `--disable-fps-guessing`, `--speed-optimization 0`, `--interval`, and `--allow-negative-timestamps`. AutoSubSync adds encodings and configurable penalty, interval and speed options; its extra arguments are user-defined. Representative subtitle-reference calls are covered by the CLI test `alass_callers_options_and_shift_report_work`; these applications themselves have not been run against rustcue.

The callers treat nonzero exit as failure; rustcue's code 4 for missing FFmpeg is different from alass but is still nonzero. rustcue respects the alass FFmpeg environment variables unless the corresponding `RUSTCUE_` variable overrides them. Progress and shift reports go to stderr rather than alass's stdout. These callers capture or merge stderr, but other scripts that parse stdout will break. arrsubsync uses shift text to decide whether to replace a subtitle, and SubSyncr parses shift and FPS text; their parsers need direct end-to-end validation. In particular, SubSyncr's numeric FPS regex reads only the first number of a ratio such as `25/24`; alass itself also prints that form. Do not rely on the reported FPS value in that case.

## Rust library

The workspace example `cargo run --locked --offline -p rustcue-core --example offset` uses `align_nosplit` on millisecond spans and prints a -2000 ms offset. See `rustcue-core/examples/offset.rs`. Core only aligns timing spans: callers supply parsed data and handle encoding, confidence, output and media decoding themselves. The API has not been independently reviewed for stability and its name/ownership on crates.io has not been verified; it is not ready to publish without those checks. Nothing was published.
