# Speed comparison

[Raw numbers](speed-results.json) include all trials, exit codes, peak memory and cue errors. The chart shows median elapsed time for three runs per case. These generated cases have a constant 2.8 second subtitle delay. Audio is a synthetic voiced tone, not real speech; the speech boundaries are quantized to seconds. The subtitle and audio inputs are not evidence of real-world accuracy or performance.

The run used Windows 11, Intel64 Family 6 Model 183 Stepping 1, rustcue 0.2.0 at 61e6e9c, alass built from 874f02d, ffsubsync 0.5.1, FFmpeg 9.1 and Python 3.15 free-threaded. All tools used their default alignment settings. Memory is the maximum sampled sum of working sets across the process tree, including FFmpeg; shared pages may be counted more than once and short-lived peaks may be missed. Elapsed times include process startup and sampling overhead. Cue error is the larger absolute start/end error per cue; the results report both its median and worst value for each run. A failed run or cue count mismatch is shown as a failure rather than omitted from the raw data.

To repeat on Windows, build rustcue and alass 874f02d separately and provide an existing Python environment containing ffsubsync. Install nothing without your own approval. Give paths to the executable files:

```powershell
py benchmark_speed.py --rustcue C:\path\to\rustcue.exe --alass C:\path\to\alass-cli.exe --ffsubsync-python C:\path\to\venv\Scripts\python.exe --ffmpeg C:\path\to\ffmpeg.exe --ffprobe C:\path\to\ffprobe.exe
```

Use `--runs` and `--minutes` to change the sample count and durations. The script generates temporary inputs, then overwrites `docs/speed-results.json` and `docs/speed.svg` with the new measurements. The caller is responsible for checking the alass revision and the versions recorded in the output.

For real-media accuracy cases and different timing errors, see `python benchmark.py --help`.
