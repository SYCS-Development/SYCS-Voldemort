"""Web（Rust）のイメージと、compose・CI の確かめ・nginx の設定の噛み合わせのテスト。

compose の sycs-voldemort-web は、CI が作って GHCR に置いたイメージを取ってくる（本番のサーバーでは作らない）。
この形は、compose・イメージ・CI の確かめ・nginx の設定が同じ前提を持っていて初めて成り立つ。どれか 1 つだけを
書き換えると、CI は全部通ったまま、本番で Web が起動しなくなる（か、起動しても nginx から届かない・ログや鍵を
書けない）。その前提を、文字のまま読んで確かめる（docker も compose も動かさない）。全部のサービスに共通の
決まりは tests/test_compose_images.py。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPOSE = ROOT / "docker-compose.yml"
DOCKERFILE = ROOT / "docker" / "web-rs.Dockerfile"
SMOKE = ROOT / "docker" / "web-rs-smoke.sh"
RUST_WORKFLOW = ROOT / ".github" / "workflows" / "rust.yml"
UPGRADE = ROOT / "docs" / "UPGRADE.ja.md"
WEB_MANIFEST = ROOT / "rust" / "apps" / "web" / "Cargo.toml"
WEB_MAIN = ROOT / "rust" / "apps" / "web" / "src" / "main.rs"
SHARED_WEB_LIB = ROOT / "rust" / "crates" / "sycs-web" / "src" / "lib.rs"

# イメージが自分に尋ねて確かめたときに書く文（Dockerfile の cpu-check の段が grep する）。
SELF_CHECK_LINE = "Web の確かめ: 応答を受け取りました"

# Rust の Web が環境変数を読むコードのある場所（Web そのものと、共有の土台）。
RUST_SOURCES = (
    ROOT / "rust" / "apps" / "web" / "src",
    ROOT / "rust" / "crates" / "sycs-core" / "src",
    ROOT / "rust" / "crates" / "sycs-web" / "src",
)
# compose が Web に渡すが、Rust の Web のコードには名前が出てこないもの（理由つき）。ここに足すときは、
# UPGRADE の 8. の「切り替えると変わること」にも「読まない」と書くこと（TZ のほかは、下のテストが確かめる）。
NOT_READ_BY_RUST = {
    "TZ": "コードは読まない。時刻のライブラリが読む（イメージに tzdata を入れてある）",
    "WEB_WORKERS": "1 プロセスで動く（tokio のスレッドで足りる）",
}


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def web_service() -> str:
    """compose の sycs-voldemort-web のサービスの文（次のサービスの手前まで。次のサービスの前置きのコメントも入る）。"""
    found = re.search(r"^  sycs-voldemort-web:\n(.*?)^  sycs-voldemort-cdn:\n", read(COMPOSE), re.MULTILINE | re.DOTALL)
    assert found is not None
    return found.group(1)


def compose_environment(service: str) -> set[str]:
    """サービスの environment に並んだ名前（`- 名前=値` の形）。"""
    return set(re.findall(r"^      - ([A-Z][A-Z0-9_]*)=", service, re.MULTILINE))


class WebCutoverWiringTests(unittest.TestCase):
    """compose・イメージ・CI の確かめ・文書が、同じ前提を持っていること。"""

    def test_compose_pulls_the_published_image(self):
        """compose は、CI が置いた Rust の Web を取ってくる（作らない。環境変数で版を決め打ちにできる）。"""
        service = web_service()
        self.assertIn("    image: ${WEB_IMAGE:-ghcr.io/sukun-inu/sycs-voldemort-web-rs:main}\n", service)
        self.assertIn("    pull_policy: ${WEB_PULL_POLICY:-always}\n", service)
        self.assertIn("    container_name: sycs-voldemort-web\n", service)

    def test_the_smoke_starts_it_the_way_compose_does(self):
        """compose は command を付けない。CI の確かめも、command を付けずに（ENTRYPOINT のまま）起こす。"""
        self.assertNotRegex(web_service().split("\n  #", 1)[0], r"(?m)^    command:")
        self.assertIn('"$IMAGE" >/dev/null', read(SMOKE))
        self.assertIn('ENTRYPOINT ["/usr/local/bin/sycs-webapp"]', read(DOCKERFILE))

    def test_the_image_builds_the_binary_the_entrypoint_names(self):
        """Dockerfile が作って写す実行ファイルの名前が、crate の名前（＝実行ファイルの名前）と同じ。"""
        manifest = read(WEB_MANIFEST)
        self.assertIn('name = "sycs-webapp"\n', manifest)
        # 実行ファイルの名前を別に付けていない（付けたら、Dockerfile の 3 か所も直すこと）。
        self.assertNotIn("[[bin]]", manifest)
        dockerfile = read(DOCKERFILE)
        self.assertIn("RUN cargo build --release --locked -p sycs-webapp\n", dockerfile)
        self.assertIn("COPY --from=build /src/target/release/sycs-webapp /usr/local/bin/sycs-webapp\n", dockerfile)

    def test_the_cpu_check_greps_what_the_binary_prints(self):
        """cpu-check の段が探す文を、実行ファイルが本当に書く（文を変えると、起動できていても CI が落ちる）。"""
        self.assertIn(f'grep -q "{SELF_CHECK_LINE}" /tmp/out', read(DOCKERFILE))
        self.assertIn(f'"{SELF_CHECK_LINE}（{{}} {{}}）"', read(WEB_MAIN))
        self.assertIn('Some("--self-check")', read(WEB_MAIN))

    def test_the_smoke_passes_only_what_compose_passes(self):
        """CI の確かめが渡す環境変数は、どれも compose が Web に渡している名前（確かめだけが知っている名前を作らない）。

        compose の名前を変えたのに確かめを直し忘れると、確かめは既定の値で通り、本番だけが違う値で動く。
        """
        smoke = set(re.findall(r"^    -e ([A-Z][A-Z0-9_]*)=", read(SMOKE), re.MULTILINE))
        self.assertGreater(len(smoke), 10)
        self.assertEqual(sorted(smoke - compose_environment(web_service())), [])

    def test_the_image_writes_only_where_compose_lets_it(self):
        """書く場所は、compose が付けるボリュームと /tmp だけ（ルートは読み取り専用）。確かめも同じ付け方で起こす。"""
        service = web_service()
        self.assertIn("    read_only: true\n", service)
        self.assertIn("      - app_data:/app/data\n", service)
        self.assertIn("      - shared_secrets:/shared\n", service)
        self.assertIn("    tmpfs:\n      - /tmp\n", service)
        self.assertIn("--read-only --tmpfs /tmp --tmpfs /app/data --tmpfs /shared", read(SMOKE))
        # ログの置き場: compose は SETTINGS_DIR を渡さない。Rust の既定が、ボリュームの場所（/app/data）であること。
        self.assertNotIn("SETTINGS_DIR", compose_environment(service))
        self.assertIn('env.path("SETTINGS_DIR", "/app/data").join("logs")', read(SHARED_WEB_LIB))
        # VAPID の鍵とパスワードのファイル: どちらも /shared の下。
        self.assertIn("      - VAPID_KEYS_DIR=/shared/vapid\n", service)
        self.assertIn("      - POSTGRES_PASSWORD_FILE=/shared/postgres_password\n", service)

    def test_nginx_is_the_only_way_in(self):
        """Web はホストに口を出さない。外からは nginx（上流は sycs-voldemort-web:8000）を通してだけ届く。"""
        text = read(COMPOSE)
        self.assertIn("      - SYCS_WEB_UPSTREAM=${NGINX_WEB_UPSTREAM:-sycs-voldemort-web:8000}\n", text)
        service = web_service()
        self.assertNotRegex(service.split("\n  #", 1)[0], r"(?m)^    ports:")
        # compose は WEB_PORT を渡さない。Rust の既定の口が、nginx の上流と同じ 8000 であること。
        self.assertNotIn("WEB_PORT", compose_environment(service))
        self.assertIn("const DEFAULT_PORT: u16 = 8000;", read(WEB_MAIN))
        self.assertIn("EXPOSE 8000\n", read(DOCKERFILE))

    def test_ci_publishes_the_image_compose_pulls(self):
        """CI が GHCR に置く名前と、compose が取ってくる名前が同じ。版の決め打ちの仕方が文書にある。"""
        workflow = read(RUST_WORKFLOW)
        self.assertIn('"sycs-web-rs:final sycs-voldemort-web-rs"', workflow)
        self.assertIn("sh docker/web-rs-smoke.sh sycs-web-rs:final", workflow)
        self.assertRegex(workflow, r"needs: \[[^\]]*web-app-image[^\]]*\]")
        self.assertIn("`WEB_IMAGE`", read(UPGRADE))

    def test_every_variable_compose_passes_is_read_or_named_as_unread(self):
        """compose が Web に渡す環境変数は、Rust の Web が読むか、「読まない」と文書に書いてあるかのどちらか。

        Portainer で値を変えたのに Rust の Web が黙って読んでいない、を作らない（Python のときは効いていた設定が、
        切り替えたら効かなくなる）。読んでいるかは、Rust のソースにその名前の文字があるかで見る。
        """
        sources = "".join(read(path) for root in RUST_SOURCES for path in sorted(root.rglob("*.rs")))
        unread = sorted(name for name in compose_environment(web_service()) if f'"{name}"' not in sources)
        self.assertEqual(unread, sorted(NOT_READ_BY_RUST))
        section = read(UPGRADE).split("## 8. Rust の Web に切り替える", 1)[1].split("## 付録 A.", 1)[0]
        for name in sorted(set(NOT_READ_BY_RUST) - {"TZ"}):
            self.assertIn(f"`{name}` は読まない", section)

    def test_the_push_sender_uses_the_operating_systems_randomness(self):
        """本番の Web Push の送り手は、OS の乱数を使う（決めた値の乱数は、基準のテストのためのもの）。

        Web Push の本文の暗号は、送るたびに新しい salt と使い捨ての鍵を使うことで守られている。テスト用の
        決めた乱数（FixedRandomness）が本番の入口に紛れ込むと、どのテストも落ちないまま、全部の通知が同じ鍵で
        閉じられる。入口（main.rs）がどちらを使っているかを、文字のまま確かめる。
        """
        main = read(WEB_MAIN)
        self.assertIn("PushSender::new(clock::system(), Arc::new(OsRandomness))", main)
        self.assertNotIn("FixedRandomness", main)


if __name__ == "__main__":
    unittest.main()
