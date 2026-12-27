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

The order is: video, subtitle to fix, output file. In place of the video you can give a subtitle file with the right timing:

```
rustcue english.srt german.srt german.fixed.srt
```

It reads and writes `.srt`, `.ass`, `.ssa`, `.idx` and MicroDVD `.sub` files. The output has the same format as the input, and text is always written as UTF-8.

## Fix a folder

```
rustcue --folder "D:\Shows\Season 1"
```

Each subtitle is matched with the video of the same name. A language may follow the name, so `Show.S01E01.en.srt` goes with `Show.S01E01.mkv`. If a match is unclear, the file is skipped and you are told why. Subfolders are not searched.

The subtitle is replaced, and the old version is kept next to it as `Show.S01E01.en.srt.bak`. Backups are never overwritten. If another program saves the subtitle at the same moment, rustcue keeps that version and reports the file as failed.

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
| `--index <number>` | Which audio stream of the video to use |
| `-i`, `--interval <ms>` | Smallest time step. Default 1; larger is faster and less exact |
| `-O`, `--speed-optimization <number>` | Trade accuracy for speed. Default 1; 0 turns it off |
| `-n`, `--allow-negative-timestamps` | Write times before 0 instead of moving those lines to the start |
| `--sub-fps-inc`, `--sub-fps-ref <fps>` | Framerate for MicroDVD `.sub` files. Default 30 |

`rustcue --help` has the details.

## Limits

- **Lines that end up far away.** If rustcue hears no speech in part of a video, for example under loud music, it can move the lines there by a minute or more. If the whole file is off by the same amount, use `--no-split`. In a test with made-up timings and no detected speech in the second scene, the worst line was 92 seconds off by default and exactly right with `--no-split`.
- **Framerate guessing.** Rustcue keeps the original rate unless changing it gives a clear gain in overlap or brings consistently timed cue starts into closer agreement. Use `-g` to turn off guessing.
- **Brackets.** Lines that are entirely in brackets are taken as sound descriptions and not used for matching, unless more than three follow each other. If your file puts spoken lines in brackets and the result is wrong, use `--match-all-lines`.
- **Encodings.** Older subtitle files do not say which encoding they use, so rustcue has to guess, and it warns you when it does. If letters come out wrong, use `--encoding-inc`.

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

kaegi describes the algorithm in a [thesis](documentation/thesis.pdf) and in [slides](documentation/slides.pdf).
