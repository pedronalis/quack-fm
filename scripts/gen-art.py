#!/usr/bin/env python3
"""Generates the colour file and folder art in `assets/art/` (Papirus-like,
muted to the colours of the app's tags).

Each file type is a coloured sheet with a folded corner; its symbol is the
line icon the app already draws (`assets/icons/type-*.svg`), in white, at one
stroke weight for every type. Folders are slate blue with the place's symbol
in a deeper tone. Every type also gets a `-16` variant for rows: the sheet
alone, since a symbol at 16 px is a smudge.

Run after changing an icon or a colour:  python3 scripts/gen-art.py
Needs `resvg` (cargo install resvg) to measure each symbol."""
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICONS = os.path.join(ROOT, "assets", "icons")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "assets", "art")

# The tag colours, so icons and tags read as one family.
C = {
    "red": "#c9545f", "orange": "#c98a4e", "yellow": "#c4ad57", "olive": "#959c5e",
    "green": "#6f9e76", "teal": "#5f9c96", "blue": "#6f8fbd", "violet": "#8f7cb3",
    "plum": "#a8749f", "rose": "#b97186", "brown": "#a3836a", "grey": "#8a8a87",
    "slate": "#7f8b9b", "ink": "#6e6e6b", "paper": "#9a9a96",
}
FOLDER = "#7b93b5"
WHITE = "#ffffff"
# Final stroke width on the 64 grid per unit of the icon's own stroke: the
# 1.3-1.6 outlines land near 2, the 0.75-0.9 details near 1.1.
WEIGHT = 1.4


def shade(hexc, f):
    """f < 1 darkens toward black, f > 1 lightens toward white."""
    h = hexc.lstrip("#")
    r, g, b = (int(h[i:i + 2], 16) for i in (0, 2, 4))
    if f <= 1:
        r, g, b = (round(v * f) for v in (r, g, b))
    else:
        t = f - 1
        r, g, b = (round(v + (255 - v) * t) for v in (r, g, b))
    return f"#{r:02x}{g:02x}{b:02x}"


SHEET_OUTLINE = ("M7 3h7l4.5 4.5", "M14 3v3a1.5")


def elements(name):
    """The icon's drawing elements and its default stroke width, sheet outline dropped."""
    text = open(os.path.join(ICONS, name + ".svg")).read()
    root = re.search(r"<svg[^>]*>", text).group(0)
    default = float(re.search(r'stroke-width="([\d.]+)"', root).group(1))
    body = text[len(root):text.rindex("</svg>")]
    items = re.findall(r"<(?:path|rect|circle|ellipse)\b[^>]*/>", body)
    return [e for e in items if not any(o in e for o in SHEET_OUTLINE)], default


def restroke(element, default, scale, color):
    """Colours an element and sets a stroke width that lands at `WEIGHT` after `scale`."""
    element = element.replace("currentColor", color)
    if 'stroke="none"' in element:
        return element
    own = re.search(r'stroke-width="([\d.]+)"', element)
    width = float(own.group(1)) if own else default
    final = f'stroke-width="{width * WEIGHT / scale:.3f}"'
    if own:
        return element.replace(own.group(0), final)
    return element.replace("/>", f" {final}/>", 1)


def bbox(items, default):
    """Ink bounds of the elements on the 24 grid, measured by rendering them."""
    group = "".join(restroke(e, default, 1.0, "#000") for e in items)
    svg = ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="480" height="480" '
           f'fill="none" stroke="#000" stroke-linecap="round" stroke-linejoin="round">{group}</svg>')
    with tempfile.TemporaryDirectory() as tmp:
        src, png = os.path.join(tmp, "g.svg"), os.path.join(tmp, "g.png")
        open(src, "w").write(svg)
        subprocess.run(["resvg", src, png], check=True)
        from PIL import Image
        box = Image.open(png).getchannel("A").getbbox()
    return tuple(v / 20 for v in box)


def glyph(name, color, center, extent, scale_cap=None):
    """The icon `name` in `color`, its ink centred on `center` and `extent` units wide or tall."""
    items, default = elements(name)
    if not items:
        return ""
    x0, y0, x1, y1 = bbox(items, default)
    scale = extent / max(x1 - x0, y1 - y0)
    if scale_cap:
        scale = min(scale, scale_cap)
    tx = center[0] - (x0 + x1) / 2 * scale
    ty = center[1] - (y0 + y1) / 2 * scale
    body = "".join(restroke(e, default, scale, color) for e in items)
    return (f'<g transform="translate({tx:.3f} {ty:.3f}) scale({scale:.4f})" fill="none" stroke="{color}" '
            f'stroke-linecap="round" stroke-linejoin="round">{body}</g>')


def svg(body, size=64):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}">{body}</svg>'


