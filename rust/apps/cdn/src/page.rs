//! 断るときの文面とページ。Python の `services/djaudio_cdn.py`（文面・`render_link_error_page`・`wants_json`）と、
//! 管理画面の `webapp_admin/app.py`（`_http_exception_response` のコードごとの文・`_error_response` の振り分け）。
//!
//! ページの見た目は、管理画面と同じ CSS（Tailwind CSS と daisyUI）の class だけで付ける。インラインの `<style>` は
//! CSP（`style-src 'self'`）に止められて、本番では飾りなしの素の文字で出ていた。
//!
//! CSS と、対応していないブラウザ向けの案内のスクリプトは、**`/dlaudio/static/` の下から読む**
//! （`/dlaudio/static/app.css`・`/dlaudio/static/browser-check.js`。nginx が、管理画面の `/static/css/app.css`・
//! `/static/js/browser-check.js` と同じファイルを返す。`docker/nginx/sycs.conf.template`）。配信のリンクを外へ
//! 出しているホストには `/dlaudio/` の下しか通していないことがあり、そこでは管理画面の `/static/` が届かない。
//! CSS が届かなくても、文は読める。
//!
//! 題・見出し・文は Python の f-string と 1 文字も違わないこと。ページの形（class と読み込むもの）は画面の作り直しで
//! 変え、そのあと管理画面のエラーのページ（500 のページ）と同じ形にそろえた（本人の指示 2026-12-01。エラーのページは、
//! どこが返すものも 1 つの形にする）。基準（`tests/fixtures/dlaudio/expected.json`）の本文も、同じ形に直してある。

use crate::python::html_escape;

/// 印やギルドの形が違う（404）。
pub const LINK_INVALID: &str =
    "リンクが正しくありません。Discordに投稿されたリンクをそのまま開いてください。";
/// 情報が無い・期限切れ・本体が無い（410）。
pub const LINK_EXPIRED: &str = "このリンクの有効期限が切れました。Discordでもう一度URLを投稿して、新しいリンクを取得してください。";
/// 別のサーバー向けのリンク（403）。
pub const LINK_WRONG_GUILD: &str = "このリンクは別のサーバー向けに発行されたものです。";
/// 拾えなかった例外（500。管理画面の `_unhandled_request_response` と `_exception_group_response`）。
pub const SERVER_ERROR: &str = "サーバーエラーが発生しました。";
/// ファイルの置き場（受け渡しの DB）に届かない（503。リンクが正しいか・期限内かを確かめられない）。
pub const LINK_UNAVAILABLE: &str =
    "いまファイルの置き場に届きません。しばらくしてから、もう一度このリンクを開いてください。";

/// 配信のエラーのページの見出し。Python の `_LINK_ERROR_TITLES`（無いコードは「エラーが発生しました」）。
pub fn link_error_title(status: u16) -> &'static str {
    match status {
        400 => "リクエストが正しくありません",
        403 => "アクセスできません",
        404 => "リンクが見つかりません",
        405 => "この URL では受け付けていない操作です",
        410 => "リンクの有効期限切れ",
        416 => "要求された範囲を返せません",
        429 => "アクセスが集中しています",
        500 => "処理に失敗しました",
        503 => "いまは開けません",
        _ => "エラーが発生しました",
    }
}

/// 管理画面の、コードごとの日本語の文。`_http_exception_response` の `msgs`（無いコードは「エラーが発生しました。」）。
pub fn admin_message(status: u16) -> &'static str {
    match status {
        400 => "不正なリクエストです。",
        403 => "アクセス権限がありません。",
        404 => "ページが見つかりません。",
        405 => "このURLでは受け付けていない操作です。",
        409 => "この内容では処理できません。",
        410 => "リンクの有効期限が切れています。",
        416 => "要求された範囲を返せません。",
        429 => "リクエストが多すぎます。",
        500 => "サーバーエラーが発生しました。",
        503 => "一時的に利用できません。",
        _ => "エラーが発生しました。",
    }
}

/// そのコードの英語の既定の文（Python の `HTTPStatus(code).phrase`）。Starlette は理由を渡さずに断るとこれを入れ、
/// 管理画面はそれを「理由ではない」として落とす。
pub fn default_reason_phrase(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        416 => "Requested Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "",
    }
}

/// エラーを JSON で返すべき相手か。Python の `wants_json`（`Accept` に application/json があり、text/html が無い）。
///
/// ブラウザの遷移は text/html を求め、fetch する側は application/json を指定する。大文字小文字はそのまま比べる。
pub fn wants_json(accept: &str) -> bool {
    accept.contains("application/json") && !accept.contains("text/html")
}

const PAGE_HEAD: &str = "<!doctype html>
<html lang=\"ja\">
<head>
<meta charset=\"utf-8\">
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">
<title>";

