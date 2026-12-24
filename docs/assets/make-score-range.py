"""Draw the score-range diagram in docs/explanation/skipping-coverage.md.

One bar per complexity, from the score at 100% coverage to the score at 0%,
against the default threshold. A light and a dark version:

    python3 docs/assets/make-score-range.py docs/assets
"""

import math
import sys
from pathlib import Path

THRESHOLD = 30
LAST = 36
W, H = 880, 470
LEFT, RIGHT, TOP, BOTTOM = 62, 24, 92, 58
Y_MAX = 2000
FONT = "system-ui,-apple-system,'Segoe UI',Helvetica,Arial,sans-serif"
CASES = {"pass": "#0aac23", "open": None, "fail": "#dc3c3d"}
MODES = {
    "": {"surface": "#ffffff", "ink": "#191919", "soft": "#666666", "grid": "#e7e7e7", "open": "#257de0"},
    "-dark": {"surface": "#191919", "ink": "#efefef", "soft": "#9c9c9c", "grid": "#303030", "open": "#338ced"},
}


def case(c):
    if c * c + c <= THRESHOLD:
        return "pass"
    return "open" if c <= THRESHOLD else "fail"


def y(score):
    return TOP + (H - TOP - BOTTOM) * (1 - math.log(score) / math.log(Y_MAX))


def draw(mode):
    step = (W - LEFT - RIGHT) / LAST
    edge = lambda c: LEFT + step * (c - 1)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" font-family="{FONT}" role="img">',
        "<title>Score range by complexity at threshold 30</title>",
        "<desc>Complexity 1 to 5 stays at or below 30 at any coverage. From 6 to 30 the range crosses 30. From 31 on it lies above 30.</desc>",
        f'<rect width="{W}" height="{H}" rx="8" fill="{mode["surface"]}"/>',
    ]

    def text(x, at, label, fill="soft", size=13, anchor="middle", weight=400):
        out.append(f'<text x="{x:.1f}" y="{at:.1f}" fill="{mode[fill]}" font-size="{size}" text-anchor="{anchor}" font-weight="{weight}">{label}</text>')

    text(LEFT, 26, "Score range by complexity, from 100% to 0% coverage", "ink", 16, "start", 600)
    for score in (1, 10, 100, 1000):
        out.append(f'<line x1="{LEFT}" x2="{W - RIGHT}" y1="{y(score):.1f}" y2="{y(score):.1f}" stroke="{mode["grid"]}"/>')
        text(LEFT - 8, y(score) + 4, f"{score:,}", anchor="end")

    zones = [("pass", "Always passes"), ("open", "Coverage decides"), ("fail", "Always fails")]
    for kind, name in zones:
        members = [c for c in range(1, LAST + 1) if case(c) == kind]
        x1, x2 = edge(members[0]) + 3, edge(members[-1] + 1) - 3
        color = CASES[kind] or mode["open"]
        out.append(f'<rect x="{x1:.1f}" y="{TOP - 14}" width="{x2 - x1:.1f}" height="4" rx="2" fill="{color}"/>')
        text((x1 + x2) / 2, TOP - 24, name, "ink", 14, weight=600)

    for c in range(1, LAST + 1):
        kind = case(c)
        top, bottom = y(c * c + c), y(c)
        color = CASES[kind] or mode["open"]
        out.append(f'<rect x="{edge(c) + 4:.1f}" y="{top:.1f}" width="{step - 8:.1f}" height="{bottom - top:.1f}" rx="4" fill="{color}"/>')

    line = y(THRESHOLD)
    out.append(f'<line x1="{LEFT}" x2="{W - RIGHT}" y1="{line:.1f}" y2="{line:.1f}" stroke="{mode["ink"]}" stroke-width="2" stroke-dasharray="6 4"/>')
    text(LEFT - 8, line + 4, "30", "ink", 13, "end", 600)
    text(LEFT + 6, line - 8, "Threshold", "ink", 13, "start", 600)

    for c in (1, 5, 6, 10, 15, 20, 25, 30, 31, 36):
        text(edge(c) + step / 2, H - BOTTOM + 20, c)
    text((LEFT + W - RIGHT) / 2, H - 14, "Complexity of the function. Score on a logarithmic scale.")
    return "\n".join([*out, "</svg>"]) + "\n"


for suffix, mode in MODES.items():
    Path(sys.argv[1], f"score-range{suffix}.svg").write_text(draw(mode), encoding="utf-8")
