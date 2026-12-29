"""Build the release program with profile-guided optimization (PGO).

Builds an instrumented program, runs it on generated subtitles and audio, and builds the program again
with the recorded profile. Then it runs both programs on the same jobs and fails unless every output
is byte-identical. The training data is generated here and is separate from the benchmark data.

    python bench/pgo.py --target x86_64-pc-windows-msvc

The result is target/<target>/release/rustcue. Needs the rustup component "llvm-tools", or --profdata.
"""

from __future__ import annotations

import argparse
import array
import json
import math
import os
import random
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXE = ".exe" if os.name == "nt" else ""
Cue = tuple[int, int]


def cues(rng: random.Random, count: int) -> list[Cue]:
    result, end = [], 4000
    for _ in range(count):
        start = end + rng.choice((rng.randrange(80, 900), rng.randrange(900, 9000)))
        end = start + rng.randrange(600, 5200)
        result.append((start, end))
    return result


def stamp(ms: int, separator: str = ",") -> str:
    ms = max(0, ms)
    return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02}{separator}{ms % 1000:03}"


def srt(timeline: list[Cue]) -> str:
    texts = ("Where were you?", "I was at home.", "Again?", "Every single night.", "(door closes)", "Stop it.",
             "- No.\n- Yes, I think so.", "\u266a a song \u266a", "It's caf\u00e9 time.")
    return "".join(
        f"{i + 1}\n{stamp(start)} --> {stamp(end)}\n{texts[i % len(texts)]}\n\n"
        for i, (start, end) in enumerate(timeline)
    )


def ass(timeline: list[Cue]) -> str:
    header = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Text\n"
    return header + "".join(
        f"Dialogue: 0,{stamp(start, '.')[1:-1]},{stamp(end, '.')[1:-1]},Default,Line {i}\n"
        for i, (start, end) in enumerate(timeline)
    )


