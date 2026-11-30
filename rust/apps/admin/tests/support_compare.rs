//! 基準との比べ方（`support::without_styling` と `support::compare_reply`）そのもののテスト。
//!
//! 管理画面の HTML の答えは、class 属性・スタイルシートの `<link>`・`data-ui-extra` の行を除いてから基準と比べる
//! （画面を Tailwind CSS と daisyUI で作り直したため。理由は `without_styling` の説明）。除くものが多すぎると、
//! 基準と違う答えを「同じ」と言ってしまう。除くものと残すものの両方を、ここで決め打ちで確かめる。

mod support;

use serde_json::{Value, json};
use support::{compare_reply, without_styling};
use sycs_admin::app::Reply;

/// Python のころのページ（スタイルシートは 4 本）。
const PYTHON_PAGE: &str = concat!(
    "<!DOCTYPE html>\n",
    "<html lang=\"ja\">\n",
    "<head>\n",
    "  <meta charset=\"UTF-8\">\n",
    "  <title>ログイン - SYCS Voldemort</title>\n",
    "  <link rel=\"icon\" type=\"image/png\"  href=\"/static/favicon.png?v=admin\">\n",
    "  <link rel=\"stylesheet\" href=\"/static/css/tokens.css?v=admin\">\n",
    "  <link rel=\"stylesheet\" href=\"/static/css/base.css?v=admin\">\n",
    "  <link rel=\"stylesheet\" href=\"/static/css/components.css?v=admin\">\n",
    "  <link rel=\"stylesheet\" href=\"/static/css/page.css?v=admin\">\n",
    "</head>\n",
    "<body class=\"aero-page auth-page\">\n",
    "  <main class=\"login-card lens\" data-specular>\n",
    "    <h1 class=\"login-title\">SYCS Voldemort</h1>\n",
    "  </main>\n",
    "</body>\n",
    "</html>",
);

/// いまのページ（スタイルシートは 1 本、ブラウザの確かめの行が 1 つ、class は Tailwind と daisyUI のもの）。
const TAILWIND_PAGE: &str = concat!(
    "<!DOCTYPE html>\n",
    "<html lang=\"ja\">\n",
    "<head>\n",
    "  <meta charset=\"UTF-8\">\n",
    "  <title>ログイン - SYCS Voldemort</title>\n",
    "  <link rel=\"icon\" type=\"image/png\"  href=\"/static/favicon.png?v=admin\">\n",
    "  <link rel=\"stylesheet\" href=\"/static/css/app.css?v=admin\">\n",
    "  <script src=\"/static/js/browser-check.js?v=admin\" data-ui-extra></script>\n",
    "</head>\n",
    "<body class=\"min-h-screen bg-base-200\">\n",
    "  <main class=\"card bg-base-100 shadow-sm\" data-specular>\n",
    "    <h1>SYCS Voldemort</h1>\n",
    "  </main>\n",
    "</body>\n",
    "</html>",
);

/// 除いたあとの形（Python のころのページと、いまのページの、どちらもこれになる）。
const WITHOUT_STYLING: &str = concat!(
    "<!DOCTYPE html>\n",
    "<html lang=\"ja\">\n",
    "<head>\n",
    "  <meta charset=\"UTF-8\">\n",
    "  <title>ログイン - SYCS Voldemort</title>\n",
    "  <link rel=\"icon\" type=\"image/png\"  href=\"/static/favicon.png?v=admin\">\n",
    "</head>\n",
    "<body>\n",
    "  <main data-specular>\n",
    "    <h1>SYCS Voldemort</h1>\n",
    "  </main>\n",
    "</body>\n",
    "</html>",
);

/// Python のころのページと、class・スタイルシート・確かめの行だけが違ういまのページが、同じ形になること。
#[test]
fn the_python_page_and_the_tailwind_page_meet() {
    assert_eq!(without_styling(PYTHON_PAGE), WITHOUT_STYLING);
    assert_eq!(without_styling(TAILWIND_PAGE), WITHOUT_STYLING);
}

/// class が複数ある・1 つのタグに 2 つある・無い。どれも class だけを、前の空白 1 つごと除く。
#[test]
fn every_class_attribute_goes_with_one_space() {
    assert_eq!(
        without_styling("<div class=\"a b\" id=\"x\"><span class=\"c\">t</span></div>"),
        "<div id=\"x\"><span>t</span></div>"
    );
    assert_eq!(
        without_styling("<input class=\"a\" disabled class=\"b\">"),
        "<input disabled>"
    );
    assert_eq!(
        without_styling("<p class=\"\">空</p><p id=\"y\">無い</p>"),
        "<p>空</p><p id=\"y\">無い</p>"
    );
    // 前の空白は 1 つだけ（行を分けて書いた属性でも、改行と字下げの残りは残る。基準と答えの両方に同じに効く）。
    assert_eq!(
        without_styling("<button type=\"button\"\n        class=\"btn\">x</button>"),
        "<button type=\"button\"\n       >x</button>"
    );
}

