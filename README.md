# rustcue

rustcue adjusts subtitle timing to match a video, audio, or another subtitle file.

[![Release](https://img.shields.io/github/v/release/louisdibiasi/rustcue)](https://github.com/louisdibiasi/rustcue/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)

## Install

Download a build from [Releases](https://github.com/louisdibiasi/rustcue/releases). To build from source, use Rust and a C compiler.

```sh
cargo build --release --locked -p rustcue
```

The executable is in `target/release`. Put it on your PATH to use the commands below. Install [FFmpeg and FFprobe](https://ffmpeg.org/download.html) for video and audio references.

## Use

```sh
rustcue movie.mkv movie.srt movie.fixed.srt
rustcue english.srt german.srt german.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output file. An existing output file can be replaced. For a video reference, rustcue checks embedded text tracks against audio and uses audio if none passes. Add `--force-audio` to use audio directly.

Low-confidence results exit with code 3 without writing a file. Use `--allow-low-confidence` to write the result anyway; this also overrides `--max-offset`. The warning remains, and `--dry-run` still writes nothing. In folder mode low-confidence results are skipped. Timing jumps are reported with their positions so you can check nearby cues. Recoverable audio decoding errors also produce a warning.

```sh
rustcue --list-tracks movie.mkv
rustcue movie.mkv movie.srt movie.fixed.srt --subtitle-track 2
```

Use an absolute stream index from `--list-tracks` with `--subtitle-track`. See [embedded references](docs/embedded.md) for the selection rules and limits.

Preview a folder, then run it to apply the changes.

```sh
rustcue --folder "Season 1" --dry-run
rustcue --folder "Season 1"
```

Folder mode keeps backups, skips uncertain matches and scans only the named folder. Run `rustcue --help` for options.

## Limits

Check the result before deleting a backup. Rustcue can refuse an uncertain audio match, and a bad match can still pass its checks. The [accuracy tests](docs/accuracy.md) use video files built from book narration. Real films and TV are untested in that benchmark.

See [formats and folder behavior](docs/formats.md), [integrations](docs/integrations.md) and [earlier speed benchmarks](docs/speed.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). rustcue is a GPL-3.0 fork of [kaegi/alass](https://github.com/kaegi/alass); see [LICENSE](LICENSE).
