"""Render the recorded benchmark medians as SVG without third-party packages."""
import html
import json
from pathlib import Path

DOCS = Path(__file__).resolve().parent
DATA = json.loads((DOCS / "speed-results.json").read_text(encoding="utf-8"))


def draw(filename, title, subtitle, groups):
    width = 820
    height = 100 + sum(44 + 32 * len(rows) for _, rows in groups)
    maximum = max(value for _, rows in groups for _, value, _ in rows if value is not None)
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img" aria-labelledby="title desc">',
           f'<title id="title">{html.escape(title)}</title>',
           f'<desc id="desc">{html.escape(subtitle)}</desc>',
           f'<rect width="{width}" height="{height}" fill="#ffffff"/>',
           f'<g font-family="Arial, sans-serif" fill="#20252b"><text x="24" y="32" font-size="22" font-weight="bold">{html.escape(title)}</text>',
           f'<text x="24" y="57" font-size="14">{html.escape(subtitle)}</text>']
    y = 90
    for group, rows in groups:
        out.append(f'<text x="24" y="{y}" font-size="16" font-weight="bold">{html.escape(group)}</text>')
        y += 14
        for label, value, accent in rows:
            out.append(f'<text x="24" y="{y+17}" font-size="14">{html.escape(label)}</text>')
            if value is None:
                out.append(f'<text x="260" y="{y+17}" font-size="14">failed</text>')
            else:
                bar = 445 * value / maximum
                color = '#245f9e' if accent else '#737b84'
                out.append(f'<rect x="260" y="{y}" width="{bar:.2f}" height="23" fill="{color}"/>')
                # Small bars need an outside label to stay readable.
                if bar >= 68:
                    out.append(f'<text x="{260+bar-7:.2f}" y="{y+16}" text-anchor="end" font-size="13" fill="#fff">{value:.3f} s</text>')
                else:
                    out.append(f'<text x="{268+bar:.2f}" y="{y+16}" font-size="13">{value:.3f} s</text>')
            y += 32
        y += 30
    out.append('</g></svg>')
    (DOCS / filename).write_text('\n'.join(out) + '\n', encoding='utf-8')


def value(rows, reference, minutes, engine='rustcue'):
    return next((r['median_seconds'] for r in rows if r['reference'] == reference and r['minutes'] == minutes and r['engine'] == engine), None)


rows = DATA['results']
minutes = 30 if any(r['minutes'] == 30 for r in rows) else max(r['minutes'] for r in rows)
groups = [(f'{kind.title()} reference, {minutes} minutes', [(engine, value(rows, kind, minutes, engine), engine == 'rustcue') for engine in ('rustcue', 'alass', 'ffsubsync')]) for kind in ('subtitle', 'audio')]
draw('speed.svg', 'Single-file speed', f"Generated inputs · median of {DATA['runs']} runs · lower is faster", groups)
old = DATA['before_optimization']['results']
groups = [(f'{kind.title()} reference, 30 minutes', [('Before optimization', value(old, kind, 30), False), ('After optimization', value(rows, kind, 30), True)]) for kind in ('subtitle', 'audio')]
draw('speed-single-before-after.svg', 'rustcue before and after', f"Generated single files · medians: 3 before, {DATA['runs']} after · lower is faster", groups)
groups = [(case['label'], [('Before optimization', case['before_seconds'], False), ('After optimization', case['after_seconds'], True)]) for case in DATA['folder_comparison']['cases']]
draw('speed-folder-before-after.svg', 'Folder dry-run speed', 'Generated inputs · median of 3 runs · lower is faster', groups)
