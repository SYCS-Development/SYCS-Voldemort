#!/usr/bin/env python3
"""2 つの置き場のスクリーンショットを比べる（CI の UI のジョブが回す。手元の PC では回さない）。

    python tools/ui/compare.py --base ui-out/base --head ui-out/head --out ui-out/diff

base は main の画面、head はこの木の画面（どちらも tools/ui/screens.py が、同じ撮り方で撮ったもの）。同じ名前の絵を
1 枚ずつ比べて、違う画素の割合を出す。違いのある絵は、「前・後・違うところを赤く塗ったもの」を横に並べた絵を
--out に置く（<名前>.png が全体、<名前>.zoom.png が違う所のまわりを切り出して拡大したもの）。まとめは summary.md
（と summary.json）。CI では、ジョブのまとめ（GITHUB_STEP_SUMMARY）にも書く。

■ 違いの数え方

色の 3 つの成分のどれかが TOLERANCE を超えて違う画素を「違う」と数える（文字の縁のにじみのような、目に見えない
ゆれを拾わないため）。絵の大きさが違うときは、大きいほうに合わせて、足りない所を「違う」と数える。

■ 終わりの値

違いがあっても 0（見た目を変える変更では、違いが出るのが正しい。人が絵を見て決める）。--max-ratio を渡すと、
それを超える絵が 1 枚でもあれば 1。この木（head）で撮れなかった場面（report.json の error）があれば、いつも 1。
main（base）で撮れなかった場面は、まとめに並べるだけ（場面や操作を足した変更では、main に無いものは撮れない）。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

# 色の成分（0〜255）がこれを超えて違えば、その画素を「違う」と数える。
TOLERANCE = 8
# まとめの表に載せる数（違いの大きい順）。
LISTED = 40
PAD = (255, 0, 255)
# 拡大した絵で、違う所のまわりに付ける余白（画素）と、拡大の上限・拡大したあとの長い辺の目安。
ZOOM_MARGIN = 12
ZOOM_MAX = 8
ZOOM_EDGE = 640


def pair_names(base: Path, head: Path) -> tuple[list[str], list[str], list[str]]:
    """絵の名前を、両方にあるもの・base だけ・head だけに分ける。"""
    before = {path.name for path in base.glob("*.png")}
    after = {path.name for path in head.glob("*.png")}
    return sorted(before & after), sorted(before - after), sorted(after - before)


def on_canvas(image, size: tuple[int, int]):
    """絵を、決めた大きさの台紙の左上に置く（足りない所は、絵に出てこない色で埋める）。"""
    from PIL import Image

    if image.size == size:
        return image
    canvas = Image.new("RGB", size, PAD)
    canvas.paste(image, (0, 0))
    return canvas


def difference(before, after):
    """2 枚の絵の、違う画素の印（違う所が白、同じ所が黒の絵）。"""
    from PIL import ImageChops

    red, green, blue = ImageChops.difference(before, after).split()
    strongest = ImageChops.lighter(ImageChops.lighter(red, green), blue)
    return strongest.point(lambda value: 255 if value > TOLERANCE else 0)


def marked(after, mask):
    """後の絵を薄くして、違う所を赤く塗ったもの。"""
    from PIL import Image

    faded = Image.blend(after, Image.new("RGB", after.size, (255, 255, 255)), 0.6)
    return Image.composite(Image.new("RGB", after.size, (230, 0, 0)), faded, mask)


def side_by_side(images: list):
    """同じ大きさの絵を、すき間を空けて横に並べた絵。"""
    from PIL import Image

    width, height = images[0].size
    sheet = Image.new("RGB", (width * len(images) + 16 * (len(images) - 1), height), (40, 40, 40))
    for index, image in enumerate(images):
        sheet.paste(image, (index * (width + 16), 0))
    return sheet


def close_up(images: list, box: tuple[int, int, int, int]):
    """違う所のまわりを切り出して拡大し、横に並べた絵（数画素の違いを目で見るため）。"""
    from PIL import Image

    width, height = images[0].size
    area = (
        max(box[0] - ZOOM_MARGIN, 0),
        max(box[1] - ZOOM_MARGIN, 0),
        min(box[2] + ZOOM_MARGIN, width),
        min(box[3] + ZOOM_MARGIN, height),
    )
    size = (area[2] - area[0], area[3] - area[1])
    scale = max(1, min(ZOOM_MAX, ZOOM_EDGE // max(size)))
    larger = (size[0] * scale, size[1] * scale)
    return side_by_side([image.crop(area).resize(larger, Image.Resampling.NEAREST) for image in images])


def compare_one(name: str, base: Path, head: Path, out: Path) -> dict:
    """同じ名前の絵 1 組を比べる。違いがあれば、並べた絵を out に置く。"""
    from PIL import Image

    with Image.open(base / name) as first, Image.open(head / name) as second:
        before, after = first.convert("RGB"), second.convert("RGB")
    size = (max(before.width, after.width), max(before.height, after.height))
    row = {"name": name, "base_size": list(before.size), "head_size": list(after.size), "ratio": 0.0, "box": None}
    before, after = on_canvas(before, size), on_canvas(after, size)
    mask = difference(before, after)
    changed = mask.histogram()[255]
    if changed:
        row["ratio"] = changed / (size[0] * size[1])
        row["box"] = list(mask.getbbox())
        images = [before, after, marked(after, mask)]
        side_by_side(images).save(out / name)
        close_up(images, mask.getbbox()).save(out / name.replace(".png", ".zoom.png"))
    return row


def recorded_shots(folder: Path) -> list[dict] | None:
    """撮った記録（report.json か、分担して撮ったときの report.1of2.json など）の shots。記録が無ければ None。"""
    paths = sorted(folder.glob("report*.json"))
    if not paths:
        return None
    shots: list[dict] = []
    for path in paths:
        shots += json.loads(path.read_text(encoding="utf-8")).get("shots", [])
    return shots


def failed_shots(folder: Path) -> list[str]:
    """撮れなかった場面（記録の error）。記録が 1 つも無ければ、そのことを 1 行で返す。"""
    shots = recorded_shots(folder)
    if shots is None:
        return [f"{folder.name}: report.json がありません（撮る段が途中で止まった）"]
    return [f"{folder.name}: {shot['name']}: {shot['error']}" for shot in shots if shot.get("error")]


def console_lines(folder: Path) -> list[str]:
    """ブラウザのコンソールに出た誤りと警告（同じ文は 1 回にまとめ、出た場面の数を付ける）。"""
    seen: dict[str, int] = {}
    for shot in recorded_shots(folder) or []:
        for line in dict.fromkeys(shot.get("console", [])):
            seen[line] = seen.get(line, 0) + 1
    return [f"{count} 場面: {line[:300]}" for line, count in sorted(seen.items(), key=lambda item: -item[1])]


def summary(
    rows: list[dict], only_base: list[str], only_head: list[str], failed: list[str], head_console: list[str]
) -> str:
    """まとめ（Markdown）。"""
    changed = sorted((row for row in rows if row["ratio"] > 0), key=lambda row: -row["ratio"])
    resized = [row for row in rows if row["base_size"] != row["head_size"]]
    lines = [
        "## UI screenshots (this tree vs main)",
        "",
        f"- compared: {len(rows)}",
        f"- identical: {len(rows) - len(changed)}",
        f"- changed: {len(changed)} (of which the size changed: {len(resized)})",
        f"- only in main: {len(only_base)}",
        f"- only in this tree: {len(only_head)}",
        f"- failed to capture: {len(failed)}",
        "",
    ]
    if changed:
        lines += ["| screenshot | changed pixels | main size | this tree | box |", "|---|---:|---|---|---|"]
        for row in changed[:LISTED]:
            base_size = "x".join(str(value) for value in row["base_size"])
            head_size = "x".join(str(value) for value in row["head_size"])
            lines.append(f"| `{row['name']}` | {row['ratio']:.3%} | {base_size} | {head_size} | {row['box']} |")
        if len(changed) > LISTED:
            lines.append(f"| … {len(changed) - LISTED} more | | | | |")
        lines.append("")
    for title, names in (("Only in main", only_base), ("Only in this tree", only_head), ("Failed to capture", failed)):
        if names:
            lines += [f"### {title}", ""] + [f"- `{name}`" for name in names] + [""]
    if head_console:
        lines += ["### Browser console (this tree)", ""] + [f"- {line}" for line in head_console[:20]] + [""]
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    """比べて、まとめを書く。"""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--base", type=Path, required=True, help="main の絵の置き場")
    parser.add_argument("--head", type=Path, required=True, help="この木の絵の置き場")
    parser.add_argument("--out", type=Path, required=True, help="違いの絵とまとめを置く場所")
    parser.add_argument("--max-ratio", type=float, default=None, help="この割合を超えて違う絵があれば 1 で終わる")
    args = parser.parse_args(argv)
    args.out.mkdir(parents=True, exist_ok=True)
    both, only_base, only_head = pair_names(args.base, args.head)
    rows = [compare_one(name, args.base, args.head, args.out) for name in both]
    # 落とすのは、この木で撮れなかった場面だけ。main の側は、場面や操作を足した変更では撮れないことがある
    # （まだ無い画面・まだ無いボタン）。それは変更の誤りではないので、まとめに並べるだけにする。
    failed = failed_shots(args.head)
    text = summary(rows, only_base, only_head, failed, console_lines(args.head))
    missing_on_main = failed_shots(args.base)
    if missing_on_main:
        text += "\n".join(["", "### Not captured on main (new scenes, or controls main does not have)", ""])
        text += "\n" + "\n".join(f"- `{name}`" for name in missing_on_main) + "\n"
    (args.out / "summary.md").write_text(text + "\n", encoding="utf-8")
    (args.out / "summary.json").write_text(json.dumps(rows, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(text)
    step_summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if step_summary:
        with open(step_summary, "a", encoding="utf-8") as handle:
            handle.write(text + "\n")
    worst = max((row["ratio"] for row in rows), default=0.0)
    over = args.max_ratio is not None and worst > args.max_ratio
    return 1 if failed or over or not rows else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