/// Rust が組み立てる `<svg class="…">`（テンプレートの `icon`）も、class だけを除くこと。
#[test]
fn the_icon_markup_loses_only_its_class() {
    let inside = "<use href=\"/static/icons/sprite.svg#book\"></use></svg>";
    assert_eq!(
        without_styling(&format!(
            "<svg class=\"icon\" aria-hidden=\"true\" focusable=\"false\">{inside}"
        )),
        format!("<svg aria-hidden=\"true\" focusable=\"false\">{inside}")
    );
}

/// class 以外の属性（名前に class を含むもの・値が class のもの）と、ほかの要素は、1 文字も除かないこと。
#[test]
fn other_attributes_stay() {
    for html in [
        "<div data-class=\"k\" aria-label=\"class\" id=\"x\">x</div>",
        "<a href=\"/x\" title=\"a class=&#34;b&#34;\">t</a>",
        "<p title='x class=\"y\"'>z</p>",
        "<link rel=\"icon\" href=\"/static/favicon.png\">",
        "<link rel=\"preload\" href=\"/static/css/app.css\" as=\"style\">",
        "<script src=\"/static/js/main.js\" type=\"module\"></script>",
    ] {
        assert_eq!(without_styling(html), html);
    }
}

/// 本文の文の中に `class="…"` と書いてあっても、タグの外なので除かないこと。
#[test]
fn class_in_the_text_stays() {
    for html in [
        "<p>class=\"x\" と書くと、見た目が付く。</p>",
        "<p>a class=\"b\"</p>",
        "<code>&lt;p class=&#34;a&#34;&gt;</code>",
        "x < y class=\"z\"",
        "</div class=\"x\">",
    ] {
        assert_eq!(without_styling(html), html);
    }
}

/// 属性の値の中の `>` で、タグを閉じたと読まないこと（読み違えると、その後ろの class が残る）。
#[test]
fn a_closing_bracket_inside_a_value_does_not_end_the_tag() {
    assert_eq!(
        without_styling("<a title=\"a > b\" class=\"x\" href=\"/y\">t</a>"),
        "<a title=\"a > b\" href=\"/y\">t</a>"
    );
    assert_eq!(
        without_styling("<a title='値 > 二' class=\"y\">字</a><p class=\"z\">日本語</p>"),
        "<a title='値 > 二'>字</a><p>日本語</p>"
    );
}

/// 単引用符・引用符なし・空白の無い class は除かないこと（テンプレートにも基準にも無い形。書けば違いとして出る）。
#[test]
fn only_the_double_quoted_class_with_a_space_goes() {
    for html in [
        "<p class='a'>x</p>",
        "<p class=a>y</p>",
        "<a href=\"/x\"class=\"y\">t</a>",
        "<p class = \"a\">z</p>",
        "<p class=\"unterminated>x</p>",
    ] {
        assert_eq!(without_styling(html), html);
    }
}

/// スタイルシートの `<link>` は、何行あっても、行頭の空白と行末の改行ごと除くこと。ほかの `<link>` は残す。
#[test]
fn stylesheet_links_go_with_their_lines() {
    let links = concat!(
        "<head>\n",
        "  <meta charset=\"UTF-8\">\n",
        "  <link rel=\"icon\" href=\"/i.png\">\n",
        "  <link rel=\"stylesheet\" href=\"/a.css?v=1\">\n",
        "  <link rel=\"stylesheet\" href=\"/b.css\">\n",
        "</head>\n",
    );
    assert_eq!(
        without_styling(links),
        "<head>\n  <meta charset=\"UTF-8\">\n  <link rel=\"icon\" href=\"/i.png\">\n</head>\n"
    );
    // 1 本でも、行ごと（Python のころの 4 本と、いまの 1 本が同じ形になる）。
    assert_eq!(
        without_styling(
            "<head>\n  <link rel=\"stylesheet\" href=\"/static/css/app.css\">\n</head>"
        ),
        "<head>\n</head>"
    );
    // rel の語の 1 つが stylesheet なら同じ。大文字でも同じ。
    assert_eq!(
        without_styling("<head>\n\t<LINK REL=\"Alternate Stylesheet\" href=\"x\">\n</head>"),
        "<head>\n</head>"
    );
}

/// 行の中にあるスタイルシートの `<link>` は、要素だけを除き、行の残りは触らないこと。
#[test]
fn a_stylesheet_link_inside_a_line_goes_alone() {
    assert_eq!(
        without_styling("<p>a<link rel=\"stylesheet\" href=\"x\">b</p>\n"),
        "<p>ab</p>\n"
    );
    assert_eq!(
        without_styling("  <meta charset=\"UTF-8\"><link rel=\"stylesheet\" href=\"x\">\n<p>"),
        "  <meta charset=\"UTF-8\">\n<p>"
    );
}

