"""nginx が自分で返す Web の答えを作る道具と設定のテスト（W3-2）。

nginx の前の Web では、Python が返していたもののうち、中身がイメージを作るときに決まるもの
（/static/…・書き換えた index.html と sw.js・manifest・予約の 404）を nginx が自分で返す（docker/nginx/）。
Python の Web は 2026-11-30 に消した。nginx の答えが Python の答えと同じことは、消す前に Python から作って固定した
基準（rust/apps/web/tests/fixtures/static_files・web_shell の expected.json）が持っていて、CI が作ったばかりの
nginx のイメージに突き合わせる（docker/nginx/smoke.sh と web_golden.py）。基準のうち、静的ファイルの中身で決まる値
（本文の sha256・長さ・Content-Length。答えに "body_of" の印があるもの）は、tools/web_goldens.py が今の webapp/static
から作り直す（CI の Format）。ここでは nginx を立てずに確かめられることを確かめる:

- 書き換えの script（docker/nginx/web_assets.sh）の出力が、Python の書き換え（消した webapp/asset_version.py の
  render_index_html・render_service_worker。ここに写してある）とバイトまで同じこと（本物の webapp/static と、
  作った例で）。sed では同じにできない形（CR・行をまたぐ値）では、黙って違うものを出さずに止まること
- 許すホストの map を作る script（docker/nginx/25-sycs-web-hosts.sh）が、表の Host を表のとおりに許し、断ること
  （表の答えは、消す前の Python〔starlette 1.10.0 の TrustedHostMiddleware〕と、この script の両方が出していたもの）
- nginx の設定に書き写した値（見出し・予約の先頭・Cache-Control・405 の Allow・型）が、固定した基準の答えと
  同じこと。圧縮する型と Vary を付けない型が食い違わないこと。設定が読むファイルがイメージに入ること
- 画面（index.html）を返すのは / と /index.html だけで、無い URL は 404 と案内のページにすること（Python は、
  どんな URL にも画面を返していた。わざと変えた）。画面のスクリプトが、API の場所を自分の URL から決めること
- 突き合わせの道具（docker/nginx/web_golden.py）が、食い違いを見落とさないこと
- 基準の、静的ファイルの中身で決まる値が、今の webapp/static と合っていること。作り直す道具
  （tools/web_goldens.py）の決まり（印の付け方・作り直し方・止まるとき）
- 基準の例の文書と基準（static_files・web_shell）の形

script は sh で回す（CI の ubuntu の runner と、変異テストの python:3.13-slim。どちらも dash と GNU sed で、
nginx のイメージを作る段〔python:3.13-slim〕と同じ）。手元の PC では回さない。
"""

import contextlib
import gzip
import hashlib
import importlib.util
import io
import json
import mimetypes
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parent.parent
NGINX = ROOT / "docker" / "nginx"
WEB_ASSETS = NGINX / "web_assets.sh"
HOSTS_SCRIPT = NGINX / "25-sycs-web-hosts.sh"
TEMPLATE = NGINX / "sycs.conf.template"
DOCKERFILE = NGINX / "Dockerfile"
SECURITY_HEADERS = NGINX / "sycs-web-security-headers.conf"
GZIP_CONF = NGINX / "sycs-web-gzip.conf"
INDEX_CONF = NGINX / "sycs-web-index.conf"
NOT_FOUND_PAGE = NGINX / "web-not-found.html"
STATIC = ROOT / "webapp" / "static"
APP_JS = STATIC / "app.js"
FIXTURES = ROOT / "rust" / "apps" / "web" / "tests" / "fixtures"
HOSTS_MAP = "sycs-web-hosts.map"
WEB_GOLDENS = ROOT / "tools" / "web_goldens.py"