def sheet64(color, symbol=""):
    fold = shade(color, 1.38)
    return svg(
        '<g id="sheet">'
        f'<path d="M14.5 4H40l12 12v41.5a2.5 2.5 0 0 1-2.5 2.5h-35a2.5 2.5 0 0 1-2.5-2.5v-51A2.5 2.5 0 0 1 14.5 4z" fill="{color}"/>'
        '<path d="M12 57v.5A2.5 2.5 0 0 0 14.5 60h35a2.5 2.5 0 0 0 2.5-2.5V57a2.5 2.5 0 0 1-2.5 2.5h-35A2.5 2.5 0 0 1 12 57z" fill="#000" opacity=".2"/>'
        '<path d="M40 16h12v5z" fill="#000" opacity=".1"/>'
        '</g>'
        f'<g id="fold"><path d="M40 4l12 12H42.5a2.5 2.5 0 0 1-2.5-2.5z" fill="{fold}"/></g>'
        f'<g id="glyph">{symbol}</g>')


def sheet16(color):
    # Whole-pixel edges: a half-covered column reads as a dark seam at 16 px.
    fold = shade(color, 1.38)
    return svg(
        f'<g id="sheet"><path d="M3.8 1H9.5L13 4.5v9.7a.8.8 0 0 1-.8.8H3.8a.8.8 0 0 1-.8-.8V1.8a.8.8 0 0 1 .8-.8z" fill="{color}"/>'
        '<path d="M3 14v.2a.8.8 0 0 0 .8.8h8.4a.8.8 0 0 0 .8-.8V14a.8.8 0 0 1-.8.8H3.8A.8.8 0 0 1 3 14z" fill="#000" opacity=".22"/></g>'
        f'<g id="fold"><path d="M9.5 1L13 4.5h-2.7a.8.8 0 0 1-.8-.8z" fill="{fold}"/></g>', 16)


def folder64(symbol="", photos=None):
    """`photos` draws one layer of the folder that photos stick out of: "back"
    goes under them and "front", which starts lower, over them."""
    top = 34 if photos else 18
    back, deep = shade(FOLDER, 0.8), shade(FOLDER, 0.56)
    behind = (
        '<g id="back">'
        f'<path d="M7.5 7h13.6a3 3 0 0 1 2.2.95L26.6 11.5H56.5a3 3 0 0 1 3 3V51a3 3 0 0 1-3 3h-49a3 3 0 0 1-3-3V10a3 3 0 0 1 3-3z" fill="{back}"/>'
        + ("" if photos else '<rect x="8" y="14.5" width="48" height="8" rx="1.5" fill="#fff" opacity=".85"/>') +
        '</g>'
    )
    front = (
        '<g id="front">'
        f'<path d="M7.5 {top}h49a3 3 0 0 1 3 3v{51 - top}a3 3 0 0 1-3 3h-49a3 3 0 0 1-3-3V{top + 3}a3 3 0 0 1 3-3z" fill="{FOLDER}"/>'
        f'<path d="M7.5 {top}h49a3 3 0 0 1 3 3v1a3 3 0 0 0-3-3h-49a3 3 0 0 0-3 3v-1a3 3 0 0 1 3-3z" fill="#fff" opacity=".25"/>'
        '<path d="M4.5 53.5v.5a3 3 0 0 0 3 3h49a3 3 0 0 0 3-3v-.5a3 3 0 0 1-3 3h-49a3 3 0 0 1-3-3z" fill="#000" opacity=".2"/>'
        '</g>'
    )
    if photos:
        return svg(behind if photos == "back" else front)
    body = behind + front
    if symbol:
        body += f'<g id="glyph">{glyph(symbol, deep, (32, 38.5), 20)}</g>'
    return svg(body)


def folder16():
    back = shade(FOLDER, 0.8)
    return svg(
        f'<g id="back"><path d="M2 2.5h4l1.2 1.5H14a1 1 0 0 1 1 1V13a1 1 0 0 1-1 1H2a1 1 0 0 1-1-1V3.5a1 1 0 0 1 1-1z" fill="{back}"/></g>'
        f'<g id="front"><rect x="1" y="5.5" width="14" height="8.5" rx="1" fill="{FOLDER}"/>'
        '<rect x="1" y="5.5" width="14" height=".7" rx=".35" fill="#fff" opacity=".3"/></g>', 16)