def voice(timeline: list[Cue]) -> bytes:
    """8 kHz mono PCM with a voice-like sound during every cue."""
    rate = 8000
    period = [
        int(9000 * (0.6 + 0.4 * math.sin(math.tau * 4 * t / rate))
            * sum(math.sin(math.tau * 140 * h * t / rate) / h for h in range(1, 21)) / 2)
        for t in range(rate)
    ]
    samples = array.array("h", bytes(2 * rate * (timeline[-1][1] // 1000 + 3)))
    for start, end in timeline:
        for index in range(start * 8, end * 8):
            samples[index] = period[index % rate]
    if sys.byteorder == "big":
        samples.byteswap()
    return samples.tobytes()


def prepare(folder: Path) -> list[list[str]]:
    """Write the training files and return the command lines. Every output name starts with "out"."""
    rng = random.Random(2047)
    jobs: list[list[str]] = [["--version"], ["--help"]]
    changes = {
        "delay": lambda ms: ms + 1700,
        "jump": lambda ms: ms - 2600 if ms > 700_000 else ms + 900,
        "rate": lambda ms: round(ms * 25 / 23.976) + 400,
    }
    batch = []
    for size in (24, 90, 420, 760, 1100):
        timeline = cues(rng, size)
        (folder / f"ref{size}.srt").write_text(srt(timeline), encoding="utf-8")
        for name, change in changes.items():
            source = f"{name}{size}.srt"
            # Real files differ in more than one offset: drop and trim a few cues.
            moved = [(change(a) + rng.randrange(-40, 40), change(b)) for a, b in timeline if rng.random() > 0.04]
            (folder / source).write_text(srt(moved), encoding="utf-8")
            jobs.append([f"ref{size}.srt", source, f"out-{source}", "--allow-low-confidence", "--json"])
            batch.append({"reference": f"ref{size}.srt", "input": source, "output": f"out-batch-{source}"})
    (folder / "delay.ass").write_text(ass([(a + 1200, b + 1200) for a, b in cues(rng, 300)]), encoding="utf-8")
    jobs.append(["ref420.srt", "delay.ass", "out-delay.ass", "--allow-low-confidence"])
    jobs.append(["ref420.srt", "jump420.srt", "out-full.srt", "-O", "0", "--allow-low-confidence"])
    jobs.append(["ref760.srt", "delay760.srt", "out-fixed.srt", "--no-split", "-g", "--allow-low-confidence"])
    (folder / "jobs.json").write_text(json.dumps({"schema_version": 1, "jobs": batch}), encoding="utf-8")
    jobs.append(["--batch", "--manifest", "jobs.json", "--json", "--allow-low-confidence"])

    timeline = cues(rng, 170)
    (folder / "audio.pcm").write_bytes(voice(timeline))
    (folder / "audio.mkv").write_bytes(b"the stand-in tools read audio.pcm instead")
    for name in ("delay", "jump"):
        moved = [(changes[name](a), changes[name](b)) for a, b in timeline]
        (folder / f"{name}-audio.srt").write_text(srt(moved), encoding="utf-8")
        jobs.append(["audio.mkv", f"{name}-audio.srt", f"out-{name}-audio.srt", "--allow-low-confidence", "--json"])
    return jobs


def run_jobs(program: Path, folder: Path, jobs: list[list[str]], tools: Path) -> list[object]:
    """Run every job and return all results, so that two programs can be compared."""
    env = dict(os.environ, RUSTCUE_FFMPEG_PATH=str(tools), RUSTCUE_FFPROBE_PATH=str(tools),
               PGO_TRAINING_PCM=str(folder / "audio.pcm"))
    results: list[object] = []
    for job in jobs:
        process = subprocess.run([program, *job], cwd=folder, env=env, capture_output=True, timeout=600)
        if process.returncode != 0:
            raise SystemExit(f"{program} failed on {job}: {process.stderr.decode(errors='replace')}")
        results += [process.stdout, process.stderr]
    for path in sorted(folder.glob("out*")):
        results += [path.name, path.read_bytes()]
        path.unlink()
    return results


def cargo_build(target: str, target_dir: Path, flag: str) -> Path:
    # Cargo ignores the variable for one target if RUSTFLAGS is set, so extend that variable.
    variable = f"CARGO_TARGET_{target.upper().replace('-', '_')}_RUSTFLAGS"
    if os.environ.get("RUSTFLAGS") or os.environ.get("CARGO_ENCODED_RUSTFLAGS"):
        raise SystemExit(f"set {variable} instead of RUSTFLAGS")
    if " " in flag:
        raise SystemExit(f"cargo splits these flags at spaces: '{flag}'; use --work with another folder")
    env = dict(os.environ)
    env[variable] = f"{env.get(variable, '')} {flag}".strip()
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "rustcue", "--target", target,
                    "--target-dir", str(target_dir)], cwd=ROOT, env=env, check=True)
    return target_dir / target / "release" / f"rustcue{EXE}"


def find_profdata() -> Path:
    query = ["rustc", "--print", "target-libdir"]
    libdir = Path(subprocess.run(query, cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip())
    tool = libdir.parent / "bin" / f"llvm-profdata{EXE}"
    if not tool.is_file():
        raise SystemExit(f"'{tool}' is missing; run: rustup component add llvm-tools")
    return tool


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--target", required=True, help="target triple; it must run on this computer")
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target", help="where the final build goes")
    parser.add_argument("--profdata", type=Path, help="path of llvm-profdata if the rustup component is missing")
    parser.add_argument("--work", type=Path, help="parent of the temporary folder; its path must not have spaces")
    args = parser.parse_args()
    profdata = args.profdata or find_profdata()

    with tempfile.TemporaryDirectory(prefix="rustcue-pgo-", dir=args.work) as scratch:
        work = Path(scratch).resolve()
        training, raw = work / "training", work / "raw"
        training.mkdir()
        tools = work / f"fake_media_tools{EXE}"
        subprocess.run(["rustc", "--edition", "2024", "-O", ROOT / "bench" / "fake_media_tools.rs", "-o", tools],
                       cwd=work, check=True)
        jobs = prepare(training)

        instrumented = cargo_build(args.target, work / "instrumented", f"-Cprofile-generate={raw}")
        expected = run_jobs(instrumented, training, jobs, tools)
        profiles = sorted(raw.glob("*.profraw"))
        if not profiles:
            raise SystemExit("the instrumented program wrote no profile")
        profile = work / "rustcue.profdata"
        subprocess.run([profdata, "merge", "-o", profile, *profiles], check=True)

        optimized = cargo_build(args.target, args.target_dir.resolve(), f"-Cprofile-use={profile}")
        actual = run_jobs(optimized, training, jobs, tools)
        if actual != expected:
            raise SystemExit("the optimized program gives different results")
        print(f"{optimized}: {len(jobs)} jobs give identical results with and without the profile")


if __name__ == "__main__":
    main()
