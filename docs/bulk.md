# Bulk test

100 generated subtitle files, one command per file, one at a time, on one Windows 11 PC. 25 each of a constant offset, a frame rate drift, a jump partway through and already aligned. A file is correct only if every cue start and end is within 0.5 s of the expected time.

| Tool | Total time | Correct |
| --- | --- | --- |
| rustcue 0.6.0 | 3.7 s | 100 / 100 |
| rustcue 0.6.0, one batch | 0.12 s | not scored |
| alass 2.0.0 | 3.8 s | 100 / 100 |
| suba 0.8.4 | 32.3 s | 75 / 100 |
| ffsubsync 0.5.1 | 45.9 s | 75 / 100 |
| lapse 2.6.1 | 70.8 s | 100 / 100 |

All the misses are jump files. ffsubsync applies one offset to the whole file. suba refused 21 jump files rather than write them, and on 3 it left out lines, which this test counts as wrong; on one more its output was outside the limit. Times include process startup and failed attempts.

autosubsync is not included because it only takes a video as the reference.

This uses a subtitle file as the reference. It says nothing about audio references or real films.

To repeat it, from the repository root:

```sh
python bench/bulk_benchmark.py --run bulk-srt
python bench/plot_bulk.py bulk-srt
```

`--rustcue`, `--alass`, `--ffsubsync`, `--lapse` and `--suba` set tool paths when they are not on `PATH`.

## Single-file launches versus batch

The [release comparison harness](../bench/compare_release.py) runs the same 100 independent pairs, then repeats the comparison with 100 inputs against one subtitle reference. It checks every destination byte against installed rustcue 0.5.2. A warm-up trial compares exit codes, correction fields and warnings in JSON. Timed trials use plain commands, capture diagnostics, and rotate the order of installed single, candidate single, and candidate batch runs.

Five timed trials on Windows, on a PC with 24 CPU threads and without the release profile, gave these medians and min–max ranges in seconds per 100 jobs. Every trial produced 100 byte-identical outputs.

| Reference workload | Installed 0.5.2, 100 launches | Candidate, 100 launches | Candidate, one batch |
| --- | ---: | ---: | ---: |
| 100 distinct SRT references | 4.150 (4.052–4.248) | 4.097 (4.029–4.151) | 0.270 (0.236–0.323) |
| One shared SRT reference | 3.980 (3.942–4.182) | 3.983 (3.856–4.089) | 0.255 (0.233–0.299) |

The batch measurements cover generated subtitles. The media compatibility cases check output and reference reuse without timing audio throughput.

From PowerShell, build the candidate with the Windows release flags and supply the installed baseline path.

```powershell
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release --target x86_64-pc-windows-msvc --offline --locked -p rustcue
python -B bench/compare_release.py "$env:USERPROFILE/scoop/apps/rustcue/current/rustcue.exe" target/x86_64-pc-windows-msvc/release/rustcue.exe --samples 5
```

Pass `--ffmpeg` and `--ffprobe` with the executable paths to include the generated media and folder compatibility cases.
