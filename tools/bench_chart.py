"""Writes the README's speed charts to assets/. Update the numbers from tools/bench.py."""

from html import escape
from pathlib import Path

GROUPED_CHART = (
    "Single-core speed vs sqlglot[c] (compiled)",
    "TPC-H + TPC-DS geomean (DuckDB & Databricks, PGO wheel) · higher is faster (sqlglot[c] = 1×)",
    [
        ("Transpile", [("ferrosql", 37.3, "37.3× (110.1× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.34, "0.34×")]),
        ("Generate", [("ferrosql", 18.7, "18.7× (38.9× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.48, "0.48×")]),
        ("Optimize", [("ferrosql", 13.6, "13.6× (22.6× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.60, "0.60×")]),
        ("Lineage", [("ferrosql", 11.7, "11.7× (22.1× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.53, "0.53×")]),
        ("Tokenize", [("ferrosql", 11.0, "11.0× (65.7× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.17, "0.17×")]),
        ("Parse", [("ferrosql", 10.3, "10.3× (37.0× vs pure)"), ("sqlglot[c]", 1.0, "1.0×"), ("sqlglot", 0.28, "0.28×")]),
    ],
    [10, 20, 30],
)

CHARTS = {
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
    "": ("#2a78d6", "#0b0b0b", "#5c5b57", "#c3c2b7", "#d97706", "#94a3b8"),
    "-dark": ("#3987e5", "#ffffff", "#a3a29d", "#52514e", "#f59e0b", "#64748b"),
}


def bar_path(left, y, w, h):
    r = min(3.0, w / 2.0)
    return f'<path d="M{left} {y}h{w - r:.1f}q{r:.1f} 0 {r:.1f} {r:.1f}v{h - 2 * r:.1f}q0 {r:.1f} -{r:.1f} {r:.1f}h{r - w:.1f}z"'


def grouped_chart(title, subtitle, groups, ticks, bar, ink, muted, axis, compiled_bar, pure_bar):
    width, left, span = 760, 116, 470
    bar_h, inner_gap, group_gap = 13, 3, 14
    legend_y, top = 56, 82
    group_h = 3 * bar_h + 2 * inner_gap
    axis_bottom = top + len(groups) * (group_h + group_gap) - group_gap + 6
    height = axis_bottom + 26
    biggest = max(val for _, series in groups for _, val, _ in series)
    colors = {"ferrosql": bar, "sqlglot[c]": compiled_bar, "sqlglot": pure_bar}
    legend = [("ferrosql (PGO)", bar, 0), ("sqlglot[c] (compiled, 1×)", compiled_bar, 140), ("sqlglot (pure)", pure_bar, 344)]

    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" '
        f'role="img" aria-label="{escape(title)}" font-family="system-ui,-apple-system,Segoe UI,sans-serif" font-size="13">',
        f'<text x="0" y="20" font-size="16" font-weight="600" fill="{ink}">{escape(title)}</text>',
        f'<text x="0" y="39" font-size="12" fill="{muted}">{escape(subtitle)}</text>',
    ]
    for label, color, dx in legend:
        out.append(f'<rect x="{dx}" y="{legend_y - 10}" width="12" height="12" rx="3" fill="{color}"/>')
        out.append(f'<text x="{dx + 18}" y="{legend_y}" font-size="12" fill="{ink}">{escape(label)}</text>')
    for tick in ticks:
        tx = left + span * tick / biggest
        out.append(
            f'<line x1="{tx:.1f}" y1="{top - 6}" x2="{tx:.1f}" y2="{axis_bottom}" '
            f'stroke="{axis}" stroke-dasharray="3 4" stroke-width="1" opacity="0.65"/>'
        )
        out.append(
            f'<text x="{tx:.1f}" y="{axis_bottom + 16}" text-anchor="middle" font-size="11" fill="{muted}">{tick}×</text>'
        )
    out.append(f'<text x="{left}" y="{axis_bottom + 16}" text-anchor="middle" font-size="11" fill="{muted}">0×</text>')

    for gi, (name, series) in enumerate(groups):
        gy = top + gi * (group_h + group_gap)
        out.append(f'<text x="{left - 12}" y="{gy + group_h / 2 + 5:.1f}" text-anchor="end" font-size="14" font-weight="600" fill="{ink}">{escape(name)}</text>')
        for si, (engine, value, label) in enumerate(series):
            y = gy + si * (bar_h + inner_gap)
            w = max(3.0, span * value / biggest)
            weight = ' font-weight="600"' if engine == "ferrosql" else ""
            fill = ink if engine == "ferrosql" else muted
            out.append(f'{bar_path(left, y, w, bar_h)} fill="{colors[engine]}"/>')
            out.append(f'<text x="{left + w + 7:.1f}" y="{y + bar_h - 2}" font-size="11.5"{weight} fill="{fill}">{escape(label)}</text>')

    out.append(f'<path d="M{left} {top - 6}V{axis_bottom}" stroke="{axis}"/></svg>')
    return "\n".join(out) + "\n"


def chart(title, subtitle, rows, ref_line, bar, ink, muted, axis, *_rest):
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
        out.append(f'{bar_path(left, y, w, 22)} fill="{bar}"/>')
        out.append(f'<text x="{left + w + 8:.1f}" y="{y + 16}" font-weight="600" fill="{ink}">{escape(label)}</text>')
    out.append(f'<path d="M{left} {top - 8}V{axis_bottom}" stroke="{axis}"/></svg>')
    return "\n".join(out) + "\n"


assets = Path(__file__).parents[1].joinpath("assets")
for suffix, colours in MODES.items():
    assets.joinpath(f"speed{suffix}.svg").write_text(grouped_chart(*GROUPED_CHART, *colours))
for stem, (title, subtitle, rows, ref_line) in CHARTS.items():
    for suffix, colours in MODES.items():
        assets.joinpath(f"{stem}{suffix}.svg").write_text(
            chart(title, subtitle, rows, ref_line, *colours)
        )
