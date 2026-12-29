"""Check legacy command bytes and optionally time 100 jobs with release binaries."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import statistics
import struct
import subprocess
import sys
import tempfile
from time import perf_counter
import wave

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "bench"))
from bulk_benchmark import generated_cases, read_srt, write_srt


def run(executable, root, args, env=None):
    return subprocess.run([executable, *args], cwd=root, env=env, capture_output=True, timeout=120)


def check_legacy(before, after, root):
    fixtures = ROOT / "test_data" / "rename-baseline"
    for name in ("reference", "offset", "split"):
        (root / f"{name}.srt").write_bytes((fixtures / f"{name}.srt").read_bytes())
    ref, shifted = "reference.srt", "offset.srt"
    cases = [
        ("plain", [ref, shifted, "out.srt"]),
        ("plain dry run", [ref, shifted, "out.srt", "--dry-run"]),
        ("plain refusal", [ref, shifted, "out.srt", "--max-offset", "0"]),
        ("replacement", [ref, shifted, "out.srt", "-lg", "--json"]),
        ("splits", [ref, "split.srt", "out.srt", "--json"]),
        ("no splits", [ref, "split.srt", "out.srt", "-l", "--json"]),
        ("dry run", [ref, shifted, "out.srt", "--json", "--dry-run"]),
        ("refusal", [ref, shifted, "out.srt", "--max-offset", "0", "--json"]),
        ("override", [ref, shifted, "out.srt", "--max-offset", "0", "--allow-low-confidence", "--json"]),
        ("missing input", ["absent.mkv", "missing.srt", "out.srt", "--json"]),
        ("missing reference", ["absent.srt", shifted, "out.srt", "--json"]),
        ("format mismatch", [ref, shifted, "out.ass", "--json"]),
        ("invalid option", [ref, shifted, "out.srt", "--interval", "0", "--json"]),
        ("unknown option", [ref, shifted, "out.srt", "--not-an-option", "--json"]),
        ("extraction", [ref, "_", "out.srt"]),
        ("unsupported extraction preview", [ref, "_", "out.srt", "--json", "--dry-run"]),
        ("missing media tool", ["missing.mkv", shifted, "out.srt", "--json", "--force-audio"]),
        ("list tracks without probe", ["--list-tracks", "missing.mkv", "--json"]),
        ("legacy separator", ["--", ref, shifted, "out.srt"]),
        ("stage timing report", [ref, shifted, "out.srt", "--timings", "--json", "--dry-run"]),
        ("version", ["--version"]),
    ]
    two_cues = "1\r\n00:00:01,000 --> 00:00:02,000\r\nCafé\r\n\r\n2\n00:00:03,000 --> 00:00:04,000\nB\n"
    (root / "two.srt").write_bytes(two_cues.encode())
    for name, contents in {
        "utf8-bom.srt": b"\xef\xbb\xbf" + two_cues.encode(),
        "utf16.srt": two_cues.replace("Café", "élan").encode("utf-16"),
        "cp1252.srt": two_cues.encode("cp1252"),
        "missing-blank.srt": two_cues.replace("\r\n\r\n2", "\r\n2").encode(),
        "malformed.srt": b"not a subtitle",
        "in.ass": b"[Events]\r\nFormat: Start, End, Text\r\nDialogue: 0:00:02.00,0:00:03.00,A\r\nDialogue: 0:00:04.00,0:00:05.00,B",
        "in.sub": b"{1}{1}30.000\r\n{60}{90}A\r\n{120}{150}B",
        "in.idx": b"id: en, index: 0\r\ntimestamp: 00:00:02:000, filepos: 000000010\r\ntimestamp: 00:00:04:000, filepos: 000000020",
    }.items():
        (root / name).write_bytes(contents)
        cases.append((name, ["two.srt", name, f"out{Path(name).suffix}", "-l", "-g", "--json"]))

    env = dict(os.environ, RUSTCUE_FFMPEG_PATH=str(root / "missing-ffmpeg"),
               RUSTCUE_FFPROBE_PATH=str(root / "missing-ffprobe"))
    for label, args in cases:
        outputs = [root / arg for arg in args if arg.startswith("out.")]
        observed = []
        for executable in (before, after):
            for path in outputs:
                path.unlink(missing_ok=True)
                if label in ("replacement", "refusal", "dry run"):
                    path.write_bytes(b"existing output\r\n")
            process = run(executable, root, args, env)
            observed.append((
                process.returncode, process.stdout,
                re.sub(rb"(?<==)[0-9]+\.[0-9]+ms", b"TIME", process.stderr) if "--timings" in args else process.stderr,
                [path.read_bytes() if path.exists() else None for path in outputs],
            ))
        for field, left, right in zip(("exit", "stdout", "stderr", "output files"), *observed):
            assert left == right, (label, field, left, right)
    # Help differs from 0.5.2 on purpose: it now describes batch mode.
    for args in ([], ["--help"], ["-h"]):
        old, new = (run(executable, root, args, env) for executable in (before, after))
        assert (old.returncode, old.stderr) == (new.returncode, new.stderr), args
        assert b"--out-dir" in new.stdout, args
    print(f"{len(cases)} legacy invocations matched exit, stdout, stderr and destination bytes")


def check_media(before, after, root, ffmpeg, ffprobe):
    # Synthetic harmonics and silences provide repeatable detector input.
    speech = [(1, 2), (4, 5), (8, 10), (13, 15)]
    rate = 8000
    with wave.open(str(root / "talk.wav"), "wb") as audio:
        audio.setparams((1, 2, rate, 0, "NONE", ""))
        data = bytearray()
        for tick in range(17 * rate):
            time = tick / rate
            voice = 0
            if any(start <= time < end for start, end in speech):
                phase = math.tau * 140 * time
                envelope = 0.6 + 0.4 * math.sin(math.tau * 4 * time)
                voice = int(9000 * envelope * sum(math.sin(phase * h) / h for h in range(1, 21)))
            data.extend(struct.pack("<h", voice))
        audio.writeframes(data)
    write_srt(root / "embedded.srt", [(a * 1000, b * 1000, "A cue") for a, b in speech])
    write_srt(root / "track.srt", [(a * 1000 + 800, b * 1000 + 800, "A cue") for a, b in speech])
    fixture = subprocess.run([ffmpeg, "-hide_banner", "-loglevel", "error", "-i", "talk.wav",
                              "-i", "embedded.srt", "-c:a", "pcm_s16le", "-c:s", "srt", "talk.mkv"],
                             cwd=root, capture_output=True, timeout=60)
    assert fixture.returncode == 0, fixture.stderr
    env = dict(os.environ, RUSTCUE_FFMPEG_PATH=str(ffmpeg), RUSTCUE_FFPROBE_PATH=str(ffprobe))
    dest = root / "media.srt"
    cases = [
        ["talk.wav", "track.srt", dest.name, "--force-audio", "--allow-low-confidence", "--json", "-lg"],
        ["talk.mkv", "track.srt", dest.name, "--allow-low-confidence", "--json", "-lg"],
        ["talk.mkv", "track.srt", dest.name, "--subtitle-track", "1", "--json", "-lg"],
        ["--list-tracks", "talk.mkv", "--json"],
    ]
    for args in cases:
        observed = []
        for exe in (before, after):
            dest.unlink(missing_ok=True)
            process = run(exe, root, args, env)
            assert process.returncode == 0, (args, process.stdout, process.stderr)
            observed.append((process.stdout, process.stderr, dest.read_bytes() if dest.exists() else None))
        assert observed[0] == observed[1], (args, observed)

    series = root / "series"
    series.mkdir()
    (series / "talk.mkv").write_bytes((root / "talk.mkv").read_bytes())
    incoming, backup = series / "talk.srt", series / "talk.srt.bak"
    original = (root / "track.srt").read_bytes()
    for flags in (["--dry-run"], []):
        observed = []
        for exe in (before, after):
            backup.unlink(missing_ok=True)
            incoming.write_bytes(original)
            process = run(exe, root, ["--folder", "series", "-lg", *flags], env)
            assert process.returncode == 0, process.stderr
            assert backup.exists() == (not flags), process.stderr
            observed.append((process.stdout, process.stderr, incoming.read_bytes(),
                             backup.read_bytes() if backup.exists() else None))
        assert observed[0] == observed[1], observed

    expected = run(before, root, cases[0], env)
    assert expected.returncode == 0, expected.stderr
    expected_json = json.loads(expected.stdout)
    (root / "track2.srt").write_bytes(original)
    (root / "audio-out").mkdir()
    batch = run(after, root, ["talk.wav", "--out-dir", "audio-out", "track.srt", "track2.srt",
                             "--force-audio", "--allow-low-confidence", "--json", "-lg"], env)
    assert batch.returncode == 0, (batch.stdout, batch.stderr)
    assert batch.stderr.count(b"reference: audio") == 1, batch.stderr
    for file in json.loads(batch.stdout)["files"]:
        assert (root / file["output_path"]).read_bytes() == dest.read_bytes()
        for key in ("reference", "fps_scale", "offsets_ms", "split_count", "confidence", "warnings"):
            assert file[key] == expected_json[key], key
    print("6 legacy media/folder invocations matched, including backup bytes; 2 audio batch files matched one reference preparation")


def benchmark(before, after, root, samples, shared):
    root.mkdir()
    cases = list(generated_cases(root, 100))
    if shared:
        reference = cases[0].reference
        expected = cases[0].expected
        for index, case in enumerate(cases):
            delay = 1000 + index * 20
            write_srt(case.incoming, [(start + delay, end + delay, text) for start, end, text in expected])
            case.reference, case.expected = reference, expected

    raw = {mode: [] for mode in ("installed_single", "candidate_single", "candidate_batch")}
    for sample in range(-1, samples):
        # Alternate which invocation pattern runs first, excluding one warm-up.
        modes = list(raw)
        rotation = max(sample, 0) % len(modes)
        outputs = {}
        corrections = {}
        flags = ["--json"] if sample < 0 else []
        for mode in modes[rotation:] + modes[:rotation]:
            destination = root / f"trial-{sample}-{mode}"
            destination.mkdir()
            jobs = [
                {"reference": str(case.reference.relative_to(root)), "input": str(case.incoming.relative_to(root)),
                 "output": str((destination / case.incoming.name).relative_to(root))}
                for case in cases
            ]
            if shared:
                batch_args = [jobs[0]["reference"], f"--out-dir={destination.name}", *[job["input"] for job in jobs]]
            else:
                manifest = root / "jobs.json"
                manifest.write_text(json.dumps({"schema_version": 1, "jobs": jobs}), encoding="utf-8")
                batch_args = ["--batch", "--manifest", manifest.name]
            start = perf_counter()
            if mode == "candidate_batch":
                processes = [run(after, root, [*batch_args, *flags])]
            else:
                executable = before if mode == "installed_single" else after
                processes = [
                    run(executable, root, [job["reference"], job["input"], job["output"], *flags])
                    for job in jobs
                ]
            elapsed = perf_counter() - start
            failed = next(((i, p) for i, p in enumerate(processes) if p.returncode != 0), None)
            assert failed is None, (mode, sample, failed)
            if sample >= 0:
                assert all(not p.stdout for p in processes)
                raw[mode].append(elapsed)
            else:
                reports = [json.loads(p.stdout) for p in processes]
                if mode == "candidate_batch":
                    reports = reports[0]["files"]
                    assert all(report["index"] == index and report["exit_code"] == 0
                               and report["status"] == "written" for index, report in enumerate(reports))
                keys = ("written", "reference", "fps_scale", "offsets_ms", "split_count", "confidence", "warnings")
                corrections[mode] = [tuple(report[field] for field in keys) for report in reports]
            files = [root / job["output"] for job in jobs]
            outputs[mode] = [file.read_bytes() for file in files]
            for case, file in zip(cases, files):
                actual = read_srt(file)
                assert len(actual) == len(case.expected), file
                assert all(a[2] == e[2] and max(abs(a[0] - e[0]), abs(a[1] - e[1])) <= 500
                           for a, e in zip(actual, case.expected)), file
        assert outputs["installed_single"] == outputs["candidate_single"] == outputs["candidate_batch"]
        if corrections:
            assert corrections["installed_single"] == corrections["candidate_single"] == corrections["candidate_batch"]
    return {mode: {"median_s": statistics.median(values), "min_s": min(values), "max_s": max(values),
                   "samples_s": values} for mode, values in raw.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--samples", type=int, default=0, help="timed samples per benchmark after warm-up")
    parser.add_argument("--ffmpeg", type=Path)
    parser.add_argument("--ffprobe", type=Path)
    args = parser.parse_args()
    if bool(args.ffmpeg) != bool(args.ffprobe) or args.samples < 0:
        parser.error("provide both media tool paths and a nonnegative sample count")
    before, after = args.before.resolve(strict=True), args.after.resolve(strict=True)
    for exe in (before, after):
        print(f"{exe}: {hashlib.sha256(exe.read_bytes()).hexdigest()}")
    with tempfile.TemporaryDirectory(prefix="rustcue-compare-") as scratch:
        root = Path(scratch)
        check_legacy(before, after, root)
        if args.ffmpeg:
            check_media(before, after, root, args.ffmpeg.resolve(strict=True), args.ffprobe.resolve(strict=True))
        if args.samples:
            results = {
                label: benchmark(before, after, root / label, args.samples, shared)
                for label, shared in [("distinct", False), ("shared", True)]
            }
            print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
