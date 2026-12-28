# rustcue

rustcue adjusts subtitle timing to match a video, audio, or another subtitle file.

[![Release](https://img.shields.io/github/v/release/louisdibiasi/rustcue)](https://github.com/louisdibiasi/rustcue/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)
[![Release build](https://github.com/louisdibiasi/rustcue/actions/workflows/release.yml/badge.svg)](https://github.com/louisdibiasi/rustcue/actions/workflows/release.yml)

## Install

Download a build from [Releases](https://github.com/louisdibiasi/rustcue/releases), or build from source with Rust and a C compiler:

```sh
cargo build --release --locked -p rustcue
```

The executable is in `target/release`. Put it on your PATH to use the commands below. Video and audio references also need [FFmpeg and FFprobe](https://ffmpeg.org/download.html).

## Use

```sh
rustcue movie.mkv movie.srt movie.fixed.srt
rustcue english.srt german.srt german.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output file. An existing output file can be replaced. Video references use a suitable embedded text subtitle when one passes a basic audio check; otherwise they use audio. This changes the default for the three-argument command. Check the result: a bad embedded track can still pass.

```sh
rustcue --list-tracks movie.mkv
rustcue movie.mkv movie.srt movie.fixed.srt --subtitle-track 2
rustcue movie.mkv movie.srt movie.fixed.srt --force-audio
```

Track numbers are absolute FFprobe stream indices. `--index` also selects audio. See [embedded references](docs/embedded.md) for the selection rules and limits.

For matching videos and subtitles in one folder:

```sh
rustcue --folder "Season 1" --dry-run
rustcue --folder "Season 1"
```

The first command previews changes. Folder mode keeps backups, skips uncertain matches and does not scan subfolders. Run `rustcue --help` for options.

## Speed

These are medians of three runs on generated inputs on one Windows machine. Background activity may affect the results, which do not predict real-media speed or accuracy. See [all results and methods](docs/speed.md).

![Speed with 30-minute subtitle and audio references](docs/speed.svg)

## Limits

Check the result before deleting a backup. Audio can align badly, and some bad results give no warning. In one 84-minute briefing, the result was off by more than a minute and flagged as low confidence. The available [accuracy baseline](docs/accuracy.md) covers controlled cases on a small, unrepresentative set; film, TV and other subtitle languages have not been validated. See [formats and folder behavior](docs/formats.md) and the [integration guide](docs/integrations.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). rustcue is a GPL-3.0 fork of [kaegi/alass](https://github.com/kaegi/alass); see [LICENSE](LICENSE).
