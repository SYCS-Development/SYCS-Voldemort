"""Bot のイメージの層の使い回し（CI が、前に GHCR に置いたイメージの層を使ってビルドする）の噛み合わせのテスト。

本番は Bot のイメージを GHCR から取ってくる（再デプロイのたびに `:main` を取り直す）。層の印（digest）が同じなら
取り直さないので、CI は前に置いたイメージの層を使ってビルドする（`.github/workflows/rust.yml` の image と
`docker/bot-rs.Dockerfile`。説明は `docs/CI.ja.md` の 3.）。この仕組みは、workflow と Dockerfile が同じ前提を持って
いて初めて効く。どちらかだけを書き換えると、CI は通ったまま、黙って元の「毎回 334 MiB を取り直す」に戻る
（落ちる検査が無い）。その前提を、文字のまま読んで確かめる（docker は動かさない）。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCKERFILE = ROOT / "docker" / "bot-rs.Dockerfile"
RUST_WORKFLOW = ROOT / ".github" / "workflows" / "rust.yml"


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def image_job() -> str:
    """workflow の image（Bot のイメージ）のジョブの文（次のジョブの手前まで）。"""
    found = re.search(r"^  image:\n(.*?)^  web-images:\n", read(RUST_WORKFLOW), re.MULTILINE | re.DOTALL)
    assert found is not None
    return found.group(1)


def build_commands(job: str) -> list[str]:
    """ジョブの中の `docker build` の文（`run: >-` の続きの行をつないだもの。コメントの行は除く）。"""
    commands = []
    for found in re.finditer(r"^        run: >-\n((?:          .*\n)+)", job, re.MULTILINE):
        command = " ".join(line.strip() for line in found.group(1).splitlines())
        if command.startswith("docker build "):
            commands.append(command)
    return commands


class BotImageLayerReuseTests(unittest.TestCase):
    """workflow と Dockerfile が、同じ使い回し方を前提にしていること。"""

    def test_the_build_reuses_the_image_that_publish_pushes(self):
        """使い回す元は、publish が GHCR に置くのと同じ名前の `:main`（別の名前を見ても、何も使い回せない）。"""
        workflow = read(RUST_WORKFLOW)
        self.assertIn('echo "CACHE_IMAGE=ghcr.io/$owner/sycs-voldemort-bot-rs:main"', image_job())
        self.assertIn('"sycs-bot-rs:final sycs-voldemort-bot-rs"', workflow)
        # 置く名札の 1 つが main（使い回す元の名札）。
        self.assertIn('for tag in main "sha-$SHA"; do', workflow)

    def test_both_builds_take_the_same_layers(self):
        """cpu-check のビルドと、置くイメージのビルドの両方が、同じ元・同じ印で作る。

        片方だけに付けると、2 つ目のビルドが 1 つ目と違う層を作る（確かめたものと、置くものが別物になる）。
        """
        commands = build_commands(image_job())
        self.assertEqual(len(commands), 2)
        for command in commands:
            self.assertIn('--cache-from "type=registry,ref=$CACHE_IMAGE"', command)
            self.assertIn('--build-arg "APT_REFRESH=$APT_REFRESH"', command)
        checked, published = commands
        self.assertIn("--target cpu-check", checked)
        self.assertIn("-t sycs-bot-rs:final", published)

    def test_the_published_image_carries_the_record_the_next_build_reads(self):
        """置くイメージに、層の控え（inline のキャッシュ）を書く。無いと、次のビルドは何も使い回せない。"""
        checked, published = build_commands(image_job())
        self.assertIn("--cache-to type=inline", published)
        self.assertNotIn("--cache-to", checked)

    def test_the_package_layer_is_rebuilt_once_a_week(self):
        """apt の層は、週ごとに変わる印で作り直す（使い回し続けると、apt の更新が入らない）。"""
        self.assertIn('echo "APT_REFRESH=$(date -u +%G-W%V)"', image_job())
        dockerfile = read(DOCKERFILE)
        runtime = dockerfile.split("FROM debian:bookworm-slim AS runtime\n", 1)[1].split("\nFROM ", 1)[0]
        # 印を受ける ARG が apt の RUN の直前にあり、RUN がその値を読む（読まないと、印が変わっても作り直さない）。
        self.assertIn(
            'ARG APT_REFRESH=unset\nRUN echo "apt layer stamp: ${APT_REFRESH}" \\\n    && apt-get update \\\n',
            runtime,
        )
        # 印を受けるのは apt の層だけ（ほかの段や、後ろの RUN に ARG を増やすと、そこも週ごとに作り直しになる）。
        self.assertEqual(dockerfile.count("ARG APT_REFRESH"), 1)
        self.assertEqual(dockerfile.count("${APT_REFRESH}"), 1)

    def test_the_big_layer_comes_before_the_ones_that_change(self):
        """大きい apt の層が、よく変わる層（yt-dlp・deno・Bot の実行ファイル）より前にある。

        層は、手前の層が変わると作り直しになる。順を入れ替えると、Bot を直すたびに 240 MiB の層の印が変わる。
        """
        dockerfile = read(DOCKERFILE)
        runtime = dockerfile.split("FROM debian:bookworm-slim AS runtime\n", 1)[1].split("\nFROM ", 1)[0]
        order = [
            runtime.index("apt-get install -y --no-install-recommends ca-certificates"),
            runtime.index("ADD --chmod=0755 https://github.com/yt-dlp/"),
            runtime.index("COPY --from=denoland/deno:bin"),
            runtime.index("COPY --from=build /src/target/release/sycs-bot"),
        ]
        self.assertEqual(order, sorted(order))


if __name__ == "__main__":
    unittest.main()
