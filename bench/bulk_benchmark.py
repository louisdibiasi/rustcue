"""Compare three installed subtitle sync CLIs on the same local files, serially."""

import argparse
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import shutil
import subprocess
from time import perf_counter


ROOT = Path(__file__).resolve().parent
ENGINES = ("rustcue", "alass", "ffsubsync", "lapse", "suba")
TOLERANCE_MS = 500
STAMP = r"(\d+:[0-5]\d:[0-5]\d[,.]\d{3})"
TIMING = re.compile(rf"{STAMP}[ \t]+-->[ \t]+{STAMP}(?:[ \t]+.*)?")


@dataclass
class Case:
    name: str
    reference: Path
    incoming: Path
    truth: Path
    expected: list


def milliseconds(stamp):
    hours, minutes, seconds, fraction = map(int, re.split("[:,.]", stamp))
    return ((hours * 60 + minutes) * 60 + seconds) * 1000 + fraction


def timestamp(ms):
    return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02},{ms % 1000:03}"


def read_srt(path):
    cues = []
    for block in re.split(r"\n[ \t]*\n", path.read_text(encoding="utf-8-sig").strip()):
        lines = block.splitlines()
        match = TIMING.fullmatch(lines[1].strip()) if len(lines) >= 3 and lines[0].strip().isdigit() else None
        if match is None:
            raise ValueError(f"{path.name}: invalid SRT block {len(cues) + 1}")
        start, end = map(milliseconds, match.groups())
        caption = " ".join(" ".join(lines[2:]).split())
        if end <= start or not caption:
            raise ValueError(f"{path.name}: empty text or invalid duration at cue {len(cues) + 1}")
        cues.append((start, end, caption))
    return cues


def captions(cues):
    return [text for _, _, text in cues]


def write_srt(path, cues):
    path.write_text("".join(
        f"{index}\n{timestamp(start)} --> {timestamp(end)}\n{caption}\n\n"
        for index, (start, end, caption) in enumerate(cues, 1)
    ), encoding="utf-8")


def generated_cases(folder, count):
    inputs = folder / "inputs"
    inputs.mkdir()
    rng = random.Random(278)
    for index in range(count):
        kind = ("offset", "drift", "jump", "aligned")[index % 4]
        name = f"{index + 1:03d}-{kind}"
        truth = inputs / f"{name}.truth.srt"
        incoming = inputs / f"{name}.input.srt"
        expected, shifted = [], []
        start = 12000
        for cue in range(45 + index % 36):
            start += rng.randrange(2100, 12000)
            end = start + rng.randrange(450, 2000)
            caption = f"Dialogue cue {cue + 1}"
            expected.append((start, end, caption))
            delay = (2800, -4100, 9200)[index % 3] if kind != "aligned" else 0
            if kind == "jump" and cue >= 20:
                delay += 7000
            scale = 25 / 24 if kind == "drift" else 1
            shifted.append((round(start * scale) + delay, round(end * scale) + delay, caption))
        write_srt(truth, expected)
        write_srt(incoming, shifted)
        yield Case(name, truth, incoming, truth, expected)


def manifest_cases(manifest, count):
    entries = json.loads(manifest.read_text(encoding="utf-8-sig"))
    if not isinstance(entries, list) or len(entries) < count:
        raise ValueError(f"manifest must contain at least {count} cases")
    names, inputs = set(), set()
    for entry in entries[:count]:
        name = entry["id"]
        if not re.fullmatch(r"[A-Za-z0-9_-]+", name) or name.casefold() in names:
            raise ValueError(f"invalid or duplicate case ID: {name}")
        reference, incoming, truth = (
            (manifest.parent / entry[key]).resolve(strict=True)
            for key in ("reference", "input", "truth")
        )
        if not all(path.is_file() for path in (reference, incoming, truth)):
            raise ValueError(f"{name}: expected local files")
        if incoming in inputs or incoming == reference:
            raise ValueError(f"{name}: reuse of input file or input used as its own reference")
        if incoming.suffix.lower() != ".srt" or truth.suffix.lower() != ".srt":
            raise ValueError(f"{name}: input and truth must be SRT files")
        expected = read_srt(truth)
        if captions(read_srt(incoming)) != captions(expected):
            raise ValueError(f"{name}: input and truth must contain the same cue text in the same order")
        names.add(name.casefold())
        inputs.add(incoming)
        yield Case(name, reference, incoming, truth, expected)


