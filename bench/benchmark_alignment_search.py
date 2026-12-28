"""Compare scoring and search methods on the Stage 1 tuning split only."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
from statistics import median
from time import perf_counter

from benchmark_accuracy_corpus import BAD_ERROR_MS, case_inputs, identify, measure
from benchmark_speech_detection import fingerprint


DETECTORS = ("quality", "aggressive", "energy", "silero")
METHODS = ("standard", "dense", "window-vote", "robust-split")


def summarize(rows, configs):
    summary = {}
    pairs = {(row["build"], row["item"], row["variant"]): row for row in rows}
    for name, (detector, _, _) in configs.items():
        measured = [row for row in rows if row["build"] == name and row["status"] == "measured"]
        maxima = [row["max_ms"] for row in measured]
        changes = []
        for row in measured:
            control = pairs[detector, row["item"], row["variant"]]
            if control["status"] == "measured":
                changes.append(row["max_ms"] - control["max_ms"])
        summary[name] = {
            "measured": len(measured),
            "bad": sum(row["bad"] for row in measured),
            "median_case_max_ms": median(maxima) if maxima else None,
            "worst_ms": max(maxima, default=None),
            "improved": sum(change < 0 for change in changes),
            "tied": changes.count(0),
            "worsened": sum(change > 0 for change in changes),
            "total_wall_s": sum(row["wall_s"] for row in measured),
        }
    return summary


def warning_counts(rows):
    measured = [row for row in rows if row["status"] == "measured"]
    return {
        "measured": len(measured),
        "bad": sum(row["bad"] for row in measured),
        "missed_bad": sum(row["bad"] and not row["confidence_warned"] for row in measured),
        "false_warnings": sum(not row["bad"] and row["confidence_warned"] for row in measured),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("corpus", "output", "binary", "ffmpeg", "ffprobe"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--ort-runtime", type=Path)
    parser.add_argument("--standalone", action="store_true", help="Run just the ordinary detector and each method without a VAD switch")
    parser.add_argument("--trust", action="store_true", help="Measure confidence before and after verifying the proposed timing against audio")
    parser.add_argument("--timeout", type=float, default=420)
    args = parser.parse_args()
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    if not args.standalone and (args.model is None or args.ort_runtime is None):
        parser.error("the detector matrix requires --model and --ort-runtime")
    corpus, output = args.corpus.resolve(), args.output.resolve()
    if output.is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    index_bytes = (corpus / "index.json").read_bytes()
    index = json.loads(index_bytes)
    tuning = [item for item in index["items"] if item["split"] == "tuning"]
    if index.get("schema") != 1 or not tuning or len({item["id"] for item in tuning}) != len(tuning):
        parser.error("expected a Stage 1 index with unique tuning items")

    binary = args.binary.resolve()
    tools = {name: getattr(args, name).resolve() for name in ("ffmpeg", "ffprobe")}
    env = os.environ.copy()
    for name, path in tools.items():
        env[f"RUSTCUE_{name.upper()}_PATH"] = str(path)

    common = ("--force-audio",)
    configs = {"default": ("default", "standard", common)}
    neural = {}
    model_argument = None
    if args.standalone:
        env.pop("ORT_DYLIB_PATH", None)
        for method in METHODS[1:]:
            configs[f"default.{method}"] = ("default", method, (*common, "--experiment-align", method))
    else:
        model, runtime = args.model.resolve(), args.ort_runtime.resolve()
        model_argument = str(model)
        env["ORT_DYLIB_PATH"] = str(runtime)
        neural = {"model": fingerprint(model), "ort_runtime": fingerprint(runtime)}
        for detector in DETECTORS:
            flags = (*common, "--experiment-vad", detector)
            if detector == "silero":
                flags += ("--experiment-silero-model", model_argument)
            for method in METHODS:
                name = detector if method == "standard" else f"{detector}.{method}"
                method_flags = flags if method == "standard" else (*flags, "--experiment-align", method)
                configs[name] = (detector, method, method_flags)
    result = {
        "schema": 1,
        "corpus_index_sha256": sha256(index_bytes).hexdigest(),
        "bad_if_max_ms_greater_than": BAD_ERROR_MS,
        "binary": identify(binary, "--version") | {"bytes": binary.stat().st_size},
        "tools": {name: identify(path, "-version") for name, path in tools.items()},
        **neural,
        "configurations": {
            name: {"detector": detector, "method": method,
                   "flags": [Path(arg).name if arg == model_argument else arg for arg in flags]}
            for name, (detector, method, flags) in configs.items()
        },
    }

    output.mkdir(parents=True, exist_ok=False)
    rows = []
    names = [(name, False) for name in configs]
    if args.trust:
        names += [(name, True) for name in configs]
    for item_index, item in enumerate(tuning):
        print(item["id"], flush=True)
        for case_index, case in enumerate(case_inputs(corpus, item, output)):
            rotation = (item_index * 4 + case_index) % len(names)
            for name, verify_audio in names[rotation:] + names[:rotation]:
                start = perf_counter()
                flags = configs[name][2]
                if verify_audio:
                    flags = (*flags, "--experiment-trust")
                row = measure(case, f"{name}.trust" if verify_audio else name, binary, env,
                              args.timeout, flags, json_proposal=verify_audio)
                row["wall_s"] = perf_counter() - start
                rows.append(row)

    result.update(rows=rows, summary=summarize(rows, configs))
    if args.trust:
        result["trust_summary"] = {
            name: {
                label: warning_counts([row for row in rows if row["build"] == build])
                for label, build in (("before", name), ("after", f"{name}.trust"))
            }
            for name in configs
        }
    path = output / "results.json"
    path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    errors = sum(row["status"] == "error" for row in rows)
    print(f"{len(rows)} sync rows, {errors} errors. Results in {path}")
    return int(errors > 0)


if __name__ == "__main__":
    raise SystemExit(main())
