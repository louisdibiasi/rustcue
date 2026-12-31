# rustcue

rustcue adjusts subtitle timing to match a video, audio, or another subtitle file.

[![Release](https://img.shields.io/github/v/release/louisdibiasi/rustcue)](https://github.com/louisdibiasi/rustcue/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

## Install

On Windows, with [Scoop](https://scoop.sh):

```powershell
scoop bucket add louisdibiasi https://github.com/louisdibiasi/scoop-bucket
scoop install louisdibiasi/rustcue
```

On macOS or Linux (x86_64), with [Homebrew](https://brew.sh):

```sh
brew install louisdibiasi/tap/rustcue
```

With Rust and a C compiler, from crates.io:

```sh
cargo install rustcue --locked
```

Or download a build from [Releases](https://github.com/louisdibiasi/rustcue/releases). To build from a checkout:

```sh
cargo build --release --locked -p rustcue
```

The executable is in `target/release`. Put it on your PATH to use the commands below. Install [FFmpeg and FFprobe](https://ffmpeg.org/download.html) for video and audio references.

## Use

```sh
rustcue movie.mkv movie.srt movie.fixed.srt
rustcue english.srt german.srt german.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output file. An existing output file can be replaced. For a video reference, rustcue checks embedded text tracks against audio and uses audio if none passes. Add `--force-audio` to use audio directly with an audio or video reference. Automatic audio selection prefers main tracks over tracks marked as commentary or audio description, then prefers default tracks, fewer channels and lower stream indexes. Use `--index` to select an absolute audio stream index.

Low-confidence results exit with code 3 without writing a file. The `--max-offset` limit applies to the timestamps that would be saved, including zero clamping and format rounding. Use `--allow-low-confidence` to override the refusal. The warning remains, and `--dry-run` still writes nothing. In folder mode low-confidence results are skipped. Timing jumps and timing-shaped SRT dialogue are reported so you can check nearby cues. Recoverable audio decoding errors also produce a warning.

```sh
rustcue --list-tracks movie.mkv
rustcue movie.mkv movie.srt movie.fixed.srt --subtitle-track 2
```

Use an absolute stream index from `--list-tracks` with `--subtitle-track`. See [embedded references](docs/embedded.md) for the selection rules and limits.

To sync several subtitles against the same reference, create the output directory first. To use a manifest, create `jobs.json` using the [manifest example](docs/integrations.md#batch-jobs).

```sh
rustcue movie.mkv --out-dir fixed movie.en.srt movie.fr.srt --dry-run --json
rustcue movie.mkv --out-dir fixed movie.en.srt movie.fr.srt
rustcue --batch --manifest jobs.json --json
```

Each subtitle keeps its filename in `fixed`. Two or more inputs select batch mode automatically. Use `--batch` to get batch results for one input, or `--single` to require one input. A manifest lets you mix references and name each output. Batch jobs continue after individual failures and publish only to new destinations. See [manifest syntax and batch results](docs/integrations.md#batch-jobs).

Preview a folder, then run it to apply the changes.

```sh
rustcue --folder "Season 1" --dry-run
rustcue --folder "Season 1"
rustcue --folder "Shows" --recursive --dry-run
```

Folder mode keeps backups and skips uncertain matches. It scans only the named folder unless you add `--recursive`, which also works through its subfolders, pairing files within each one. Run `rustcue --help` for options.

## Speed

![Median time to align 30-minute generated inputs. Subtitle reference: rustcue 0.048 s, alass 0.150 s, ffsubsync 0.622 s. Audio reference: rustcue 0.268 s, alass 0.619 s, ffsubsync 1.792 s.](docs/speed.svg)

Measured on one Windows 11 PC with generated subtitles and tones, not real films. On 2-minute inputs: subtitle reference rustcue 0.044 s and alass 0.043 s, audio reference 0.137 s and 0.152 s. See the [speed details](docs/speed.md).

![100 generated subtitle files, one launch each: rustcue 3.7 s, alass 3.8 s, suba 32 s, ffsubsync 46 s, lapse 71 s.](docs/bulk-time.svg)

![Files correct within 0.5 s out of 100: rustcue 100, alass 100, lapse 100, ffsubsync 75, suba 75.](docs/bulk-accuracy.svg)

Launched once per file, rustcue and alass take about the same time. rustcue, alass and lapse got all 100 generated subtitle-reference pairs correct. Three separate rustcue batch runs took 0.123–0.324 s and produced the same subtitles byte for byte. See the [bulk test](docs/bulk.md).

## Limits

*Check the result before deleting a backup. rustcue can refuse an uncertain match, and a bad match can still pass its checks without a warning. The [accuracy tests](docs/accuracy.md) use video files built from book narration; real films and TV are untested.*

See [formats and folder behavior](docs/formats.md) and [integrations](docs/integrations.md).

## Contributing

See the [contribution guide](https://github.com/louisdibiasi/rustcue/blob/master/CONTRIBUTING.md). rustcue is a GPL-3.0-or-later fork of [kaegi/alass](https://github.com/kaegi/alass). See [LICENSE](LICENSE).
