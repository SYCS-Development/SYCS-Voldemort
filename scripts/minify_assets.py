#!/usr/bin/env python3
"""Minify static CSS/JS assets in-place. Run during Docker image build.

css/ と js/ の下は入れ子になっているため rglob で再帰的に探す。
（glob のままだと直下のファイルしか圧縮されない）

Tailwind が作った CSS（webapp_admin/static/css/app.css。先頭が `/*! tailwindcss`）は、そのまま置く（rcssmin に
通さない）。理由:

- tools/tailwind/build.py が --minify で作った時点で、もう最小化してある（通しても小さくならない）
- rcssmin は keep_bang_comments=False で `/*! … */` の注釈を落とす。通すと、先頭の Tailwind のライセンスの注釈
  （MIT License）が消える
- rcssmin は Tailwind v4 の出力の新しい書き方（@layer・@property・入れ子・color-mix() など）を前提にした道具では
  ない。小さくならないのに通すと、読み違えて画面の見た目を壊す余地だけが増える
"""

import sys
from pathlib import Path

try:
    import rcssmin
    import rjsmin
except ImportError:
    print("rcssmin/rjsmin not installed — skipping")
    sys.exit(0)

static_dir = Path(__file__).parent.parent / "webapp_admin" / "static"
# Tailwind が作った CSS の頭（tools/tailwind/build.py の出力の、ライセンスの注釈）。
TAILWIND_BANNER = "/*! tailwindcss"
total_saved = 0

for path in sorted(static_dir.rglob("*.css")):
    src = path.read_text(encoding="utf-8")
    if src.startswith(TAILWIND_BANNER):
        print(f"  css {path.name}: {len(src):,} bytes (built and minified by Tailwind; kept as is)")
        continue
    out = rcssmin.cssmin(src, keep_bang_comments=False)
    saved = len(src) - len(out)
    total_saved += saved
    path.write_text(out, encoding="utf-8")
    print(f"  css {path.name}: {len(src):,} → {len(out):,} bytes (-{saved/len(src)*100:.1f}%)")

for path in sorted(static_dir.rglob("*.js")):
    src = path.read_text(encoding="utf-8")
    out = rjsmin.jsmin(src, keep_bang_comments=False)
    saved = len(src) - len(out)
    total_saved += saved
    path.write_text(out, encoding="utf-8")
    print(f"  js  {path.name}: {len(src):,} → {len(out):,} bytes (-{saved/len(src)*100:.1f}%)")

print(f"Total saved: {total_saved:,} bytes")
