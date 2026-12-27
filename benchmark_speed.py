"""Compare three installed executables on deterministic generated SRT and WAV inputs.

Run on Windows: python benchmark_speed.py --rustcue PATH --alass PATH
    --ffsubsync-python PATH --ffmpeg PATH --ffprobe PATH
The ffsubsync path is its environment's python.exe. No dependencies are installed.
Memory is the sampled peak combined working set of the engine and its children.
"""
import argparse
from array import array
import ctypes
from ctypes import wintypes
import json
import math
import os
from pathlib import Path
import platform
import random
import statistics
import subprocess
import sys
import tempfile
import time
import wave

sys.dont_write_bytecode = True
from benchmark import cue_times, format_time


class Counters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (name, ctypes.c_size_t) for name in (
            "peak_working_set", "working_set", "peak_paged_pool", "paged_pool",
            "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile")]


class ProcessEntry(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("usage", wintypes.DWORD), ("pid", wintypes.DWORD),
                ("heap", ctypes.c_size_t), ("module", wintypes.DWORD), ("threads", wintypes.DWORD),
                ("parent", wintypes.DWORD), ("priority", ctypes.c_long), ("flags", wintypes.DWORD),
                ("exe", wintypes.WCHAR * 260)]


def measure(command, env):
    start = time.perf_counter()
    proc = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    kernel.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry)]
    kernel.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry)]
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
    peak = 0
    while proc.poll() is None:
        snapshot = kernel.CreateToolhelp32Snapshot(2, 0)
        if snapshot == ctypes.c_void_p(-1).value:
            proc.kill()
            proc.wait()
            raise ctypes.WinError(ctypes.get_last_error())
        parents = {}
        try:
            entry = ProcessEntry()
            entry.size = ctypes.sizeof(entry)
            more = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
            while more:
                parents[entry.pid] = entry.parent
                more = kernel.Process32NextW(snapshot, ctypes.byref(entry))
        finally:
            kernel.CloseHandle(snapshot)
        tree = {proc.pid}
        while True:
            expanded = tree | {pid for pid, parent in parents.items() if parent in tree}
            if expanded == tree:
                break
            tree = expanded
        total = 0
        for pid in tree:
            handle = kernel.OpenProcess(0x1000 | 0x10, False, pid)
            if handle:
                try:
                    c = Counters()
                    c.cb = ctypes.sizeof(c)
                    if psapi.GetProcessMemoryInfo(handle, ctypes.byref(c), c.cb):
                        total += c.working_set
                finally:
                    kernel.CloseHandle(handle)
        peak = max(peak, total)
        time.sleep(0.005)
    return proc.returncode, time.perf_counter() - start, peak


