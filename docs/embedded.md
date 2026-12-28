# Embedded subtitle references

For a media reference, rustcue examines embedded SubRip, ASS/SSA, mov_text and WebVTT text tracks before using audio. It tries default tracks first, then the remaining tracks in stream order. It skips tracks marked forced or whose title contains `forced`, `signs` or `sign only`. A candidate needs at least ten usable cues spanning at least half the media duration, with plausible endpoints. It samples up to three 20-second audio windows, runs voice detection, and requires enough detected voice to overlap the cues. It compares nearby shifts and rejects a candidate when a larger shift fits substantially better. Failure or uncertainty falls back to the usual audio reference. `--index` selects audio directly.

These checks are heuristics: they cannot prove a track is correct, recognize every signs-only track, or detect errors outside the sampled windows. Speech detection can also reject a good track. A forced track or a subtitle with no audio is not selected automatically. PGS and VobSub image tracks are not used. Check results, especially for a different cut or sparse dialogue.

```sh
rustcue --list-tracks movie.mkv
rustcue --list-tracks movie.mkv --json
rustcue movie.mkv input.srt output.srt --subtitle-track 2
rustcue movie.mkv input.srt output.srt --force-audio
rustcue --folder "Season 1" --force-audio
```

The list contains absolute FFprobe stream indices, codec, language, title, forced/default flags and whether the codec is supported. `--subtitle-track` uses that exact text stream and reports an error if it cannot be extracted; it intentionally bypasses automatic quality and audio checks, so select only a track you trust. `--force-audio` skips embedded tracks. Normal diagnostics identify the reference on stderr; JSON results contain a `reference` string. Folder mode opens one reference per matched video and logs its choice. This changes the default for existing three-argument video calls; pass `--force-audio` for the previous audio-only behavior.

## Controlled comparison

On one Windows machine, a generated five-minute mono PCM audio track with 88 synthesized speech-like segments and matching embedded SRT was tested with a uniformly delayed input, `--no-split -g --json --dry-run`, and three runs per mode. The expected offset was -2000 ms. Both modes returned -2000 ms for every cue on every run (0 ms offset error). Embedded mode took 1.186, 0.294 and 0.283 seconds (median 0.294 s); forced audio took 0.149, 0.133 and 0.136 seconds (median 0.136 s). Embedded selection was slower in this test. Times include subprocess startup and may be affected by background activity; this simple waveform is not representative of compressed film audio, multiple languages, cuts or noisy speech. No general speed or accuracy improvement has been established. Reproduce with a release build and `python benchmark_embedded.py`; set `RUSTCUE_FFMPEG_PATH` and `RUSTCUE_FFPROBE_PATH` if the tools are not on PATH.

The validation lookup now merges cue intervals before sampling instead of scanning every cue for each voiced frame and shift. The same windows, offsets and thresholds are used. A separate synthetic test compared release builds before and after this change, with three runs per mode on identical media for each duration:

| Duration | Cues | Embedded before median | Embedded after median | Audio before / after median |
| --- | ---: | ---: | ---: | ---: |
| 20 min | 354 | 0.238 s | 0.224 s | 0.186 / 0.186 s |
| 1 hour | 1,079 | 0.267 s | 0.254 s | 0.379 / 0.385 s |
| 2 hours | 2,153 | 0.320 s | 0.289 s | 0.669 / 0.659 s |

Every run returned -2000 ms. These are generated waveforms, not speech or real films; timings include process startup and are not a general speed claim. The measured executable grew from 2,227,712 to 2,231,296 bytes. Reproduce with `python benchmark_embedded.py --minutes 120 --before path/to/before.exe`; use 20 or 60 for the shorter cases.
