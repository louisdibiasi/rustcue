"""Compare Windows release builds on Stage 1 tuning media and real folder writes."""

import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import platform
import re
from statistics import median
import subprocess

from benchmark import format_time
from benchmark_accuracy_corpus import case_inputs, identify, read_cues
from benchmark_speed import measure


def fingerprint(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def double_hour(item, corpus, output, ffmpeg):
    source = corpus / item["video"]
    playlist = output / "double-hour.ffconcat"
    escaped = source.as_posix().replace("'", r"'\''")
    playlist.write_text("ffconcat version 1.0\n" + f"file '{escaped}'\n" * 2, encoding="utf-8")
    video = output / "double-hour.mkv"
    subprocess.run([ffmpeg, "-v", "error", "-f", "concat", "-safe", "0", "-i", playlist,
                    "-map", "0", "-c", "copy", "-fflags", "+bitexact", video], check=True, timeout=120)
    truth = list(read_cues(corpus / item["ground_truth"]).values())
    reference = output / "double-hour.srt"
    lines = []
    for copy in range(2):
        for number, (start, end) in enumerate(truth, copy * len(truth) + 1):
            shift = copy * item["seconds"] * 1000
            lines.append(f"{number}\n{format_time(start + shift)} --> {format_time(end + shift)}\n"
                         f"Speech {number:04}\n\n")
    reference.write_text("".join(lines), encoding="utf-8")
    return dict(item, id="double-hour", video=str(video), ground_truth=str(reference),
                seconds=2 * item["seconds"], cue_count=2 * len(truth))


def run_trial(command, env, log, *, folder=False):
    with log.with_suffix(".stdout").open("wb") as stdout, log.with_suffix(".stderr").open("wb") as stderr:
        code, elapsed, peak = measure(command, env, stdout=stdout, stderr=stderr)
    stdout = log.with_suffix(".stdout").read_bytes()
    stderr = log.with_suffix(".stderr").read_bytes()
    lines = [line for line in stderr.splitlines() if line and not line.startswith(b"timing: ")]
    # Folder workers emit their reference messages concurrently, followed by ordered results.
    if folder:
        split = lines.index(b"Results:")
        lines[:split] = sorted(lines[:split])
    timings = dict(re.findall(rb"(\w+)=([\d.]+)(?:ms)?",
                              next(line for line in stderr.splitlines() if line.startswith(b"timing: "))))
    if not peak or code not in ({0} if folder else {0, 3}):
        raise RuntimeError(f"Failed benchmark: {command}, exit {code}, sampled bytes {peak}; see {log}")
    return {
        "exit_code": code,
        "seconds": elapsed,
        "peak_bytes": peak,
        "stdout_sha256": sha256(stdout).hexdigest(),
        "stderr_sha256": sha256(b"\n".join(lines)).hexdigest(),
        "timings": {name.decode(): float(value) for name, value in timings.items()},
    }


def profile_single(command, env, log, output):
    output.unlink(missing_ok=True)
    row = run_trial(command, env, log)
    result = json.loads(log.with_suffix(".stdout").read_bytes())
    written = row["exit_code"] == 0
    if result["written"] is not written or output.exists() != written:
        raise RuntimeError(f"Write and exit status disagree: {log}")
    row["files"] = {output.name: fingerprint(output)} if written else {}
    return row


def profile_folder(command, env, log, inputs):
    for path, contents in inputs.items():
        path.with_suffix(".srt.bak").unlink(missing_ok=True)
        path.write_bytes(contents)
    row = run_trial(command, env, log, folder=True)
    row["files"] = {}
    for path, contents in inputs.items():
        backup = path.with_suffix(".srt.bak")
        row["files"][path.name] = fingerprint(path)
        if backup.exists():
            if backup.read_bytes() != contents or path.read_bytes() == contents:
                raise RuntimeError(f"Incorrect folder write or backup: {path}")
            row["files"][backup.name] = fingerprint(backup)
    if len(row["files"]) == len(inputs):
        raise RuntimeError("No subtitle was corrected by the folder job")
    return row


def compare(name, binaries, env, logs, runs, profile):
    trials = {build: [] for build in binaries}
    expected = None
    for index in range(runs):
        for build in (list(binaries) if index % 2 == 0 else reversed(binaries)):
            log = logs / f"{name}-{index + 1}-{build}"
            row = profile(binaries[build], env, log)
            identity = {key: row[key] for key in ("exit_code", "stdout_sha256", "stderr_sha256", "files")}
            if expected is None:
                expected = identity
            if identity != expected:
                raise RuntimeError(f"Output changed: {name}, {build}, trial {index + 1}. See {log}")
            trials[build].append(row)
    result = {build: {
        "trials": rows,
        "median_seconds": median(row["seconds"] for row in rows),
        "median_peak_bytes": median(row["peak_bytes"] for row in rows),
        "median_timings": {key: median(row["timings"][key] for row in rows) for key in rows[0]["timings"]},
    } for build, rows in trials.items()}
    print(name, *(f"{build} {row['median_seconds']:.3f}s" for build, row in result.items()), flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "corpus", "ffmpeg", "ffprobe", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--after", type=Path)
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--check-tuning", action="store_true", help="Also compare all 32 tuning outputs once")
    args = parser.parse_args()
    if os.name != "nt" or args.runs < 1 or (args.check_tuning and not args.after):
        parser.error("Windows and positive repetitions required. --check-tuning requires --after.")
    binaries = {"before": args.before.resolve()}
    if args.after:
        binaries["after"] = args.after.resolve()
    env = dict(os.environ, RUSTCUE_FFMPEG_PATH=str(args.ffmpeg.resolve()),
               RUSTCUE_FFPROBE_PATH=str(args.ffprobe.resolve()))
    corpus, output = args.corpus.resolve(), args.output.resolve()
    if output.is_relative_to(Path(__file__).resolve().parent.parent):
        parser.error("--output must be outside the checkout")
    output.mkdir()
    logs = output / "logs"
    logs.mkdir()
    corpus_index = corpus / "index.json"
    tuning = {item["id"]: item for item in json.loads(corpus_index.read_bytes())["items"] if item["split"] == "tuning"}
    long_items = [tuning["en-time-machine"], tuning["en-world-set-free"]]
    doubled = double_hour(long_items[1], corpus, output, env["RUSTCUE_FFMPEG_PATH"])
    cases = {item["id"]: {case.variant: case for case in case_inputs(corpus, item, output)}
             for item in (*tuning.values(), doubled)}

    single_output = output / "result.srt"
    results = {}

    def single(name, case, reference, runs, *flags):
        results[name] = compare(
            name, binaries, env, logs, runs,
            lambda binary, env, log: profile_single(
                [binary, reference, case.input, single_output, "--json", "--timings", *flags],
                env, log, single_output),
        )

    for item, variant in zip((*long_items, doubled), ("offset", "cut", "ad-break"), strict=True):
        case = cases[item["id"]][variant]
        single(f"audio-{item['seconds'] // 60}m-{variant}", case, case.video, args.runs)
    single("subtitle-120m-ad-break", cases[doubled["id"]]["ad-break"], Path(doubled["ground_truth"]), args.runs)

    folder = output / "folder"
    folder.mkdir()
    inputs = {}
    for index, item in enumerate((*long_items, *long_items)):
        group = cases[item["id"]]
        video = folder / f"title{index}.mkv"
        os.link(group["offset"].video, video)
        for variant, name in (("offset", "en"), ("cut", "en.forced")):
            path = folder / f"title{index}.{name}.srt"
            inputs[path] = group[variant].input.read_bytes()
    results["folder-4-media-8-srt"] = compare(
        "folder-4-media-8-srt", binaries, env, logs, args.runs,
        lambda binary, env, log: profile_folder([binary, "--folder", folder, "--timings"], env, log, inputs),
    )
    if args.check_tuning:
        case = cases[long_items[0]["id"]]["offset"]
        single("audio-refused-max-offset", case, case.video, 1, "--max-offset", "1")
        for item in tuning:
            for variant, case in cases[item].items():
                single(f"tuning-{item}-{variant}", case, case.video, 1)
    report = {
        "platform": platform.platform(),
        "processor": os.environ.get("PROCESSOR_IDENTIFIER", platform.processor()),
        "memory": "Sampled peak sum of rustcue and descendant working sets, with a 5 ms sleep between samples",
        "runs_per_profile": args.runs,
        "builds": {build: dict(identify(binary, "--version"), bytes=binary.stat().st_size)
                   for build, binary in binaries.items()},
        "tools": {tool: identify(Path(env[f"RUSTCUE_{tool.upper()}_PATH"]), "-version")
                  for tool in ("ffmpeg", "ffprobe")},
        "corpus_index_sha256": fingerprint(corpus_index),
        "generated_120m_media_sha256": fingerprint(Path(doubled["video"])),
        "results": results,
    }
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
