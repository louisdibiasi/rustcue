"""Compare rustcue with its starting build and alass 874f02d, without fetching media."""

import argparse
from array import array
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import random
import re
from statistics import median
import subprocess
import sys
import tempfile
import wave


STAMP = r"(-?\d+:\d{2}:\d{2},\d{3})"
TIMING = re.compile(rf"^{STAMP}[ \t]*-->[ \t]*{STAMP}", re.MULTILINE)
WARNING = "warn: low confidence alignment"
BAD_ERROR_MS = 1500

CORPUS = """Keep media outside the repository. Provide release binaries built from
this checkout, rustcue 978fba5, and kaegi/alass 874f02d (package alass-cli).

--legacy-media expects these NASA SVS pairs:
  thaller.webm / thaller.original.srt
    https://svs.gsfc.nasa.gov/12713/ (Michelle Thaller without graphics)
  smith.webm / smith.original.srt
    https://svs.gsfc.nasa.gov/12548/ (Eric Smith facing the camera)
  ochs.webm / ochs.original.srt
    https://svs.gsfc.nasa.gov/12548/ (Bill Ochs canned interview)

--new-media expects these NASA SVS pairs:
  atom-blake.mp4 / atom-blake.srt
    https://svs.gsfc.nasa.gov/12350/ (Snakes on a NASA Plane, ipod_sm)
  atom-commane.mp4 / atom-commane.srt
    https://svs.gsfc.nasa.gov/12350/ (greenhouse gases, V3 ipod_sm)
  webb.webm / webb.srt
    https://svs.gsfc.nasa.gov/14071/ (Webb Post-Deployment Briefing, WebM)

Commane and Webb are held out. Test changes with --group real-known and
--group synthetic-audio before checking --group held-out.
FFmpeg is required for audio cases. Set RUSTCUE_FFMPEG_PATH and
RUSTCUE_FFPROBE_PATH to the installed executables if needed.
"""


@dataclass
class Case:
    group: str
    name: str
    reference: Path
    input: Path
    expected: list[tuple[int, int]]


def milliseconds(timestamp):
    hours, minutes, seconds, fraction = map(int, re.split("[:,]", timestamp.lstrip("-")))
    value = ((hours * 60 + minutes) * 60 + seconds) * 1000 + fraction
    return -value if timestamp.startswith("-") else value


def format_time(value):
    sign = "-" if value < 0 else ""
    value = abs(value)
    return f"{sign}{value // 3600000:02}:{value // 60000 % 60:02}:{value // 1000 % 60:02},{value % 1000:03}"


def cue_times(content):
    return [tuple(map(milliseconds, match.groups())) for match in TIMING.finditer(content)]


def read(path):
    return path.read_text(encoding="utf-8-sig")


def case_from_captions(folder, group, name, reference, captions, offset=2800, ratio=1, jump=0, at=0.5):
    content = read(captions)
    expected = cue_times(content)
    if not expected:
        raise ValueError(f"No cues in {captions}")
    cut = int(at * len(expected))

    def replace(match):
        index, first, last = next(cues)
        delay = offset + (jump if index >= cut else 0)
        start, end = (format_time(round(value / ratio) + delay) for value in (first, last))
        return f"{start} --> {end}"

    cues = ((index, *span) for index, span in enumerate(expected))
    path = folder / f"{name}.input.srt"
    path.write_text(TIMING.sub(replace, content), encoding="utf-8")
    return Case(group, name, reference, path, expected)


def generated_audio(folder):
    sections = [(5, 8), (12, 16), (21, 24), (70, 73), (85, 89)]
    rate = 8000
    voiced = array("h", (
        int(9000 * (0.6 + 0.4 * math.sin(math.tau * 4 * t / rate))
            * sum(math.sin(math.tau * 140 * h * t / rate) / h for h in range(1, 21)))
        for t in range(rate)
    ))
    if sys.byteorder == "big":
        voiced.byteswap()
    sound, silence = voiced.tobytes(), bytes(2 * rate)
    captions = folder / "generated.truth.srt"
    captions.write_text("".join(
        f"{i}\n{format_time(start * 1000)} --> {format_time(end * 1000 - 100)}\nDialogue\n\n"
        for i, (start, end) in enumerate(sections, 1)
    ), encoding="utf-8")
    for name, audible in [("generated-clean", sections), ("generated-missing", sections[:3])]:
        path = folder / f"{name}.wav"
        with wave.open(str(path), "wb") as audio:
            audio.setparams((1, 2, rate, 0, "NONE", ""))
            audio.writeframes(b"".join(sound if any(a <= s < b for a, b in audible) else silence for s in range(95)))
        yield case_from_captions(folder, "synthetic-audio", name, path, captions)