def generate(folder, minutes):
    rng = random.Random(278 + minutes)
    spans = []
    for i in range(minutes * 60 // 6):
        start = 5000 + i * 6000 + rng.randrange(1200)
        spans.append((start, start + rng.randrange(900, 2400)))
    def srt(path, offset):
        path.write_text("".join(f"{i}\n{format_time(a+offset)} --> {format_time(b+offset)}\nDialogue {i}\n\n"
                                for i, (a, b) in enumerate(spans, 1)), encoding="utf-8")
    truth, incoming, audio = (folder / f"{minutes}-{x}" for x in ("truth.srt", "input.srt", "audio.wav"))
    srt(truth, 0)
    srt(incoming, 2800)
    rate = 8000
    voiced = array("h", (int(9000 * (0.6 + 0.4 * math.sin(math.tau * 4 * t / rate)) *
                               sum(math.sin(math.tau * 140 * h * t / rate) / h for h in range(1, 21)))
                          for t in range(rate)))
    if sys.byteorder == "big":
        voiced.byteswap()
    sound = voiced.tobytes()
    silence = bytes(2 * rate)
    with wave.open(str(audio), "wb") as w:
        w.setparams((1, 2, rate, 0, "NONE", ""))
        for second in range(minutes * 60 + 8):
            w.writeframesraw(sound if any(a // 1000 <= second < b // 1000 for a, b in spans) else silence)
    return truth, incoming, audio, spans


def chart(rows, path):
    width = 1000
    height = 80 + 29 * len(rows)
    max_time = max((r["median_seconds"] or 0 for r in rows), default=1) or 1
    colors = {"rustcue": "#1b5e9b", "alass": "#a34a00", "ffsubsync": "#386641"}
    lines = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
             f'<rect width="{width}" height="{height}" fill="#fff"/>',
             '<text x="16" y="26" fill="#111" font-family="sans-serif" font-size="17">Median seconds (lower is faster); synthetic inputs</text>']
    for i, row in enumerate(rows):
        y = 52 + 29 * i
        label = f'{row["reference"]} {row["minutes"]} min / {row["engine"]}'
        value = row["median_seconds"]
        lines.append(f'<text x="16" y="{y+13}" fill="#111" font-family="sans-serif" font-size="13">{label}</text>')
        if value is not None:
            bar = max(1, 560 * value / max_time)
            lines.append(f'<rect x="250" y="{y}" width="{bar:.1f}" height="16" fill="{colors[row["engine"]]}"/>')
            lines.append(f'<text x="{260+bar:.1f}" y="{y+13}" fill="#111" font-family="sans-serif" font-size="13">{value:.2f}s</text>')
        else:
            lines.append(f'<text x="250" y="{y+13}" fill="#a00000" font-family="sans-serif" font-size="13">failed</text>')
    lines.append('</svg>')
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("rustcue", "alass", "ffsubsync-python", "ffmpeg", "ffprobe"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--minutes", type=int, nargs="+", default=[2, 10, 30])
    args = parser.parse_args()
    if os.name != "nt" or args.runs < 1 or any(m < 1 for m in args.minutes):
        parser.error("Windows, positive durations and at least one run are required")
    env = os.environ.copy()
    env.update(RUSTCUE_FFMPEG_PATH=str(args.ffmpeg), RUSTCUE_FFPROBE_PATH=str(args.ffprobe),
               ALASS_FFMPEG_PATH=str(args.ffmpeg), ALASS_FFPROBE_PATH=str(args.ffprobe))
    env["PATH"] = str(args.ffmpeg.parent) + os.pathsep + env.get("PATH", "")
    versions = {}
    for name, command in {"rustcue": [str(args.rustcue), "--version"],
                          "alass": [str(args.alass), "--version"],
                          "ffsubsync": [str(args.ffsubsync_python), "-m", "ffsubsync.ffsubsync", "--version"],
                          "ffmpeg": [str(args.ffmpeg), "-version"]}.items():
        versions[name] = subprocess.check_output(command, env=env, stderr=subprocess.DEVNULL, text=True).splitlines()[0]
    rows = []
    with tempfile.TemporaryDirectory(prefix="rustcue-speed-") as temp:
        folder = Path(temp)
        for minutes in args.minutes:
            truth, incoming, audio, expected = generate(folder, minutes)
            for kind, reference in (("subtitle", truth), ("audio", audio)):
                for engine in ("rustcue", "alass", "ffsubsync"):
                    trials = []
                    for run in range(args.runs):
                        output = folder / f"{engine}-{kind}-{minutes}-{run}.srt"
                        command = ([str(args.ffsubsync_python), "-m", "ffsubsync.ffsubsync", str(reference), "-i", str(incoming), "-o", str(output)]
                                   if engine == "ffsubsync" else [str(getattr(args, engine)), str(reference), str(incoming), str(output)])
                        code, seconds, peak = measure(command, env)
                        actual = cue_times(output.read_text(encoding="utf-8-sig")) if output.exists() else []
                        errors = [max(abs(a-c), abs(b-d)) for (a,b),(c,d) in zip(actual, expected)] if len(actual) == len(expected) else []
                        trials.append(dict(exit_code=code, seconds=seconds, peak_bytes=peak,
                                           median_cue_error_ms=statistics.median(errors) if errors else None,
                                           worst_cue_error_ms=max(errors) if errors else None))
                    good = [t for t in trials if t["exit_code"] == 0 and t["median_cue_error_ms"] is not None]
                    row = dict(reference=kind, minutes=minutes, engine=engine, trials=trials,
                               median_seconds=statistics.median(t["seconds"] for t in good) if len(good)==args.runs else None,
                               median_peak_bytes=statistics.median(t["peak_bytes"] for t in good) if len(good)==args.runs else None,
                               median_cue_error_ms=statistics.median(t["median_cue_error_ms"] for t in good) if len(good)==args.runs else None)
                    rows.append(row)
                    print(kind, minutes, engine, row["median_seconds"], flush=True)
    report = dict(machine=platform.platform(), processor=platform.processor(), python=sys.version,
                  versions=versions, alass_source="874f02d (caller must supply a build of this revision)", runs=args.runs,
                  memory="sampled peak sum of working sets of process and descendants; shared pages can be counted more than once",
                  inputs="synthetic voiced tones and subtitle timings, constant 2800 ms delay", results=rows)
    docs = Path(__file__).resolve().parent / "docs"
    (docs / "speed-results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    chart(rows, docs / "speed.svg")


if __name__ == "__main__":
    main()
