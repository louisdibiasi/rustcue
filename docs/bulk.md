# Bulk test

The test ran 100 generated subtitle pairs one at a time on one Windows 11 PC. It included 25 constant offsets, 25 frame-rate drifts, 25 timing jumps and 25 already aligned pairs. A run passed if it exited successfully, preserved cue count, text and order, and placed every cue start and end within 0.5 s of the expected time.

| Tool | Total time | Correct |
| --- | --- | --- |
| rustcue 0.7.0 | 3.2 s | 100 / 100 |
| rustcue 0.7.0, one batch | 0.11 s | not scored |
| alass 2.0.0 | 3.4 s | 100 / 100 |
| suba 0.8.4 | 28.8 s | 75 / 100 |
| ffsubsync 0.5.1 | 43.0 s | 75 / 100 |
| lapse 2.6.1 | 68.9 s | 100 / 100 |

All the misses are jump files. ffsubsync applies one offset to the whole file. suba refused 21 jump files rather than write them, and on 3 it left out lines, which this test counts as wrong; on one more its output was outside the limit. Times include process startup and failed attempts.

autosubsync is not included because it only takes a video as the reference.

This uses a subtitle file as the reference. It says nothing about audio references or real films.

To repeat it, run the [benchmark and chart scripts](https://github.com/louisdibiasi/rustcue/tree/v0.6.0/bench) from a source checkout.

```sh
python bench/bulk_benchmark.py --run bulk-srt
python bench/plot_bulk.py bulk-srt
```

`--rustcue`, `--alass`, `--ffsubsync`, `--lapse` and `--suba` set tool paths when they are not on `PATH`.

## Release batch replay

The Windows x64 rustcue 0.6.0 release processed the same 100 distinct pairs with `rustcue --batch --manifest jobs.json` and captured diagnostics. Three runs took 0.324 s, 0.123 s and 0.124 s, including process startup. Each run exited 0 and all 100 outputs matched the scored single-file outputs byte for byte. The timing covers subtitle references.

The [release comparison harness](https://github.com/louisdibiasi/rustcue/blob/v0.6.0/bench/compare_release.py) can generate the same distinct pairs and time both launch patterns. From a source checkout, pass the same 0.6.0 release executable as both arguments to compare that build against itself.

```text
python -B bench/compare_release.py RELEASE_EXE RELEASE_EXE --samples 3
```
