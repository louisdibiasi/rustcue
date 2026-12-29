"""Render the recorded bulk time and accuracy as SVGs in the benchmark run."""

import argparse
from html import escape
import json
from pathlib import Path
import re


def chart(path, title, subtitle, footer, rows, scale):
    # Match the dimensions, palette and typography of docs/speed.svg.
    body = []
    height = 140 + 34 * len(rows)
    for index, (name, value, label) in enumerate(rows):
        y = 88 + index * 34
        color = "#58a6ff" if name == "rustcue" else "#8b949e"
        label_color = "#e6edf3" if value is not None else "#9da7b3"
        body += [
            f'    <text x="24" y="{y + 15}" font-size="14">{escape(name)}</text>',
            f'    <rect x="152" y="{y}" width="378" height="20" rx="3" fill="#21262d" stroke="#30363d"/>',
        ]
        if value:
            body.append(f'    <rect x="152" y="{y}" width="{378 * value / scale:.2f}" height="20" rx="3" fill="{color}"/>')
        body.append(f'    <text x="616" y="{y + 15}" text-anchor="end" font-size="14" '
                    f'font-weight="600" fill="{label_color}">{escape(label)}</text>')

    with path.open("x", encoding="utf-8") as svg:
        svg.write("\n".join([
            f'<svg xmlns="http://www.w3.org/2000/svg" width="640" height="{height}" viewBox="0 0 640 {height}" '
            'role="img" aria-labelledby="title desc">',
            f'  <title id="title">{escape(title)}</title>',
            f'  <desc id="desc">{escape(". ".join([subtitle, footer, *(f"{name}: {label}" for name, _, label in rows)]))}</desc>',
            f'  <rect x="0.5" y="0.5" width="639" height="{height - 1}" rx="8" fill="#0d1117" stroke="#30363d"/>',
            '  <g font-family="system-ui, sans-serif" fill="#e6edf3">',
            f'    <text x="24" y="34" font-size="19" font-weight="600">{escape(title)}</text>',
            f'    <text x="24" y="56" font-size="13" fill="#9da7b3">{escape(subtitle)}</text>',
            *body,
            f'    <line x1="24" y1="{height - 44}" x2="616" y2="{height - 44}" stroke="#21262d"/>',
            f'    <text x="24" y="{height - 20}" font-size="11.5" fill="#9da7b3">{escape(footer)}</text>',
            '  </g>',
            '</svg>',
            '',
        ]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", help="Directory name passed to bulk_benchmark.py --run")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    folder = (root / args.run).resolve()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", args.run) or folder.parent != root:
        parser.error("run must be a directory name inside this script's directory")

    try:
        data = json.loads((folder / "results.json").read_text(encoding="utf-8"))
        if data["schema"] != 1:
            raise ValueError("unsupported results schema")
        count, tools = data["case_count"], data["tools"]
        speed, accuracy = [], []
        failures = []
        for name in ("rustcue", "alass", "ffsubsync", "lapse", "suba"):
            tool = tools[name]
            if tool["status"] == "skipped":
                speed.append((name, None, "skipped"))
                accuracy.append((name, None, "skipped"))
                continue
            if len(tool["trials"]) != count:
                raise ValueError(f"{name}: incomplete results")
            seconds = tool["total_wall_seconds"]
            correct = tool["correct_files"]
            speed.append((name, seconds, f"{seconds:.3f} s"))
            accuracy.append((name, correct, f"{correct} / {count}"))
            if tool["failed_runs"]:
                failures.append(f"{name} {tool['failed_runs']}")

        paths = [folder / "bulk-time.svg", folder / "bulk-accuracy.svg"]
        if any(path.exists() for path in paths):
            raise ValueError("chart files already exist in this run directory")
        label = f"{count} files · {data['workload']}"
        footer = "Failed attempts included · " + ", ".join(failures) if failures else "One CLI invocation per file · includes startup"
        chart(paths[0], "Bulk subtitle sync time", f"{label} · lower is faster", footer, speed,
              max((value for _, value, _ in speed if value is not None), default=0) or 1)
        chart(paths[1], "Bulk subtitle sync accuracy", f"{label} · higher is better",
              f"Every cue start and end within {data['tolerance_ms'] / 1000:g} s · failed outputs count as incorrect",
              accuracy, count)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    for path in paths:
        print(path)


if __name__ == "__main__":
    main()