def _load(path: Path, name: str) -> ModuleType:
    """ファイルを、パスから module として読み込む（docker/ はパッケージではないので）。"""
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _sh(script: Path, *args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    """sh で script を回す（標準出力と標準エラーは UTF-8 の文字で返す）。"""
    return subprocess.run(
        ["sh", str(script), *args],
        env=env,
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        timeout=120,
    )


# ======================================================================
# docker/nginx/web_assets.sh（index.html と sw.js の書き換え）
# ======================================================================
APP = '<script src="static/app.js?v=2" defer></script>'
CSS = '<link href="static/styles.css?v=1">'
BASE_FILES = {
    "app.js": b"console.log('app');\n",
    "styles.css": b"body { color: red; }\n",
    "index.html": f"{CSS}\n{APP}\n".encode(),
    "sw.js": b'const CACHE_NAME = "metal-tracker-v23";\nconsole.log(CACHE_NAME);\n',
}
INDEX_VARIANTS = {
    "no_query": '<script src="static/app.js"></script><link href="static/styles.css">\n',
    "single_quotes": "<script src='static/app.js?v=old'></script>\n<link href='static/styles.css?v=x'>\n",
    "empty_value": '<script src="static/app.js?v="></script> <link href="static/styles.css?v=">\n',
    "ampersand": '<script src="static/app.js?v=1&x=2"></script>\n<link href="static/styles.css?v=a&b=c">\n',
    "repeated": f'{APP}\n<script src="static/app.js"></script>\n{CSS}{CSS}\n',
    "map_suffix": '<a href="static/app.js.map">x</a><link href="static/styles.css.map">\n',
    "swallowed": '<x data-a="static/app.js?v=1 static/styles.css?v=2"></x>\n',
    "bom_without_last_newline": f"﻿{APP}{CSS}",
    "japanese": f'<!-- 金と銀 -->\n<script src="static/app.js?v=日付">価格</script>\n{CSS}\n',
}
SW_VARIANTS = {
    "no_spaces": 'const CACHE_NAME="x";\n',
    "tabs": 'const\tCACHE_NAME\t=\t"x";\n',
    "empty_name": 'const CACHE_NAME = "";\n',
    "two_on_one_line": 'const CACHE_NAME = "a"; const CACHE_NAME = "b";\n',
    "mentions_elsewhere": 'const CACHE_NAME = "v1";\ncaches.open(CACHE_NAME);\nconst x = "static/app.js";\n',
    "no_last_newline": 'self.x = 1;\nconst CACHE_NAME = "v1";',
}
DEPENDENCY_VARIANTS = {
    "empty_styles": {"styles.css": b""},
    "binary_and_crlf_in_app_js": {"app.js": b"a\r\nb\x00c\r"},
}
# sed では Python と同じにできない形（と、書き換える意味が無い形）。名前 → (差し替えるファイル, 止まる文に出る言葉)
REFUSALS = {
    "crlf_index": ({"index.html": f"{APP}\r\n{CSS}\r\n".encode()}, "CR"),
    "cr_in_sw": ({"sw.js": b'const CACHE_NAME = "x";\r\n'}, "CR"),
    "open_app_value": ({"index.html": f'<script src="static/app.js?v=1\n"></script>{CSS}\n'.encode()}, "app.js?v="),
    "open_styles_value": ({"index.html": f"{APP}\n<link href=static/styles.css?v=1>\n".encode()}, "styles.css?v="),
    "no_declaration": ({"sw.js": b"self.addEventListener('install', () => {});\n"}, "CACHE_NAME"),
    "two_declarations": ({"sw.js": b'const CACHE_NAME = "a";\nconst CACHE_NAME = "b";\n'}, "CACHE_NAME"),
    "declaration_over_two_lines": ({"sw.js": b'const CACHE_NAME =\n  "a";\n'}, "CACHE_NAME"),
    "no_app_reference": ({"index.html": f"{CSS}\n".encode()}, "static/app.js"),
    "no_styles_reference": ({"index.html": f"{APP}\n".encode()}, "static/styles.css"),
}

# 消した Python の Web（webapp/asset_version.py）の書き換えの写し。正規表現は、そこの _ASSET_QUERY_PATTERNS
# （app.js を済ませてから styles.css）と _CACHE_NAME_PATTERN をそのまま写した。基準 web_shell の / と /sw.js の
# 本文も、この書き換えで作られている。
_ASSET_QUERY_PATTERNS = (
    re.compile(r"(static/app\.js)(\?v=[^\"']*)?"),
    re.compile(r"(static/styles\.css)(\?v=[^\"']*)?"),
)
_CACHE_NAME_PATTERN = re.compile(r'(const\s+CACHE_NAME\s*=\s*")[^"]*(")')


def _content_hash(paths: list[Path]) -> str:
    """版（_content_hash の写し）。ファイルの中身のあとに \\0 を 1 つずつ挟んでつないだものの sha256 の頭 12 桁。"""
    digest = hashlib.sha256()
    for path in paths:
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()[:12]


def _python_render(src: Path) -> tuple[bytes, bytes]:
    """Python の Web が返していた index.html と sw.js の本文（render_index_html・render_service_worker の写し）。

    Python は index.html と sw.js を read_text（UTF-8。CRLF と CR は LF になる）で読み、答えを UTF-8 で書いていた。
    """
    index = (src / "index.html").read_text(encoding="utf-8")
    index_version = _content_hash([src / "app.js", src / "styles.css"])
    for pattern in _ASSET_QUERY_PATTERNS:
        index = pattern.sub(rf"\1?v={index_version}", index)
    worker = (src / "sw.js").read_text(encoding="utf-8")
    sw_version = _content_hash([src / "app.js", src / "styles.css", src / "sw.js"])
    worker = _CACHE_NAME_PATTERN.sub(rf"\g<1>metal-tracker-{sw_version}\g<2>", worker)
    return index.encode("utf-8"), worker.encode("utf-8")


def _write(directory: Path, files: dict[str, bytes]) -> Path:
    """置き場を作る（バイトのまま書く。改行を変えない）。"""
    directory.mkdir(parents=True, exist_ok=True)
    for name, content in files.items():
        (directory / name).write_bytes(content)
    return directory


def _synthetic_cases() -> dict[str, dict[str, bytes]]:
    """作った例（名前 → 置き場のファイル）。どれも、sed と Python で同じ答えになるはずの形。"""
    cases = {"base": dict(BASE_FILES)}
    for name, text in INDEX_VARIANTS.items():
        cases[f"index_{name}"] = {**BASE_FILES, "index.html": text.encode("utf-8")}
    for name, text in SW_VARIANTS.items():
        cases[f"sw_{name}"] = {**BASE_FILES, "sw.js": text.encode("utf-8")}
    for name, files in DEPENDENCY_VARIANTS.items():
        cases[f"deps_{name}"] = {**BASE_FILES, **files}
    return cases


class WebAssetsScriptTests(unittest.TestCase):
    """書き換えの script が、Python の書き換え（写し）とバイトまで同じものを出すこと。"""

    def setUp(self) -> None:
        """使い捨ての置き場を作る。"""
        self.tmp = tempfile.TemporaryDirectory(prefix="web-assets-test-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)

    def _render(self, src: Path) -> tuple[subprocess.CompletedProcess, Path]:
        """script を回し、（結果, 書き出した先）を返す。"""
        out = self.base / f"out-{src.name}"
        return _sh(WEB_ASSETS, str(src), str(out)), out

    def _assert_same_as_python(self, src: Path) -> None:
        """script の出力が、Python の書き換え（写し）とバイトまで同じこと。"""
        done, out = self._render(src)
        self.assertEqual(done.returncode, 0, done.stderr)
        index, worker = _python_render(src)
        self.assertEqual((out / "index.html").read_bytes(), index)
        self.assertEqual((out / "sw.js").read_bytes(), worker)

    def test_the_real_static_files_match_python(self):
        """本物の webapp/static で、nginx のイメージに焼くものが Python の書き換えとバイトまで同じこと。

        違えば、nginx の index.html が指す ?v= と、ブラウザが 1 年持ち続ける static の中身が食い違う
        （Service Worker のキャッシュ名も揺れる）。
        """
        self._assert_same_as_python(STATIC)

    def test_the_versions_are_content_hashes(self):
        """版が、中身のハッシュ（index は app.js・styles.css、sw.js は 3 つ）であること。

        Python の書き換えと比べるテストは版の作り方の誤りも捕まえるが、ここでは何が入っているかを直に確かめる
        （写しと script が同じ誤りをしても、通らないように）。
        """
        src = _write(self.base / "versions", BASE_FILES)
        done, out = self._render(src)
        self.assertEqual(done.returncode, 0, done.stderr)
        joined = BASE_FILES["app.js"] + b"\0" + BASE_FILES["styles.css"] + b"\0"
        index_version = hashlib.sha256(joined).hexdigest()[:12]
        sw_version = hashlib.sha256(joined + BASE_FILES["sw.js"] + b"\0").hexdigest()[:12]
        index = (out / "index.html").read_bytes()
        self.assertIn(f"static/app.js?v={index_version}".encode(), index)
        self.assertIn(f"static/styles.css?v={index_version}".encode(), index)
        self.assertIn(f'CACHE_NAME = "metal-tracker-{sw_version}";'.encode(), (out / "sw.js").read_bytes())

    def test_made_up_inputs_match_python(self):
        """作った例でも Python の書き換えと同じこと。

        ?v= の無い参照・引用符の種類・& を含む値・同じ行に 2 つ・.map・BOM・日本語・CACHE_NAME の
        空白の書き方・空のファイル・CR や NUL を含む app.js。
        """
        for name, files in _synthetic_cases().items():
            with self.subTest(name):
                self._assert_same_as_python(_write(self.base / name, files))

    def test_forms_sed_cannot_follow_are_refused(self):
        """sed では Python と同じにできない形では、何も書き出さずに止まること（黙って違うものを焼かない）。"""
        for name, (files, word) in REFUSALS.items():
            with self.subTest(name):
                src = _write(self.base / name, {**BASE_FILES, **files})
                done, out = self._render(src)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn(word, done.stderr)
                self.assertFalse((out / "index.html").exists())
                self.assertFalse((out / "sw.js").exists())

    def test_a_missing_file_is_refused(self):
        """書き換えに要るファイル（styles.css）が無ければ止まること。

        Python は無いファイルを <missing> として数えていたが、イメージに焼くときに欠けていれば誤り。
        """
        files = dict(BASE_FILES)
        del files["styles.css"]
        done, _ = self._render(_write(self.base / "missing", files))
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("styles.css", done.stderr)

    def test_the_static_directory_is_never_overwritten(self):
        """書き出す先に置き場そのものを渡されたら、置き場のファイルに触らずに止まること。

        以前、scripts/ の道具で静的ファイルを全部書き潰したことがある。同じことを起こさない。
        """
        src = _write(self.base / "same", BASE_FILES)
        done = _sh(WEB_ASSETS, str(src), str(src))
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("置き場と同じ", done.stderr)
        for name, content in BASE_FILES.items():
            self.assertEqual((src / name).read_bytes(), content, name)

    def test_wrong_arguments_print_the_usage(self):
        """引数が 2 つでなければ、使い方を出して 2 で終わること。"""
        done = _sh(WEB_ASSETS, str(STATIC))
        self.assertEqual(done.returncode, 2)
        self.assertIn("使い方", done.stderr)


# ======================================================================
# docker/nginx/25-sycs-web-hosts.sh（許すホストの map）
# ======================================================================
# 長い ALLOWED_HOSTS（host に使える記号と、[ ] で囲んだ IP の書き方。. $ ( ) + は正規表現で意味を持つ文字）。
SYMBOL_HOSTS = "a~b.example,x$y.example,p+q.example,(paren).example,it's.example,semi;colon.example,100%.example"
MORE_SYMBOL_HOSTS = "a=b.example,a&b.example,a!b.example,*.w$x.example"
BRACKETED_HOSTS = "[2001:DB8::1],[::ffff:192.0.2.1],[1.2.3.4],[g::1],[]"
PRODUCTION_HOSTS = "metals.kawasaki-n3t.f5.si,localhost,127.0.0.1,::1"
# 許すホストの決め方の表（ALLOWED_HOSTS〔None は無いとき〕, Host〔None は Host の無い要求〕, 許すか）。
#
# どの組も、Python の Web を消す前に、この script の map と Python（starlette 1.10.0 の TrustedHostMiddleware）の
# 両方に渡して、答えが同じことを CI で確かめていた組（このテストの前の形が、ALLOWED_HOSTS 19 通りと Host 80 通りを
# 全部突き合わせていた。2026-11-30 まで）から選んだ。script の決め方のどこを誤っても、どれかの行が落ちるように
# 選んである（tools/mutate/lists/w3_2_nginx_python.py）。Python と変えた組（www への 307 など）は、下の別のテスト。
HOST_DECISIONS = [
    # 無い・空のときは、Python と同じ既定（localhost,127.0.0.1,::1。::1 は Host の host になりえないので書かない）。
    (None, "localhost", True),
    (None, "127.0.0.1", True),
    (None, "127.0.0.1:18502", True),
    (None, "::1", False),
    (None, "evil.example", False),
    (None, None, False),
    ("", "localhost", True),
    ("", "evil.example", False),
    # そのままの項目。大文字小文字を問わない・ポートは数字だけ・. はその文字だけに合う・後ろは閉じる。
    ("example.com", "example.com", True),
    ("example.com", "example.com:443", True),
    ("example.com", "EXAMPLE.com:8080", True),
    ("example.com", "Example.COM", True),
    ("example.com", "examplexcom", False),
    ("example.com", "a.example.com", False),
    ("example.com", "example.com:", False),
    ("example.com", "example.com:abc", False),
    ("example.com", "example.com:80:80", False),
    ("Example.COM", "example.com", True),
    ("Example.COM", "example.COM", True),
    (" a.example.com , *.example.org ", "a.example.com", True),
    (" a.example.com , *.example.org ", "a.example.com.evil", False),
    (" a.example.com , *.example.org ", "a.example.org", True),
    (" a.example.com , *.example.org ", "example.org", False),
    (PRODUCTION_HOSTS, "metals.kawasaki-n3t.f5.si", True),
    (PRODUCTION_HOSTS, "localhost", True),
    (PRODUCTION_HOSTS, "evil.example", False),
    # *.example.com は「.example.com で終わる」。前は host に使える文字だけ。
    ("*.example.com", "a.example.com", True),
    ("*.example.com", "b.a.example.com", True),
    ("*.example.com", "a.example.com:8443", True),
    ("*.example.com", "example.com", False),
    ("*.example.com", "x:a.example.com", False),
    ("*.example.com", "a b.example.com", False),
    ("*.example.com", "a/b.example.com", False),
    ("*.example.com", "a.example.com.evil", False),
    ("*.example.com", "a.example.com:x", False),
    # * は全部許す（Host の形も確かめない）。
    ("*", "evil.example", True),
    ("*", None, True),
    # [ ] で囲んだ IP の書き方は、囲みごと比べる。書くのは、IPv6 の書き方に使う文字だけで : が 1 つはあるものだけ。
    ("[::1],::1,localhost:8000", "[::1]", True),
    ("[::1],::1,localhost:8000", "[::1]:8000", True),
    ("[::1],::1,localhost:8000", "::1", False),
    ("[::1],::1,localhost:8000", "localhost", False),
    ("[::1],::1,localhost:8000", "localhost:8000", False),
    (BRACKETED_HOSTS, "[2001:db8::1]", True),
    (BRACKETED_HOSTS, "[2001:DB8::1]:443", True),
    (BRACKETED_HOSTS, "[::ffff:192.0.2.1]", True),
    (BRACKETED_HOSTS, "[2001:db8::2]", False),
    (BRACKETED_HOSTS, "[1.2.3.4]", False),
    (BRACKETED_HOSTS, "[g::1]", False),
    (BRACKETED_HOSTS, "[]", False),
    # host に使える記号。正規表現で意味を持つ文字も、その文字だけに合う。
    (SYMBOL_HOSTS, "a~b.example", True),
    (SYMBOL_HOSTS, "A~B.Example:8000", True),
    (SYMBOL_HOSTS, "x$y.example", True),
    (SYMBOL_HOSTS, "xy.example", False),
    (SYMBOL_HOSTS, "x$y_example", False),
    (SYMBOL_HOSTS, "p+q.example", True),
    (SYMBOL_HOSTS, "pq.example", False),
    (SYMBOL_HOSTS, "ppq.example", False),
    (SYMBOL_HOSTS, "(paren).example", True),
    (SYMBOL_HOSTS, "paren.example", False),
    (SYMBOL_HOSTS, "it's.example", True),
    (SYMBOL_HOSTS, "semi;colon.example", True),
    (SYMBOL_HOSTS, "100%.example", True),
    (MORE_SYMBOL_HOSTS, "a=b.example", True),
    (MORE_SYMBOL_HOSTS, "a&b.example", True),
    (MORE_SYMBOL_HOSTS, "a!b.example", True),
    (MORE_SYMBOL_HOSTS, "sub.w$x.example", True),
    (MORE_SYMBOL_HOSTS, "sub.wx.example", False),
    (MORE_SYMBOL_HOSTS, "s~u.b.w$x.example:1", True),
]
# Python（starlette）が起動時に止まっていた書き方。nginx も起動しない。
INVALID_HOST_CONFIGS = ["a*b", "*example.com", "**", "localhost,*x"]
# Host の見出しの host になりえない文字（引用符・空白・{ } など）を含む項目。Python でもどの Host にも合わなかった。
# map に書くと設定を壊しうるので、書かない。
UNUSABLE_HOST_CONFIG = 'a"b,c d,e;f{g},localhost'


def _run_hosts(value: str | None) -> tuple[subprocess.CompletedProcess, str | None, list[str]]:
    """map を作る script を回し、（結果, map の中身〔無ければ None〕, 置き場に残ったファイル）を返す。"""
    with tempfile.TemporaryDirectory(prefix="web-hosts-test-") as tmp:
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "NGINX_ENVSUBST_OUTPUT_DIR": tmp}
        if value is not None:
            env["SYCS_WEB_ALLOWED_HOSTS"] = value
        done = _sh(HOSTS_SCRIPT, env=env)
        written = Path(tmp) / HOSTS_MAP
        text = written.read_text(encoding="utf-8") if written.exists() else None
        left = sorted(path.name for path in Path(tmp).iterdir())
    return done, text, left


def _nginx_allows(map_text: str, host: str | None) -> bool:
    """nginx がその map で、その Host を許すか（正規表現のどれかに合えば 1。無ければ default）。

    nginx の map は、`~` で始まる鍵を正規表現として、`~*` なら大文字小文字を問わずに当てる。
    """
    regexes = re.findall(r'^    "~(\*?)(.*)" 1;$', map_text, re.MULTILINE)
    default = re.search(r"^    default ([01]);$", map_text, re.MULTILINE)
    assert default is not None, map_text
    for caseless, pattern in regexes:
        if re.search(pattern, host or "", re.IGNORECASE if caseless else 0):
            return True
    return default.group(1) == "1"


class AllowedHostsMapTests(unittest.TestCase):
    """許すホストの map が、表の Host を表のとおりに許し、断ること。"""

    def test_the_map_decides_as_recorded(self):
        """表の ALLOWED_HOSTS と Host で、許すか断るかが表のとおりであること。

        違うと、nginx が返す index.html や /static だけが 400 になる（または断るはずの Host を通す）。Host を
        `host[:数字のポート]` として読む・形の違う Host は断る・大文字小文字を問わない・*. は終わりで比べる・
        [ ] で囲んだ IP は囲みごと比べる・. や $ はその文字だけに合う、をまとめて確かめる（www への 307 と、
        IPv6 として正しくない項目は、別のテスト）。

        最初は starlette 1.6 のソース（: で割るだけ・大文字小文字を区別）を読んで写していて、このテストの前の形
        （Python と突き合わせていた）が 8 か所で落ちて分かった（2026-11-30）。
        """
        maps: dict[str | None, str] = {}
        for value, host, allowed in HOST_DECISIONS:
            if value not in maps:
                done, text, _ = _run_hosts(value)
                self.assertEqual(done.returncode, 0, f"{value!r}: {done.stderr}")
                assert text is not None
                maps[value] = text
            with self.subTest(allowed_hosts=value, host=host):
                self.assertEqual(_nginx_allows(maps[value], host), allowed)

    def test_www_redirect_is_answered_with_400(self):
        """www.example.com だけを許すとき、Host: example.com を nginx は 400 にすること。

        Python は www へ 307 で回していた。本番の ALLOWED_HOSTS に www. の項目は無いので起きない。写していない
        ことをここに残す（script の説明の「Python と変えたところ」と同じ）。
        """
        done, text, _ = _run_hosts("www.example.com")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertTrue(_nginx_allows(text, "www.example.com"))
        self.assertFalse(_nginx_allows(text, "example.com"))

    def test_a_bracketed_entry_is_not_checked_as_an_address(self):
        """[1:2]（IPv6 として読めない）を許すホストに書いたとき、nginx はその書き方の Host を通すこと。

        Python はどの Host も通さなかった。script は [ ] の中の文字（16 進・:・.）しか確かめない（sh で IPv6 を
        読み切らない）。書き間違えた項目そのままの Host が通るだけで、本番の ALLOWED_HOSTS に [ ] の項目は無い。
        写していないことをここに残す。
        """
        done, text, _ = _run_hosts("[1:2],localhost")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertTrue(_nginx_allows(text, "[1:2]"))
        self.assertFalse(_nginx_allows(text, "[1:3]"))

    def test_an_ipvfuture_entry_is_left_out(self):
        """[v1.fe]（IP の将来の書き方）を許すホストに書いたとき、nginx はその Host を断ること。

        starlette の Host の読み方は [v<16 進>.…] の形も受け、Python はその Host を通していた。使われていない
        書き方なので script は書かない（標準エラーに出す）。断る側に倒れるだけで、本番の ALLOWED_HOSTS には無い。
        写していないことをここに残す。
        """
        done, text, _ = _run_hosts("[v1.fe],localhost")
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        self.assertIn("書かない", done.stderr)
        self.assertFalse(_nginx_allows(text, "[v1.fe]"))
        self.assertTrue(_nginx_allows(text, "localhost"))

    def test_bad_wildcards_stop_the_script(self):
        """* の書き方の誤りで、script が止まって map を書かないこと（nginx が起動しない）。

        Python も起動時に止まっていた（TrustedHostMiddleware の assert）。
        """
        for value in INVALID_HOST_CONFIGS:
            with self.subTest(value):
                done, text, left = _run_hosts(value)
                self.assertNotEqual(done.returncode, 0)
                self.assertIn("*", done.stderr)
                self.assertIsNone(text)
                self.assertEqual(left, [])

    def test_unusable_entries_are_left_out_without_being_copied(self):
        """引用符・空白・; などを含む項目は map に書かず（設定を壊さない）、ほかの項目は効くこと。"""
        done, text, left = _run_hosts(UNUSABLE_HOST_CONFIG)
        self.assertEqual(done.returncode, 0, done.stderr)
        assert text is not None
        for raw in ('a"b', "c d", "e;f", "{g}"):
            self.assertNotIn(raw, text)
        self.assertIn("書かない", done.stderr)
        self.assertTrue(_nginx_allows(text, "localhost"))
        self.assertFalse(_nginx_allows(text, "evil.example"))
        self.assertEqual(left, [HOSTS_MAP])

    def test_the_map_is_where_the_template_reads_it(self):
        """script が書く場所と、テンプレートが include する場所が同じこと（違えば nginx が起動しない）。"""
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        self.assertIn(f"include /tmp/nginx/{HOSTS_MAP};", TEMPLATE.read_text(encoding="utf-8"))
        self.assertIn("NGINX_ENVSUBST_OUTPUT_DIR=/tmp/nginx", dockerfile)
        self.assertIn("25-sycs-web-hosts.sh /docker-entrypoint.d/", dockerfile)


# ======================================================================
# nginx の設定に書いた値と、固定した基準
# ======================================================================
# 基準の / の答えの見出しのうち、場所ごとに付けるもの（sycs-web-security-headers.conf の 8 つではないもの）。
SHELL_OWN_HEADERS = {"cache-control", "content-length", "content-type", "vary"}
# 無い URL の案内のページ（docker/nginx/web-not-found.html）が読み込んでよいもの（?v= は付けても付けなくてもよい）。
NOT_FOUND_PAGE_LOADS = {"/static/icons/metal-logo.svg", "/static/styles.css", "/static/browser-check.js"}


def _golden(name: str) -> dict:
    """固定した基準（rust/apps/web/tests/fixtures/<name>/expected.json）。"""
    return json.loads((FIXTURES / name / "expected.json").read_text(encoding="utf-8"))


def _golden_response(document: dict, case_name: str, step: int = 0) -> tuple[int, dict[str, str]]:
    """基準の例 1 つの、step 番目の答え（状態, 見出し〔名前は小文字〕）。"""
    case = next(case for case in document["cases"] if case["name"] == case_name)
    response = case["steps"][step]["response"]
    return response["status"], dict(response["headers"])


def _web_server(template: str) -> str:
    """テンプレートの Web（8000 番）の server の部分（管理画面〔5001 番〕にも location / があるので、分けて読む）。"""
    start = template.index("    listen 8000;")
    assert "listen 5001;" in template[:start] and "listen" not in template[start + 1 :].replace("listen 8000;", "", 1)
    return template[start:]


def _location(server: str, name: str) -> str:
    """server の中の、その場所（location <name> { … }）の中身。"""
    found = re.search(rf"^    location {re.escape(name)} \{{\n(.*?)^    \}}$", server, re.DOTALL | re.MULTILINE)
    assert found is not None, name
    return found.group(1)


def _reserved_names(template: str) -> set[str]:
    """予約の 404 の正規表現（location ~ ^/(api|static|…)(/|$)）の名前。"""
    found = re.search(r"location ~ \^/\(([^)]*)\)\(/\|\$\) \{", template)
    assert found is not None
    return {part.replace("\\", "") for part in found.group(1).split("|")}


def _excluded_types(template: str) -> tuple[set[str], set[str]]:
    """Vary を付けない型（そのままの型, 「x/*」の x）。sycs.conf.template の map から読む。

    starlette 1.10.0 の GZipMiddleware が圧縮しない型（DEFAULT_EXCLUDED_CONTENT_TYPES）の写し。このテストの前の形が、
    入っていた starlette と同じことを確かめていた。
    """
    listed = re.search(r'"~\*\^\(([^)]*)\)\(;\|\$\)" "";', template)
    wild = re.search(r'"~\*\^\(([^)]*)\)/" "";', template)
    assert listed is not None and wild is not None
    return {part.replace("\\", "") for part in listed.group(1).split("|")}, set(wild.group(1).split("|"))


class NginxConfigTests(unittest.TestCase):
    """nginx の設定に書き写した値が、固定した基準の答えと同じこと（写し間違いと、片方だけの変更を捕まえる）。"""

    @classmethod
    def setUpClass(cls) -> None:
        """テンプレートと基準を読む。"""
        cls.template = TEMPLATE.read_text(encoding="utf-8")
        cls.web = _web_server(cls.template)
        cls.shell = _golden("web_shell")
        cls.static = _golden("static_files")

    def test_security_headers_match_the_golden(self):
        """nginx が付ける 8 つの見出しが、基準の答え（/ の 200）のものと同じ名前・同じ値であること。"""
        pattern = re.compile(r'^add_header (\S+) "([^"]*)" always;$')
        nginx = {}
        for line in SECURITY_HEADERS.read_text(encoding="utf-8").splitlines():
            found = pattern.match(line)
            if found:
                nginx[found.group(1).lower()] = found.group(2)
        _, golden = _golden_response(self.shell, "index_root")
        expected = {name: value for name, value in golden.items() if name not in SHELL_OWN_HEADERS}
        self.assertEqual(len(expected), 8, sorted(expected))
        self.assertEqual(nginx, expected)

    def test_reserved_prefixes_match_the_golden(self):
        """予約の 404 の名前が、基準で 404 を返している予約の先頭と、上流へ回す api と同じこと。

        足りないと、その名前の下の無い URL が、JSON の 404 ではなく案内のページ（HTML の 404）になる。
        基準の reserved_without_a_route は、Python の RESERVED_TOP_LEVEL_PATHS のうち api のほかを全部尋ねている。
        """
        case = next(case for case in self.shell["cases"] if case["name"] == "reserved_without_a_route")
        asked = set()
        for step in case["steps"]:
            self.assertEqual(step["response"]["status"], 404, step["request"]["target"])
            asked.add(step["request"]["target"].split("/")[1])
        self.assertEqual(_reserved_names(self.template), asked | {"api"})

    def test_static_cache_control_matches_the_golden(self):
        """/static の Cache-Control（版つきは 1 年・版なしは 5 分）が、基準の答えと同じ文であること。

        Range に答える 206 にも同じ文を付ける（Python は、206 にする前の答えに付けるので、206 にも付いている。
        最初は付けない設定にしていて、基準との突き合わせで分かった）。
        """
        for status, versioned, case_name in (
            (200, 1, "versioned"),
            (200, 0, "unversioned"),
            (206, 1, "range_versioned"),
            (206, 0, "range"),
        ):
            with self.subTest(case=case_name):
                golden_status, golden = _golden_response(self.static, case_name)
                self.assertEqual(golden_status, status)
                found = re.search(rf'"{status}:{versioned}" "([^"]*)";', self.template)
                assert found is not None
                self.assertEqual(found.group(1), golden["cache-control"])

    def test_static_405_allow_matches_the_golden(self):
        """/static の 405 に付ける Allow が、基準の答え（starlette 1.10.0 の StaticFiles）と同じこと。

        starlette 1.6 までは付けず、1.10.0 は「GET, HEAD」を付けていた。
        """
        status, golden = _golden_response(self.static, "post")
        self.assertEqual(status, 405)
        block = re.search(r"location @sycs_web_static_not_allowed \{(.*?)\n    \}", self.template, re.DOTALL)
        assert block is not None
        self.assertEqual(re.findall(r'add_header Allow "([^"]*)" always;', block.group(1)), [golden["allow"]])

    def test_unknown_extensions_get_the_golden_type(self):
        """型の分からない拡張子に付ける型が、基準の答え（woff2 のフォント）と同じこと。

        starlette 1.6 までは text/plain、1.10.0 は application/octet-stream。Python 3.13 の mimetypes は
        .woff・.woff2 を知らないので、Web のフォントがこの型で出る（基準との突き合わせで分かった）。
        """
        static_types = _load(NGINX / "static_types.py", "nginx_static_types")
        _, golden = _golden_response(self.static, "file:vendor/bootstrap-icons/font/fonts/bootstrap-icons.woff2")
        self.assertEqual(static_types.UNKNOWN_TYPE, golden["content-type"])
        with tempfile.TemporaryDirectory(prefix="unknown-type-test-") as tmp:
            (Path(tmp) / "file.sycs-unknown-extension").write_bytes(b"x")
            rendered = static_types.render([tmp])
        self.assertIn(f"default_type {golden['content-type']};", rendered)

    def test_shell_cache_control_matches_the_golden(self):
        """index.html・sw.js の no-store と、manifest の 1 時間が、基準の答えと同じ文であること。

        画面（index.html）の設定は sycs-web-index.conf（/ と /index.html が include する）、sw.js と manifest の設定は
        テンプレートの中にある。
        """
        pattern = r'add_header Cache-Control "([^"$]*)" always;'
        _, index = _golden_response(self.shell, "index_root")
        _, worker = _golden_response(self.shell, "service_worker")
        _, manifest = _golden_response(self.shell, "manifest")
        self.assertEqual(re.findall(pattern, INDEX_CONF.read_text(encoding="utf-8")), [index["cache-control"]])
        self.assertEqual(re.findall(pattern, _location(self.web, "= /sw.js")), [worker["cache-control"]])
        in_manifest = re.findall(pattern, _location(self.web, "= /manifest.webmanifest"))
        self.assertEqual(in_manifest, [manifest["cache-control"]])

    def test_the_page_is_served_only_at_the_root_and_index_html(self):
        """画面（index.html）を返すのは / と /index.html だけで、ほかの URL は 404 にすること。

        以前は、どんな URL にも画面を返していた（受け皿）。画面のスクリプトは API の場所を取り違え
        （/fdfsdfd で開くと /fdfsdfd/api/… を取りに行く）、返ってきた画面の HTML を JSON として読んで、誤りの文
        （Unexpected token '<' …）を画面に出していた。画面には経路の切り替えが無い（1 枚だけ）ので、無い URL は
        「無い」と返す。先に見るもの（許すホスト → GET と HEAD だけ）は、ほかの経路と同じ。
        """
        include = "include /etc/nginx/sycs-web-index.conf;"
        for name in ("= /", "= /index.html"):
            self.assertEqual(_location(self.web, name).strip(), include, name)
        self.assertEqual(self.template.count(include), 2)
        self.assertIn("try_files /index.html =404;", INDEX_CONF.read_text(encoding="utf-8"))
        rest = _location(self.web, "/")
        self.assertNotIn("index.html", rest)
        self.assertNotIn("try_files", rest)
        self.assertRegex(
            rest,
            r"include /etc/nginx/sycs-web-guard\.conf;\n +error_page 404 @sycs_web_page_not_found;\n +return 404;\n",
        )

    def test_unknown_urls_get_the_not_found_page(self):
        """無い URL の答え（404）が、イメージに入れた案内のページであること。

        案内のページが読み込むのは、焼き込んだ webapp/static のうち NOT_FOUND_PAGE_LOADS のものだけ（アイコン・
        画面と同じ CSS・対応していないブラウザに「使用できません」と出すスクリプト。2026-12-01 に、インラインの
        <style> をやめて画面と同じ CSS を読む形にし、スクリプトを 1 つ足した）。スクリプトは src で読むものだけで、
        ページの中には書かない。検索に載せない。戻る先は /。
        """
        block = _location(self.web, "@sycs_web_page_not_found")
        for line in (
            "root /srv/web/shell;",
            "default_type text/html;",
            "charset utf-8;",
            "include /etc/nginx/sycs-web-security-headers.conf;",
            "try_files /404.html =404;",
        ):
            self.assertIn(line, block)
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        self.assertIn("COPY docker/nginx/web-not-found.html /srv/web/shell/404.html\n", dockerfile)
        page = NOT_FOUND_PAGE.read_text(encoding="utf-8")
        self.assertIn('<meta name="robots" content="noindex" />', page)
        references = re.findall(r'(?:src|href)="([^"]*)"', page)
        self.assertIn("/", references)
        loaded = {reference.split("?", 1)[0] for reference in references if reference != "/"}
        self.assertIn("/static/icons/metal-logo.svg", loaded)
        self.assertLessEqual(loaded, NOT_FOUND_PAGE_LOADS)
        for path in sorted(loaded):
            self.assertTrue((STATIC / path.removeprefix("/static/")).is_file(), path)
        for attributes, body in re.findall(r"<script\b([^>]*)>(.*?)</script>", page, re.DOTALL):
            self.assertRegex(attributes, r'\bsrc="[^"]+"')
            self.assertEqual(body.strip(), "", "案内のページの中にスクリプトを書いている")
        self.assertEqual(page.count("<script"), len(re.findall(r"<script\b[^>]*>.*?</script>", page, re.DOTALL)))

    def test_the_golden_expects_the_page_only_at_the_root_and_index_html(self):
        """基準（Python の答え）が画面を返している URL のうち、/ と /index.html のほかは、404 に変えたと書いてあること。

        基準は Python の答えのまま持つ（Python は、予約の先頭でない URL に全部、画面を返していた）。nginx を
        わざと違えた例は、基準の例の "nginx" に理由つきで書く決まり。書き忘れると、突き合わせ（smoke.sh）が落ちる。
        """
        page = next(case for case in self.shell["cases"] if case["name"] == "index_root")
        page_sha = page["steps"][0]["response"]["body_sha256"]
        elsewhere = set()
        for case in self.shell["cases"]:
            for step in case["steps"]:
                path = step["request"]["target"].split("?", 1)[0]
                if step["response"]["body_sha256"] == page_sha and path not in ("/", "/index.html"):
                    elsewhere.add(case["name"])
                    self.assertEqual(case.get("nginx", {}).get("status"), 404, case["name"])
        self.assertGreaterEqual(len(elsewhere), 6, sorted(elsewhere))
        for name in ("index_root", "index_html", "index_with_query"):
            case = next(case for case in self.shell["cases"] if case["name"] == name)
            self.assertNotIn("nginx", case, name)
        # 置き場の外を指す URL（/static/%2e%2e/app.py）は、nginx が .. を畳んで /app.py として見る。これも無い URL
        # （以前は、受け皿に当たって画面を返していた。Python は JSON の 404）。
        outside = next(case for case in self.static["cases"] if case["name"] == "dot_segments_out_of_the_directory")
        self.assertEqual(outside["nginx"]["status"], 404)
        self.assertNotIn("受け皿", json.dumps([case.get("nginx") for case in self.static["cases"]], ensure_ascii=False))

    def test_gzip_types_and_vary_exclusions_agree(self):
        """圧縮する型に、焼き込むファイルの型と JSON・text が全部入り、Vary を付けない型が入っていないこと。

        どちらも starlette の GZipMiddleware の決まり（圧縮しない型には Vary も付けない）の写しで、Vary を付けない
        型は sycs.conf.template の map に、圧縮する型は sycs-web-gzip.conf に、別々に書いてある。片方だけを変えると、
        圧縮しないのに Vary を付ける（か、圧縮するのに Vary が無い）答えになる。
        型の名前は static_types.py と同じく Python の mimetypes に聞く（nginx の型の表と同じ）。
        text/html は nginx がいつも圧縮するので、書かない（書くと nginx が警告を出す）。
        """
        found = re.search(r"^gzip_types (.*);$", GZIP_CONF.read_text(encoding="utf-8"), re.MULTILINE)
        assert found is not None
        listed = set(found.group(1).split())
        exact, prefixes = _excluded_types(self.template)

        def excluded(kind: str) -> bool:
            """Vary を付けない（圧縮しない）型か。"""
            return kind in exact or kind.split("/", 1)[0] in prefixes

        static_types = _load(NGINX / "static_types.py", "nginx_static_types")
        extensions = static_types.extensions([STATIC])
        served = {mimetypes.guess_type("x." + ext)[0] or static_types.UNKNOWN_TYPE for ext in extensions}
        needed = served | {"application/json", "text/plain", "application/javascript", "application/manifest+json"}
        missing = sorted(kind for kind in needed - {"text/html"} if not excluded(kind) and kind not in listed)
        self.assertEqual(sorted(kind for kind in listed if excluded(kind)), [])
        self.assertNotIn("text/html", listed)
        self.assertEqual(missing, [])

    def test_every_included_file_is_copied_into_the_image(self):
        """テンプレートと include の中で読む /etc/nginx/sycs-web-*.conf を、Dockerfile が全部焼き込むこと。"""
        texts = [self.template] + [path.read_text(encoding="utf-8") for path in NGINX.glob("sycs-web-*.conf")]
        included = set()
        for text in texts:
            included.update(re.findall(r"include /etc/nginx/(sycs-web-[a-z-]+\.conf);", text))
        self.assertTrue(included)
        dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        for name in sorted(included):
            self.assertIn(f"docker/nginx/{name}", dockerfile)
            self.assertTrue((NGINX / name).is_file(), name)


# ======================================================================
# webapp/static/app.js（画面のスクリプト）の、API の取りに行き方
# ======================================================================
class WebAppScriptTests(unittest.TestCase):
    """画面のスクリプトが、API をどこへ取りに行き、答えをどう読むかの決めごと。

    ブラウザは CI で回していないので、スクリプトを文字のまま読んで確かめる（動きそのものは確かめられない）。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """スクリプトを読む。"""
        cls.script = APP_JS.read_text(encoding="utf-8")

    def test_the_app_base_comes_from_the_script_url(self):
        """アプリの置き場（API の場所）を、開いているページの URL からではなく、スクリプト自身の URL から決めること。

        以前は、開いているページの URL を置き場と見なしていた。/index.html や無い URL で開くと、API を
        /index.html/api/… へ取りに行き、返ってきた画面の HTML を JSON として読んで、誤りの文
        （Unexpected token '<', "<!doctype "... is not valid JSON）を画面に出していた。
        """
        self.assertIn('const APP_SCRIPT_URL = document.currentScript ? document.currentScript.src : "";\n', self.script)
        base = 'const APP_BASE = APP_SCRIPT_URL ? new URL("../", APP_SCRIPT_URL) : new URL("./", document.baseURI);\n'
        self.assertIn(base, self.script)
        self.assertNotIn("location.pathname", self.script)
        self.assertNotIn("CURRENT_URL", self.script)

    def test_every_request_goes_through_the_app_base(self):
        """API は全部 appUrl() を通して取りに行くこと（ページからの相対や、決め打ちの道すじで取りに行かない）。"""
        targets = re.findall(r"\bfetch\(([^,)]*)", self.script)
        self.assertGreaterEqual(len(targets), 7)
        for target in targets:
            self.assertIn("appUrl(", target, target)

    def test_api_answers_are_read_through_read_json(self):
        """API の答えは readJson() で読むこと（JSON でない答えのとき、ブラウザの誤りの文をそのまま画面に出さない）。

        誤りの文は、そのまま画面に出る（showAppAlert(err.message) など）。途中の機器が HTML の誤りのページを返すと、
        response.json() は「Unexpected token '<' …」で失敗する。response.json() を直に呼んでよいのは、readJson の
        中と、誤りの答えの本文を読む所（try の中。読めなければ、決めてある文に倒す）だけ。
        """
        helper = (
            "async function readJson(response, failureMessage) {\n"
            "  try {\n"
            "    return await response.json();\n"
            "  } catch (error) {\n"
            "    console.error(error);\n"
            "    throw new Error(failureMessage);\n"
            "  }\n"
            "}\n"
        )
        self.assertEqual(self.script.count(helper), 1)
        rest = self.script.replace(helper, "")
        direct = [found.start() for found in re.finditer(r"await response\.json\(\)", rest)]
        self.assertEqual(len(direct), 2)
        for position in direct:
            before = rest[:position]
            self.assertGreater(before.rfind("try {"), before.rfind("} catch"), "try の中でない response.json()")
        self.assertEqual(len(re.findall(r'await readJson\(response, "[^"]+"\)', self.script)), 5)


# ======================================================================
# docker/nginx/web_golden.py（nginx の答えと基準の突き合わせ）
# ======================================================================
def _expected(body: bytes = b"hello") -> dict:
    """基準の答え 1 つ（web_shell の 1 つと同じ形）。"""
    return {
        "status": 200,
        "headers": [
            ["cache-control", "no-store"],
            ["content-length", str(len(body))],
            ["content-type", "text/plain; charset=utf-8"],
            ["etag", "<mtime>"],
            ["vary", "Accept-Encoding"],
        ],
        "body_length": len(body),
        "body_sha256": hashlib.sha256(body).hexdigest(),
    }


class WebChartLayoutTests(unittest.TestCase):
    """貴金属サイトのグラフが、入れ物の幅に合わせて縮めること（ブラウザ無しで確かめられる分）。

    グラフ（Lightweight Charts）は幅を px で持ち、入れ物の大きさの変化を見て付け直す。入れ物が「中身の幅より
    縮まない」作りだと、縮んだことがグラフに伝わらず、大きいままカードからはみ出す。2026-12-01 に本番で、拡大表示から
    戻したとき・窓を狭めたときに起きた（画面を Tailwind で作り直したとき、カードを並べる格子の列を決めていなかった）。
    動きそのものは、手元のブラウザで撮る道具の場面（web-chart-restored・web-window-narrowed）が測る。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """ページを読む。"""
        cls.page = (STATIC / "index.html").read_text(encoding="utf-8")

    def test_the_cards_sit_in_a_track_that_can_shrink(self):
        """グラフのカードを並べる格子に grid-cols-1 が付いていること（列が minmax(0, 1fr) になり、中身より縮む）。"""
        grid = re.search(r'<div class="([^"]*)">\s*<article class="[^"]*" data-metal="gold">', self.page)
        self.assertIsNotNone(grid, "金のカードを包む格子が見つからない")
        classes = grid.group(1).split()
        self.assertIn("grid", classes)
        self.assertIn("grid-cols-1", classes)

    def test_every_chart_block_can_shrink(self):
        """グラフの塊（拡大表示のときにダイアログへ移すもの）に min-w-0 が付いていること。

        ダイアログの中では、塊は横に並べる入れ物の中に置かれる。min-w-0 が無いと、拡大表示のまま窓を狭めても縮まない。
        """
        blocks = re.findall(r'<div class="([^"]*)" data-chart-block="(\w+)">', self.page)
        self.assertEqual(sorted(name for _, name in blocks), ["gold", "platinum", "silver"])
        for classes, name in blocks:
            with self.subTest(name):
                self.assertIn("min-w-0", classes.split())


NGINX_PAIRS = [
    ("cache-control", "no-store"),
    ("content-length", "5"),
    ("content-type", "text/plain; charset=utf-8"),
    ("vary", "Accept-Encoding"),
    ("date", "Mon, 30 Nov 2026 01:00:00 GMT"),
    ("server", "nginx"),
    ("etag", '"6766f0a2-5"'),
    ("last-modified", "Mon, 30 Nov 2026 00:00:00 GMT"),
]


class WebGoldenCompareTests(unittest.TestCase):
    """突き合わせの道具が、食い違いを見落とさず、決めた違い（ETag など）だけを見逃すこと。

    道具が甘いと、smoke.sh は nginx の答えが基準と違っても通り、「基準と同じ」と言えなくなる。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """道具を読み込む。"""
        cls.golden = _load(NGINX / "web_golden.py", "nginx_web_golden")

    def _compare(self, pairs: list, body: bytes = b"hello", status: int = 200, override: dict | None = None) -> list:
        """基準の答え（_expected）と、作った nginx の答えを比べる。"""
        return self.golden.compare(_expected(), (status, pairs, body), override or {})

    def test_the_same_answer_passes(self):
        """同じ答えなら食い違いが無いこと（日付・サーバー名・ETag・Last-Modified の違いは見ない）。"""
        self.assertEqual(self._compare(NGINX_PAIRS), [])

    def test_a_different_status_is_reported(self):
        """状態の違いを捕まえること。"""
        self.assertEqual(len(self._compare(NGINX_PAIRS, status=404)), 1)

    def test_a_different_or_missing_header_is_reported(self):
        """見出しの値の違いと、無い見出しを捕まえること。"""
        changed = [(name, "public" if name == "cache-control" else value) for name, value in NGINX_PAIRS]
        missing = [(name, value) for name, value in NGINX_PAIRS if name != "vary"]
        self.assertEqual(len(self._compare(changed)), 1)
        self.assertEqual(len(self._compare(missing)), 1)

    def test_an_unexpected_header_is_reported(self):
        """基準に無い見出しと、同じ見出しが 2 つあるのを捕まえること（決めた NGINX_EXTRA のほか）。"""
        self.assertEqual(len(self._compare([*NGINX_PAIRS, ("x-extra", "1")])), 1)
        self.assertEqual(len(self._compare([*NGINX_PAIRS, ("vary", "Accept-Encoding")])), 1)

    def test_a_different_body_is_reported(self):
        """本文の違いを捕まえること。"""
        self.assertEqual(len(self._compare(NGINX_PAIRS, body=b"hellO")), 1)

    def test_the_body_mark_is_only_a_note(self):
        """答えの印（body_of。tools/web_goldens.py が付ける本文の出どころ）は比べるものでなく、読んでも落ちないこと。"""
        expected = {**_expected(), "body_of": "static/styles.css"}
        self.assertEqual(self.golden.compare(expected, (200, NGINX_PAIRS, b"hello"), {}), [])
        self.assertEqual(len(self.golden.compare(expected, (200, NGINX_PAIRS, b"hellO"), {})), 1)

    def test_a_gzip_answer_is_decoded_before_comparing(self):
        """nginx が圧縮した本文は戻してから比べ、圧縮した答えの Accept-Ranges の有無は見ないこと。"""
        expected = _expected()
        expected["headers"] = [
            ["accept-ranges", "bytes"],
            ["content-encoding", "gzip"],
            ["content-type", "text/plain; charset=utf-8"],
            ["vary", "Accept-Encoding"],
        ]
        pairs = [
            ("content-encoding", "gzip"),
            ("content-type", "text/plain; charset=utf-8"),
            ("vary", "Accept-Encoding"),
            ("transfer-encoding", "chunked"),
        ]
        self.assertEqual(self.golden.compare(expected, (200, pairs, gzip.compress(b"hello")), {}), [])
        self.assertEqual(len(self.golden.compare(expected, (200, pairs, b"not gzip"), {})), 2)

    def test_overrides_limit_what_is_compared(self):
        """例の "nginx" の status は状態だけを、ignore_headers は書いた見出しを除いて比べること。"""
        only_status = {"status": 404, "why": "x"}
        self.assertEqual(self._compare([], body=b"", status=404, override=only_status), [])
        self.assertEqual(len(self._compare([], body=b"", status=200, override=only_status)), 1)
        missing = [(name, value) for name, value in NGINX_PAIRS if name != "vary"]
        self.assertEqual(self._compare(missing, override={"ignore_headers": ["vary"], "why": "x"}), [])

    def test_a_document_for_other_hosts_is_refused(self):
        """基準を作ったときの許すホストと、nginx に渡した並びが違えば止まること。"""
        document = {"env": {"ALLOWED_HOSTS": "testserver"}, "base_url": "http://testserver", "cases": [{}]}
        with self.assertRaises(SystemExit):
            self.golden.check_document("http://127.0.0.1:9", "localhost", document, "x")

    def test_an_unreachable_nginx_is_a_failure(self):
        """nginx に尋ねられなかった要求は、食い違いとして数えること（黙って飛ばさない）。"""
        step = {"request": {"method": "GET", "target": "/", "headers": []}, "response": _expected()}
        document = {
            "env": {"ALLOWED_HOSTS": "x"},
            "base_url": "http://testserver",
            "cases": [{"name": "one", "nginx": {"status": 200, "why": "例"}, "steps": [step]}],
        }
        checked, failures, notes = self.golden.check_document("http://127.0.0.1:9", "x", document, "t")
        self.assertEqual(checked, 0)
        self.assertEqual(len(failures), 1)
        self.assertEqual(notes, ["t one: 例"])

    def test_main_needs_arguments_and_the_documents(self):
        """引数が足りなければ 2 で終わり、基準のファイルが無ければ止まること（黙って 0 件で通らない）。"""
        self.assertEqual(self.golden.main(["http://127.0.0.1:9"]), 2)
        with self.assertRaises(SystemExit):
            self.golden.main(["http://127.0.0.1:9", "x", str(FIXTURES / "no-such" / "expected.json")])


# ======================================================================
# tools/web_goldens.py（基準のうち、静的ファイルの中身で決まる値の作り直し）
# ======================================================================
# 印の付かない 200 の答え（静的ファイルでないもの。FastAPI が出していた /docs・/redoc・/openapi.json）。
NOT_FILE_ANSWERS = {"api_documents_are_not_served"}
# 使い捨ての木の webapp/static に、BASE_FILES のほかに置くもの。2 つのアイコンは同じ中身（印は URL で決まる）。
# アイコンには CR のバイトがある（文字のファイルでなければ、CR があってよい）。
TOOL_EXTRA_FILES = {
    "icons/a.png": b"\x89PNG\r\n\x1a\n" + bytes(range(32)),
    "icons/b.png": b"\x89PNG\r\n\x1a\n" + bytes(range(32)),
    "manifest.webmanifest": b'{\n  "name": "x"\n}\n',
}
CSS_TYPE = ["content-type", "text/css; charset=utf-8"]
# 使い捨ての木の基準で、印が付くはずのもの（例の名前 → 印）。ほかの例（404・/docs）には付かない。
TOOL_MARKS = {
    "get": "static/styles.css",
    "gzip": "static/styles.css",
    "head": "static/styles.css",
    "range": "static/styles.css",
    "icon": "static/icons/b.png",
    "page": "shell/index.html",
    "elsewhere": "shell/index.html",
    "worker": "shell/sw.js",
    "manifest_range": "static/manifest.webmanifest",
}


def _response(status: int, body: bytes, headers: list, keep: bool = False, parsed: object = None) -> dict:
    """基準の答え 1 つ（keep なら、基準を作った道具が小さい答えに入れていた本文そのもの〔body〕も持つ）。"""
    response: dict = {"status": status, "headers": headers}
    if keep:
        response["body"] = body.decode("utf-8")
    response["json"] = parsed
    response["body_length"] = len(body)
    response["body_sha256"] = hashlib.sha256(body).hexdigest()
    return response


def _case(name: str, method: str, target: str, response: dict) -> dict:
    """基準の例 1 つ（要求 1 つ）。"""
    request = {"method": method, "target": target, "client": "198.51.100.7", "headers": [["user-agent", "test"]]}
    return {"name": name, "service": {}, "steps": [{"request": request, "calls": [], "response": response}]}


def _sized(body: bytes, *headers: list) -> list:
    """content-length と、ほかの見出し。"""
    return [["content-length", str(len(body))], *headers]


def _tool_documents(files: dict[str, bytes], index: bytes, worker: bytes) -> tuple[dict, dict]:
    """使い捨ての木の基準（static_files, web_shell）。答えの形を全部 1 つずつ持つ。"""
    styles, icon, manifest = files["styles.css"], files["icons/b.png"], files["manifest.webmanifest"]
    missing, docs = b'{"detail":"Not Found"}', b"<html>docs</html>"
    ranged = _response(206, styles[2:12], _sized(styles[2:12], ["content-range", f"bytes 2-11/{len(styles)}"]), True)
    static = [
        _case("get", "GET", "/static/styles.css?v=abc", _response(200, styles, _sized(styles, CSS_TYPE))),
        _case("gzip", "GET", "/static/styles.css", _response(200, styles, [["content-encoding", "gzip"], CSS_TYPE])),
        _case("head", "HEAD", "/static//styles.css", _response(200, b"", _sized(styles, CSS_TYPE), keep=True)),
        _case("range", "GET", "/static/styles.css", ranged),
        _case("icon", "GET", "/static/icons/%62.png", _response(200, icon, _sized(icon))),
        _case("missing", "GET", "/static/x.css", _response(404, missing, _sized(missing), True, json.loads(missing))),
    ]
    part = _response(206, manifest[:4], _sized(manifest[:4], ["content-range", f"bytes 0-3/{len(manifest)}"]), True)
    shell = [
        _case("page", "GET", "/", _response(200, index, _sized(index))),
        _case("elsewhere", "GET", "/settings", _response(200, index, _sized(index))),
        _case("worker", "GET", "/%73w.js", _response(200, worker, _sized(worker))),
        _case("docs", "GET", "/docs", _response(200, docs, _sized(docs), True)),
        _case("manifest_range", "GET", "/manifest.webmanifest", part),
    ]
    head = {"generated_by": "test", "base_url": "http://testserver", "env": {"ALLOWED_HOSTS": "testserver"}}
    return {**head, "cases": static}, {**head, "cases": shell}


def _dump(document: dict) -> bytes:
    """基準の書き方（インデント 1・ensure_ascii なし・末尾の改行 1 つ）。"""
    return (json.dumps(document, ensure_ascii=False, indent=1) + "\n").encode("utf-8")


class WebGoldensToolTests(unittest.TestCase):
    """基準の、静的ファイルの中身で決まる値が今の webapp/static と合っていることと、作り直す道具の決まり。

    styles.css は Tailwind のビルドの出力で、class を 1 つ変えるたびに styles.css と、版を入れた index.html・sw.js が
    変わる。CI の Format が CSS を作り直したあとに道具を回し、Autofix が積む。道具が誤ると、smoke.sh の突き合わせが
    落ちるか（値が違う）、黙って違う値で通る（見るべき答えに印が無い）。道具は使い捨ての木で回す（本物の基準を
    書き換えるのは、本物の基準と webapp/static が合っているかを --check で見るときだけで、そのときも書き換えない）。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """道具を読み込む。"""
        cls.tool = _load(WEB_GOLDENS, "web_goldens")

    def setUp(self) -> None:
        """使い捨ての置き場を作る。"""
        self.tmp = tempfile.TemporaryDirectory(prefix="web-goldens-test-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)

    def _run(self, root: Path, *args: str) -> tuple[int, str]:
        """道具を回し、（終わりの番号, 出したもの）を返す。"""
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = self.tool.main(["--root", str(root), *args])
        return code, out.getvalue()

    def _tree(self, name: str, annotate: bool = True) -> Path:
        """使い捨ての木（webapp/static と、それに合った 2 つの基準）。annotate なら印も付けておく。"""
        root = self.base / name
        self._put(root, {**BASE_FILES, **TOOL_EXTRA_FILES})
        index, worker = _python_render(root / "webapp" / "static")
        static, shell = _tool_documents({**BASE_FILES, **TOOL_EXTRA_FILES}, index, worker)
        for document, fixture in ((static, "static_files"), (shell, "web_shell")):
            path = root / "rust" / "apps" / "web" / "tests" / "fixtures" / fixture / "expected.json"
            path.parent.mkdir(parents=True)
            path.write_bytes(_dump(document))
        if annotate:
            code, out = self._run(root, "--annotate")
            self.assertEqual(code, 0, out)
        return root

    @staticmethod
    def _put(root: Path, files: dict[str, bytes]) -> None:
        """webapp/static にファイルを置く（バイトのまま）。"""
        for name, content in files.items():
            path = root / "webapp" / "static" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)

    @staticmethod
    def _goldens(root: Path) -> dict[str, bytes]:
        """2 つの基準のバイト。"""
        return {
            name: (root / "rust" / "apps" / "web" / "tests" / "fixtures" / name / "expected.json").read_bytes()
            for name in ("static_files", "web_shell")
        }

    @classmethod
    def _answers(cls, root: Path) -> dict[str, dict]:
        """2 つの基準の答え（例の名前 → 1 回目の答え）。"""
        answers = {}
        for raw in cls._goldens(root).values():
            for case in json.loads(raw)["cases"]:
                answers[case["name"]] = case["steps"][0]["response"]
        return answers

    def test_the_goldens_match_the_static_files(self):
        """本物の基準が、今の webapp/static から作り直したものと同じこと（道具の --check と同じ判定）。

        落ちたら、webapp/static を直したのに基準を作り直していない。python tools/web_goldens.py で作り直す（CI の
        Format が作り直して、Autofix がブランチに積む）。
        """
        code, out = self._run(ROOT, "--check")
        self.assertEqual(code, 0, out)

    def test_format_regenerates_the_goldens_after_the_css(self):
        """CI の Format が、CSS を作り直したあとに基準を作り直し、新しくできたファイルも差分に入れること。

        順が逆だと、古い CSS の値が基準に残る（Autofix が積んだあとも、テストと突き合わせが落ちる）。新しいファイルを
        差分に入れないと、初めて作った CSS が Autofix で積まれない。
        """
        workflow = (ROOT / ".github" / "workflows" / "format.yml").read_text(encoding="utf-8")
        build, goldens = "\n          python tools/tailwind/build.py\n", "\n          python tools/web_goldens.py\n"
        self.assertEqual((workflow.count(build), workflow.count(goldens)), (1, 1))
        self.assertLess(workflow.index(build), workflow.index(goldens))
        self.assertLess(workflow.index(goldens), workflow.index("name: Fail if anything changed"))
        self.assertIn("xargs -0 -r git add --intent-to-add --\n", workflow)

    def test_every_file_answer_is_marked(self):
        """本物の基準の 200・206 の答えのうち、静的ファイルでないもの（/docs など）のほかに全部、印があること。

        印の無い答えは作り直されないので、そのファイルを直すと smoke.sh の突き合わせが落ちる。file: の例の印は、
        その名前のファイルを指すこと。
        """
        marked = 0
        for name in ("static_files", "web_shell"):
            for case in _golden(name)["cases"]:
                for step in case["steps"]:
                    mark = step["response"].get(self.tool.MARK)
                    marked += mark is not None
                    if case["name"].startswith("file:"):
                        self.assertEqual(mark, "static/" + case["name"][len("file:") :], case["name"])
                    if step["response"]["status"] in (200, 206):
                        self.assertEqual(mark is None, case["name"] in NOT_FILE_ANSWERS, case["name"])
        self.assertGreaterEqual(marked, 80)

    def test_the_shell_is_rendered_like_web_assets(self):
        """道具が版を入れた index.html・sw.js が、Python の書き換え（写し）とバイトまで同じこと。

        写しと web_assets.sh が同じことは WebAssetsScriptTests が確かめるので、3 つが同じになる。本物の
        webapp/static と、作った例の全部で。
        """
        for name, files in {"real": {n: (STATIC / n).read_bytes() for n in BASE_FILES}, **_synthetic_cases()}.items():
            with self.subTest(name):
                src = _write(self.base / f"render-{name}", files)
                rendered = self.tool.render_shell(files)
                self.assertEqual((rendered["shell/index.html"], rendered["shell/sw.js"]), _python_render(src))

    def test_marks_are_put_by_the_content(self):
        """--annotate が、今の値と中身の合うファイルに印を付け、値は変えないこと。

        同じ中身のファイルが 2 つあれば、要求の URL（% を戻したもの）が指すほう。HEAD は content-length で合わせる。
        200・206 でない答えと、合うファイルの無い答え（/docs）には付けない。
        """
        root = self._tree("annotate", annotate=False)
        before = self._answers(root)
        code, out = self._run(root, "--annotate")
        self.assertEqual(code, 0, out)
        after = self._answers(root)
        marks = {name: answer["body_of"] for name, answer in after.items() if "body_of" in answer}
        self.assertEqual(marks, TOOL_MARKS)
        self.assertEqual({name: {k: v for k, v in a.items() if k != "body_of"} for name, a in after.items()}, before)
        self.assertIn("docs の 1 回目", out)

    def test_values_follow_the_files(self):
        """CSS を変えると、その本文を返す答えの値が、答えの形ごとに作り直されること（ほかは変えない）。"""
        root = self._tree("follow")
        styles = b"body { color: blue; margin: 0; }\n"
        self._put(root, {"styles.css": styles})
        index, worker = _python_render(root / "webapp" / "static")
        before = self._answers(root)
        code, out = self._run(root)
        self.assertEqual(code, 0, out)
        got = self._answers(root)
        for name, body in (("get", styles), ("page", index), ("elsewhere", index), ("worker", worker)):
            with self.subTest(name):
                headers = _sized(body, *before[name]["headers"][1:])
                self.assertEqual(got[name], {**_response(200, body, headers), "body_of": TOOL_MARKS[name]})
        self.assertEqual(got["gzip"]["headers"], before["gzip"]["headers"])
        self.assertEqual((got["gzip"]["body_length"], got["gzip"]["body_sha256"]), (len(styles), _sha(styles)))
        self.assertEqual(got["head"], {**before["head"], "headers": _sized(styles, CSS_TYPE)})
        part = styles[2:12]
        self.assertEqual(got["range"]["headers"], _sized(part, ["content-range", f"bytes 2-11/{len(styles)}"]))
        self.assertEqual((got["range"]["body"], got["range"]["body_sha256"]), (part.decode(), _sha(part)))
        for name in ("icon", "missing", "docs", "manifest_range"):
            self.assertEqual(got[name], before[name], name)
        self.assertEqual(self._run(root, "--check")[0], 0)

    def test_check_reports_without_writing(self):
        """--check は、作り直すと違う所を出して 1 で終わり、基準を書き換えないこと。"""
        root = self._tree("check")
        self._put(root, {"styles.css": b"p { margin: 0; }\n"})
        before = self._goldens(root)
        code, out = self._run(root, "--check")
        self.assertEqual(code, 1, out)
        self.assertIn("get の 1 回目", out)
        self.assertEqual(self._goldens(root), before)

    def test_a_marked_file_that_is_gone_stops_everything(self):
        """印が指すファイルが無ければ、例の名前を出して 1 で終わり、ほかの値も書き換えないこと（黙って飛ばさない）。"""
        root = self._tree("gone")
        self._put(root, {"styles.css": b"p { margin: 0; }\n"})
        (root / "webapp" / "static" / "icons" / "b.png").unlink()
        before = self._goldens(root)
        code, out = self._run(root)
        self.assertEqual(code, 1, out)
        self.assertIn("icon の 1 回目", out)
        self.assertIn("static/icons/b.png", out)
        self.assertEqual(self._goldens(root), before)

    def test_unsafe_inputs_are_refused(self):
        """作ると違う値になりうる形では、1 で終わって何も書き換えないこと。

        書き方の違う基準（書き戻すと整形が変わる）・文字のファイルの CR（手元の Windows の CRLF）・印の無い基準
        （黙って 0 件で通らない）・Range の範囲が収まらないほど短くなった本文・content-length のある gzip の答え。
        """
        for name in ("format", "crlf", "no_marks", "short", "gzip_length"):
            with self.subTest(name):
                root = self._tree(name, annotate=name != "no_marks")
                self._break(root, name)
                before = self._goldens(root)
                code, out = self._run(root)
                self.assertEqual(code, 1, out)
                self.assertEqual(self._goldens(root), before)

    def _break(self, root: Path, how: str) -> None:
        """test_unsafe_inputs_are_refused の壊し方。"""
        golden = root / "rust" / "apps" / "web" / "tests" / "fixtures" / "static_files" / "expected.json"
        document = json.loads(golden.read_bytes())
        if how == "format":
            golden.write_text(json.dumps(document, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
        elif how == "crlf":
            self._put(root, {"styles.css": b"body {\r\n  color: red;\r\n}\r\n"})
        elif how == "short":
            self._put(root, {"styles.css": b"p{}\n"})
        elif how == "gzip_length":
            gzipped = next(case for case in document["cases"] if case["name"] == "gzip")
            gzipped["steps"][0]["response"]["headers"].append(["content-length", "9"])
            golden.write_bytes(_dump(document))


def _sha(body: bytes) -> str:
    """本文の sha256。"""
    return hashlib.sha256(body).hexdigest()


# ======================================================================
# 基準の例の文書と基準（static_files・web_shell）
# ======================================================================
class NginxFixtureCasesTests(unittest.TestCase):
    """基準の例の文書（cases.json）と基準（expected.json）の形。

    どちらも固定したもの（Python から作り直す道具は消した）。基準のうち、静的ファイルの中身で決まる値だけは
    tools/web_goldens.py が作り直す（下の WebGoldensToolTests）。
    """

    @classmethod
    def setUpClass(cls) -> None:
        """例の文書と基準を読む。"""
        cls.documents = {
            name: json.loads((FIXTURES / name / "cases.json").read_text(encoding="utf-8"))
            for name in ("static_files", "web_shell")
        }
        cls.goldens = {name: _golden(name) for name in ("static_files", "web_shell")}

    def test_requests_are_complete(self):
        """要求ごとに method と target（/ から始まる）があり、expect_status は整数、見出しは文字であること。"""
        for name, document in self.documents.items():
            for case in document["cases"]:
                self.assertTrue(case["requests"], case["name"])
                for request in case["requests"]:
                    with self.subTest(document=name, case=case["name"]):
                        self.assertIn(request["method"], {"GET", "HEAD", "POST", "PUT"})
                        self.assertTrue(request["target"].startswith("/"))
                        self.assertIsInstance(request.get("expect_status", 0), int)
                        for key, value in (request.get("headers") or {}).items():
                            self.assertEqual(key, key.lower())
                            self.assertIsInstance(value, str)

    def test_names_are_unique_and_leave_room_for_generated_cases(self):
        """例の名前が重ならず、基準を作った道具が足した例の頭（file:・gzip:）を使っていないこと。"""
        for name, document in self.documents.items():
            names = [case["name"] for case in document["cases"]]
            self.assertEqual(len(names), len(set(names)), name)
            self.assertEqual([n for n in names if n.startswith(("file:", "gzip:"))], [], name)

    def test_overrides_say_why(self):
        """nginx をわざと Python と違えた例には、理由と、比べ方（status か ignore_headers）があること。

        web_golden.py は、基準の例の "nginx" を読む。書き間違えたままだと、黙って全部比べる（か、比べなさすぎる）。
        鍵は why・status・ignore_headers だけ、status は整数、ignore_headers は小文字の見出しの名前の並び。
        """
        for name, document in self.goldens.items():
            overrides = [case for case in document["cases"] if "nginx" in case]
            self.assertTrue(overrides, name)
            for case in overrides:
                override = case["nginx"]
                with self.subTest(document=name, case=case["name"]):
                    self.assertTrue(str(override.get("why", "")).strip())
                    self.assertEqual(sorted(set(override) - {"why", "status", "ignore_headers"}), [])
                    self.assertTrue({"status", "ignore_headers"} & set(override))
                    self.assertIsInstance(override.get("status", 0), int)
                    for header in override.get("ignore_headers", []):
                        self.assertEqual(header, header.lower())

    def test_every_static_file_has_a_golden_case(self):
        """基準（static_files）が、webapp/static の全部のファイルと、全部の拡張子の gzip の例を持つこと。

        基準を作った道具（消した）が、置き場のファイルから足していた例。webapp/static のファイルを足したり
        消したりしたら、基準の例も手で揃える（揃えないと、足したファイルを nginx が正しく返すかを、誰も確かめなく
        なる）。足すときは、同じ拡張子の file: の例を写して名前・target・印（body_of）を変え、値は
        tools/web_goldens.py に入れさせる（見出しは型・置き場・版の有無で決まり、同じ拡張子なら同じ）。

        2026-12-01: Bootstrap（vendor/bootstrap/ の 2 つ）を消したので、その 2 つの例も消した。確かめていたこと
        （置き場の下の深い道すじの CSS と JS を、型・大きさ・Cache-Control・Vary のとおりに返す）は、残るファイルの
        例が同じ形で確かめている（vendor/bootstrap-icons/font/bootstrap-icons.min.css と
        vendor/lightweight-charts/…js）。対応していないブラウザに案内を出す browser-check.js を足したので、その例を
        足した（app.js の例を写したもの）。
        """
        names = [case["name"] for case in self.goldens["static_files"]["cases"]]
        files = sorted(path.relative_to(STATIC).as_posix() for path in STATIC.rglob("*") if path.is_file())
        self.assertEqual(sorted(name[len("file:") :] for name in names if name.startswith("file:")), files)
        suffixes = {Path(name).suffix.lower() for name in files}
        self.assertEqual({name[len("gzip:") :] for name in names if name.startswith("gzip:")}, suffixes)

    def test_every_reserved_prefix_is_asked(self):
        """web_shell が、予約の先頭を全部尋ねること（api は上流へ回すので除く）。予約の先頭は nginx の設定から読む。"""
        reserved = _reserved_names(TEMPLATE.read_text(encoding="utf-8"))
        asked = set()
        for case in self.documents["web_shell"]["cases"]:
            for request in case["requests"]:
                asked.add(request["target"].split("?", 1)[0].split("/")[1])
        self.assertEqual(sorted(reserved - {"api"} - asked), [])


if __name__ == "__main__":
    unittest.main()
