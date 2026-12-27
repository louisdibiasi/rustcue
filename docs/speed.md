# Speed comparison

[Raw numbers](speed-results.json) include all trials, exit codes, peak memory and cue errors. The charts show median elapsed time for three runs per case. The comparison chart shows the 30-minute cases; the raw results also include two- and ten-minute cases. These generated cases have a constant 2.8 second subtitle delay. Audio is a synthetic voiced tone, not real speech; the speech boundaries are quantized to seconds. The subtitle and audio inputs are not evidence of real-world accuracy or performance.

The run used Windows 11, Intel64 Family 6 Model 183 Stepping 1, the optimized rustcue 0.2.0 working tree based on b73ba52, alass built from 874f02d, ffsubsync 0.5.1, FFmpeg 9.1 and Python 3.12.10. All tools used their default alignment settings. Memory is the maximum sampled sum of working sets across the process tree, including FFmpeg; shared pages may be counted more than once and short-lived peaks may be missed. Elapsed times include process startup and sampling overhead. Cue error is the larger absolute start/end error per cue; the results report both its median and worst value for each run. A failed run or cue count mismatch is shown as a failure rather than omitted from the raw data.

For the single-file before/after chart, the earlier run used rustcue at 61e6e9c and Python 3.15 free-threaded; the later run used Python 3.12.10. They were separate runs, so startup, sampling and machine load can affect the comparison. The earlier raw trials are preserved in the JSON.

For a separate folder dry run on the same machine, three-run medians against b73ba52 were 3.808s to 1.222s for 25 videos with one subtitle each, and 2.610s to 0.952s for 10 videos with four subtitles each. These generated cases improved by 3.1x and 2.7x respectively; the individual folder trials were not recorded here. Folder mode processes up to four videos at a time and reads each video's audio once for its subtitles. Results depend on the machine and media; long-video decoding still takes a substantial share of runtime.

To repeat on Windows, build rustcue and alass 874f02d separately and provide an existing Python environment containing ffsubsync. Install nothing without your own approval. Give paths to the executable files:

```powershell
py benchmark_speed.py --rustcue C:\path\to\rustcue.exe --alass C:\path\to\alass-cli.exe --ffsubsync-python C:\path\to\venv\Scripts\python.exe --ffmpeg C:\path\to\ffmpeg.exe --ffprobe C:\path\to\ffprobe.exe
```

Use `--runs` and `--minutes` to change the sample count and durations. The script generates temporary inputs, then overwrites the current measurements in `docs/speed-results.json` and regenerates the charts. The earlier single-file results and folder medians are retained as historical measurements, not rerun. New measurements may use a different environment and should not be compared without noting the difference. The caller is responsible for checking the alass revision and the versions recorded in the output.

For real-media accuracy cases and different timing errors, see `python benchmark.py --help`.

To regenerate the SVG charts from the committed results without running benchmarks, use `python docs/generate_speed_charts.py`.
