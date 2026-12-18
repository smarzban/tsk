#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools==4.69.1", "brotli==1.2.1"]
# ///
"""Reproducibly subset Google Fonts JetBrains Mono (variable normal 400..800) for tsk's site.

Source font:
  JetBrains Mono (v2.211 / Google Fonts v24 latin variable woff2, weights 400..800, normal).
  Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono).
  Licensed under the SIL Open Font License, Version 1.1 (see site/src/assets/fonts/OFL.txt).

Usage:
  uv run --with fonttools==4.69.1 --with brotli==1.2.1 site/scripts/subset-font.py
"""

from __future__ import annotations

import pathlib
import tempfile
import urllib.request

from fontTools import subset
from fontTools.ttLib import TTFont

SOURCE_URL = (
    "https://fonts.gstatic.com/s/jetbrainsmono/v24/"
    "tDbv2o-flEEny0FZhsfKu5WU4zr3E_BX0PnT8RD8yKwBNntkaToggR7BYRbKPxDcwgknk-4.woff2"
)

# 115 codepoints:
# - 95 printable ASCII (U+0020-007E)
# - Site non-ASCII present in GF latin + safe punctuation buffer:
#   NBSP, ©, ·, ×, –, —, ‘, ’, ‚, “, ”, „, •, …, ‹, ›, ™, ↑, ↓, −
UNICODES = (
    "U+0020-007E,"
    "U+00A0,U+00A9,U+00B7,U+00D7,"
    "U+2013-2014,U+2018-2019,U+201A,U+201C-201E,"
    "U+2022,U+2026,U+2039-203A,"
    "U+2122,U+2191,U+2193,U+2212"
)

OUTPUT_PATH = pathlib.Path(__file__).resolve().parent.parent / "src/assets/fonts/jetbrains-mono.woff2"


def main() -> None:
    OUTPUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmpdir:
        src_path = pathlib.Path(tmpdir) / "jetbrains-mono-upstream.woff2"
        with urllib.request.urlopen(SOURCE_URL, timeout=30) as resp:
            src_bytes = resp.read()
        src_path.write_bytes(src_bytes)

        args = [
            str(src_path),
            f"--output-file={OUTPUT_PATH}",
            "--flavor=woff2",
            f"--unicodes={UNICODES}",
            # The site disables ligatures and contextual alternates in CSS
            # (font-feature-settings: "calt" 0, "liga" 0; font-variant-ligatures: none).
            "--layout-features=",
            "--drop-tables+=GSUB,GPOS,GDEF",
            "--no-glyph-names",
            # Preserve SIL OFL 1.1 attribution and family metadata.
            "--name-IDs=0,1,2,4,6,14",
        ]
        subset.main(args)

    out_bytes = OUTPUT_PATH.read_bytes()
    font = TTFont(OUTPUT_PATH)
    cmap = font.getBestCmap() or {}
    axes = [(a.axisTag, a.minValue, a.defaultValue, a.maxValue) for a in font["fvar"].axes]
    print(f"Upstream: {len(src_bytes):,} B -> Subset: {len(out_bytes):,} B ({OUTPUT_PATH})")
    print(f"Codepoints: {len(cmap)} | Glyphs: {len(font.getGlyphOrder())} | Tables: {sorted(font.keys())}")
    print(f"Variable axes: {axes}")


if __name__ == "__main__":
    main()