# Art name, sheet colour, source icon, symbol extent on the 64 grid.
# Symbols drawn inside a sheet in the line set (pdf, text...) are small there,
# so they grow to the same extent as the rest.
TYPES = [
    ("generic", C["grey"], "type-generic", 0),
    ("text", C["paper"], "type-text", 15),
    ("document", C["blue"], "type-document", 17),
    ("log", C["paper"], "type-log", 17),
    ("pdf", C["red"], "type-pdf", 19),
    ("spreadsheet", C["green"], "type-spreadsheet", 22),
    ("presentation", C["orange"], "type-presentation", 22),
    ("image", C["teal"], "type-image", 22),
    ("vector", C["plum"], "type-vector", 22),
    ("video", C["rose"], "type-video", 22),
    ("audio", C["yellow"], "type-audio", 22),
    ("archive", C["brown"], "type-archive", 0),
    ("disk-image", C["grey"], "type-disk-image", 22),
    ("iso", C["grey"], "type-iso", 22),
    ("package", C["brown"], "type-package", 22),
    ("executable", C["ink"], "type-executable", 22),
    ("font", C["slate"], "type-font", 22),
    ("ebook", C["rose"], "type-ebook", 22),
    ("comic", C["orange"], "type-comic", 22),
    ("3d", C["blue"], "type-3d", 22),
    ("database", C["teal"], "type-database", 22),
    ("data", C["olive"], "type-data", 22),
    ("key", C["yellow"], "type-key", 22),
    ("nes", C["plum"], "type-nes", 23),
    ("snes", C["plum"], "type-snes", 23),
    ("gameboy", C["plum"], "type-gameboy", 22),
    ("gba", C["plum"], "type-gba", 23),
    ("n64", C["plum"], "type-n64", 23),
    ("ds", C["plum"], "type-ds", 22),
    ("switch", C["plum"], "type-switch", 24),
    ("megadrive", C["plum"], "type-megadrive", 23),
    ("game", C["plum"], "type-game", 22),
    ("save", C["plum"], "type-save", 21),
    ("patch", C["olive"], "type-patch", 21),
    ("torrent", C["violet"], "type-torrent", 22),
    ("psp", C["plum"], "type-psp", 22),
    ("gamecube", C["plum"], "type-gamecube", 22),
    ("wii", C["plum"], "type-wii", 22),
    ("rust", shade(C["brown"], 0.92), "type-rust", 23),
    ("python", C["blue"], "type-python", 22),
    ("go", C["teal"], "type-go", 22),
    ("dart", C["teal"], "type-dart", 22),
    ("javascript", C["yellow"], "type-javascript", 21),
    ("typescript", C["blue"], "type-typescript", 21),
    ("react", C["teal"], "type-react", 23),
    ("html", C["orange"], "type-html", 22),
    ("css", C["violet"], "type-css", 22),
    ("markdown", C["paper"], "type-markdown", 23),
    ("shell", C["ink"], "type-shell", 17),
    ("c", C["blue"], "type-c", 22),
    ("cpp", C["blue"], "type-cpp", 22),
    ("lua", C["blue"], "type-lua", 22),
    ("java", C["red"], "type-java", 22),
    ("kotlin", C["violet"], "type-kotlin", 21),
    ("docker", C["blue"], "type-docker", 24),
    ("git", C["orange"], "type-git", 22),
    ("code", C["violet"], "code", 21),
]

FOLDERS = [
    ("folder", ""), ("folder-home", "house"), ("folder-desktop", "desktop"),
    ("folder-documents", "documents"), ("folder-downloads", "downloads"),
    ("folder-pictures", "pictures"), ("folder-music", "music"), ("folder-videos", "videos"),
]

# The sheet's face below the fold: the symbol's optical centre.
CENTER = (32, 37)


def archive_symbol():
    """The zipper runs from the sheet's top edge, as on a real archive icon."""
    items, default = elements("type-archive")
    scale = 2.7
    tx, ty = 32 - 11 * scale, 4 - 3 * scale
    body = "".join(restroke(e, default, scale, WHITE) for e in items)
    return (f'<g transform="translate({tx:.3f} {ty:.3f}) scale({scale})" fill="none" stroke="{WHITE}" '
            f'stroke-linecap="round" stroke-linejoin="round">{body}</g>')


def main():
    os.makedirs(OUT, exist_ok=True)
    for name, color, icon, extent in TYPES:
        if name == "archive":
            symbol = archive_symbol()
        else:
            symbol = glyph(icon, WHITE, CENTER, extent) if extent else ""
        open(os.path.join(OUT, f"type-{name}.svg"), "w").write(sheet64(color, symbol))
        open(os.path.join(OUT, f"type-{name}-16.svg"), "w").write(sheet16(color))
    for name, icon in FOLDERS:
        open(os.path.join(OUT, f"{name}.svg"), "w").write(folder64(icon))
    for layer in ("back", "front"):
        open(os.path.join(OUT, f"folder-photos-{layer}.svg"), "w").write(folder64(photos=layer))
    open(os.path.join(OUT, "folder-16.svg"), "w").write(folder16())
    print(f"{len(TYPES)} types, {len(FOLDERS)} folders -> {OUT}")


if __name__ == "__main__":
    main()
