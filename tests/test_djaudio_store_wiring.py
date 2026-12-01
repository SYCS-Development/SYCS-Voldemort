"""DJAudio の置き場（受け渡しの DB sycs_runtime の表）と、compose・nginx・Rust の噛み合わせのテスト。

DJAudio のファイルは、Bot が sycs_runtime の表（djaudio_entry・djaudio_chunk）に入れ、配信（rust/apps/cdn）が
そこから流す。どちらかの compose だけが別の DB を見ていると、CI は全部通ったまま、本番で新しいリンクが全部 410
（または 503）になる。その前提を、文字のまま読んで確かめる（docker も compose も動かさない）。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPOSE = ROOT / "docker-compose.yml"
NGINX = ROOT / "docker" / "nginx" / "sycs.conf.template"
STORE = ROOT / "rust" / "crates" / "sycs-core" / "src" / "db" / "djaudio.rs"
CDN_APP = ROOT / "rust" / "apps" / "cdn" / "src" / "app.rs"
BACKUP = ROOT / "docker" / "postgres-backup.sh"

RUNTIME_DB = "      - RUNTIME_POSTGRES_DB=${RUNTIME_POSTGRES_DB:-sycs_runtime}\n"
PASSWORD_FILE = "      - POSTGRES_PASSWORD_FILE=/shared/postgres_password\n"


def service(name: str, following: str) -> str:
    """compose のサービスの文（次のサービスの手前まで）。"""
    text = COMPOSE.read_text(encoding="utf-8")
    found = re.search(rf"^  {name}:\n(.*?)^  {following}:\n", text, re.MULTILINE | re.DOTALL)
    assert found is not None, name
    return found.group(1)


class DjaudioStoreWiringTests(unittest.TestCase):
    """Bot と配信が同じ表を見て、nginx が流れを溜めず、バックアップが中身を外すこと。"""

    def test_the_bot_and_the_cdn_use_the_same_runtime_database(self):
        """Bot と配信は、同じ sycs_runtime（共通の POSTGRES_* と RUNTIME_POSTGRES_DB）につなぐ。"""
        bot = service("sycs-voldemort", "sycs-voldemort-admin")
        cdn = service("sycs-voldemort-cdn", "sycs-voldemort-nginx")
        for name, text in (("Bot", bot), ("配信", cdn)):
            with self.subTest(name):
                self.assertIn(RUNTIME_DB, text)
                self.assertIn(PASSWORD_FILE, text)
                self.assertIn("      - POSTGRES_HOST=postgres\n", text)
                self.assertIn("      - POSTGRES_USER=${POSTGRES_USER:-metal_user}\n", text)
        # パスワードのファイルは読むだけ。Postgres の healthy は待たない（届かなくても配信は起きて 503 を返す）。
        self.assertIn("      - shared_secrets:/shared:ro\n", cdn)
        self.assertIn("      postgres-secret-init:\n        condition: service_completed_successfully\n", cdn)
        self.assertNotIn("      postgres:\n        condition: service_healthy\n", cdn)

    def test_the_bot_gets_the_two_limits(self):
        """本人が決めた上限 2 つ（1 ファイル 200MiB・合計 5GiB）が、Rust の既定と同じ値で Bot に渡る。"""
        bot = service("sycs-voldemort", "sycs-voldemort-admin")
        self.assertIn("      - DJAUDIO_MAX_FILE_BYTES=${DJAUDIO_MAX_FILE_BYTES:-209715200}\n", bot)
        self.assertIn("      - DJAUDIO_CACHE_MAX_TOTAL_BYTES=${DJAUDIO_CACHE_MAX_TOTAL_BYTES:-5368709120}\n", bot)
        store = STORE.read_text(encoding="utf-8")
        self.assertIn("pub const DEFAULT_MAX_FILE_BYTES: u64 = 209_715_200;", store)
        self.assertIn("pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 5_368_709_120;", store)

    def test_nginx_does_not_buffer_the_stream(self):
        """nginx は /dlaudio/ で proxy_buffering を切らない。

        流すのは配信の答えの見出しで決める（案内のページや X-Accel-Redirect の答えは、いままでどおり溜める）。
        """
        location = NGINX.read_text(encoding="utf-8")
        block = location[location.index("    location /dlaudio/ {") :]
        block = block[: block.index("\n    }\n")]
        self.assertNotRegex(block, r"(?m)^\s*proxy_buffering\s")
        self.assertIn('("x-accel-buffering", "no".to_string())', CDN_APP.read_text(encoding="utf-8"))

    def test_the_backup_leaves_out_the_audio(self):
        """バックアップは、表の形だけ取り、音声（2 つの表の中身）は外す。"""
        backup = BACKUP.read_text(encoding="utf-8")
        for table in ("djaudio_chunk", "djaudio_entry"):
            with self.subTest(table):
                self.assertIn(f"--exclude-table-data-and-children={table}", backup)
                self.assertIn(f"CREATE TABLE IF NOT EXISTS {table} (", STORE.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