def find_tool(name, args, env):
    requested = getattr(args, name)
    aliases = {"rustcue": ("rustcue",), "alass": ("alass-cli", "alass"), "ffsubsync": ("ffsubsync", "ffs"),
               "lapse": ("lapse",), "suba": ("suba",)}
    candidates = (requested,) if requested else aliases[name]
    for candidate in candidates:
        executable = shutil.which(candidate)
        if executable is None and Path(candidate).is_file():
            executable = candidate
        if executable is None:
            continue
        # Windows runs batch files through cmd, which would read manifest paths as commands.
        if Path(executable).suffix.lower() in (".bat", ".cmd"):
            return {"status": "skipped", "reason": f"batch files are not supported: {executable}"}
        command = [str(Path(executable).resolve())]
        try:
            version = subprocess.run(
                command + ["--help" if name == "suba" else "--version"], capture_output=True, timeout=15, env=env,
                text=True, encoding="utf-8", errors="replace",
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            return {"status": "skipped", "reason": str(error)}
        if version.returncode == 0:
            label = (version.stdout.strip() or version.stderr.strip() or "version unavailable").splitlines()[0]
            if name == "suba":
                label = "suba (no --version flag)"
            return {"status": "available", "command": command, "version": label}
        return {"status": "skipped", "reason": f"{command[0]} --version exited {version.returncode}: {version.stderr.strip()}"}
    return {"status": "skipped", "reason": f"executable unavailable ({', '.join(candidates)})"}


def measure(case, name, tool, folder, timeout, env):
    output = folder / f"{case.name}.srt"
    paths = [str(case.reference), str(case.incoming), str(output)]
    if name == "ffsubsync":
        paths = [paths[0], "-i", paths[1], "-o", paths[2]]
    elif name == "lapse":
        paths = [paths[0], paths[1], "--output", paths[2], "--no-backup", "--no-cache"]
    elif name == "suba":
        paths = [paths[1], paths[0], "-o", paths[2], "--no-cache"]
    command = tool["command"] + paths
    row = {"case": case.name, "command": command, "correct": False, "exit_code": None}
    log = b""
    start = perf_counter()
    try:
        run = subprocess.run(command, cwd=folder, capture_output=True, timeout=timeout, env=env)
        row.update(exit_code=run.returncode, status="exit_error" if run.returncode else "written")
        log = run.stdout + b"\n" + run.stderr
    except subprocess.TimeoutExpired as error:
        row.update(status="timeout", error=f"exceeded {timeout:g} s")
        log = (error.stdout or b"") + b"\n" + (error.stderr or b"")
    except OSError as error:
        row.update(status="launch_error", error=str(error))
    row["wall_seconds"] = perf_counter() - start
    output.with_suffix(".log").write_bytes(log)

    if row["status"] == "written":
        try:
            actual = read_srt(output)
            if captions(actual) != captions(case.expected):
                raise ValueError("cue count, text or order differs from truth")
        except (OSError, ValueError) as error:
            row.update(status="invalid_output", error=str(error))
        else:
            errors = [
                max(abs(start - expected_start), abs(end - expected_end))
                for (start, end, _), (expected_start, expected_end, _) in zip(actual, case.expected)
            ]
            worst = max(errors)
            row.update(max_error_ms=worst, correct=worst <= TOLERANCE_MS,
                       cues_within_tolerance=sum(error <= TOLERANCE_MS for error in errors),
                       cues=len(errors))
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True, help="New directory name inside this script's directory")
    parser.add_argument("--count", type=int, default=100, help="Number of input files (default 100)")
    parser.add_argument("--manifest", type=Path, help="Local JSON case array, otherwise generate subtitle-only cases")
    parser.add_argument("--timeout", type=float, default=180, help="Seconds per invocation (default 180)")
    for name in ENGINES:
        parser.add_argument(f"--{name}", help=f"Path to installed {name} executable, otherwise search PATH")
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", args.run):
        parser.error("--run must be a simple directory name")
    if not 1 <= args.count <= 100 or not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--count must be 1–100 and --timeout must be positive and finite")

    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONIOENCODING="utf-8")
    tools = {name: find_tool(name, args, env) for name in ENGINES}
    folder = ROOT / args.run
    try:
        if args.manifest:
            cases = list(manifest_cases(args.manifest.resolve(), args.count))
        folder.mkdir()
        if not args.manifest:
            cases = list(generated_cases(folder, args.count))
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))

    active = []
    for name, tool in tools.items():
        tool["trials"] = []
        if tool["status"] == "available":
            active.append(name)
            (folder / name).mkdir()
            print(f"{name}: {tool['version']}", flush=True)
        else:
            print(f"{name}: skipped ({tool['reason']})", flush=True)

    # Rotate first/last position to distribute startup and filesystem cache effects.
    for index, case in enumerate(cases):
        if not active:
            break
        first = index % len(active)
        for name in active[first:] + active[:first]:
            trial = measure(case, name, tools[name], folder / name, args.timeout, env)
            tools[name]["trials"].append(trial)
        print(f"{index + 1}/{len(cases)} {case.name}", flush=True)

    for name in active:
        trials = tools[name]["trials"]
        total = sum(row["wall_seconds"] for row in trials)
        correct = sum(row["correct"] for row in trials)
        failures = sum(row["status"] != "written" for row in trials)
        tools[name].update(total_wall_seconds=total, correct_files=correct, failed_runs=failures)
        print(f"{name}: {total:.3f} s total, {correct}/{len(cases)} correct, {failures} failed runs")
    results = {
        "schema": 1, "case_count": len(cases), "tolerance_ms": TOLERANCE_MS,
        "workload": "manifest" if args.manifest else "generated subtitle reference",
        "host": {"platform": platform.platform(), "processor": platform.processor()},
        "timeout_seconds": args.timeout,
        "cases": [
            {"id": case.name, "reference": str(case.reference), "input": str(case.incoming),
             "truth": str(case.truth), "cues": len(case.expected)}
            for case in cases
        ],
        "tools": tools,
    }
    destination = folder / "results.json"
    destination.write_text(json.dumps(results, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    print(destination)
    return 0 if active else 1


if __name__ == "__main__":
    raise SystemExit(main())