/// 題のあとから番号の前まで。
///
/// **形は、管理画面のエラーのページ（`webapp_admin/templates/error.html`。500 のページ）の写し**: 中央のカードに、
/// 大きな番号・見出し・文を縦に並べる（エラーのページは、どこが返すものも同じ形にする。docs/DESIGN_SYSTEM.ja.md の
/// 「エラーのページ」。class の並びが 500 のページと同じであることは tests/test_error_pages.py が見る）。
/// ボタンは置かない（Discord のリンクから開いた人には、戻る先も、管理画面も無い）。
///
/// class は `webapp_admin/tailwind.css` がこのファイルから拾う（完全な名前で書く）。
const PAGE_CARD: &str = r#" - DJAudio-DL</title>
<link rel="stylesheet" href="/dlaudio/static/app.css">
<script src="/dlaudio/static/browser-check.js"></script>
</head>
<body class="bg-base-200 text-base-content antialiased">
<main class="flex min-h-dvh items-center justify-center px-4 py-10">
  <section class="card w-full max-w-md bg-base-100 px-6 py-10 text-center shadow-sm sm:px-10">
    <p class="text-6xl font-medium tracking-tight text-primary tabular-nums">"#;

/// 番号のあとから見出しの前まで。
const PAGE_TITLE: &str = r#"</p>
    <h1 class="mt-4 text-2xl font-normal tracking-tight">"#;

/// 見出しのあとから文の前まで。
const PAGE_MESSAGE: &str = r#"</h1>
    <p class="mt-3 text-sm/6 text-base-content/70">"#;

/// 文のあと。
const PAGE_TAIL: &str = "</p>\n  </section>\n</main>\n</body>\n</html>";

/// 配信のリンクをブラウザで開いた人に見せる案内のページ。Python の `render_link_error_page`。
///
/// `detail` が空なら「この操作を完了できませんでした。」にする（白紙を返さない）。見出しと文は HTML として逃がす。
pub fn render_link_error_page(status: u16, detail: &str) -> String {
    let title = html_escape(link_error_title(status));
    let message = html_escape(if detail.is_empty() {
        "この操作を完了できませんでした。"
    } else {
        detail
    });
    let mut page = String::with_capacity(PAGE_HEAD.len() + PAGE_CARD.len() + 768);
    page.push_str(PAGE_HEAD);
    page.push_str(&title);
    page.push_str(PAGE_CARD);
    page.push_str(&status.to_string());
    page.push_str(PAGE_TITLE);
    page.push_str(&title);
    page.push_str(PAGE_MESSAGE);
    page.push_str(&message);
    page.push_str(PAGE_TAIL);
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 番号・見出し・文が、この順に 1 つずつ入ること。読み込むのは管理画面と同じ CSS とブラウザの確かめの
    /// スクリプトの 1 本ずつだけで、CSP に止められるインラインのスタイルも、管理画面へのリンクも無いこと。
    #[test]
    fn the_page_reads_only_the_shared_stylesheet() {
        let page = render_link_error_page(410, LINK_EXPIRED);
        assert!(page.starts_with("<!doctype html>\n<html lang=\"ja\">"));
        assert!(page.contains("<title>リンクの有効期限切れ - DJAudio-DL</title>"));
        let heading = format!("{PAGE_CARD}410{PAGE_TITLE}リンクの有効期限切れ{PAGE_MESSAGE}");
        assert!(page.contains(&heading));
        assert!(page.ends_with(PAGE_TAIL));
        for wanted in [
            r#"<link rel="stylesheet" href="/dlaudio/static/app.css">"#,
            r#"<script src="/dlaudio/static/browser-check.js"></script>"#,
        ] {
            assert_eq!(page.matches(wanted).count(), 1, "{wanted}");
        }
        assert_eq!(page.matches("<link").count(), 1);
        assert_eq!(page.matches("<script").count(), 1);
        for absent in ["<style", "style=", "/admin/"] {
            assert!(!page.contains(absent), "{absent}");
        }
    }

    /// 文は HTML として逃がし、空なら決まった文にすること。
    #[test]
    fn the_message_is_escaped_and_never_blank() {
        let page = render_link_error_page(404, "<script>alert(1)</script>");
        assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!page.contains("<script>"));
        let blank = render_link_error_page(418, "");
        let fallback = format!("{PAGE_MESSAGE}この操作を完了できませんでした。</p>");
        assert!(blank.contains(&fallback));
        assert!(blank.contains("エラーが発生しました</h1>"));
    }

    /// JSON を返すのは、application/json を求めて text/html を求めない相手だけであること。
    #[test]
    fn json_is_for_fetching_clients_only() {
        assert!(wants_json("application/json"));
        assert!(!wants_json("text/html, application/json"));
        assert!(!wants_json("*/*"));
        assert!(!wants_json("Application/JSON"));
        assert!(!wants_json(""));
    }
}
