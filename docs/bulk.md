# Bulk test

100 generated subtitle files, one command per file, one at a time, on one Windows 11 PC. 25 each of a constant offset, a frame rate drift, a jump partway through and already aligned. A file is correct only if every cue start and end is within 0.5 s of the expected time.

| Tool | Total time | Correct |
| --- | --- | --- |
| rustcue 0.5.2 | 3.4 s | 100 / 100 |
| alass 2.0.0 | 3.4 s | 100 / 100 |
| suba 0.8.4 | 31.2 s | 75 / 100 |
| ffsubsync 0.5.1 | 44.0 s | 75 / 100 |
| lapse 2.6.1 | 69.7 s | 100 / 100 |

All the misses are jump files. ffsubsync applies one offset to the whole file. suba refused 21 jump files rather than write them, and on 3 it left out lines, which this test counts as wrong; on one more its output was outside the limit. Times include process startup and failed attempts.

autosubsync is not included because it only takes a video as the reference.

This uses a subtitle file as the reference. It says nothing about audio references or real films.

To repeat it, from the repository root:

```sh
python bench/bulk_benchmark.py --run bulk-srt
python bench/plot_bulk.py bulk-srt
```

`--rustcue`, `--alass`, `--ffsubsync`, `--lapse` and `--suba` set tool paths when they are not on `PATH`.
