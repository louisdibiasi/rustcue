# Bulk test

100 generated subtitle files, one command per file, one at a time, on one Windows 11 PC. 25 each of a constant offset, a frame rate drift, a jump partway through and already aligned. A file is correct only if every cue start and end is within 0.5 s of the expected time.

| Tool | Total time | Correct |
| --- | --- | --- |
| rustcue 0.5.2 | 3.6 s | 100 / 100 |
| alass 2.0.0 | 3.6 s | 100 / 100 |
| ffsubsync 0.5.1 | 44.5 s | 75 / 100 |

All 25 ffsubsync misses are the jump files. Times include process startup, so ffsubsync's Python startup is part of its total.

This uses a subtitle file as the reference. It says nothing about audio references or real films.

To repeat it, from the repository root:

```sh
python bench/bulk_benchmark.py --run bulk-srt
python bench/plot_bulk.py bulk-srt
```

`--rustcue`, `--alass` and `--ffsubsync` set tool paths when they are not on `PATH`.
