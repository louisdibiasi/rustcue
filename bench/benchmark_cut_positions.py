"""Test audio alignment with cuts and insertions at many places in the accuracy corpus.

benchmark_accuracy_corpus.py edits each video once. The result then depends on what is said at
that one place, so this script edits up to 24 places per video. The noisy half also drops a
tenth of the cues and moves cue edges, because real subtitles do not match speech exactly.
Media is decoded once per video and build, and nothing but the inputs and results is written.
"""

import argparse
from collections import Counter
import json
from pathlib import Path
import random
from statistics import median
import subprocess

from benchmark import BAD_ERROR_MS, format_time
from benchmark_accuracy_corpus import OFFSET_MS, SLOWDOWN, read_cues

CUTS_MS = (3000, 7000, 15000)
INSERTIONS_MS = (8000, 35000)
PLACES = 24


def edited(truth, place=0, cut=0, insert=0):
    """Pairs of (time in the video, time in the input subtitle)."""
    rows = []
    for start, end in truth:
        shift = OFFSET_MS
        if cut and start < place + cut and end > place:
            continue
        if cut and start >= place + cut:
            shift -= cut
        if insert and start >= place:
            shift += insert
        rows.append(((start, end), (start + shift, end + shift)))
    return rows


def with_noise(truth, rng):
    rows = []
    for start, end in truth:
        if rng.random() < 0.1:
            continue
        start = max(0, round(start + rng.gauss(0, 120)))
        rows.append((start, max(start + 400, round(end + rng.gauss(150, 200)))))
    return rows


def cases(item, clean):
    rng = random.Random(item["id"])
    gaps = [(before[1] + after[0]) // 2 for before, after in zip(clean, clean[1:]) if before[1] < after[0]]
    usable = [gap for gap in gaps if 20_000 < gap < item["seconds"] * 1000 - 30_000]
    for name, truth in (("clean", clean), ("noisy", with_noise(clean, rng))):
        yield name, "offset", edited(truth)
        yield name, "framerate", [((start, end), tuple(round(t * SLOWDOWN) + OFFSET_MS for t in (start, end)))
                                  for start, end in truth]
        for place in rng.sample(usable, min(PLACES, len(usable))):
            for cut in CUTS_MS:
                yield name, f"cut-{cut}-{place}", edited(truth, place, cut=cut)
            for insert in INSERTIONS_MS:
                yield name, f"insert-{insert}-{place}", edited(truth, place, insert=insert)


def prepare(corpus, item, output):
    clean = list(read_cues(corpus / item["ground_truth"]).values())
    prepared = []
    for noise, edit, rows in cases(item, clean):
        path = output / f"{item['id']}-{noise}-{edit}.srt"
        path.write_text("".join(f"{i}\n{format_time(start)} --> {format_time(end)}\nSpeech {i:04}\n\n"
                                for i, (_, (start, end)) in enumerate(rows, 1)), encoding="utf-8")
        prepared.append((noise, edit, path, rows))
    return prepared


def measure(corpus, item, prepared, binary, output):
    manifest = output / f"{item['id']}.json"
    video = str((corpus / item["video"]).resolve())
    manifest.write_text(json.dumps({"schema_version": 1, "jobs": [
        {"reference": video, "input": str(path), "output": str(path.with_suffix(".fixed.srt"))}
        for _, _, path, _ in prepared]}), encoding="utf-8")
    run = subprocess.run([binary, "--batch", "--manifest", manifest, "--force-audio", "--dry-run", "--json"],
                         capture_output=True, check=False)
    for (noise, edit, _, rows), file in zip(prepared, json.loads(run.stdout)["files"], strict=True):
        rate = file["fps_scale"]
        worst = max(abs(int(a * rate) + offset - b)
                    for (truth, shifted), offset in zip(rows, file["offsets_ms"], strict=True)
                    for a, b in zip(shifted, truth))
        yield {"item": item["id"], "split": item["split"], "noise": noise, "edit": edit, "max_ms": worst,
               "refused": file["status"] == "needs_review", "warnings": file["warnings"]}


def summarize(rows):
    counts = Counter()
    for row in rows:
        bad = row["max_ms"] > BAD_ERROR_MS
        counts["bad proposals"] += bad
        counts["bad written"] += bad and not row["refused"]
        counts["bad written, no warning"] += bad and not row["refused"] and not row["warnings"]
        counts["good refused"] += row["refused"] and not bad
        counts["good written"] += not row["refused"] and not bad
    return {"cases": len(rows), **counts, "median max ms": median(row["max_ms"] for row in rows)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--corpus", type=Path, required=True, help="directory containing index.json")
    parser.add_argument("--output", type=Path, required=True, help="new work directory outside the checkout")
    parser.add_argument("builds", type=Path, nargs="+", help="rustcue executables to compare")
    args = parser.parse_args()
    output = args.output.resolve()
    if output.is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    items = json.loads((args.corpus / "index.json").read_text(encoding="utf-8"))["items"]
    output.mkdir(parents=True)
    prepared = [prepare(args.corpus, item, output) for item in items]
    results = {}
    for binary in args.builds:
        rows = [row for item, inputs in zip(items, prepared)
                for row in measure(args.corpus, item, inputs, binary.resolve(), output)]
        results[str(binary)] = rows
        print(binary)
        for split in sorted({row["split"] for row in rows}):
            for noise in ("clean", "noisy"):
                group = [row for row in rows if (row["split"], row["noise"]) == (split, noise)]
                print(f"  {split}, {noise}: {summarize(group)}")
    (output / "results.json").write_text(json.dumps(results, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
