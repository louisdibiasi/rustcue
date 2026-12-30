# Speed comparison

[Raw numbers](speed-results.json) include all trials, exit codes, peak memory and cue errors. The chart shows the median elapsed time of three runs for the 30-minute cases.

| Median seconds | rustcue 0.6.0 | alass | ffsubsync |
| --- | ---: | ---: | ---: |
| Subtitle reference, 2 min | 0.044 | 0.043 | 0.377 |
| Subtitle reference, 10 min | 0.047 | 0.058 | 0.427 |
| Subtitle reference, 30 min | 0.048 | 0.150 | 0.622 |
| Audio reference, 2 min | 0.137 | 0.152 | 0.666 |
| Audio reference, 10 min | 0.191 | 0.277 | 0.980 |
| Audio reference, 30 min | 0.268 | 0.619 | 1.792 |

Each case is a generated subtitle with a constant 2.8 second delay. The audio is a synthetic voiced tone, not speech, with boundaries on whole seconds. These inputs do not measure accuracy or speed on real films. All three tools placed every subtitle-reference cue exactly; with the audio reference their median cue errors were within 0.11 s of each other.

The run used Windows 11 on an Intel64 Family 6 Model 183 processor, alass built from 874f02d, ffsubsync 0.5.1, FFmpeg 9.1 and Python 3.12.10, on a desktop that was not otherwise idle. All tools used their default settings. Memory is the sampled sum of working sets across the process tree, including FFmpeg, so shared pages may be counted more than once. Elapsed times include process startup and sampling overhead.

[Earlier 0.2.0 results](speed-v020-results.json) are kept for reference. They are not comparable run for run.

To repeat on Windows, build rustcue and alass 874f02d separately and provide an existing Python environment containing ffsubsync. Install nothing without your own approval. Give paths to the executable files:

```powershell
py bench/benchmark_speed.py --rustcue C:\path\to\rustcue.exe --alass C:\path\to\alass-cli.exe --ffsubsync-python C:\path\to\venv\Scripts\python.exe --ffmpeg C:\path\to\ffmpeg.exe --ffprobe C:\path\to\ffprobe.exe
```

Use `--runs` and `--minutes` to change the sample count and durations. The script generates temporary inputs, then overwrites `docs/speed-results.json` and regenerates the chart.

For real-media accuracy cases and different timing errors, see `python bench/benchmark.py --help`.

To regenerate the SVG chart from the committed results without running benchmarks, use `python docs/generate_speed_charts.py`.
