"""管理画面を Python から Rust へ入れ替える口（rust-06 の A11）の、ファイルどうしの噛み合わせのテスト。

切り替えは「環境変数 3 つで、同じ名前のコンテナのイメージを入れ替える」形（docs/UPGRADE.ja.md の 7.）。この形は、
compose・Rust の管理画面のイメージ・CI の確かめ・nginx の設定の 4 つが同じ前提を持っていて初めて成り立つ。
どれか 1 つだけを書き換えると、CI は全部通ったまま、本番で切り替えた瞬間に管理画面が起動しなくなる。
その前提を、文字のまま読んで確かめる（docker も compose も動かさない）。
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
    """compose・イメージ・CI の確かめ・文書が、同じ切り替え方を前提にしていること。"""

    def test_the_default_is_still_python_built_here(self):
        """何も足さなければ、これまでどおり Python の管理画面をこのサーバーで作って動かす（既定を変えない）。"""
        service = admin_service()
        self.assertIn("    image: ${ADMIN_IMAGE:-sycs-voldemort-admin:local}\n", service)
        self.assertIn("    pull_policy: ${ADMIN_PULL_POLICY:-build}\n", service)
        self.assertIn("      dockerfile: ${ADMIN_DOCKERFILE:-Dockerfile}\n", service)
        self.assertIn("    container_name: sycs-voldemort-admin\n", service)

    def test_the_rust_image_is_started_with_the_python_command(self):
        """compose の command（Python のもの）が、そのまま Rust のイメージに渡る。CI はその command で起こして確かめる。

        compose の command だけを書き換えると、CI の確かめは古い command のまま通り、本番で初めて食い違う。
        """
        found = re.search(r"^    command: (.+)$", admin_service(), re.MULTILINE)
        assert found is not None
        command = found.group(1)
        self.assertEqual(command, "python admin_main.py")
        self.assertIn(f'"$IMAGE" {command} >/dev/null', SMOKE.read_text(encoding="utf-8"))
        # 引数を読まずに起動するのは、ENTRYPOINT が sycs-admin そのものだから（CMD だと command に置き換えられる）。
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

    def test_nginx_keeps_pointing_at_the_same_container(self):
        """nginx の上流は、Python でも Rust でも同じ名前（sycs-voldemort-admin）。切り替えで nginx を触らない。"""
        text = COMPOSE.read_text(encoding="utf-8")
        self.assertIn("      - SYCS_ADMIN_UPSTREAM=${NGINX_ADMIN_UPSTREAM:-sycs-voldemort-admin:5001}\n", text)

    def test_ci_publishes_the_image_the_guide_tells_to_pull(self):
        """CI が GHCR に置く名前と、UPGRADE の手順に書いた名前・環境変数が同じ。"""
        workflow = RUST_WORKFLOW.read_text(encoding="utf-8")
        self.assertIn('"sycs-admin-rs:final sycs-voldemort-admin-rs"', workflow)
        self.assertIn("sh docker/admin-rs-smoke.sh sycs-admin-rs:final", workflow)
        self.assertRegex(workflow, r"needs: \[[^\]]*admin-image[^\]]*\]")
        guide = UPGRADE.read_text(encoding="utf-8")
        for line in (
            "`ADMIN_IMAGE=ghcr.io/sukun-inu/sycs-voldemort-admin-rs:main`",
            "`ADMIN_PULL_POLICY=always`",
            "`ADMIN_DOCKERFILE=docker/admin-rs.Dockerfile`",
        ):
            self.assertIn(line, guide)


if __name__ == "__main__":
    unittest.main()
