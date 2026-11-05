#!/usr/bin/env python3
"""Add (or replace) the `settings` cog glyph in assets/justquery-icons.ttf.

The icon set's original SVG → TTF pipeline was not kept in the repo, so this hand-draws the one
glyph that came later — a cog in the set's outlined style (1000 upem, ~70-unit stroke, centred in
the em like the Ionicons-derived glyphs) — and writes it straight into the font with fontTools.
Also writes icons/settings.svg (the same outline, on the set's 512 grid, for the record) and a
preview PNG next to the font for eyeballing. Run from the repo root:

    python tools/icon_font_settings.py

Requires `fonttools` (and `Pillow` for the preview — skipped if missing).
"""
import json
import math
import os

from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

FONT = os.path.join("assets", "justquery-icons.ttf")
SVG = os.path.join("icons", "settings.svg")
PREVIEW = os.path.join("icons", "build", "settings_preview.png")
NAME = "settings"
CODEPOINT = 0xE920

UPEM = 1000
CX, CY = 500.0, 500.0
STROKE = 70.0  # ≈36 on the 512 grid — inside the set's 32–48 range
TEETH = 8
R_OUT = 440.0  # tooth tip radius
R_ROOT = 352.0  # tooth root radius
TIP_HALF = math.radians(8.5)  # half-angle of a tooth tip
BASE_HALF = math.radians(14.5)  # half-angle of a tooth base
ROOT_SEGS = 8  # segments per root arc
HUB_R = 165.0  # centre ring outer radius


def cog_outline():
    """The cog's outer silhouette (counter-clockwise, y up) as a list of (x, y)."""
    pts = []
    pitch = 2 * math.pi / TEETH
    for i in range(TEETH):
        a = i * pitch  # tooth centre angle
        # tooth: base-left → tip-left → tip-right → base-right (ccw)
        for ang, r in (
            (a - BASE_HALF, R_ROOT),
            (a - TIP_HALF, R_OUT),
            (a + TIP_HALF, R_OUT),
            (a + BASE_HALF, R_ROOT),
        ):
            pts.append((CX + r * math.cos(ang), CY + r * math.sin(ang)))
        # root arc to the next tooth's base
        a0, a1 = a + BASE_HALF, a + pitch - BASE_HALF
        for k in range(1, ROOT_SEGS):
            t = a0 + (a1 - a0) * k / ROOT_SEGS
            pts.append((CX + R_ROOT * math.cos(t), CY + R_ROOT * math.sin(t)))
    return pts


def offset_polygon(pts, d):
    """Offset a simple ccw polygon inward by `d` (edge normals + line intersections)."""
    n = len(pts)
    lines = []
    for i in range(n):
        (x0, y0), (x1, y1) = pts[i], pts[(i + 1) % n]
        ex, ey = x1 - x0, y1 - y0
        L = math.hypot(ex, ey)
        # inward normal of a ccw polygon = left normal (-ey, ex)
        nx, ny = -ey / L, ex / L
        lines.append((x0 + nx * d, y0 + ny * d, ex, ey))
    out = []
    for i in range(n):
        px, py, ux, uy = lines[i - 1]
        qx, qy, vx, vy = lines[i]
        den = ux * vy - uy * vx
        if abs(den) < 1e-9:
            out.append((qx, qy))
            continue
        t = ((qx - px) * vy - (qy - py) * vx) / den
        out.append((px + ux * t, py + uy * t))
    return out


def circle(r, segs=48):
    return [(CX + r * math.cos(2 * math.pi * k / segs), CY + r * math.sin(2 * math.pi * k / segs)) for k in range(segs)]


def contours():
    """(points, clockwise) per contour: outer ring edges cw (filled), inner edges ccw (holes)."""
    outer = cog_outline()
    inner = offset_polygon(outer, STROKE)
    hub_out = circle(HUB_R)
    hub_in = circle(HUB_R - STROKE)
    return [
        (list(reversed(outer)), True),
        (inner, False),
        (list(reversed(hub_out)), True),
        (hub_in, False),
    ]


def build_glyph():
    pen = TTGlyphPen(None)
    for pts, _cw in contours():
        pen.moveTo((round(pts[0][0]), round(pts[0][1])))
        for x, y in pts[1:]:
            pen.lineTo((round(x), round(y)))
        pen.closePath()
    return pen.glyph()


def write_font():
    font = TTFont(FONT)
    glyph = build_glyph()
    order = font.getGlyphOrder()
    if NAME not in order:
        font.setGlyphOrder(order + [NAME])
    font["glyf"][NAME] = glyph
    font["hmtx"][NAME] = (UPEM, 0)  # the set's advance: one em, zero lsb (glyphs centre themselves)
    for table in font["cmap"].tables:
        if table.isUnicode():
            table.cmap[CODEPOINT] = NAME
    if "post" in font and hasattr(font["post"], "extraNames") and NAME not in font["post"].extraNames:
        font["post"].extraNames.append(NAME)
    glyph.recalcBounds(font["glyf"])
    font["maxp"].recalc(font)
    font.save(FONT)
    print(f"{FONT}: '{NAME}' at U+{CODEPOINT:04X}, bounds "
          f"{glyph.xMin} {glyph.yMin} {glyph.xMax} {glyph.yMax}, {glyph.numberOfContours} contours")


def write_svg():
    """The same outline on the set's 512 grid, y flipped (SVG y is down), as one even-odd path."""
    s = 512 / UPEM
    d = []
    for pts, _ in contours():
        d.append("M" + " L".join(f"{x * s:.1f} {(UPEM - y) * s:.1f}" for x, y in pts) + " Z")
    with open(SVG, "w", encoding="utf-8") as f:
        f.write('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" fill="currentColor">\n')
        f.write('  <!-- settings: a cog in the set\'s outlined style (generated by tools/icon_font_settings.py) -->\n')
        f.write(f'  <path fill-rule="evenodd" d="{" ".join(d)}"/>\n</svg>\n')
    print(f"{SVG} written")


def write_preview():
    try:
        from PIL import Image, ImageDraw, ImageFont
    except ImportError:
        print("Pillow missing — preview skipped")
        return
    # the glyph as the app shows it: 17.5pt in a 30px toolbar cell, next to its neighbours
    sizes = [(17.5, 30), (14, 24), (15, 22), (64, 96)]
    w = sum(cell for _, cell in sizes) * 3 + 40
    img = Image.new("RGB", (w * 2, 96 * 2), "white")
    draw = ImageDraw.Draw(img)
    x = 10
    for pt, cell in sizes:
        f = ImageFont.truetype(FONT, int(pt * 2))
        for ch in (chr(0xE91F), chr(CODEPOINT), chr(0xE911)):
            draw.text((x * 2, 10), ch, font=f, fill="black", anchor="lt")
            x += cell
        x += 10
    os.makedirs(os.path.dirname(PREVIEW), exist_ok=True)
    img.save(PREVIEW)
    print(f"{PREVIEW} written")


if __name__ == "__main__":
    write_font()
    write_svg()
    write_preview()
    with open(os.path.join("icons", "codepoints.json"), encoding="utf-8") as f:
        assert json.load(f).get(NAME) == CODEPOINT, "icons/codepoints.json lacks the settings entry"
