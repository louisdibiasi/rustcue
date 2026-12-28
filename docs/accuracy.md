# Subtitle sync accuracy

We built the test videos from public-domain book narration in English, French, German and Spanish. The clips combine speech with quiet, noise and generated background audio. They are benchmark fixtures. Real films and TV were outside this test.

The corpus has 12 videos. Eight readers were used for tuning and four different readers were reserved for testing. The builder records when the narration excerpts were placed and writes the matching subtitle cues. Each video has four test cases. One shifts the subtitles by 2.8 seconds. The other three add a 7-second cut, a 35-second ad break or a 25/24 timestamp stretch to that shift.

## Held-out results

A proposal is counted as bad if any cue start or end is off by more than 1,500 milliseconds. The benchmark compared audio alignment for the same 16 cases across all three builds. It scored proposed timings even when rustcue refused to write them.

![Held-out cases with a cue error above 1.5 seconds. alass and rustcue 0.2.0 each had 2 of 16. The 0.4.0 candidate had 1 of 16.](accuracy.svg)

| Build | Bad proposals | Median of case maxima (ms) | Worst (ms) | Bad without warning | Good with warning | Files written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| alass (`874f02d`) | 2 / 16 | 89 | 7,088 | — | — | 16 |
| rustcue 0.2.0 (`d41208a`) | 2 / 16 | 77 | 7,087 | 2 | 4 | 16 |
| rustcue 0.4.0 candidate (`f16d14f`) | 1 / 16 | 70 | 7,087 | 0 | 0 | 15 |

The two-hour Spanish cut improved from 6,948 ms of maximum error in both older builds to 52 ms. The German cut still reached 7,087 ms and rustcue refused the write. On the French cut, the median cue error rose from 87 ms in alass to 90 ms, while the worst cue error fell from 241 to 111 ms. alass has no comparable confidence warning in this benchmark.

The reserved set was run once with the integrated candidate. The final 0.4.0 binary was checked separately on the 32 tuning cases. It matched the candidate's cue timings and write decisions on those cases. Each edit has one location per video, and the narration has one speaker per video. Repeated or dense speech can still give the audio check a plausible but incorrect match. The held-out comparison measures audio alignment. The embedded-track checks use separate integration fixtures.

The [per-case results](accuracy-corpus-results.csv) include both the held-out and tuning runs. The [earlier NASA baseline data](accuracy-results.json) come from a separate benchmark. See `accuracy-corpus.json` in the source checkout for the corpus manifest.

## Reproduce the tuning run

From a source checkout in PowerShell, use Python 3 with PyAV and NumPy, Rust with a C compiler, and FFmpeg and FFprobe. The corpus builder uses the manifest to verify source sizes and checksums. `--offline` uses an existing source cache. Choose an unused name for a rebuild and a fresh output directory for each benchmark run. Source audio, generated videos and benchmark outputs belong outside the checkout.

```powershell
python -X utf8 build_accuracy_corpus.py --offline --output-name stage-10-rebuild
cargo build --release --locked -p rustcue
```

Set `$alass` and `$v020` to local executables built from the commits in the table, and `$tools` to the directory containing `ffmpeg.exe` and `ffprobe.exe`. The command below uses the corpus from the initial build. Change `stage-1` to `stage-10-rebuild` to use the rebuild instead.

```powershell
$root = Join-Path $env:LOCALAPPDATA 'Temp/rustcue-corpus'
$stage = Join-Path $root 'stage-10'
python benchmark_accuracy_corpus.py --corpus (Join-Path $root 'stage-1') --output (Join-Path $stage 'tuning') --alass $alass --v020 $v020 --current 'target/release/rustcue.exe' --ffmpeg (Join-Path $tools 'ffmpeg.exe') --ffprobe (Join-Path $tools 'ffprobe.exe') --split tuning --current-json
```

`--split held-out` selects the reserved readers. `--current-json` records the proposed timings and whether rustcue wrote them. The benchmark saves metrics, versions, checksums and per-case logs in the output directory.
