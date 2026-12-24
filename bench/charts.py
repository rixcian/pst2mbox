#!/usr/bin/env python3
"""Draws the benchmark charts of the README into docs/. Needs fonttools: python3 bench/charts.py

Text becomes outlines, because GitHub does not load fonts for images.
"""
import pathlib
import sys

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont

ROOT = pathlib.Path(__file__).resolve().parent.parent
FONTS = {w: TTFont(ROOT / f"app/assets/fonts/Figtree-{w}.ttf") for w in ("Medium", "SemiBold", "Bold")}
THEMES = {
    "light": {"ink": "#10131f", "soft": "#565d70", "line": "#c9cedb", "bar": "#2447e6"},
    "dark": {"ink": "#f0f3fa", "soft": "#a3abbd", "line": "#3a4252", "bar": "#5c86ff"},
}

# Computer, what was converted, MB/s
RUNS = [
    ("Intel Core i9-13900H", "Test file, 14.43 GB in 33.1 s", 447),
    ("Apple M4", "Test file, 14.43 GB in 45.9 s", 322),
    ("Intel Core i9-13900H", "Real mailbox, 47.50 GB in 3.0 min", 271),
]
CONTENTS = [
    ("25,000", "emails"),
    ("58,372", "attachments"),
    ("13.4 GB", "of attachment data"),
    ("166", "folders, up to 10 levels deep"),
    ("3,853", "emails attached to other emails"),
    ("273,966", "recipients"),
]
# Size, number of files, GB. The other 3,853 attachments are emails.
ATTACHMENTS = [
    ("Under 6 KB", 32620, 0.1),
    ("20 to 400 KB", 18566, 3.6),
    ("1 to 4 MB", 3170, 7.7),
    ("5 to 20 MB", 163, 2.0),
]


def text(x, y, s, size, weight="Medium", color="ink"):
    font = FONTS[weight]
    glyphs, cmap, k = font.getGlyphSet(), font.getBestCmap(), size / font["head"].unitsPerEm
    out = []
    for c in s:
        name = cmap[ord(c)]
        pen = SVGPathPen(glyphs, ntos=lambda v: f"{v:g}")
        glyphs[name].draw(pen)
        if pen.getCommands():
            out.append(f'<path transform="translate({x:.1f} {y}) scale({k:.4f} {-k:.4f})" d="{pen.getCommands()}"/>')
        x += glyphs[name].width * k
    return f'<g fill="{{{color}}}">{"".join(out)}</g>'


def bar(x, y, width, tip, height=22):
    """Square at the baseline, rounded at the end"""
    r = min(4, width / 2)
    d = f"M{x} {y}h{width - r:.1f}q{r:g} 0 {r:g} {r:g}v{height - 2 * r:g}q0 {r:g} {-r:g} {r:g}h{r - width:.1f}z"
    return f'<path class="bar" data-tip="{tip}" fill="{{bar}}" d="{d}"/>'


def baseline(x, y1, y2):
    return f'<path d="M{x - 0.5} {y1}V{y2}" stroke="{{line}}"/>'


def svg(width, height, label, parts):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" aria-label="{label}">'
        f'{"".join(parts)}</svg>\n'
    )


def speed(width):
    narrow = width < 600
    left, step, top = (0, 92, 74) if narrow else (330, 66, 72)
    room = width - left - 100
    parts = [text(0, 28, "Conversion speed", 24, "Bold"), text(0, 52, "MB of the Outlook file per second", 15, color="soft")]
    for i, (computer, what, rate) in enumerate(RUNS):
        y = top + i * step
        parts += [text(0, y + 18, computer, 17, "SemiBold"), text(0, y + 38, what, 15, color="soft")]
        w, by = room * rate / RUNS[0][2], y + (48 if narrow else 10)
        parts += [bar(left, by, w, f"{computer}: {rate} MB/s. {what}"), text(left + w + 10, by + 17, f"{rate} MB/s", 17, "Bold")]
        if narrow:
            parts.append(baseline(left + 0.5, by - 4, by + 26))
    if not narrow:
        parts.append(baseline(left, top, top + 3 * step - 24))
    label = "Conversion speed: " + "; ".join(f"{c}, {w}, {r} MB/s" for c, w, r in RUNS)
    return svg(width, top + 3 * step - (0 if narrow else 14), label, parts)


def contents(width):
    columns = 2 if width < 600 else 3
    size = 34 if width < 600 else 44
    parts = [text(0, 28, "What the test file contains", 24, "Bold")]
    for i, (value, name) in enumerate(CONTENTS):
        x, y = width / columns * (i % columns), 92 + i // columns * 100
        parts.append(text(x, y, value, size, "Bold"))
        for j, line in enumerate(name.split(", ") if width >= 600 else wrap(name)):
            parts.append(text(x, y + 24 + 18 * j, line, 15, color="soft"))
    label = "The test file contains " + "; ".join(" ".join(c) for c in CONTENTS)
    return svg(width, 92 + (len(CONTENTS) // columns - 1) * 100 + 50, label, parts)


def wrap(s, limit=20):
    lines = [""]
    for word in s.split():
        if lines[-1] and len(lines[-1]) + len(word) >= limit:
            lines.append("")
        lines[-1] += (" " if lines[-1] else "") + word
    return lines


def attachments(width):
    narrow = width < 600
    left = 118 if narrow else 130
    panels = [("Number of files", 1, "{:,}"), ("Data in GB", 2, "{:.1f}")]
    parts = [text(0, 28, "Attachments by size", 24, "Bold")]
    for p, (head, column, form) in enumerate(panels):
        x = left if narrow else left + p * (width - left + 30) / 2
        top = 62 + (p * 190 if narrow else 0)
        room = (width - left if narrow else (width - left - 30) / 2) - 70
        parts += [text(x, top, head, 16, "SemiBold"), baseline(x, top + 14, top + 158)]
        for i, row in enumerate(ATTACHMENTS):
            y = top + 20 + i * 36
            if narrow or p == 0:
                parts.append(text(0, y + 17, row[0], 15, color="soft"))
            w = max(2, room * row[column] / max(r[column] for r in ATTACHMENTS))
            value = form.format(row[column])
            parts += [bar(x, y, w, f"{row[0]}: {row[1]:,} files, {row[2]} GB"), text(x + w + 8, y + 17, value, 15, "SemiBold")]
    label = "Attachments by size: " + "; ".join(f"{n}, {c:,} files, {g} GB" for n, c, g in ATTACHMENTS)
    return svg(width, 418 if narrow else 226, label, parts)


CHARTS = {"speed": speed, "contents": contents, "attachments": attachments}

if __name__ == "__main__":
    out = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "docs"
    for name, draw in CHARTS.items():
        for theme, colors in THEMES.items():
            chart = draw(880)
            for key, value in colors.items():
                chart = chart.replace("{" + key + "}", value)
            (out / f"benchmark-{name}-{theme}.svg").write_text(chart, encoding="utf-8", newline="\n")
