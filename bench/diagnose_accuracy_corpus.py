"""Isolate the stages responsible for Stage 2's tuning failures."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess

from benchmark_accuracy_corpus import TIMING, format_time, identify, milliseconds, read, read_cues


BUILD_PATHS = {
    "alass": "874f02d/target/release/alass-cli.exe",
    "v020": "v0.2.0/target/release/rustcue.exe",
    "current": "41693c5/target/release/rustcue.exe",
}
RATE = re.compile(r"ratio is ([^\s]+)")
RATING_UNIT = 1 << 32
SPLIT_PENALTY = 7


def run(binary, reference, subtitles, output, env, *flags):
    proc = subprocess.run([binary, *flags, reference, subtitles, output], env=env,
                          capture_output=True, timeout=420, check=False)
    log = (proc.stdout + b"\n" + proc.stderr).decode("utf-8", "replace")
    output.with_suffix(".log").write_text(log, encoding="utf-8")
    proc.check_returncode()
    return log


def measure(cues, expected, log, limit):
    if cues.keys() != expected.keys():
        raise ValueError("Output speech IDs differ from input")
    errors = {i: max(abs(a - b) for a, b in zip(span, expected[i])) for i, span in cues.items()}
    rate = RATE.search(log)
    return {"max_ms": max(errors.values()), "median_ms": median(errors.values()),
            "worst_speech_id": max(errors, key=errors.__getitem__),
            "bad_speech_ids": [i for i, error in errors.items() if error > limit],
            "rate": rate[1] if rate else "1"}


def read_vad(path):
    spans = []
    for line in read(path).splitlines():
        match = TIMING.fullmatch(line)
        if match:
            spans.append(tuple(map(milliseconds, match.groups())))
    require_disjoint(spans)
    return spans


def require_disjoint(spans):
    if (not spans or any(start >= end for start, end in spans)
            or any(end > start for (_, end), (start, _) in zip(spans, spans[1:]))):
        raise ValueError("Scoring analysis requires ordered, disjoint, positive-length spans")


def overlap_and_rating(reference, candidate):
    """Measure duration overlap and the default objective before split penalties."""
    require_disjoint(candidate)
    overlap_ms = weighted = j = 0
    for a, b in candidate:
        while j < len(reference) and reference[j][1] <= a:
            j += 1
        k = j
        while k < len(reference) and reference[k][0] < b:
            c, d = reference[k]
            overlap = min(b, d) - max(a, c)
            shorter, longer = sorted((b - a, d - c))
            # In the alignment search the contribution per ms is standard_scoring / shorter,
            # quantized to fixed point before multiplying by the intersecting duration.
            weighted += overlap * int((shorter / longer) / shorter * RATING_UNIT)
            overlap_ms += overlap
            k += 1
    return overlap_ms, weighted / RATING_UNIT


def groups(cues, input_cues):
    offsets = []
    for i, (start, end) in input_cues.items():
        delta = cues[i][0] - start
        if cues[i][1] - end != delta:
            raise ValueError("Expected an unscaled, unclamped alignment")
        if not offsets or offsets[-1][1] != delta:
            offsets.append((i, delta))
    return offsets


def score(vad, cues, splits):
    _, overlap_rating = overlap_and_rating(vad, list(cues.values()))
    penalty = int(min(len(vad), len(cues)) * SPLIT_PENALTY / 1000 * RATING_UNIT) / RATING_UNIT
    return overlap_rating - penalty * splits


def score_correct_boundary(run_case, inputs, expected, vad, vad_srt, exact, folder, edit):
    before = -edit["offset_ms"]
    after = before + edit["cut_end_ms"] - edit["cut_start_ms"]
    offsets = {i: expected[i][0] - start for i, (start, _) in inputs.items()}
    blocks = [{i: v for i, v in inputs.items() if offsets[i] == delta} for delta in (before, after)]
    if set(offsets.values()) != {before, after} or list(blocks[0]) + list(blocks[1]) != list(inputs):
        raise ValueError("Expected the Stage 2 cut with one known boundary")
    fitted = {}
    for block_no, block in enumerate(blocks):
        path = folder / f"true-block-{block_no}.srt"
        path.write_text("".join(f"{n}\n{format_time(start)} --> {format_time(end)}\nSpeech {i:04}\n\n"
                                for n, (i, (start, end)) in enumerate(block.items(), 1)), encoding="utf-8")
        fitted.update(run_case(f"true-block-{block_no}-fit", vad_srt, "-g", "-l", source=path)[0])
    require_disjoint(list(fitted.values()))
    # Fitting each true block independently relaxes the boundary's no-overlap constraint.
    # The sum of those two best scores, minus one split penalty, is an upper bound.
    block_rating = sum(overlap_and_rating(vad, [fitted[i] for i in block])[1] for block in blocks)
    _, overlap_rating = overlap_and_rating(vad, list(exact.values()))
    return {"true_first_post_cut_id": next(iter(blocks[1])), "exact_search_pre_penalty_rating": overlap_rating,
            "true_boundary_pre_penalty_upper_bound": block_rating,
            "score_advantage_for_wrong_boundary": overlap_rating - block_rating,
            "true_boundary_independent_fit_max_ms": measure(fitted, expected, "", float("inf"))["max_ms"]}


def diagnose(row, item, args, binary, env, limit):
    folder = args.output / row["item"] / row["variant"] / row["build"]
    folder.mkdir(parents=True)
    media = args.corpus / item["video"]
    truth_srt = args.corpus / item["ground_truth"]
    baseline_files = args.stage2 / "baseline" / row["item"]
    source_srt = baseline_files / row["input"]
    inputs = read_cues(source_srt)
    truth = read_cues(truth_srt)
    expected = {i: truth[i] for i in inputs}
    require_disjoint(list(inputs.values()))
    vad_srt = folder / "vad.srt"
    run(binary, media, "_", vad_srt, env)
    vad = read_vad(vad_srt)
    covered, _ = overlap_and_rating(vad, list(truth.values()))
    metrics = {}

    def run_case(label, reference, *flags, source=source_srt):
        out = folder / f"{label}.srt"
        log = run(binary, reference, source, out, env, *flags)
        cues = read_cues(out)
        supplied = inputs if source == source_srt else read_cues(source)
        metrics[label] = measure(cues, {i: expected[i] for i in supplied}, log, limit)
        if metrics[label]["rate"] == "1":
            metrics[label]["offset_groups"] = groups(cues, supplied)
        return cues, log

    baseline, _ = run_case("media_default", media)
    original = read_cues(baseline_files / row["output"])
    if baseline != original or any(metrics["media_default"][key] != row[key]
                                   for key in ("median_ms", "max_ms", "worst_speech_id")):
        raise ValueError(f"Stage 2 replay differs in {folder}")
    audio_fixed, fixed_log = run_case("media_fixed_rate", media, "-g")
    media_full, _ = run_case("media_fixed_rate_full_search", media, "-g", "-O", "0")
    if metrics["media_default"]["rate"] != "1":
        run_case("media_full_search", media, "-O", "0")
    vad_fixed, _ = run_case("vad_fixed_rate", vad_srt, "-g")
    vad_full, _ = run_case("vad_fixed_rate_full_search", vad_srt, "-g", "-O", "0")
    run_case("oracle_fixed_rate", truth_srt, "-g")
    run_case("oracle_fixed_rate_full_search", truth_srt, "-g", "-O", "0")
    if vad_fixed != audio_fixed or vad_full != media_full or "ambiguous timing jumps" in fixed_log:
        raise ValueError(f"Dumped speech did not reproduce media-path decisions in {folder}")

    exact_groups = groups(vad_full, inputs)
    if row["variant"] == "cut" and len(exact_groups) == 2 and metrics["vad_fixed_rate_full_search"]["bad_speech_ids"]:
        boundary = score_correct_boundary(run_case, inputs, expected, vad, vad_srt, vad_full, folder, row["edit"])
    else:
        boundary = None
    return {
        "item": row["item"], "variant": row["variant"], "build": row["build"], "edit": row["edit"],
        "vad_sha256": sha256(vad_srt.read_bytes()).hexdigest(), "vad_spans": len(vad),
        "vad_duration_ms": sum(end - start for start, end in vad),
        "oracle_duration_ms": sum(end - start for start, end in truth.values()),
        "vad_and_oracle_overlap_ms": covered,
        "vad_fixed_rate_rating": score(vad, vad_fixed, len(groups(vad_fixed, inputs)) - 1),
        "vad_fixed_rate_full_search_rating": score(vad, vad_full, len(exact_groups) - 1),
        "true_boundary_score_check": boundary, "runs": metrics,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("corpus", "stage2", "baseline", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    if args.output.resolve().is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    index_bytes = (args.corpus / "index.json").read_bytes()
    baseline_bytes = args.baseline.read_bytes()
    baseline = json.loads(baseline_bytes)
    if sha256(index_bytes).hexdigest() != baseline["corpus_index_sha256"]:
        raise ValueError("Stage 1 corpus index differs from Stage 2")
    items = {x["id"]: x for x in json.loads(index_bytes)["items"] if x["split"] == "tuning"}
    rows = [r for r in baseline["rows"] if r["split"] == "tuning"]
    if any(r["status"] != "measured" or r["item"] not in items for r in rows):
        raise ValueError("Expected measured Stage 2 tuning rows")
    failures = [r for r in rows if r["bad"]]
    limit = baseline["bad_if_max_ms_greater_than"]
    binaries = {name: (args.stage2 / path).resolve() for name, path in BUILD_PATHS.items()}
    env = os.environ.copy()
    for variant, path in binaries.items():
        if identify(path, "--version") != baseline["builds"][variant]:
            raise ValueError(f"Stage 2 binary differs for {variant}")
    for tool in ("ffmpeg", "ffprobe"):
        path = (args.stage2 / "ffmpeg" / f"{tool}.exe").resolve()
        if identify(path, "-version") != baseline["tools"][tool]:
            raise ValueError(f"Stage 2 tool differs for {tool}")
        for prefix in ("ALASS", "RUSTCUE"):
            env[f"{prefix}_{tool.upper()}_PATH"] = str(path)

    args.output.mkdir(parents=True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        tasks = [pool.submit(diagnose, r, items[r["item"]], args, binaries[r["build"]], env, limit)
                 for r in failures]
        results = [task.result() for task in tasks]
    path = args.output / "results.json"
    path.write_text(json.dumps({"schema": 1, "stage2_sha256": sha256(baseline_bytes).hexdigest(),
                                "bad_if_max_ms_greater_than": limit, "tuning_rows": len(rows),
                                "failures": results}, indent=2) + "\n", encoding="utf-8")
    print(f"Replayed {len(results)} tuning failures and saved diagnostic measurements to {path}")


if __name__ == "__main__":
    main()
