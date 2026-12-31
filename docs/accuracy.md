# Subtitle sync accuracy

We built the test videos from public-domain book narration in English, French, German and Spanish. The clips combine speech with quiet, noise and generated background audio. They are benchmark fixtures. Real films and TV were outside this test.

The corpus has 12 videos. Eight readers were used for tuning and four different readers were reserved for testing. The builder records when the narration excerpts were placed and writes the matching subtitle cues. Each video has four test cases. One shifts the subtitles by 2.8 seconds. The other three add a 7-second cut, a 35-second ad break or a 25/24 timestamp stretch to that shift.

## Reserved-reader results

A proposal is counted as bad if any cue start or end is off by more than 1,500 milliseconds. The benchmark compared audio alignment for the same 16 cases across all three builds. It scored proposed timings even when rustcue refused to write them.

![Reserved-reader cases with a cue error above 1.5 seconds. alass and rustcue 0.2.0 each had 2 of 16. The 0.4.0 candidate had 1 of 16.](accuracy.svg)

| Build | Bad proposals | Median of case maxima (ms) | Worst (ms) | Bad without warning | Good with warning | Files written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| alass (`874f02d`) | 2 / 16 | 89 | 7,088 | — | — | 16 |
| rustcue 0.2.0 (`d41208a`) | 2 / 16 | 77 | 7,087 | 2 | 4 | 16 |
| rustcue 0.4.0 candidate (`f16d14f`) | 1 / 16 | 70 | 7,087 | 0 | 0 | 15 |

The two-hour Spanish cut improved from 6,948 ms of maximum error in both older builds to 52 ms. The German cut still reached 7,087 ms and rustcue refused the write. On the French cut, the median cue error rose from 87 ms in alass to 90 ms, while the worst cue error fell from 241 to 111 ms. alass has no comparable confidence warning in this benchmark.

The reserved readers were different from the tuning readers, but their baseline results were generated before tuning. The available record does not establish that those results were hidden from the people doing the tuning, so this is not a verified blind holdout. The integrated candidate was run on the reserved cases once. The final 0.4.0 binary was checked separately on the 32 tuning cases. It matched the candidate's cue timings and write decisions on those cases. Each edit has one location per video, and the narration has one speaker per video. Repeated or dense speech can still give the audio check a plausible but incorrect match. The comparison measures audio alignment, not embedded-track selection. It does not compare against 0.3.0. The embedded-track checks use separate integration fixtures.

The [per-case results](accuracy-corpus-results.csv) include both the held-out and tuning runs. The [earlier NASA baseline data](accuracy-results.json) come from a separate benchmark. See `accuracy-corpus.json` in the source checkout for the corpus manifest.

## Additional 0.3.0 comparison

A later check used two new LibriVox readers, German (Gesine) and English (Aaron Decker), not in the original manifest. Each 240-second constructed video contains speech over generated music, noise, room sound and quiet. The existing builder places excerpts and records their boundaries; these are not hand-transcribed dialogue timings. The test uses the same four edit types and scoring as above, so it is a new set of recordings, not a new test design. It does not establish accuracy on films or TV.

| Reader and edit | 0.3.0 maximum error (ms) | 0.4.0 maximum error (ms) |
| --- | ---: | ---: |
| German, offset | 47 | 47 |
| German, cut | 102 | 102 |
| German, ad break | 95 | 95 |
| German, framerate | 48 | 48 |
| English, offset | 50 | 50 |
| English, cut | 15,510 | 7,140 |
| English, ad break | 15,510 | 142 |
| English, framerate | 51 | 51 |

0.3.0 warned on all eight cases and wrote them. 0.4.0 warned on none and wrote them, including the English cut with a 7.14-second maximum error. Thus 0.4.0 improved two cases on this small sample, but its confidence check missed the remaining bad case. Both builds were fresh release builds; the 0.3.0 source was `7bbe22a`. The 0.4.0 build included the CLI override described in the changelog, which was not passed during this comparison. The [per-case measurements](accuracy-review-040.csv) are also available. Logs and generated media are in `%LOCALAPPDATA%/Temp/rustcue-corpus/review-040-independent` on the test machine; they are not part of the repository.

After adding timing-jump warnings, the eight cases were rerun on Windows with the same inputs. Their offsets and frame-rate scales matched the recorded candidate results. The warning appeared on the English cut at 00:02:04 and on 3 of the 7 cases whose recorded maximum error was below 1.5 seconds. All eight wrote successfully. This small constructed sample does not establish warning rates for films or other media.

