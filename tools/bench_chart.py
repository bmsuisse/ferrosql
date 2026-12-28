"""Writes the README's speed charts to assets/. Update the numbers from tools/bench.py."""

from html import escape
from pathlib import Path

CHARTS = {
    "speed": (
        "Single-core speedup vs sqlglot[c] (compiled)",
        "TPC-H + TPC-DS geomean (DuckDB & Databricks, PGO wheel)",
        [
            ("Transpile", 37.3, "37.3×"),
            ("Generate", 18.7, "18.7×"),
            ("Optimize", 13.6, "13.6×"),
            ("Lineage", 11.7, "11.7×"),
            ("Tokenize", 11.0, "11.0×"),
            ("Parse", 10.3, "10.3×"),
        ],
        (10.0, "10×"),
    ),
    "speed-pure": (
        "Single-core speedup vs pure sqlglot",
        "TPC-H + TPC-DS geomean (DuckDB & Databricks, PGO wheel)",
        [
            ("Transpile", 110.1, "110.1×"),
            ("Tokenize", 65.7, "65.7×"),
            ("Generate", 38.9, "38.9×"),
            ("Parse", 37.0, "37.0×"),
            ("Optimize", 22.6, "22.6×"),
            ("Lineage", 22.1, "22.1×"),
        ],
        None,
    ),
    "speed-batch": (
        "Batches on 24 threads vs sqlglot[c] on one core",
        "Throughput compared with single-core sqlglot[c]",
        [
            ("Optimize many", 120.0, "120×"),
            ("Transpile many", 47.5, "40–55×"),
            ("Parse many", 39.0, "39×"),
        ],
        None,
    ),
}
MODES = {
    "": ("#2a78d6", "#0b0b0b", "#5c5b57", "#c3c2b7"),
    "-dark": ("#3987e5", "#ffffff", "#a3a29d", "#52514e"),
}


def chart(title, subtitle, rows, ref_line, bar, ink, muted, axis):
    left, span, step, top = 170, 460, 34, 62
    bottom_pad = 28 if ref_line else 12
    height = top + step * len(rows) + bottom_pad
    biggest = max(value for _, value, _ in rows)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="720" height="{height}" viewBox="0 0 720 {height}" '
        f'role="img" aria-label="{escape(title)}" font-family="system-ui,-apple-system,Segoe UI,sans-serif" font-size="14">',
        f'<text x="0" y="20" font-size="16" font-weight="600" fill="{ink}">{escape(title)}</text>',
        f'<text x="0" y="40" font-size="12" fill="{muted}">{escape(subtitle)}</text>',
    ]
    axis_bottom = top + step * len(rows) - 6
    if ref_line is not None:
        ref_val, ref_label = ref_line
        rx = left + span * ref_val / biggest
        out.append(
            f'<line x1="{rx:.1f}" y1="{top - 8}" x2="{rx:.1f}" y2="{axis_bottom}" '
            f'stroke="{axis}" stroke-dasharray="4 4" stroke-width="1"/>'
        )
        out.append(
            f'<text x="{rx:.1f}" y="{axis_bottom + 16}" text-anchor="middle" font-size="11" fill="{muted}">'
            f'{escape(ref_label)}</text>'
        )
    for i, (name, value, label) in enumerate(rows):
        y, w = top + i * step, span * value / biggest
        out.append(f'<text x="{left - 12}" y="{y + 15}" text-anchor="end" fill="{ink}">{escape(name)}</text>')
        # square at the baseline, rounded at the data end
        out.append(f'<path d="M{left} {y}h{w - 4:.1f}q4 0 4 4v14q0 4 -4 4h{4 - w:.1f}z" fill="{bar}"/>')
        out.append(f'<text x="{left + w + 8:.1f}" y="{y + 16}" font-weight="600" fill="{ink}">{escape(label)}</text>')
    out.append(f'<path d="M{left} {top - 8}V{axis_bottom}" stroke="{axis}"/></svg>')
    return "\n".join(out) + "\n"


for stem, (title, subtitle, rows, ref_line) in CHARTS.items():
    for suffix, colours in MODES.items():
        Path(__file__).parents[1].joinpath("assets", f"{stem}{suffix}.svg").write_text(
            chart(title, subtitle, rows, ref_line, *colours)
        )