/// `data-ui-extra` を含む行は、行頭の空白と行末の改行ごと除くこと（無い・1 行・2 行）。
#[test]
fn ui_extra_lines_go_whole() {
    let none = "<head>\n  <title>t</title>\n</head>";
    assert_eq!(without_styling(none), none);
    let one = concat!(
        "<head>\n",
        "  <script src=\"/static/js/browser-check.js\" data-ui-extra></script>\n",
        "  <title>t</title>\n",
        "</head>",
    );
    assert_eq!(without_styling(one), none);
    let two = concat!(
        "<head>\n",
        "  <script src=\"/a.js\" data-ui-extra></script>\n",
        "  <title>t</title>\n",
        "    <meta name=\"x\" content=\"y\" data-ui-extra>\n",
        "</head>",
    );
    assert_eq!(without_styling(two), none);
}

/// 違う文・違うほかの属性・足した要素・違う空白は、除いたあとも違うままであること（「同じ」と言ってしまわない）。
#[test]
fn other_differences_survive() {
    let want = without_styling(PYTHON_PAGE);
    for (label, changed) in [
        (
            "文",
            TAILWIND_PAGE.replace("<h1>SYCS Voldemort</h1>", "<h1>SYCS</h1>"),
        ),
        ("属性", TAILWIND_PAGE.replace("data-specular", "data-other")),
        (
            "要素",
            TAILWIND_PAGE.replace("</main>", "  <p>x</p>\n  </main>"),
        ),
        ("空白", TAILWIND_PAGE.replace("  <main", "    <main")),
        (
            "ほかの link",
            TAILWIND_PAGE.replace("favicon.png", "favicon.webp"),
        ),
    ] {
        assert_ne!(without_styling(&changed), want, "{label}");
    }
}

/// HTML の答え（Python の基準の形）。
fn html_want(body: &str, length: usize) -> Value {
    json!({
        "status": 200,
        "headers": [
            ["content-length", length.to_string()],
            ["content-type", "text/html; charset=utf-8"],
            ["x-frame-options", "DENY"],
        ],
        "body": body,
    })
}

fn html_reply(body: &str) -> Reply {
    let mut reply = Reply::html(200, body.to_string());
    reply
        .headers
        .push(("x-frame-options".to_string(), "DENY".to_string()));
    reply
}

/// HTML の答えは、class とスタイルシートを除いて本文を比べ、`content-length` を見ないこと。ほかの見出しと文の違いは
/// 出すこと。
#[test]
fn html_replies_are_compared_without_styling() {
    let want = html_want(PYTHON_PAGE, PYTHON_PAGE.len());
    assert_eq!(
        compare_reply(&want, &html_reply(TAILWIND_PAGE), false),
        Vec::<String>::new()
    );
    let other_text = TAILWIND_PAGE.replace("SYCS Voldemort</h1>", "SYCS</h1>");
    let wrong = compare_reply(&want, &html_reply(&other_text), false);
    assert_eq!(wrong.len(), 1, "{wrong:?}");
    assert!(wrong[0].starts_with("本文"), "{wrong:?}");
    let mut other_header = html_reply(TAILWIND_PAGE);
    other_header
        .headers
        .retain(|(name, _)| name != "x-frame-options");
    let wrong = compare_reply(&want, &other_header, false);
    assert_eq!(wrong.len(), 1, "{wrong:?}");
    assert!(wrong[0].starts_with("見出し"), "{wrong:?}");
    // HEAD は本文を比べない（長さの見出しも比べない）。
    assert_eq!(
        compare_reply(&want, &html_reply(&other_text), true),
        Vec::<String>::new()
    );
}

/// HTML でない答え（基準の `content-type` が text/html でないもの）は、これまでどおり本文と `content-length` を
/// バイトまで比べること。本文が HTML の形でも、class の違いを違いとして出す。
#[test]
fn other_replies_are_compared_byte_for_byte() {
    for kind in ["text/plain; charset=utf-8", "application/json"] {
        let body = "<p class=\"a\">x</p>";
        let want = json!({
            "status": 200,
            "headers": [["content-length", body.len().to_string()], ["content-type", kind]],
            "body": body,
        });
        let same = Reply::new(200, Some(kind), body.as_bytes().to_vec());
        assert_eq!(compare_reply(&want, &same, false), Vec::<String>::new());
        let restyled = Reply::new(200, Some(kind), b"<p class=\"b\">x</p>".to_vec());
        let wrong = compare_reply(&want, &restyled, false);
        assert_eq!(wrong.len(), 1, "{kind}: {wrong:?}");
        assert!(wrong[0].starts_with("本文"), "{kind}: {wrong:?}");
        // HEAD でも、長さの見出しは比べる。
        let longer = Reply::new(200, Some(kind), format!("{body} ").into_bytes());
        let wrong = compare_reply(&want, &longer, true);
        assert_eq!(wrong.len(), 1, "{kind}: {wrong:?}");
        assert!(wrong[0].starts_with("見出し"), "{kind}: {wrong:?}");
    }
}
