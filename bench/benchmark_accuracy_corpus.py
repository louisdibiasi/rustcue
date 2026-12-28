"""Measure the default audio alignment of three builds on the Stage 1 corpus."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from fractions import Fraction
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess

from benchmark import BAD_ERROR_MS, TIMING, WARNING, format_time, milliseconds, read


OFFSET_MS = 2800
CUT_MS = 7000
AD_MS = 35000
SLOWDOWN = Fraction(25, 24)
VARIANTS = ("offset", "cut", "ad-break", "framerate")


@dataclass
class Case:
    item: dict
    video: Path
    input: Path
    expected: dict
    variant: str
    edit: dict


def read_cues(path):
    """Key intervals by the Stage 1 speech IDs, even if a build reorders cues."""
    cues = {}
    for block in re.split(r"\n[ \t]*\n", read(path).strip()):
        lines = block.splitlines()
        if len(lines) != 3 or not lines[0].strip().isdigit():
            raise ValueError(f"Malformed SRT cue in {path.name}")
        timing = TIMING.fullmatch(lines[1].strip())
        speech = re.fullmatch(r"Speech ([0-9]+)", lines[2].strip())
        if not timing or not speech:
            raise ValueError(f"Invalid timing or speech ID in {path.name}")
        cue_id = int(speech[1])
        start, end = map(milliseconds, timing.groups())
        if cue_id in cues or end < start:
            raise ValueError(f"Duplicate ID or reversed timing for Speech {cue_id:04}")
        cues[cue_id] = (start, end)
    return cues


def case_inputs(corpus, item, output):
    truth = read_cues(corpus / item["ground_truth"])
    spans = list(truth.values())
    if len(truth) != item["cue_count"] or len(spans) < 2:
        raise ValueError(f"Reference cue count mismatch for {item['id']}")
    video = corpus / item["video"]
    if not video.is_file():
        raise FileNotFoundError(video)
    folder = output / item["id"]
    folder.mkdir()

    # Edit the alternate subtitle timeline and keep the MKV as the audio reference.
    # Choose a point in a gap to avoid creating a cue that straddles the ad break.
    middle_ms = item["seconds"] * 500
    gaps = [(before[1] + after[0]) // 2 for before, after in zip(spans, spans[1:])
            if before[1] < after[0]]
    boundary = min(gaps, key=lambda ms: abs(ms - middle_ms))
    edits = {
        "offset": {"offset_ms": OFFSET_MS},
        "cut": {"offset_ms": OFFSET_MS, "cut_start_ms": boundary, "cut_end_ms": boundary + CUT_MS},
        "ad-break": {"offset_ms": OFFSET_MS, "insert_at_ms": boundary, "insert_ms": AD_MS},
        "framerate": {"offset_ms": OFFSET_MS, "reference_fps": 25, "input_fps": 24},
    }
    for variant in VARIANTS:
        expected = {}
        lines = []
        for cue_id, (start, end) in truth.items():
            shift = OFFSET_MS
            if variant == "cut":
                if start < boundary + CUT_MS and end > boundary:
                    continue
                if start >= boundary + CUT_MS:
                    shift -= CUT_MS
            if variant == "ad-break" and start >= boundary:
                shift += AD_MS
            ratio = SLOWDOWN if variant == "framerate" else 1
            first, last = (format_time(round(value * ratio) + shift) for value in (start, end))
            expected[cue_id] = (start, end)
            lines.append(f"{len(lines) + 1}\n{first} --> {last}\nSpeech {cue_id:04}\n\n")
        input_path = folder / f"{variant}.input.srt"
        input_path.write_text("".join(lines), encoding="utf-8")
        yield Case(item, video, input_path, expected, variant, edits[variant])


def measure(case, name, binary, env, timeout, flags=(), *, json_proposal=False):
    stem = case.input.parent / f"{case.variant}.{name}"
    output = Path(f"{stem}.srt")
    log = Path(f"{stem}.log")
    if json_proposal:
        flags = (*flags, "--json")
    row = {
        "item": case.item["id"], "language": case.item["language"],
        "split": case.item["split"], "seconds": case.item["seconds"],
        "variant": case.variant, "edit": case.edit, "build": name,
        "reference_cues": case.item["cue_count"], "input_cues": len(case.expected),
        "input": case.input.name, "output": output.name, "log": log.name,
        "exit_code": None, "confidence_warned": None, "confidence_messages": [],
    }
    try:
        run = subprocess.run([binary, case.video, case.input, output, *flags], env=env,
                             capture_output=True, timeout=timeout, check=False)
        row["exit_code"] = run.returncode
        diagnostics = (run.stdout + b"\n" + run.stderr).decode("utf-8", "replace")
        log.write_text(diagnostics, encoding="utf-8")
        row["confidence_messages"] = [line.strip() for line in diagnostics.splitlines()
                                      if line.strip().startswith(WARNING)]
        if name != "alass":
            row["confidence_warned"] = bool(row["confidence_messages"])
        if json_proposal and run.returncode in (0, 3):
            result = json.loads(run.stdout)
            Path(f"{stem}.json").write_bytes(run.stdout)
            rejected = run.returncode == 3
            if (result["status"] != ("low_confidence" if rejected else "done")
                    or result["written"] is not (not rejected)
                    or output.exists() == rejected
                    or row["confidence_warned"] != rejected):
                raise ValueError("Audio review decision, diagnostic and file write disagree.")
            row["written"] = result["written"]
            # A refused proposal still counts in the error statistics. Reproduce the SRT
            # timestamps from the CLI's reported rate and per-cue offsets.
            proposed = {}
            inputs = read_cues(case.input)
            rate = result["fps_scale"]
            for (cue_id, (start, end)), offset in zip(inputs.items(), result["offsets_ms"], strict=True):
                start, end = int(start * rate) + offset, int(end * rate) + offset
                proposed[cue_id] = (max(start, 0), end - min(start, 0))
            if not rejected and read_cues(output) != proposed:
                raise ValueError("Written timings disagree with the reported proposal.")
            actual = proposed
        elif run.returncode:
            raise ValueError(f"Tool exited with code {run.returncode}. See the case log.")
        else:
            actual = read_cues(output)
        if actual.keys() != case.expected.keys():
            missing = sorted(case.expected.keys() - actual.keys())
            extra = sorted(actual.keys() - case.expected.keys())
            raise ValueError(f"Output speech IDs differ. Missing: {missing}. Extra: {extra}.")
        errors = {cue_id: max(abs(a - b) for a, b in zip(actual[cue_id], expected))
                  for cue_id, expected in case.expected.items()}
        worst = max(errors, key=errors.__getitem__)
        row.update(status="measured", median_ms=median(errors.values()), max_ms=errors[worst],
                   worst_speech_id=worst, bad=errors[worst] > BAD_ERROR_MS)
    except subprocess.TimeoutExpired as error:
        log.write_bytes((error.stdout or b"") + b"\n" + (error.stderr or b""))
        row.update(status="error", reason=f"Tool exceeded the {timeout:g} s timeout.")
    except (OSError, ValueError, KeyError) as error:
        row.update(status="error", reason=str(error))
    return row


def identify(binary, flag):
    with binary.open("rb") as stream:
        checksum = file_digest(stream, "sha256").hexdigest()
    version = subprocess.run([binary, flag], capture_output=True, text=True, encoding="utf-8",
                             errors="replace", timeout=30, check=True).stdout.splitlines()[0]
    return {"filename": binary.name, "version": version, "sha256": checksum}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="Stage 1 directory containing index.json")
    parser.add_argument("--output", type=Path, required=True, help="New work directory outside the checkout")
    for name in ("alass", "v020", "current", "ffmpeg", "ffprobe"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--timeout", type=float, default=420, help="Seconds allowed per tool run")
    parser.add_argument("--split", choices=("tuning", "held-out"), help="Only benchmark this corpus split")
    parser.add_argument("--current-json", action="store_true",
                        help="Score current binary's proposal even if it refuses the write")
    args = parser.parse_args()
    if args.jobs < 1 or not 0 < args.timeout < float("inf"):
        parser.error("--jobs and --timeout must be positive and finite")
    output = args.output.resolve()
    if output.is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    corpus = args.corpus.resolve()
    index_bytes = (corpus / "index.json").read_bytes()
    index = json.loads(index_bytes)
    items = index["items"]
    ids = [item["id"] for item in items]
    if index.get("schema") != 1 or not ids or len(set(ids)) != len(ids):
        parser.error("expected a Stage 1 index with unique item IDs")
    if args.split:
        items = [item for item in items if item["split"] == args.split]
        if not items:
            parser.error(f"corpus contains no {args.split} items")

    builds = {name: getattr(args, name).resolve() for name in ("alass", "v020", "current")}
    tools = {name: getattr(args, name).resolve() for name in ("ffmpeg", "ffprobe")}
    env = os.environ.copy()
    for name, path in tools.items():
        env[f"RUSTCUE_{name.upper()}_PATH"] = env[f"ALASS_{name.upper()}_PATH"] = str(path)
    result = {
        "schema": 1, "corpus_index_sha256": sha256(index_bytes).hexdigest(),
        "bad_if_max_ms_greater_than": BAD_ERROR_MS,
        "builds": {name: identify(path, "--version") for name, path in builds.items()},
        "tools": {name: identify(path, "-version") for name, path in tools.items()},
        "confidence_warning_supported": {"alass": False, "v020": True, "current": True},
        "current_json": args.current_json,
    }
    output.mkdir(parents=True, exist_ok=False)
    cases = [case for item in items for case in case_inputs(corpus, item, output)]
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        pending = [pool.submit(measure, case, name, path, env, args.timeout,
                               json_proposal=args.current_json and name == "current")
                   for case in cases for name, path in builds.items()]
        result["rows"] = [task.result() for task in pending]
    path = output / "results.json"
    path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    errors = sum(row["status"] == "error" for row in result["rows"])
    print(f"{len(items)} items, {len(pending)} runs, {errors} errors. Results: {path}")
    return int(errors > 0)


if __name__ == "__main__":
    raise SystemExit(main())