def cases(folder, legacy, new, stress, groups, historical_audio):
    ratios = {"25-24": 25 / 24, "24-25": 24 / 25, "25-23976": 25 / 23.976,
              "23976-25": 23.976 / 25, "24-23976": 24 / 23.976, "23976-24": 23.976 / 24}
    for label, count, step in [("short", 18, 9000), ("hour", 150, 24700)]:
        rng = random.Random(278)
        spans = []
        for i in range(count):
            start = 5000 + i * step + rng.randrange(step - 3500)
            spans.append((start, start + rng.randrange(500, 3000)))
        captions = folder / f"{label}.truth.srt"
        captions.write_text("".join(
            f"{i}\n{format_time(start)} --> {format_time(end)}\nDialogue\n\n"
            for i, (start, end) in enumerate(spans, 1)
        ), encoding="utf-8")
        for name, jump in [("offset", 0), ("cut", 7000), ("long-break", 35000)]:
            yield case_from_captions(folder, "synthetic", f"{label}-{name}", captions, captions, jump=jump)
        for name, ratio in ratios.items():
            yield case_from_captions(folder, "synthetic", f"{label}-rate-{name}", captions, captions, ratio=ratio)

    if "synthetic-audio" in groups:
        yield from generated_audio(folder)
    if legacy and historical_audio and "synthetic-audio" in groups:
        for name in ("clean", "music", "noisy", "missing"):
            captions = legacy / "gaptruth.srt"
            video = legacy / f"{name}.wav"
            yield Case("synthetic-audio", name, video, legacy / "gapshift.srt", cue_times(read(captions)))
    if legacy and "real-known" in groups:
        for name in ("thaller", "smith", "ochs"):
            video, captions = legacy / f"{name}.webm", legacy / f"{name}.original.srt"
            yield case_from_captions(folder, "real-known", f"{name}-offset", video, captions)
            yield case_from_captions(folder, "real-known", f"{name}-cut", video, captions, jump=7000)
            for tag, at, jump in [("early-2s", 0.2, 2000), ("late-2s", 0.8, 2000)]:
                yield case_from_captions(folder, "real-known", f"{name}-{tag}", video, captions, jump=jump, at=at)
            if stress:
                for at in (0.2, 0.5, 0.8):
                    for jump in (-7000, 12000):
                        label = f"{name}-cut-{at}-{jump}"
                        yield case_from_captions(folder, "real-known", label, video, captions, jump=jump, at=at)
                for rate, ratio in ratios.items():
                    yield case_from_captions(folder, "real-known", f"{name}-rate-{rate}", video, captions, ratio=ratio)
                    yield case_from_captions(
                        folder, "real-known", f"{name}-cut-rate-{rate}", video, captions, ratio=ratio, jump=7000
                    )
    if new:
        for name, suffix, group in [
            ("atom-blake", ".mp4", "real-known"),
            ("atom-commane", ".mp4", "held-out"),
            ("webb", ".webm", "held-out"),
        ]:
            if group not in groups:
                continue
            video, captions = new / (name + suffix), new / f"{name}.srt"
            if suffix == ".mp4":
                # The NASA MP4s include a data track without codec_long_name that alass
                # cannot probe. Keep both builds on the same lossless A/V stream copy.
                remuxed = folder / video.name
                ffmpeg = os.environ.get("RUSTCUE_FFMPEG_PATH", "ffmpeg")
                subprocess.run([ffmpeg, "-v", "error", "-i", str(video), "-map", "0:v", "-map", "0:a",
                                "-c", "copy", str(remuxed)], check=True, timeout=120)
                video = remuxed
            for kind, offset, jump in [("original", 0, 0), ("offset", 2800, 0), ("cut", 2800, 7000)]:
                yield case_from_captions(
                    folder, group, f"{name}-{kind}", video, captions, offset=offset, jump=jump
                )


