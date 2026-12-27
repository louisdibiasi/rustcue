# rustcue

rustcue moves subtitles to match speech in a video or the timing of another subtitle file. It can correct a steady delay, a cut, or a framerate mismatch. The two files can use different languages.

rustcue is a GPL-3.0 fork of [kaegi’s alass](https://github.com/kaegi/alass). See [LICENSE](LICENSE).

## Get started

Download Windows or Linux builds from [Releases](https://github.com/louisdibiasi/rustcue/releases), or build with Rust and a C compiler.

```sh
cargo build --release --locked -p rustcue
```

The executable is in `target/release`. The examples below assume it is on your PATH. Video and audio input use [FFmpeg](https://ffmpeg.org/download.html). If the tools are outside your PATH, set `RUSTCUE_FFMPEG_PATH` and `RUSTCUE_FFPROBE_PATH` to their full executable paths.

```sh
rustcue movie.mkv movie.srt movie.fixed.srt
rustcue english.srt german.srt german.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output file. rustcue supports SRT, ASS, SSA, VobSub IDX, and MicroDVD SUB. For MicroDVD, supply the file’s framerate with `--sub-fps-inc` or `--sub-fps-ref` when it differs from the 30 fps default. If you give a VobSub IDX output a new name, copy its binary SUB alongside it with the same new basename.

If rustcue warns about low confidence, check the output. Try a correctly timed subtitle reference, or use `--no-split -g` when only a constant delay is expected. Use `--index` to select a different audio stream. See `rustcue --help` for all options.

For scripts and Rust applications, see [integration options and exit codes](docs/integrations.md).

## Fix a folder

```sh
rustcue --folder "Season 1"
```

rustcue pairs subtitles with videos by filename, including language suffixes such as `Show.en.srt` and `Show.mkv`. It skips unclear matches and low-confidence results and lists them in the summary. It leaves a subtitle unchanged when every cue would move by at most 110 ms. Subfolders are outside the scan.

Each replacement keeps the original alongside it as `.bak`, then `.bak2` and so on. Close subtitle editors before a batch run. If a run is interrupted and a subtitle is missing, copy its backup to the original filename before rerunning.

## Limits

Results from audio are less reliable than from a subtitle reference. In testing, an 84-minute briefing with a cut was still off by up to 72 seconds, and some bad results print no warning. Watch a few lines from the start, middle and end before you delete a backup.

## Accuracy checks

Run `python benchmark.py --help` for the corpus and comparison options. The script measures median and worst cue error against saved captions, using the larger of each cue’s start and end errors. Real-media cut and delay cases use altered copies of the original captions.
