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

The arguments are the reference, the subtitle to fix, and the output file. An existing output file can be replaced.

For matching videos and subtitles in one folder:

```sh
rustcue --folder "Season 1" --dry-run
rustcue --folder "Season 1"
```

The first command previews changes. Folder mode keeps backups, skips uncertain matches and does not scan subfolders. Run `rustcue --help` for options.

## Speed

These are medians of three runs on generated inputs on one Windows machine. They do not predict real-media speed or accuracy. At two minutes, alass was slightly faster for a subtitle reference. ffsubsync had lower median cue error on the two- and ten-minute generated audio cases. See [all results and methods](docs/speed.md).

![Speed with 30-minute subtitle and audio references](docs/speed.svg)

![Single-file speed before and after optimization](docs/speed-single-before-after.svg)

![Folder dry-run speed before and after optimization](docs/speed-folder-before-after.svg)

## Limits

Check the result before deleting a backup. Audio can align badly, and some bad results give no warning. See [formats and folder behavior](docs/formats.md) and the [integration guide](docs/integrations.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). rustcue is a GPL-3.0 fork of [kaegi/alass](https://github.com/kaegi/alass); see [LICENSE](LICENSE).