def measure(job):
    folder, case, label, executable, mode = job
    stem = folder / f"{case.name}.{label}.{mode}"
    output = Path(f"{stem}.srt")
    args = [str(executable), str(case.reference), str(case.input), str(output)]
    if mode == "no-split":
        args.append("--no-split")
    result = {"group": case.group, "case": case.name, "build": label, "mode": mode, "cues": len(case.expected)}
    try:
        run = subprocess.run(args, cwd=folder, capture_output=True, timeout=420, check=False)
        log = (run.stdout + run.stderr).decode("utf-8", "replace")
        Path(f"{stem}.log").write_text(log, encoding="utf-8")
        if run.returncode != 0:
            raise ValueError(f"exit {run.returncode}")
        actual = cue_times(read(output))
        if len(actual) != len(case.expected):
            raise ValueError(f"expected {len(case.expected)} cues, got {len(actual)}")
        errors = [max(abs(a - c), abs(b - d)) for (a, b), (c, d) in zip(actual, case.expected)]
        result.update(median_ms=median(errors), max_ms=max(errors), worst_cue=errors.index(max(errors)) + 1,
                      warned=WARNING in log)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        result["error"] = str(error)
    return result


def report(rows):
    print("Group | Case | Build | Mode | Median ms | Max ms | Warned")
    for row in rows:
        if "error" in row:
            print("{group} | {case} | {build} | {mode} | ERROR".format(**row), row["error"], flush=True)
        else:
            print("{group} | {case} | {build} | {mode} | {median_ms} | {max_ms} | {warned}".format(**row), flush=True)
    for group, mode in sorted({(row["group"], row["mode"]) for row in rows}):
        tested = [r for r in rows if (r["group"], r["mode"]) == (group, mode)
                  and r["build"] == "rustcue" and "error" not in r]
        false_warnings = sum(r["warned"] and r["max_ms"] <= BAD_ERROR_MS for r in tested)
        missed = sum(not r["warned"] and r["max_ms"] > BAD_ERROR_MS for r in tested)
        print(f"{group} {mode}: {false_warnings} false warnings, {missed} missed, {len(tested)} runs"
              f" (> {BAD_ERROR_MS} ms is bad)")


def main():
    parser = argparse.ArgumentParser(description=__doc__, epilog=CORPUS,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    for label in ("rustcue", "before", "alass"):
        parser.add_argument(f"--{label}", type=Path, required=True)
    parser.add_argument("--legacy-media", type=Path, help="Smith, Ochs, and Thaller media and caption pairs")
    parser.add_argument("--historical-audio", action="store_true",
                        help="Also use clean/music/noisy/missing WAVs and gaptruth/gapshift SRTs in --legacy-media")
    parser.add_argument("--new-media", type=Path, help="ATom Blake/Commane and Webb media and SRT pairs")
    groups = ("real-known", "held-out", "synthetic", "synthetic-audio")
    parser.add_argument("--group", action="append", choices=groups, help="Select a group (repeatable)")
    parser.add_argument("--stress", action="store_true", help="Sweep more cut locations and framerate changes")
    parser.add_argument("--jobs", type=int, default=3)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if args.historical_audio and not args.legacy_media:
        parser.error("--historical-audio requires --legacy-media")
    folder = Path(tempfile.mkdtemp(prefix="rustcue-bench-"))
    print(f"Outputs and logs: {folder}", flush=True)
    builds = [(label, getattr(args, label).resolve()) for label in ("alass", "before", "rustcue")]
    for label, executable in builds:
        if not executable.is_file():
            parser.error(f"{label} executable not found: {executable}")
    legacy, new = [p.resolve() if p else None for p in (args.legacy_media, args.new_media)]
    if os.name == "nt" and "RUSTCUE_FFMPEG_PATH" in os.environ:
        ffmpeg_folder = str(Path(os.environ["RUSTCUE_FFMPEG_PATH"]).resolve().parent)
        os.environ["PATH"] = ffmpeg_folder + os.pathsep + os.environ["PATH"]
    groups = args.group or groups
    inputs = [c for c in cases(folder, legacy, new, args.stress, groups, args.historical_audio) if c.group in groups]
    if not inputs:
        parser.error("no benchmark cases selected")
    jobs = [(folder, case, label, binary, mode) for case in inputs for label, binary in builds
            for mode in (("default",) if case.group == "synthetic" else ("default", "no-split"))]
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        rows = list(pool.map(measure, jobs))
    (folder / "results.json").write_text(json.dumps(rows, indent=2) + "\n", encoding="utf-8")
    report(rows)
    return int(any("error" in row for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