Sources: [German recording](https://archive.org/details/ueber_die_weiber_librivox), SHA-256 `ffea04fd7f4d27bdb5a638a174365bd35d9027b1c4504472903aa210f1a182f8`; [English recording](https://archive.org/details/christiancommonwealth_2106_librivox), SHA-256 `09b5271940f4ddc19314b304f5930550183a995c8a96cd92220ae883df4ba11d`. Both recordings are identified as public domain by LibriVox.

The scripts `bench/review_040_build.py` and `bench/review_040_compare.py` reproduce this comparison from the workspace root on Windows. The builder downloads and checksum-verifies the two recordings and requires that the `review-040-independent` output directory does not already exist. The comparison expects a fresh 0.3.0 release binary at `target/review-v030/target/release/rustcue.exe` and the current release binary at `target/release/rustcue.exe`. Set `RUSTCUE_FFMPEG_PATH` and `RUSTCUE_FFPROBE_PATH` when FFmpeg and FFprobe are not on PATH. Both scripts require the Python dependencies listed below.

## Cuts at many places (after 0.6.0)

The tests above edit each video at one place. One place says little about cuts, because the result depends on what is said there. `bench/benchmark_cut_positions.py` edits up to 24 places in each of the 14 videos, with cuts of 3, 7 and 15 seconds and insertions of 8 and 35 seconds. Half of the 3,416 cases are noisy: a tenth of the cues is missing and cue edges are moved by a random 0.1 to 0.2 seconds, with ends about 0.15 seconds late.

| Tuning and reserved readers together | 0.6.0 | Current |
| --- | ---: | ---: |
| Bad proposals | 780 | 644 |
| Bad files written | 463 | 287 |
| Bad files written without any warning | 114 | 103 |
| Good files written | 2,493 | 2,546 |
| Good proposals refused | 143 | 226 |

The bad files written fell from 291 to 172 for the tuning readers and from 172 to 115 for the reserved readers. 90 more cases are written correctly, and 37 that 0.6.0 wrote correctly are now refused or wrong. 11 cases that 0.6.0 refused or got right are now written with a bad cue. All 11 have a timing warning. No case that was right or warned about before became wrong without a warning. The 56 cases of the two benchmarks above have the same errors and write decisions as with 0.6.0.

What changed for audio references with a timing jump:

- When choosing between two offsets for a cue, half of its score now comes from where speech starts and ends, instead of a quarter. In dense dialogue, speech covers a cue almost anywhere.
- A fit is refused if the two speech detectors together prefer other cues around a jump. The earlier check with one detector is unchanged.
- A fit with at least four jumps and only one or two cues between some of them is refused. Cuts and ad breaks leave longer stretches with one offset. In 144 further cases with up to five ad breaks per video this refused nothing that was right.
- A warning names both places for the cues at a jump, unless the audio clearly rules the other place out. It appeared for 174 of the 182 bad files written with a jump, and for 1,295 of the 2,488 good ones. The other place it names is not always the right one.

The English cut with the 7.14-second error is still written. Both detectors prefer the wrong place, so the audio cannot settle it. The new warning names both places: `uncertain cut: the cue at 00:02:04.580 could belong at 00:01:57.508 instead; check both places`.

Shortening the detected speech by the detector's trailing hold time fixed that case and looked better on 24 cases, but not on this larger set: bad files written rose from 463 to 563, and the median error of the noisy cases grew. It is not used.

These are constructed narration videos. The only film checked is the first 588 seconds of *Sintel*, which has only 24 cues, much of it under music and effects. The same edits of six of its subtitle tracks gave 1,404 cases. Audio alignment found the right timing in none of them, before or after this change. 0.6.0 wrote 146 of the wrong results and the current version refuses all of them. The rule about jumps every few cues came from this film, so this does not show how it does on others. Use a subtitle reference for films with little dialogue.

## Reproduce the tuning run

From a source checkout in PowerShell, use Python 3 with PyAV and NumPy, Rust with a C compiler, and FFmpeg and FFprobe. The corpus builder uses the manifest to verify source sizes and checksums. `--offline` uses an existing source cache. Choose an unused name for a rebuild and a fresh output directory for each benchmark run. Source audio, generated videos and benchmark outputs belong outside the checkout.

```powershell
python -X utf8 bench/build_accuracy_corpus.py --offline --output-name stage-10-rebuild
cargo build --release --locked -p rustcue
```

Set `$alass` and `$v020` to local executables built from the commits in the table, and `$tools` to the directory containing `ffmpeg.exe` and `ffprobe.exe`. The command below uses the corpus from the initial build. Change `stage-1` to `stage-10-rebuild` to use the rebuild instead.

```powershell
$root = Join-Path $env:LOCALAPPDATA 'Temp/rustcue-corpus'
$stage = Join-Path $root 'stage-10'
python bench/benchmark_accuracy_corpus.py --corpus (Join-Path $root 'stage-1') --output (Join-Path $stage 'tuning') --alass $alass --v020 $v020 --current 'target/release/rustcue.exe' --ffmpeg (Join-Path $tools 'ffmpeg.exe') --ffprobe (Join-Path $tools 'ffprobe.exe') --split tuning --current-json
```

`--split held-out` selects the reserved readers. `--current-json` records the proposed timings and whether rustcue wrote them. The benchmark saves metrics, versions, checksums and per-case logs in the output directory.
