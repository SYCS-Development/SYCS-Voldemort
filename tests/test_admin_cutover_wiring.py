"""管理画面（Rust）のイメージと、compose・CI の確かめ・nginx の設定の噛み合わせのテスト。

compose の sycs-voldemort-admin は、CI が作って GHCR に置いたイメージを取ってくる（本番のサーバーでは作らない）。
この形は、compose・イメージ・CI の確かめ・nginx の設定が同じ前提を持っていて初めて成り立つ。どれか 1 つだけを
書き換えると、CI は全部通ったまま、本番で管理画面が起動しなくなる。その前提を、文字のまま読んで確かめる
（docker も compose も動かさない）。全部のサービスに共通の決まりは tests/test_compose_images.py。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPOSE = ROOT / "docker-compose.yml"
DOCKERFILE = ROOT / "docker" / "admin-rs.Dockerfile"
SMOKE = ROOT / "docker" / "admin-rs-smoke.sh"
RUST_WORKFLOW = ROOT / ".github" / "workflows" / "rust.yml"
UPGRADE = ROOT / "docs" / "UPGRADE.ja.md"


def admin_service() -> str:
    """compose の sycs-voldemort-admin のサービスの文（次のサービスの手前まで）。"""
    text = COMPOSE.read_text(encoding="utf-8")
    found = re.search(r"^  sycs-voldemort-admin:\n(.*?)^  sycs-voldemort-web:\n", text, re.MULTILINE | re.DOTALL)
    assert found is not None
    return found.group(1)


class AdminCutoverWiringTests(unittest.TestCase):
    """compose・イメージ・CI の確かめ・文書が、同じ前提を持っていること。"""

    def test_compose_pulls_the_published_image(self):
        """compose は、CI が置いた Rust の管理画面を取ってくる（作らない。環境変数で版を決め打ちにできる）。"""
        service = admin_service()
        self.assertIn("    image: ${ADMIN_IMAGE:-ghcr.io/sycs-development/sycs-voldemort-admin-rs:main}\n", service)
        self.assertIn("    pull_policy: ${ADMIN_PULL_POLICY:-always}\n", service)
        self.assertIn("    container_name: sycs-voldemort-admin\n", service)

    def test_the_smoke_starts_it_the_way_compose_does(self):
        """compose は command を付けない。CI の確かめも、command を付けずに（ENTRYPOINT のまま）起こす。"""
        self.assertNotRegex(admin_service(), r"(?m)^    command:")
        self.assertIn('"$IMAGE" >/dev/null', SMOKE.read_text(encoding="utf-8"))
        self.assertIn('ENTRYPOINT ["/usr/local/bin/sycs-admin"]', DOCKERFILE.read_text(encoding="utf-8"))

    def test_the_image_carries_what_the_admin_reads_at_start(self):
        """テンプレートと静的ファイルを、sycs-admin の既定の場所（/app/webapp_admin/…）に焼き込む。

        compose は ADMIN_TEMPLATES_DIR・ADMIN_STATIC_DIR を渡していない。場所がずれると、起動で止まる。
        """
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        self.assertIn("WORKDIR /app\n", dockerfile.split("AS runtime", 1)[1])
        self.assertIn("COPY webapp_admin/templates /app/webapp_admin/templates\n", dockerfile)
        self.assertIn("COPY --from=assets /app/webapp_admin/static /app/webapp_admin/static\n", dockerfile)
        service = admin_service()
        self.assertNotIn("ADMIN_TEMPLATES_DIR", service)
        self.assertNotIn("ADMIN_STATIC_DIR", service)

    def test_the_monitor_tables_share_the_backup_database_name(self):
        """管理画面は、バックアップが結果を書くのと同じ受け渡しの DB（RUNTIME_POSTGRES_DB）を読む。

        名前がずれると、管理画面は表 backup_run を空と読み、バックアップの状態をファイルから出し続ける（巡回の担当の
        ロックも、別の DB で取ることになる）。init が作る DB とも同じ既定にする。
        """
        line = "      - RUNTIME_POSTGRES_DB=${RUNTIME_POSTGRES_DB:-sycs_runtime}\n"
        self.assertIn(line, admin_service())
        text = COMPOSE.read_text(encoding="utf-8")
        backup = re.search(r"^  postgres-backup:\n(.*?)^  [a-z-]+:\n", text, re.MULTILINE | re.DOTALL)
        assert backup is not None
        self.assertIn(line, backup.group(1))
        self.assertIn('RUNTIME_DB="${RUNTIME_POSTGRES_DB:-sycs_runtime}"', text)

    def test_nginx_is_the_only_way_in(self):
        """管理画面はホストに口を出さない。外からは nginx（上流は sycs-voldemort-admin:5001）を通してだけ届く。"""
        self.assertNotRegex(admin_service(), r"(?m)^    ports:")
        text = COMPOSE.read_text(encoding="utf-8")
        self.assertIn("      - SYCS_ADMIN_UPSTREAM=${NGINX_ADMIN_UPSTREAM:-sycs-voldemort-admin:5001}\n", text)
        self.assertIn("      - ADMIN_PORT=5001\n", admin_service())

    def test_ci_publishes_the_image_compose_pulls(self):
        """CI が GHCR に置く名前と、compose が取ってくる名前が同じ。版の決め打ちの仕方が文書にある。"""
        workflow = RUST_WORKFLOW.read_text(encoding="utf-8")
        self.assertIn('"sycs-admin-rs:final sycs-voldemort-admin-rs"', workflow)
        self.assertIn("sh docker/admin-rs-smoke.sh sycs-admin-rs:final", workflow)
        self.assertRegex(workflow, r"needs: \[[^\]]*admin-image[^\]]*\]")
        self.assertIn("`ADMIN_IMAGE`", UPGRADE.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
