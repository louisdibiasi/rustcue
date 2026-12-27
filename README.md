# rustcue

rustcue adjusts subtitle timing to match a video, audio, or another subtitle file.

## Install

Download a Windows or Linux build from [Releases](https://github.com/louisdibiasi/rustcue/releases), or build it with Rust and a C compiler:

```sh
cargo build --release --locked -p rustcue
```

The executable is in `target/release`. Put it on your PATH to use the commands below. Audio and video references also need [FFmpeg and FFprobe](https://ffmpeg.org/download.html).

## Use

```sh
rustcue movie.mkv movie.srt movie.fixed.srt
rustcue english.srt german.srt german.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output file. The languages can differ. An existing output file can be replaced.

To fix matching videos and subtitles in a folder:

```sh
rustcue --folder "Season 1"
```

Folder mode saves backups, skips uncertain matches and does not scan subfolders. Use `--dry-run` to preview. See [the integration guide](docs/integrations.md) and `rustcue --help` for more options.

## Speed

![Median benchmark times](docs/speed.svg)

These timings use generated inputs on one Windows machine. For a 30-minute reference, rustcue's median was 0.090s for subtitles and 0.318s for audio. See [the results and method](docs/speed.md) for memory, timing errors and every run.

## Limits

Check the result before deleting a backup. Audio can align badly, and not every bad result triggers a warning. SRT, ASS, SSA, VobSub IDX and MicroDVD SUB are supported; see [format details](docs/formats.md).

rustcue is a GPL-3.0 fork of [kaegi's alass](https://github.com/kaegi/alass). See [LICENSE](LICENSE).
