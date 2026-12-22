"""Draw the README benchmark cards from docs/benchmarks/*.json.

Usage:
    python scripts/benchmark_cards.py

Writes docs/assets/benchmarks.svg: one card per app, one bar per measure. Each
measure keeps its own colour on every card, and bars share a scale per measure so
cards compare at a glance. Lower is better for every measure.
"""

import json
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "docs/benchmarks"
TARGET = ROOT / "docs/assets/benchmarks.svg"

# (key, label, unit, digits, light colour, dark colour): slots 1-4 of the dataviz palette.
MEASURES = [
    ("startup_s", "Startup", "s", 2, "#257de0", "#338ced"),
    ("private_mib", "Private memory", "MiB", 0, "#f47230", "#e76624"),
    ("working_set_mib", "Working set", "MiB", 0, "#00b894", "#00a888"),
    ("size_mib", "Size on disk", "MiB", 0, "#f2a600", "#d28e05"),
]
FIRST = ["CastorDB", "DBeaver"]

WIDTH, PAD, CARD_GAP = 880, 16, 12
LABEL_W, BAR_W, ROW_H, HEAD_H = 150, 520, 28, 44
CARD_H = HEAD_H + ROW_H * len(MEASURES) + 12
TOP = 40


def value(app, key):
    return app["size_mib"] if key == "size_mib" else app["median"][key]


def load():
    apps = [json.loads(p.read_text(encoding="utf-8")) for p in sorted(SOURCE.glob("*.json"))]
    order = {name: i for i, name in enumerate(FIRST)}
    return sorted(apps, key=lambda a: (order.get(a["name"], len(FIRST)), a["name"].lower()))


def card(app, index, peaks):
    y = TOP + index * (CARD_H + CARD_GAP)
    title = escape(app["name"])
    version = escape(app.get("version") or "")
    parts = [
        f'<g transform="translate({PAD},{y})">',
        f'<rect class="card" width="{WIDTH - 2 * PAD}" height="{CARD_H}" rx="10"/>',
        f'<text class="name" x="20" y="28">{title}</text>',
        f'<text class="muted" x="{WIDTH - 2 * PAD - 20}" y="28" text-anchor="end">{version}</text>',
    ]
    for row, (key, label, unit, digits, *_rest) in enumerate(MEASURES):
        amount = value(app, key)
        width = max(4, BAR_W * amount / peaks[key])
        top = HEAD_H + row * ROW_H
        parts += [
            f'<text class="label" x="20" y="{top + 15}">{label}</text>',
            f'<rect class="m{row}" x="{LABEL_W}" y="{top + 3}" width="{width:.1f}" height="16" rx="4">'
            f"<title>{title}: {label} {amount:.{digits}f} {unit}</title></rect>",
            f'<text class="value" x="{LABEL_W + width + 8:.1f}" y="{top + 15}">{amount:.{digits}f} {unit}</text>',
        ]
    parts.append("</g>")
    return "\n".join(parts)


def main():
    apps = load()
    peaks = {key: max(value(app, key) for app in apps) for key, *_ in MEASURES}
    height = TOP + len(apps) * (CARD_H + CARD_GAP) + PAD
    light = "\n".join(f".m{i} {{ fill: {m[4]}; }}" for i, m in enumerate(MEASURES))
    dark = "\n".join(f".m{i} {{ fill: {m[5]}; }}" for i, m in enumerate(MEASURES))
    rows = apps[0]["database_rows"]
    assert all(app["database_rows"] == rows for app in apps), "results use different databases"
    svg = f"""<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" viewBox="0 0 {WIDTH} {height}" role="img" aria-label="Startup time, memory and disk size of CastorDB and other database clients">
<style>
text {{ font-family: -apple-system, 'Segoe UI', Helvetica, Arial, sans-serif; font-size: 13px; fill: #191919; }}
.card {{ fill: #ffffff; stroke: #d0d7de; }}
.name {{ font-size: 16px; font-weight: 600; }}
.muted {{ fill: #666666; }}
.label {{ fill: #444444; }}
.value {{ font-weight: 600; }}
{light}
@media (prefers-color-scheme: dark) {{
text {{ fill: #efefef; }}
.card {{ fill: #191919; stroke: #3d444d; }}
.muted, .label {{ fill: #9c9c9c; }}
{dark}
}}
</style>
<text class="muted" x="{PAD}" y="24">Lower is better. Opening a {rows:,}-row SQLite file on Windows 11; median of 5 runs.</text>
{chr(10).join(card(app, i, peaks) for i, app in enumerate(apps))}
</svg>
"""
    TARGET.write_text(svg, encoding="utf-8", newline="\n")
    print(f"wrote {TARGET.relative_to(ROOT)} with {len(apps)} cards")


if __name__ == "__main__":
    main()
