# rustcue

rustcue fixes subtitles that are out of sync. It listens for speech in a video, or reads a second subtitle file that is already right, and moves your lines to match.

It can correct:

- a constant delay
- jumps, for example where commercials or scenes were cut
- a different framerate

It only looks at when people speak, so the subtitles and the video can be in different languages.

rustcue is a fork of [alass](https://github.com/kaegi/alass) 2.0.0 by kaegi. The alignment algorithm is kaegi's work.

## Install

If you have a release archive, unpack it and run the `rustcue` program inside. To build it yourself you need [Rust](https://www.rust-lang.org/tools/install) and a C compiler. In this folder, run:

```
cargo install --locked --path rustcue
```

To read video or audio you also need FFmpeg:

- Windows: `winget install Gyan.FFmpeg`
- macOS: `brew install ffmpeg`
- Debian and Ubuntu: `sudo apt install ffmpeg`

If `ffmpeg` and `ffprobe` are not on your PATH, set `RUSTCUE_FFMPEG_PATH` and `RUSTCUE_FFPROBE_PATH` to their full paths.

## Fix one file

```
rustcue movie.mkv movie.srt movie.fixed.srt
```

The arguments are the reference, the subtitle to fix, and the output path. The reference can also be an audio file or a subtitle file with the right timing.

```
rustcue english.srt german.srt german.fixed.srt
```

It reads and writes `.srt`, `.ass`, `.ssa`, VobSub `.idx` and MicroDVD `.sub` files. It keeps the source encoding, styling and line endings. When rustcue repairs malformed SRT separators, it can also change the whitespace between cues or add a missing cue number.

VobSub images live in a separate binary `.sub` file. Retiming changes only the `.idx`. If you give the output a new name, copy the original binary `.sub` next to it with the new basename. The `.idx` stores start times only, so alignment against a reference with different cue durations can be less accurate.

## Fix a folder

```
rustcue --folder "D:\Shows\Season 1"
```

Each subtitle is matched with the video of the same name. A language may follow the name, so `Show.S01E01.en.srt` goes with `Show.S01E01.mkv`. If a match is unclear, the file is skipped and you are told why. Subfolders are not searched.

The subtitle is replaced, and the old version is kept next to it as `Show.S01E01.en.srt.bak`. Later backups use `.bak2`, `.bak3` and so on. If another program saves a new file to the subtitle path during replacement, rustcue keeps that file and reports a conflict. Close subtitle editors before a batch run, especially if they write through open files.

If rustcue is stopped between backing up a subtitle and installing its replacement, the subtitle may be present only as a backup. Copy the relevant backup to the original filename before rerunning.

A file is left alone if every cue start and end would move by at most 110 ms. In tests with generated speech, a second pass still moved cues by up to 102 ms before this skip was applied. To apply a smaller correction, fix that file on its own.

## Options

| Option | What it does |
|---|---|
| `-f`, `--folder <folder>` | Fix all subtitles in a folder |
| `-l`, `--no-split` | Move all lines by the same amount. Faster |
| `-p`, `--split-penalty <0-1000>` | How hard to avoid jumps. Default 7, useful from 1 to 20 |
| `-g`, `--disable-fps-guessing` | Do not look for a framerate difference |
| `--match-all-lines` | Also use lyrics, sound descriptions and signs for matching |
| `--encoding-inc <name>` | Encoding of the subtitle to fix, such as `windows-1251` |
| `--encoding-ref <name>` | Encoding of the reference subtitle |
| `--index <stream>` | Absolute FFprobe stream index. By default, rustcue uses the audio track with the fewest channels. Run `ffprobe -v error -show_entries stream=index,codec_type,channels movie.mkv` to list them. |
| `-i`, `--interval <ms>` | Smallest time step. Default 1; larger is faster and less exact |
| `-O`, `--speed-optimization <0-1000>` | Trade accuracy for speed. Default 1. Set to 0 for the full search. |
| `-n`, `--allow-negative-timestamps` | Write times before 0 instead of moving those lines to the start |
| `--sub-fps-inc <fps>`, `--sub-fps-ref <fps>` | Framerate for MicroDVD `.sub` files. Default 30. Pass the file's rate explicitly if it differs, including when it has an FPS header. |

`rustcue --help` has the details.

The reference encoding and MicroDVD frame rate apply to subtitle references. Folder mode always uses video references. `--split-penalty` applies when splits are enabled.

## Limits

- **Constant delay.** Use `--no-split -g` when all cues need the same shift. This also avoids jumps when rustcue misses speech, for example under loud music. In a test with no detected speech in the second scene, split mode missed a cue by 92 seconds and a single offset recovered the original timing.
- **Cuts and framerate guessing.** A cut can look like a framerate change when rustcue tries to match the whole file with one offset. For video and audio references, if a guessed rate still needs splits, rustcue checks whether splits at the original rate fit at least as well and cover as much detected speech. It needs at least three cue starts in each block to keep that original-rate fit. Short blocks, missed speech, and files with both cuts and a framerate mismatch can still align poorly. Use `-g` with split mode when you know the rates match, or use a correctly timed subtitle reference when available.
- **Brackets.** Lines that are entirely in brackets are taken as sound descriptions and not used for matching, unless more than three follow each other. If your file puts spoken lines in brackets and the result is wrong, use `--match-all-lines`.
- **Encodings.** Older subtitle files do not say which encoding they use, so rustcue has to guess, and it warns you when it does. If letters come out wrong, use `--encoding-inc`.
- **Input size.** rustcue accepts subtitle files up to 64 MiB and text timestamps within seven days of zero.

## Measurements

These tests use synthetic subtitles and generated speech. The error is the largest difference from the expected cue start or end. The mismatch cases cover 25/24, 25/23.976 and 24/23.976 in both directions.

| Timing case | Subtitle reference | Generated audio reference |
|---|---:|---:|
| Short, matched rate | 0 ms | 95 ms |
| Short, mismatched rate | 22 ms | 96 ms |
| Hour-long, matched rate | 0 ms | 101 ms |
| Hour-long, mismatched rate | 2 ms | 102 ms |

In an earlier benchmark on two generated WAV files with 28 lines each, rustcue took 126 and 123 ms and alass 2.0.0 took 150 ms for both (median of 15 runs on one Windows PC). rustcue itself used about 15 MB of memory and alass about 213 MB, excluding FFmpeg.

## License

GPL-3.0, the same as alass. See [LICENSE](LICENSE).

kaegi describes the algorithm in a [thesis](https://github.com/kaegi/alass/blob/master/documentation/thesis.pdf) and in [slides](https://github.com/kaegi/alass/blob/master/documentation/slides.pdf).
