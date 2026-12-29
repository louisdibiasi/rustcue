"""Compare release CLI bytes and collect alternating paired timings."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import statistics
import subprocess
import tempfile
import time
import wave


def srt(spans):
    def stamp(ms):
        return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02},{ms % 1000:03}"
    return "".join(f"{i}\n{stamp(a)} --> {stamp(b)}\nDialogue {i}\n\n"
                   for i, (a, b) in enumerate(spans, 1)).encode()


def fixtures(ffmpeg):
    for name, count, low, high in [("tiny", 60, 2100, 12000), ("feature", 850, 2200, 10400),
                                  ("sparse", 160, 90000, 270000), ("long", 1350, 14000, 28000),
                                  ("wide", 420, 130000, 390000)]:
        rng = random.Random(278)
        start = 12000
        spans = []
        for _ in range(count):
            start += rng.randrange(low, high)
            spans.append((start, start + rng.randrange(450, 2000)))
        Path(f"{name}.srt").write_bytes(srt(spans))
        Path(f"{name}-in.srt").write_bytes(srt((a + 2800, b + 2800) for a, b in spans))
        if name == "tiny":
            Path("cut.srt").write_bytes(srt((a + (2800 if i < 30 else 7200),
                                            b + (2800 if i < 30 else 7200))
                                           for i, (a, b) in enumerate(spans)))
        if name in ("tiny", "wide"):
            Path(f"{name}-drift.srt").write_bytes(srt((round(a * 24 / 25) + 1337, round(b * 24 / 25) + 1337)
                                                     for a, b in spans))
    Path("short.srt").write_bytes(srt([(1000, 2000), (3000, 4000)]))
    Path("utf16.srt").write_bytes(srt([(2000, 3000), (4000, 5000)]).decode()
                                   .replace("Dialogue", "Café").replace("\n", "\r\n", 4).encode("utf-16"))
    Path("malformed.srt").write_bytes(b"not a subtitle\n")
    Path("shift.ass").write_bytes(("[Script Info]\r\nTitle: Test\r\n\r\n[Events]\r\n"
                                  "Format: Style, End, Start, Text\r\n"
                                  "Dialogue: Default,0:00:03.00,0:00:02.00,Café\r\n"
                                  "Dialogue: Default,0:00:05.00,0:00:04.00,B").encode())
    Path("shift.sub").write_bytes("{1}{1}30.000\r\n{60}{90}{y:i}Café\r\n{120}{150}B".encode())
    Path("short.idx").write_bytes(b"timestamp: 00:00:01:000\ntimestamp: 00:00:02:000\n")
    Path("shift.idx").write_bytes(b"id: en, index: 0\r\ntimestamp: 00:00:03:000, filepos: 000000010\r\n"
                                  b"timestamp: 00:00:04:000, filepos: 000000020")
    tone = (b"\x00\x24" * 13 + b"\x00\xdc" * 13) * 300
    for minutes in (2, 30):
        spans = []
        with wave.open(f"audio{minutes}.wav", "wb") as audio:
            audio.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
            for sec in range(minutes * 60 // 6):
                lead = 800 + sec % 7 * 250
                audio.writeframesraw(bytes(lead * 2) + tone + bytes((48000 - lead) * 2 - len(tone)))
                start = sec * 6000 + lead // 8
                spans.append((start, start + len(tone) // 16))
        Path(f"audio{minutes}.srt").write_bytes(srt((a + 2800, b + 2800) for a, b in spans))
    subprocess.run([ffmpeg, "-v", "error", "-i", "audio2.wav", "-itsoffset", "0.3", "-i", "audio2.wav",
                    "-i", "audio2.srt", "-map", "0:a", "-map", "1:a", "-map", "2:s", "-c:a", "aac",
                    "-metadata:s:a:0", "title=Audio Description", "-disposition:a:1", "default",
                    "-c:s", "srt", "tracks.mkv"], check=True)
    Path("truncated.wav").write_bytes(Path("audio2.wav").read_bytes()[:37000])


def run(exe, args, env, folder=False, overwrite=False, stages=None):
    dest = Path(args[2]) if len(args) > 2 and args[2].startswith("out.") else Path("out.srt")
    dest.unlink(missing_ok=True)
    if overwrite:
        dest.write_bytes(b"existing destination\n")
    if folder:
        for path in Path("folder").iterdir():
            if path.suffix != ".mkv":
                path.unlink()
        Path("folder/film.srt").write_bytes(Path("audio2.srt").read_bytes())
    then = time.perf_counter_ns()
    command = [exe, *args]
    if stages is not None:
        command.append("--timings")
    p = subprocess.run(command, capture_output=True, env=env, timeout=60)
    ms = (time.perf_counter_ns() - then) / 1e6
    stderr = p.stderr
    if stages is not None:
        lines = stderr.splitlines(keepends=True)
        timing, = (line for line in lines if line.startswith(b"timing: "))
        stages.append({key: float(value.removesuffix("ms"))
                       for key, value in (field.split("=") for field in timing.decode().split()[1:])})
        stderr = b"".join(line for line in lines if line != timing)
    paths = sorted(Path("folder").iterdir()) if folder else [dest]
    files = [(str(f), f.read_bytes()) for f in paths if f.is_file() and f.suffix != ".mkv"]
    return (p.returncode, p.stdout, stderr, files), ms


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("installed", "before", "ffmpeg", "ffprobe", "results"):
        parser.add_argument("--" + flag, required=True, type=Path)
    parser.add_argument("--after", type=Path)
    parser.add_argument("--profile-variant", type=Path)
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--stages", action="store_true", help="collect --timings for successful sync benchmarks")
    parser.add_argument("--allow-batch-help", action="store_true",
                        help="compare help against the baseline build with the pre-existing batch help")
    args = parser.parse_args()
    releases = {"before": args.before.resolve()}
    if args.after:
        releases["after"] = args.after.resolve()
    if args.profile_variant:
        releases["profile-variant"] = args.profile_variant.resolve()
    installed = args.installed.resolve()
    ffmpeg, ffprobe = args.ffmpeg.resolve(), args.ffprobe.resolve()
    results_path = args.results.resolve()
    env = {**os.environ, "RUSTCUE_FFMPEG_PATH": str(ffmpeg), "RUSTCUE_FFPROBE_PATH": str(ffprobe)}
    benchmark = {"version": ["--version"]}
    for name in ("tiny", "feature", "sparse", "long"):
        benchmark[name] = [f"{name}.srt", f"{name}-in.srt", "out.srt"]
    benchmark["sparse-nosplit"] = [*benchmark["sparse"], "--no-split"]
    benchmark["wide-fps-drift"] = ["wide.srt", "wide-drift.srt", "out.srt", "--no-split",
                                  "--json", "--allow-low-confidence"]
    for name in ("audio2", "audio30"):
        benchmark[name] = [f"{name}.wav", f"{name}.srt", "out.srt", "--force-audio", "--allow-low-confidence"]
    benchmark["audio-default"] = ["audio2.wav", "audio2.srt", "out.srt", "--json", "--allow-low-confidence"]
    compare = {**benchmark, "help": ["--help"], "no-args": [], "unknown-option": ["--no-such-option"],
               "cut-exact": ["tiny.srt", "cut.srt", "out.srt", "-O", "0", "--json", "--allow-low-confidence"],
               "drift": ["tiny.srt", "tiny-drift.srt", "out.srt", "--json"],
               "utf16": ["short.srt", "utf16.srt", "out.srt", "-l", "-g"],
               "malformed": ["short.srt", "malformed.srt", "out.srt", "--json"],
               "ass": ["short.srt", "shift.ass", "out.ass", "-l", "-g"],
               "microdvd": ["short.srt", "shift.sub", "out.sub", "-l", "-g"],
               "idx": ["short.idx", "shift.idx", "out.idx", "-l", "-g"],
               "dry-run": [*benchmark["tiny"], "--json", "--dry-run"],
               "max-offset": [*benchmark["tiny"], "--json", "--max-offset", "0"],
               "missing": ["missing.srt", "tiny-in.srt", "out.srt", "--json"],
               "overwrite": [*benchmark["tiny"], "--json"],
               "audio-extract": ["audio2.wav", "_", "out.srt", "--force-audio"],
               "mkv-default": ["tracks.mkv", "audio2.srt", "out.srt", "--json"],
               "mkv-subtitle": ["tracks.mkv", "audio2.srt", "out.srt", "--subtitle-track", "2", "--json"],
               "mkv-audio": ["tracks.mkv", "audio2.srt", "out.srt", "--index", "0", "--json"],
               "mkv-no-track": ["tracks.mkv", "audio2.srt", "out.srt", "--index", "4", "--json"],
               "tracks": ["--list-tracks", "tracks.mkv"],
               "tracks-json": ["--list-tracks", "tracks.mkv", "--json"],
               "truncated": ["truncated.wav", "audio2.srt", "out.srt", "--force-audio", "--json"],
               "folder": ["--folder", "folder"]}
    evidence = {"exact": {}, "ms": {}, "stages_ms": {}, "installed_differences": {}, "sha256": {
        label: hashlib.sha256(path.read_bytes()).hexdigest()
        for label, path in {"installed": installed, **releases}.items()
    }}
    expected_benchmark = {}
    base_dir = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="rustcue-diff-") as work:
        os.chdir(work)
        try:
            fixtures(str(ffmpeg))
            Path("folder").mkdir()
            Path("folder/film.mkv").hardlink_to("tracks.mkv")
            for name, command in compare.items():
                initial = {"folder": name == "folder", "overwrite": name == "overwrite"}
                expected, _ = run(installed, command, env, **initial)
                if name in ("help", "no-args") and args.allow_batch_help:
                    baseline, _ = run(releases["before"], command, env, **initial)
                    if baseline != expected:
                        assert baseline[0] == expected[0] and baseline[2:] == expected[2:]
                        assert b"Batch usage:" in baseline[1]
                        evidence["installed_differences"][name] = "baseline already includes batch help"
                        expected = baseline
                for label, exe in releases.items():
                    actual, _ = run(exe, command, env, **initial)
                    for field, old, new in zip(("exit", "stdout", "stderr", "files"), expected, actual):
                        if old != new:
                            raise AssertionError(f"{name} {label} {field}: {old!r} != {new!r}"[:2000])
                evidence["exact"][name] = {"exit": expected[0], "files": [f for f, _ in expected[3]]}
                if name in benchmark:
                    expected_benchmark[name] = expected
            for name, command in benchmark.items():
                samples = {key: [] for key in releases}
                stages = {key: [] for key in releases} if args.stages and name != "version" else {}
                order = list(releases)
                for i in range(args.runs):
                    for label in order:
                        actual, ms = run(releases[label], command, env, stages=stages.get(label))
                        if actual[0] != 0 or ("out.srt" in command and not actual[3]):
                            raise RuntimeError(f"{name} failed: {actual[:3]}")
                        if actual != expected_benchmark[name]:
                            raise AssertionError(f"{name} {label} changed output in run {i + 1}")
                        samples[label].append(ms)
                    order = order[1:] + order[:1]
                evidence["ms"][name] = samples
                if stages:
                    evidence["stages_ms"][name] = stages
                if args.runs:
                    print(name, {k: tuple(round(x, 2) for x in (statistics.median(v), min(v), max(v)))
                                 for k, v in samples.items()}, flush=True)
        finally:
            os.chdir(base_dir)
    results_path.write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
