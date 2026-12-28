"""Measure Stage 4 speech detection and sync on the eight tuning items."""

import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
from statistics import median
import subprocess
from time import perf_counter

from benchmark_accuracy_corpus import BAD_ERROR_MS, case_inputs, identify, measure, read_cues
from diagnose_accuracy_corpus import read_vad, require_disjoint


def fingerprint(path):
    with path.open("rb") as source:
        return {"filename": path.name, "bytes": path.stat().st_size,
                "sha256": file_digest(source, "sha256").hexdigest()}


def speech_agreement(reference, detected):
    """Score the final spans sent to alignment, in milliseconds of audio."""
    require_disjoint(reference)
    require_disjoint(detected)
    true_positive = i = j = 0
    while i < len(reference) and j < len(detected):
        a, b = reference[i]
        c, d = detected[j]
        true_positive += max(0, min(b, d) - max(a, c))
        if b <= d:
            i += 1
        else:
            j += 1
    truth = sum(end - start for start, end in reference)
    predicted = sum(end - start for start, end in detected)
    return {"tp_ms": true_positive, "fp_ms": predicted - true_positive, "fn_ms": truth - true_positive}


def dump_spans(binary, flags, case, detector, rep, env, timeout):
    output = case.input.parent / f"vad.{detector}.{rep}.srt"
    start = perf_counter()
    run = subprocess.run([binary, case.video, "_", output, *flags], env=env,
                         capture_output=True, timeout=timeout, check=False)
    elapsed = perf_counter() - start
    output.with_suffix(".log").write_bytes(run.stdout + b"\n" + run.stderr)
    run.check_returncode()
    return read_vad(output), elapsed


def summarize(speech_rows, sync_rows, detectors):
    summary = {}
    for name in detectors:
        speech = [row for row in speech_rows if row["detector"] == name]
        sync = [row for row in sync_rows if row["build"] == name]
        measured = [row for row in sync if row["status"] == "measured"]
        tp, fp, fn = (sum(row[key] for row in speech) for key in ("tp_ms", "fp_ms", "fn_ms"))
        seconds = sum(median(row["wall_s"]) for row in speech)
        summary[name] = {
            "precision": tp / (tp + fp), "recall": tp / (tp + fn),
            "extraction_wall_s": seconds, "audio_seconds_per_wall_second": sum(row["seconds"] for row in speech) / seconds,
            "sync_bad": sum(row["bad"] for row in measured),
            "sync_count": len(measured), "sync_errors": len(sync) - len(measured),
            "sync_median_of_case_medians_ms": median(row["median_ms"] for row in measured) if measured else None,
            "sync_median_of_case_maxima_ms": median(row["max_ms"] for row in measured) if measured else None,
            "sync_worst_ms": max((row["max_ms"] for row in measured), default=None),
            "sync_total_wall_s": sum(row["wall_s"] for row in sync),
        }
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("corpus", "output", "parent", "experimental", "silero", "model", "ort-runtime", "ffmpeg", "ffprobe"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=420)
    args = parser.parse_args()
    if args.repetitions < 1 or not 0 < args.timeout < float("inf"):
        parser.error("--repetitions and --timeout must be positive and finite")
    output = args.output.resolve()
    if output.is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    corpus = args.corpus.resolve()
    index_bytes = (corpus / "index.json").read_bytes()
    index = json.loads(index_bytes)
    tuning = [item for item in index["items"] if item["split"] == "tuning"]
    if index.get("schema") != 1 or not tuning or len({item["id"] for item in tuning}) != len(tuning):
        parser.error("expected a Stage 1 index with unique tuning items")

    env = os.environ.copy()
    model = args.model.resolve()
    runtime = args.ort_runtime.resolve()
    env["ORT_DYLIB_PATH"] = str(runtime)
    tools = {name: getattr(args, name).resolve() for name in ("ffmpeg", "ffprobe")}
    for name, path in tools.items():
        env[f"RUSTCUE_{name.upper()}_PATH"] = str(path)
    common = ("--force-audio",)
    experimental = args.experimental.resolve()
    detectors = {
        "default": (experimental, common),
        **{name: (experimental, (*common, "--experiment-vad", name)) for name in ("quality", "aggressive", "energy")},
        "silero": (args.silero.resolve(), (*common, "--experiment-vad", "silero", "--experiment-silero-model", str(model))),
    }
    builds = {name: getattr(args, name).resolve() for name in ("parent", "experimental", "silero")}
    result = {
        "schema": 1,
        "corpus_index_sha256": sha256(index_bytes).hexdigest(),
        "bad_if_max_ms_greater_than": BAD_ERROR_MS,
        "repetitions": args.repetitions,
        "builds": {name: identify(path, "--version") | {"bytes": path.stat().st_size} for name, path in builds.items()},
        "tools": {name: identify(path, "-version") for name, path in tools.items()},
        "model": fingerprint(model),
        "ort_runtime": fingerprint(runtime),
        "flags": {name: [model.name if arg == str(model) else arg for arg in flags]
                  for name, (_, flags) in detectors.items()},
    }

    output.mkdir(parents=True, exist_ok=False)
    speech_rows, sync_rows = [], []
    names = tuple(detectors)
    for item_index, item in enumerate(tuning):
        print(item["id"], flush=True)
        cases = list(case_inputs(corpus, item, output))
        truth = list(read_cues(corpus / item["ground_truth"]).values())
        timings = {name: [] for name in names}
        spans = {}
        for rep in range(args.repetitions):
            rotation = (item_index + rep) % len(names)
            for name in names[rotation:] + names[:rotation]:
                binary, flags = detectors[name]
                current, wall_s = dump_spans(binary, flags, cases[0], name, rep, env, args.timeout)
                if spans.setdefault(name, current) != current:
                    raise ValueError(f"{item['id']} {name} produced different spans across repetitions")
                timings[name].append(wall_s)
        for name in names:
            speech_rows.append({"item": item["id"], "language": item["language"], "seconds": item["seconds"],
                                "detector": name, "spans": len(spans[name]), "wall_s": timings[name],
                                **speech_agreement(truth, spans[name])})
            binary, flags = detectors[name]
            for case in cases:
                started = perf_counter()
                row = measure(case, name, binary, env, args.timeout, flags)
                row["wall_s"] = perf_counter() - started
                sync_rows.append(row)

    result.update(speech=speech_rows, sync=sync_rows, summary=summarize(speech_rows, sync_rows, detectors))
    path = output / "results.json"
    path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    errors = sum(row["status"] == "error" for row in sync_rows)
    print(f"{len(speech_rows)} speech rows, {len(sync_rows)} sync rows, {errors} errors. Results in {path}")
    return int(errors > 0)


if __name__ == "__main__":
    raise SystemExit(main())
