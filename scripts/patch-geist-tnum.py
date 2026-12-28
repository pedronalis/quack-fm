#!/usr/bin/env python3
"""Remap Unicode digits '0'..'9' in Geist TTF cmaps to their GSUB `tnum` glyphs.

Idempotent: safe to run repeatedly on the same font files. Preserves kerning,
metrics, and GSUB tables; only updates cmap subtables referencing the
proportional digit glyph names to point at the tabular digit glyph names.
"""
from __future__ import annotations

import sys
from pathlib import Path

from fontTools.ttLib import TTFont

DEFAULT_FONTS = [
    Path("assets/fonts/Geist-Regular.ttf"),
    Path("assets/fonts/Geist-Medium.ttf"),
    Path("assets/fonts/Geist-SemiBold.ttf"),
]


def tnum_map(font: TTFont) -> dict[str, str]:
    gsub = font["GSUB"].table
    mapping: dict[str, str] = {}
    for rec in gsub.FeatureList.FeatureRecord:
        if rec.FeatureTag != "tnum":
            continue
        for li in rec.Feature.LookupListIndex:
            lookup = gsub.LookupList.Lookup[li]
            for st in lookup.SubTable:
                if hasattr(st, "mapping"):
                    mapping.update(st.mapping)
    return mapping


def patch_font(path: Path) -> bool:
    font = TTFont(path)
    best = font.getBestCmap()
    subs = tnum_map(font)
    replacements: dict[int, str] = {}
    for digit in "0123456789":
        cp = ord(digit)
        src = best.get(cp)
        dst = subs.get(src) if src else None
        if src and dst and src != dst:
            replacements[cp] = dst

    hmtx = font["hmtx"]
    if not replacements:
        widths = {d: hmtx[best[ord(d)]][0] for d in "0123456789"}
        if len(set(widths.values())) != 1:
            raise SystemExit(f"{path}: no tnum substitution found and digits are not uniform: {widths}")
        print(f"{path}: already tabular (width={next(iter(widths.values()))})")
        return False

    updated_tables = 0
    for table in font["cmap"].tables:
        if not table.isUnicode():
            continue
        changed = False
        for cp, dst in replacements.items():
            if cp in table.cmap and table.cmap[cp] != dst:
                table.cmap[cp] = dst
                changed = True
        if changed:
            updated_tables += 1

    if updated_tables == 0:
        print(f"{path}: already patched")
        return False

    new_best = font.getBestCmap()
    widths = {d: hmtx[new_best[ord(d)]][0] for d in "0123456789"}
    if len(set(widths.values())) != 1:
        raise SystemExit(f"{path}: widths not uniform after patch: {widths}")

    font.save(path)
    print(f"{path}: patched {len(replacements)} digits in {updated_tables} cmap table(s) (width={next(iter(widths.values()))})")
    return True


def main(argv: list[str]) -> int:
    paths = [Path(a) for a in argv] if argv else DEFAULT_FONTS
    for path in paths:
        if not path.is_file():
            raise SystemExit(f"missing font: {path}")
        patch_font(path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
