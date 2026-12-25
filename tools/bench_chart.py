"""Writes the README's speed charts to assets/. Update the numbers from tools/bench.py."""

from pathlib import Path

CHARTS = {
    "speed": (
        "One core: how many times faster than sqlglot",
        [
            ("Optimize a query", 9.7, "9.7×"),
            ("Translate DuckDB → Databricks", 5.7, "5.7×"),
            ("Parse", 5.5, "5.5×"),
            ("Translate Databricks → DuckDB", 4.5, "4.5×"),
            ("Parse, then visit every node", 2.0, "2×"),
        ],
    ),
    "speed-batch": (
        "Batches on 24 threads, compared with sqlglot on one",
        [
            ("Optimize many", 120, "120×"),
            ("Translate many", 47, "40–55×"),
            ("Parse many", 39, "39×"),
        ],
    ),
}
MODES = {"": ("#2a78d6", "#0b0b0b", "#c3c2b7"), "-dark": ("#3987e5", "#ffffff", "#52514e")}


def chart(title, rows, bar, ink, axis):
    left, span, step, top = 250, 400, 34, 48
    height = top + step * len(rows) + 6
    biggest = max(value for _, value, _ in rows)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="720" height="{height}" viewBox="0 0 720 {height}" '
        f'role="img" aria-label="{title}" font-family="system-ui,-apple-system,Segoe UI,sans-serif" font-size="14">',
        f'<text x="0" y="20" font-size="16" font-weight="600" fill="{ink}">{title}</text>',
    ]
    for i, (name, value, label) in enumerate(rows):
        y, w = top + i * step, span * value / biggest
        out.append(f'<text x="{left - 10}" y="{y + 15}" text-anchor="end" fill="{ink}">{name}</text>')
        # square at the baseline, rounded at the data end
        out.append(f'<path d="M{left} {y}h{w - 4:.1f}q4 0 4 4v14q0 4 -4 4h{4 - w:.1f}z" fill="{bar}"/>')
        out.append(f'<text x="{left + w + 8:.1f}" y="{y + 16}" font-weight="600" fill="{ink}">{label}</text>')
    out.append(f'<path d="M{left} {top - 8}V{height - 8}" stroke="{axis}"/></svg>')
    return "\n".join(out) + "\n"


for stem, (title, rows) in CHARTS.items():
    for suffix, colours in MODES.items():
        Path(__file__).parents[1].joinpath("assets", f"{stem}{suffix}.svg").write_text(chart(title, rows, *colours))
