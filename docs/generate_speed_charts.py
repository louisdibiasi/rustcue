"""Render recorded speed benchmark medians as a dark SVG matching accuracy.svg."""

import html
import json
import re
from pathlib import Path

DOCS = Path(__file__).resolve().parent
DATA_PATH = DOCS / "speed-results.json"


def short_ffmpeg_version(raw: str) -> str:
    match = re.search(r"ffmpeg version\s+([^\s-]+)", raw, re.IGNORECASE)
    return f"FFmpeg {match.group(1)}" if match else raw


def short_alass_commit(raw: str) -> str:
    match = re.match(r"([0-9a-f]{7,40})", raw.strip())
    return match.group(1) if match else ""


def format_versions_line(data: dict) -> str:
    versions = data.get("versions", {})
    parts = []
    if "rustcue" in versions:
        parts.append(versions["rustcue"])
    if "alass" in versions:
        alass_label = versions["alass"]
        commit = short_alass_commit(data.get("alass_source", ""))
        parts.append(f"{alass_label} ({commit})" if commit else alass_label)
    if "ffsubsync" in versions:
        parts.append(versions["ffsubsync"])
    if "ffmpeg" in versions:
        parts.append(short_ffmpeg_version(versions["ffmpeg"]))
    return " · ".join(parts)


def lookup_median(rows: list[dict], reference: str, minutes: int, engine: str):
    for row in rows:
        if (
            row.get("reference") == reference
            and row.get("minutes") == minutes
            and row.get("engine") == engine
        ):
            return row.get("median_seconds")
    return None


def draw_chart(filename: str, title: str, subtitle: str, footer: str, groups: list) -> None:
    width = 640
    track_x = 152
    track_w = 378
    value_x = 616
    row_step = 34
    group_gap = 20

    values = [v for _, rows in groups for _, v, _ in rows if v is not None]
    if not values:
        raise ValueError("No valid median_seconds values found in speed-results.json")
    maximum = max(values)

    y_cursor = 88
    body_lines = []
    for group_idx, (group_label, rows) in enumerate(groups):
        if group_idx > 0:
            y_cursor += group_gap
        body_lines.append(
            f'    <text x="24" y="{y_cursor}" font-size="13" font-weight="600" '
            f'fill="#9da7b3">{html.escape(group_label)}</text>'
        )
        y_cursor += 12
        for label, value, accent in rows:
            text_y = y_cursor + 15
            body_lines.append(
                f'    <text x="24" y="{text_y}" font-size="14" fill="#e6edf3">'
                f'{html.escape(label)}</text>'
            )
            body_lines.append(
                f'    <rect x="{track_x}" y="{y_cursor}" width="{track_w}" '
                f'height="20" rx="3" fill="#21262d" stroke="#30363d"/>'
            )
            if value is None:
                body_lines.append(
                    f'    <text x="{value_x}" y="{text_y}" text-anchor="end" '
                    f'font-size="13" font-weight="600" fill="#9da7b3">failed</text>'
                )
            else:
                bar_w = max(2.0, track_w * value / maximum)
                fill = "#58a6ff" if accent else "#8b949e"
                body_lines.append(
                    f'    <rect x="{track_x}" y="{y_cursor}" width="{bar_w:.2f}" '
                    f'height="20" rx="3" fill="{fill}"/>'
                )
                body_lines.append(
                    f'    <text x="{value_x}" y="{text_y}" text-anchor="end" '
                    f'font-size="14" font-weight="600" fill="#e6edf3">{value:.3f} s</text>'
                )
            y_cursor += row_step

    divider_y = y_cursor + 10
    footer_y = divider_y + 24
    height = footer_y + 18

    desc = f"{subtitle}. {footer}."
    svg_lines = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-labelledby="title desc">',
        f'  <title id="title">{html.escape(title)}</title>',
        f'  <desc id="desc">{html.escape(desc)}</desc>',
        f'  <rect x="0.5" y="0.5" width="{width - 1}" height="{height - 1}" '
        f'rx="8" fill="#0d1117" stroke="#30363d"/>',
        '  <g font-family="system-ui, sans-serif" fill="#e6edf3">',
        f'    <text x="24" y="34" font-size="19" font-weight="600">{html.escape(title)}</text>',
        f'    <text x="24" y="56" font-size="13" fill="#9da7b3">{html.escape(subtitle)}</text>',
        *body_lines,
        f'    <line x1="24" y1="{divider_y}" x2="{width - 24}" y2="{divider_y}" stroke="#21262d"/>',
        f'    <text x="24" y="{footer_y}" font-size="11.5" fill="#9da7b3">{html.escape(footer)}</text>',
        '  </g>',
        '</svg>',
    ]
    (DOCS / filename).write_text("\n".join(svg_lines) + "\n", encoding="utf-8")


def main() -> None:
    data = json.loads(DATA_PATH.read_text(encoding="utf-8"))
    rows = data["results"]
    minutes = 30 if any(r["minutes"] == 30 for r in rows) else max(r["minutes"] for r in rows)
    runs = data["runs"]
    groups = [
        (
            f"{kind.title()} reference, {minutes} minutes",
            [
                (engine, lookup_median(rows, kind, minutes, engine), engine == "rustcue")
                for engine in ("rustcue", "alass", "ffsubsync")
            ],
        )
        for kind in ("subtitle", "audio")
    ]
    subtitle = f"Generated inputs · median of {runs} runs · lower is faster"
    footer = f"Measured with: {format_versions_line(data)}"
    draw_chart("speed.svg", "Single-file speed", subtitle, footer, groups)


if __name__ == "__main__":
    main()
