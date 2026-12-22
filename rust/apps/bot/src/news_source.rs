//! ニュースの記事の材料: Google News の転送用の URL を元の記事の URL に直し、記事のページから説明と本文の頭を取る。
//!
//! RSS の記事のリンクは Google の転送用（`https://news.google.com/rss/articles/CBMi…?oc=5`）で、RSS の説明にも
//! 見出しと配信元くらいしか無い。それだけを Groq に渡していたので、要約は見出しから推し量った文になっていた
//! （2026-12-21 に本人が気づいた）。ここでは記事そのものから材料を取る。
//!
//! # 元の記事の URL に直す（[`ArticleSource::resolve`]）
//!
//! 今の形（`CBMi…`）は base64 を解いても URL にならないものがある。確実なのは Google のページと同じ問い合わせ:
//!
//! 1. `https://news.google.com/rss/articles/<id>` のページ（600KB ほど）から、署名 `data-n-a-sg` と時刻
//!    `data-n-a-ts` を読む（[`decoding_params`]）
//! 2. `https://news.google.com/_/DotsSplashUi/data/batchexecute` に、rpc `Fbv4je` の `garturlreq` を送る
//!    （[`batchexecute_form`]。何件かまとめて 1 回で送れる）。答えの `garturlres` に元の URL がある
//!    （[`parse_batchexecute`]。送った順に並ぶ）
//!
//! 2026-12-21 に本物で確かめた（3 件ずつ 2 回、6 件とも直った）。直せなかった記事は材料なし。回数の制限（429）で
//! 尋ねられなかった記事は、ほかの失敗と分けて返す（[`Miss::Throttled`]。Bot の巡回は、あとで取り直して概要を付け足す）。
//!
//! # 記事のページから材料を取る（[`ArticleSource::fetch_material`]・[`extract_material`]）
//!
//! - 取る前に URL の安全確認（[`url_safety`]。内向きのアドレスは取らない）。転送は自分で追い、行き先ごとに確かめ直す
//!   （[`MAX_REDIRECTS`] 回まで）
//! - 時間切れ（[`ARTICLE_TIMEOUT`]）と大きさの上限（[`ARTICLE_MAX_BYTES`]）。HTML でないものは取らない。文字コードは
//!   見出しの `charset`、無ければページの `<meta charset>` に書かれたもので読む（Shift_JIS・EUC-JP も。官公庁のサイト
//!   にまだ多い。2026-12-21 に本人が了承）。知らない名前の文字コードのページは取らない（[`page_encoding`]）
//! - 材料は、媒体が自分で書いた説明（`og:description`・`description`・`twitter:description` の順）と、本文の頭
//!   （`<article>` の中の `<p>` を、短い行〔メニューなど〕を除いてつなぎ、[`BODY_CHARS`] 字まで）
//!
//! `NEWS_PROXY`（WARP）があれば、Google へも記事へもそれを通す。WARP の出口が断られたとき（Google の 429、媒体の
//! サイトの 403・429）だけ、家の回線から取り直す（2026-12-21 に本人が了承）。
//!
//! # 信用できる媒体（[`TrustedDomains`]）
//!
//! 巡回（Bot の `news.rs`）と、管理画面の開発者パネルの「ニュースの試し送り」は、配信元（RSS の `<source url>`）が一覧にある
//! 記事だけを送る。ここでも、直した元の記事の
//! URL が一覧に無ければ、ページを取りに行かない。一覧は [`DEFAULT_TRUSTED_DOMAINS`] に環境変数で足し引きする。
//!
//! 巡回は、取った材料のうち説明（`og:description` など）を「記事の概要」としてそのまま載せる（Groq は使わない。
//! 2026-12-21 に本人が決めた。[`summary_from`]）。本文の頭は、いまは使っていない（AI で要約し直すときの材料）。
//!
//! **このファイルは管理画面も `#[path]` でそのまま読む**（`rust/apps/admin/src/lib.rs`。写さない）。なので、中の `crate::` は
//! `crate::html_unescape` だけにしてある（Bot と管理画面の両方の根にある）。Google と記事のページの取り方の決まり
//! （名乗り・Google の場所・待ち時間）も、Bot の `news.rs` を読まずにここに持つ（同じ値であることは Bot のテストが確かめる）。

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use reqwest::header::{CONTENT_TYPE, LOCATION};
use serde_json::{Value, json};
use sycs_core::ttl_cache::TtlCache;
use sycs_core::url_safety;
use tracing::{debug, info, warn};

use crate::html_unescape;

/// 記事のページを取るときの待ち時間。
pub const ARTICLE_TIMEOUT: Duration = Duration::from_secs(10);
/// 記事のページの大きさの上限（これより後ろは読まない）。
pub const ARTICLE_MAX_BYTES: usize = 1_000_000;
/// Google の転送用ページの大きさの上限（署名はページの終わり近くにある。2026-12 で 600KB ほど）。
pub const GOOGLE_PAGE_MAX_BYTES: usize = 2_000_000;
/// 記事のページの転送を追う回数の上限。
pub const MAX_REDIRECTS: usize = 3;
/// 本文の頭を取る字数。
pub const BODY_CHARS: usize = 700;
/// 説明を取る字数。
pub const DESCRIPTION_CHARS: usize = 200;
/// 材料（説明と本文の合計）がこれより短ければ、材料なし（見出しから推し量らせないため）。
pub const MIN_MATERIAL_CHARS: usize = 80;
/// 本文の段落として数える最短の字数（メニュー・ボタン・日付だけの行を落とす）。
const MIN_PARAGRAPH_CHARS: usize = 30;
/// 材料を覚えておく長さ（6 時間。要約の覚えと同じ）と件数。
const CACHE_TTL_SECONDS: f64 = 6.0 * 3600.0;
const CACHE_MAX: usize = 1000;
/// Google と記事のページを取るときに名乗る名前（ニュースの RSS と同じ、ふつうのブラウザの名前）。
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// Google News の場所（RSS と同じ）。
pub const GOOGLE_NEWS_BASE: &str = "https://news.google.com";
/// Google へ取りに行くときの待ち時間（RSS と同じ）。
pub const GOOGLE_TIMEOUT: Duration = Duration::from_secs(15);
/// 記事の概要の上限（字）。説明は [`DESCRIPTION_CHARS`] 字までしか取らないので、ふつうは届かない。
pub const SUMMARY_MAX_CHARS: usize = 400;

/// 信用できる媒体の既定の一覧（ドメイン。このドメインか、その下のサブドメインを許す）。
///
/// 全国紙・ブロック紙・通信社・在京のテレビ局・海外の通信社と報道機関の日本語版・経済誌と IT の専門媒体・公的機関
/// （`go.jp`・日本銀行・日本取引所）。まとめサイト・個人のブログ・記事の転載が混じる場所（Yahoo! ニュースは個人の
/// 寄稿も載るので入れていない）は入れない。足し引きは `NEWS_TRUSTED_DOMAINS_ADD`・`NEWS_TRUSTED_DOMAINS_REMOVE`。
pub const DEFAULT_TRUSTED_DOMAINS: &[&str] = &[
    // 公共放送・全国紙・ブロック紙
    "nhk.or.jp",
    "asahi.com",
    "mainichi.jp",
    "yomiuri.co.jp",
    "nikkei.com",
    "sankei.com",
    "tokyo-np.co.jp",
    "chunichi.co.jp",
    "hokkaido-np.co.jp",
    "nishinippon.co.jp",
    "kahoku.news",
    "kobe-np.co.jp",
    // 通信社
    "jiji.com",
    "kyodonews.jp",
    // 在京のテレビ局の報道
    "tv-asahi.co.jp",
    "tbs.co.jp",
    "ntv.co.jp",
    "fnn.jp",
    "tv-tokyo.co.jp",
    // 海外の通信社・報道機関（日本語版を含む）
    "reuters.com",
    "bloomberg.co.jp",
    "bloomberg.com",
    "afpbb.com",
    "cnn.co.jp",
    "bbc.com",
    // 経済誌・IT の専門媒体
    "toyokeizai.net",
    "diamond.jp",
    "itmedia.co.jp",
    "impress.co.jp",
    "nikkeibp.co.jp",
    // 公的機関
    "go.jp",
    "boj.or.jp",
    "jpx.co.jp",
];

/// 信用できる媒体の一覧。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedDomains {
    /// 許すドメイン（小文字）。`*` があれば全部を許す（テストと、絞らないと決めたとき）。
    domains: Vec<String>,
}

impl TrustedDomains {
    /// 全部を許す（絞らない）。
    pub fn all() -> Self {
        Self {
            domains: vec!["*".into()],
        }
    }

    /// 決めたドメインだけを許す。
    pub fn only(domains: &[&str]) -> Self {
        Self {
            domains: domains.iter().map(|d| normalize_domain(d)).collect(),
        }
    }

    /// 既定の一覧（[`DEFAULT_TRUSTED_DOMAINS`]）に、`NEWS_TRUSTED_DOMAINS_ADD` を足し、`NEWS_TRUSTED_DOMAINS_REMOVE` を
    /// 引く（どちらもカンマか空白で区切る。`ADD` に `*` を書くと絞らない）。
    pub fn from_env(env: &sycs_core::env::Env) -> Self {
        let list = |key: &str| -> Vec<String> {
            env.raw(key)
                .unwrap_or_default()
                .split([',', ' ', '\t', '\n'])
                .map(normalize_domain)
                .filter(|d| !d.is_empty())
                .collect()
        };
        let removed = list("NEWS_TRUSTED_DOMAINS_REMOVE");
        let mut domains: Vec<String> = DEFAULT_TRUSTED_DOMAINS
            .iter()
            .map(|d| (*d).to_string())
            .chain(list("NEWS_TRUSTED_DOMAINS_ADD"))
            .filter(|d| !removed.contains(d))
            .collect();
        domains.sort();
        domains.dedup();
        Self { domains }
    }

    /// その URL のホストが一覧のドメインか、その下のサブドメインか。読めない URL は偽。
    pub fn allows_url(&self, url: &str) -> bool {
        if self.domains.iter().any(|d| d == "*") {
            return true;
        }
        let Ok(Some(host)) = url_safety::hostname_of(url) else {
            return false;
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.domains
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    }
}

/// ドメインの書き方をそろえる（前後の空白・先頭の `.`・末尾の `.` を落とし、小文字にする）。
fn normalize_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// 記事から取った材料。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Material {
    /// 元の記事の URL（転送を追ったあと）。
    pub url: String,
    /// 媒体が自分で書いた説明（`og:description` など。無ければ空）。
    pub description: String,
    /// 本文の頭（[`BODY_CHARS`] 字まで。無ければ空）。
    pub body: String,
}

/// 材料（か、元の記事の URL）を取れなかったわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// Google に回数の制限（429）で断られて、尋ねられていない。時間をおけば取れることがある。
    Throttled,
    /// 尋ねたが取れなかった（媒体が断った・信用できる媒体の一覧に無い・HTML でないなど）。
    Unavailable,
}

impl Material {
    /// 要約の材料として足りるか（説明と本文の合計が [`MIN_MATERIAL_CHARS`] 字以上）。
    pub fn is_enough(&self) -> bool {
        self.description.chars().count() + self.body.chars().count() >= MIN_MATERIAL_CHARS
    }
}

/// Google の転送用ページから読む、問い合わせに要る値。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodingParams {
    /// 署名（`data-n-a-sg`）。
    pub signature: String,
    /// 時刻（`data-n-a-ts`。UNIX 秒）。
    pub timestamp: i64,
}

static GN_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://news\.google\.com/(?:rss/)?articles/([A-Za-z0-9_-]+)(?:[?#/]|$)")
        .expect("正しい正規表現")
});
static SIGNATURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"data-n-a-sg="([^"]+)""#).expect("正しい正規表現"));
static TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"data-n-a-ts="([0-9]+)""#).expect("正しい正規表現"));
static META: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("正しい正規表現"));
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-z_:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("正しい正規表現")
});
static CHARSET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)charset\s*=\s*["']?\s*([a-z0-9_-]+)"#).expect("正しい正規表現")
});
/// 本文の材料にしない要素（中身ごと落とす）。regex の crate は後方参照を持たないので、要素ごとに 1 つ。
static DROPPED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        "script", "style", "noscript", "template", "svg", "header", "footer", "nav", "aside",
        "form", "figure",
    ]
    .iter()
    .map(|tag| Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).expect("正しい正規表現"))
    .collect()
});
static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("正しい正規表現"));
static ARTICLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<article\b[^>]*>(.*)</article\s*>").expect("正しい正規表現")
});
static PARAGRAPH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<p\b[^>]*>(.*?)</p\s*>").expect("正しい正規表現"));
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("正しい正規表現"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("正しい正規表現"));

/// Google News の転送用の URL なら、その記事の ID（`CBMi…`）。
pub fn google_news_id(link: &str) -> Option<&str> {
    GN_ID
        .captures(link.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
}

/// 転送用ページから、署名と時刻を読む。どちらかが無ければ `None`。
pub fn decoding_params(page: &str) -> Option<DecodingParams> {
    let signature = SIGNATURE.captures(page)?.get(1)?.as_str().to_string();
    let timestamp = TIMESTAMP.captures(page)?.get(1)?.as_str().parse().ok()?;
    Some(DecodingParams {
        signature,
        timestamp,
    })
}

/// batchexecute に送る本文（`application/x-www-form-urlencoded` の `f.req=…`）。
///
/// 中身は Google のページが送るものと同じ形（`["garturlreq",[…],"<id>",<時刻>,"<署名>"]` を文字列にしたものを、
/// rpc `Fbv4je` として並べる）。
pub fn batchexecute_form(items: &[(&str, &DecodingParams)]) -> String {
    let rpcs: Vec<Value> = items
        .iter()
        .map(|(id, params)| {
            let inner = json!([
                "garturlreq",
                [
                    [
                        "X",
                        "X",
                        ["X", "X"],
                        null,
                        null,
                        1,
                        1,
                        "US:en",
                        null,
                        1,
                        null,
                        null,
                        null,
                        null,
                        null,
                        0,
                        1
                    ],
                    "X",
                    "X",
                    1,
                    [1, 1, 1],
                    1,
                    1,
                    null,
                    0,
                    0,
                    null,
                    0
                ],
                id,
                params.timestamp,
                params.signature
            ]);
            json!(["Fbv4je", inner.to_string(), null, "generic"])
        })
        .collect();
    let freq = json!([rpcs]).to_string();
    format!("f.req={}", utf8_percent_encode(&freq, NON_ALPHANUMERIC))
}

/// batchexecute の答えから、元の URL を送った順に読む（読めないものは `None`）。
///
/// 答えは `)]}'` の行のあとに `[["wrb.fr","Fbv4je","[\"garturlres\",\"https://…\",1]",…],…]` の行がある。
/// `Fbv4je` の項目の数だけ並べる（呼ぶ側が、送った数と同じかを確かめる）。
pub fn parse_batchexecute(text: &str) -> Vec<Option<String>> {
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("[[") {
            continue;
        }
        let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        return entries
            .iter()
            .filter(|e| e[0] == "wrb.fr" && e[1] == "Fbv4je")
            .map(|e| {
                let inner: Value = serde_json::from_str(e[2].as_str()?).ok()?;
                if inner[0] != "garturlres" {
                    return None;
                }
                let url = inner[1].as_str()?;
                is_http_url(url).then(|| url.to_string())
            })
            .collect();
    }
    Vec::new()
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// タグと実体参照を落とし、空白を 1 つにまとめた文。タグは空白にせずに消す（日本語の文の途中の `<a>` などで、
/// 語の間に空白が入らないように）。
fn plain_text(html: &str) -> String {
    let text = TAG.replace_all(html, "");
    let text = html_unescape::unescape(&text);
    SPACES.replace_all(&text, " ").trim().to_string()
}

fn first_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// 媒体が自分で書いた説明（`og:description` → `description` → `twitter:description` の順）。無ければ空。
pub fn description_of(html: &str) -> String {
    let mut found: [Option<String>; 3] = [None, None, None];
    for tag in META.find_iter(html) {
        let mut key = None;
        let mut content = None;
        for attr in ATTR.captures_iter(tag.as_str()) {
            let name = attr[1].to_ascii_lowercase();
            let value = attr
                .get(2)
                .or_else(|| attr.get(3))
                .map_or("", |m| m.as_str());
            match name.as_str() {
                "property" | "name" => key = Some(value.trim().to_ascii_lowercase()),
                "content" => content = Some(value),
                _ => {}
            }
        }
        let rank = match key.as_deref() {
            Some("og:description") => 0,
            Some("description") => 1,
            Some("twitter:description") => 2,
            _ => continue,
        };
        if let Some(content) = content
            && found[rank].is_none()
        {
            let text = plain_text(content);
            if !text.is_empty() {
                found[rank] = Some(text);
            }
        }
    }
    found
        .into_iter()
        .flatten()
        .next()
        .map_or_else(String::new, |text| first_chars(&text, DESCRIPTION_CHARS))
}

/// 本文の頭（[`BODY_CHARS`] 字まで）。`<article>` があればその中、無ければページ全体の `<p>` から、短い行と説明と
/// 同じ行を除いてつなぐ。
pub fn body_of(html: &str, description: &str) -> String {
    let mut cleaned = COMMENT.replace_all(html, " ").into_owned();
    for dropped in DROPPED.iter() {
        cleaned = dropped.replace_all(&cleaned, " ").into_owned();
    }
    let region = ARTICLE
        .captures(&cleaned)
        .and_then(|c| c.get(1))
        .map_or(cleaned.as_str(), |m| m.as_str());
    let mut parts: Vec<String> = Vec::new();
    let mut total = 0;
    for paragraph in PARAGRAPH.captures_iter(region) {
        let text = plain_text(&paragraph[1]);
        let chars = text.chars().count();
        if chars < MIN_PARAGRAPH_CHARS || description.contains(&text) || parts.contains(&text) {
            continue;
        }
        total += chars;
        parts.push(text);
        if total >= BODY_CHARS {
            break;
        }
    }
    first_chars(&parts.join("\n"), BODY_CHARS)
}

/// 媒体が書いた説明を、記事の概要にする（前後の空白を落とし、[`SUMMARY_MAX_CHARS`] 字まで）。
///
/// 見出し（`title`）か、Embed に載せる RSS の説明（`rss_description`）と同じことしか書いていなければ空（同じ文を 2 回
/// 載せない）。比べるときは、前後の空白と最後の句点（`。`・`.`・`…`）を落とす。見出しを含んでいても、何か足していれば
/// 載せる。
pub fn summary_from(title: &str, rss_description: &str, description: &str) -> String {
    let summary: String = description.trim().chars().take(SUMMARY_MAX_CHARS).collect();
    let bare = |text: &str| {
        text.trim()
            .trim_end_matches(['。', '.', '…'])
            .trim_end()
            .to_string()
    };
    let core = bare(&summary);
    if core.is_empty() || core == bare(title) || core == bare(rss_description) {
        return String::new();
    }
    summary
}

/// 記事のページ（HTML）から材料を取る。
pub fn extract_material(url: &str, html: &str) -> Material {
    let description = description_of(html);
    let body = body_of(html, &description);
    Material {
        url: url.to_string(),
        description,
        body,
    }
}

/// ページを読む文字コード。見出しの `charset` が先、無ければページの `<meta charset>`（`http-equiv` の
/// `content="…; charset=…"` も）、どちらも無ければ UTF-8。名前は WHATWG の決まりで引く（`Shift_JIS`・`sjis`・
/// `windows-31j` は Shift_JIS、`EUC-JP`・`x-euc-jp` は EUC-JP）。知らない名前なら `None`（読まない）。UTF-16 と
/// 書いてあっても UTF-8 として読む（HTML の決まり。`output_encoding`）。
pub fn page_encoding(content_type: &str, head: &str) -> Option<&'static encoding_rs::Encoding> {
    match CHARSET
        .captures(content_type)
        .or_else(|| CHARSET.captures(head))
    {
        None => Some(encoding_rs::UTF_8),
        Some(found) => encoding_rs::Encoding::for_label(found[1].trim().as_bytes())
            .map(encoding_rs::Encoding::output_encoding),
    }
}

/// 材料を取る道の設定。
#[derive(Clone, Debug)]
pub struct SourceConfig {
    /// Google News の場所（本番は `https://news.google.com`。テストで偽物に向ける）。
    pub google_base: String,
    /// Google と記事のページを取るときに通すプロキシ（`NEWS_PROXY`）。
    pub proxy: Option<String>,
    /// Google へ続けて取りに行くときに空ける時間（テストは 0）。
    pub spacing: Duration,
    /// 内向きのアドレスの記事も取るか（テストの偽物だけ。本番は偽）。
    pub allow_private: bool,
    /// 信用できる媒体。元の記事の URL がここに無ければ、ページを取りに行かない。
    pub trusted: TrustedDomains,
}

impl SourceConfig {
    /// 本番の設定（プロキシは `NEWS_PROXY`）。
    pub fn production(proxy: Option<String>, trusted: TrustedDomains) -> Self {
        Self {
            google_base: GOOGLE_NEWS_BASE.into(),
            proxy,
            spacing: Duration::from_secs(1),
            allow_private: false,
            trusted,
        }
    }
}

/// 取りに行った結果の失敗。
#[derive(Debug, PartialEq, Eq)]
enum FetchError {
    /// 回数の制限（429）。この回の残りは取りに行かない。
    Throttled,
    /// そのほかの失敗（理由）。
    Other(String),
}

/// Google へ取りに行く通り道（ログに出す名前は [`Route::name`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// プロキシ（本番は Cloudflare WARP）を通す。
    Warp,
    /// プロキシを通さない（本番は家の回線）。プロキシが無いときは、はじめからこれ。
    Direct,
}

impl Route {
    /// 回のはじめの通り道（プロキシがあれば WARP）。
    fn start(has_proxy: bool) -> Self {
        if has_proxy { Self::Warp } else { Self::Direct }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Warp => "WARP",
            Self::Direct => "家の回線",
        }
    }
}

/// 記事の材料を取る口。1 つを使い回す（取った材料を覚えておくため）。
pub struct ArticleSource {
    config: SourceConfig,
    /// Google へ取りに行く（転送は reqwest に任せる。行き先は Google だけ）。プロキシがあれば通す。
    google: reqwest::Client,
    /// Google へプロキシを通さずに取りに行く（`proxy` があるときだけ）。WARP の出口で 429 のとき、家の回線から
    /// 取り直す（RSS の取り方〔`News::fetch`〕と同じ決まり）。
    google_direct: Option<reqwest::Client>,
    /// 記事のページを取る（転送は自分で追い、行き先ごとに安全確認をする）。プロキシがあれば通す。
    article: reqwest::Client,
    /// 記事のページをプロキシを通さずに取る（`proxy` があるときだけ）。WARP の出口を媒体のサイトが断ったとき
    /// （403・429）、家の回線から取り直す（2026-12-21 の本番で、毎日新聞が WARP からの取得を 403 で断った。本人が了承）。
    article_direct: Option<reqwest::Client>,
    materials: Mutex<TtlCache<String, Material>>,
}

impl ArticleSource {
    /// 作る。
    pub fn new(config: SourceConfig) -> Self {
        let base = |redirect: reqwest::redirect::Policy, timeout: Duration| {
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(timeout)
                .redirect(redirect)
        };
        // プロキシの URL が読めれば Some。URL は認証を含みうるので出さない。
        let proxy = config
            .proxy
            .as_deref()
            .and_then(|url| match reqwest::Proxy::all(url) {
                Ok(proxy) => Some(proxy),
                Err(_) => {
                    warn!(
                        "NEWS_PROXY を読めないので、記事の材料はプロキシを通さずに取ります（http://ホスト:ポート の形で書く）"
                    );
                    None
                }
            });
        let build = |redirect: reqwest::redirect::Policy, timeout: Duration| {
            let builder = match &proxy {
                Some(proxy) => base(redirect, timeout).proxy(proxy.clone()),
                None => base(redirect, timeout),
            };
            builder.build().unwrap_or_default()
        };
        let google = build(reqwest::redirect::Policy::limited(5), GOOGLE_TIMEOUT);
        let google_direct = proxy.as_ref().map(|_| {
            base(reqwest::redirect::Policy::limited(5), GOOGLE_TIMEOUT)
                .no_proxy()
                .build()
                .unwrap_or_default()
        });
        let article = build(reqwest::redirect::Policy::none(), ARTICLE_TIMEOUT);
        let article_direct = proxy.as_ref().map(|_| {
            base(reqwest::redirect::Policy::none(), ARTICLE_TIMEOUT)
                .no_proxy()
                .build()
                .unwrap_or_default()
        });
        Self {
            config,
            google,
            google_direct,
            article,
            article_direct,
            materials: Mutex::new(TtlCache::new(CACHE_TTL_SECONDS, CACHE_MAX)),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, TtlCache<String, Material>> {
        self.materials.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 記事のリンクごとに材料を取る（並びは `links` と同じ。取れないものは `None`）。わけまで要るなら
    /// [`ArticleSource::lookup`]。
    pub async fn materials(&self, links: &[&str]) -> Vec<Option<Material>> {
        self.lookup(links)
            .await
            .into_iter()
            .map(Result::ok)
            .collect()
    }

    /// 記事のリンクごとに材料を取る（並びは `links` と同じ。取れないものは、そのわけ）。元の記事の URL が信用できる
    /// 媒体（[`SourceConfig::trusted`]）でなければ取りに行かない。
    ///
    /// 取れた材料はリンクごとに 6 時間覚える（同じ記事を別のフィードや送り直しで取り直さない）。足りるかどうか
    /// （[`Material::is_enough`]）は使い手が決める。
    pub async fn lookup(&self, links: &[&str]) -> Vec<Result<Material, Miss>> {
        let now = monotonic();
        let mut out: Vec<Result<Material, Miss>> = links
            .iter()
            .map(|link| {
                self.cache()
                    .get(&link.to_string(), now)
                    .ok_or(Miss::Unavailable)
            })
            .collect();
        let pending: Vec<usize> = (0..links.len()).filter(|&i| out[i].is_err()).collect();
        if pending.is_empty() {
            return out;
        }
        let wanted: Vec<&str> = pending.iter().map(|&i| links[i]).collect();
        let resolved = self.resolve(&wanted).await;
        for (&i, url) in pending.iter().zip(resolved) {
            let url = match url {
                Ok(url) => url,
                Err(miss) => {
                    out[i] = Err(miss);
                    continue;
                }
            };
            if !self.config.trusted.allows_url(&url) {
                debug!("元の記事が信用できる媒体の一覧に無いので、取りに行きません url={url}");
                continue;
            }
            match self.fetch_material(&url).await {
                Ok(material) => {
                    self.cache()
                        .set(links[i].to_string(), material.clone(), monotonic());
                    out[i] = Ok(material);
                }
                Err(e) => {
                    info!("記事のページを取れませんでした（概要なしにします） url={url}: {e}")
                }
            }
        }
        out
    }

    /// リンクを元の記事の URL に直す（並びは `links` と同じ。直せないものは、そのわけ）。
    ///
    /// Google News の転送用でないリンク（http・https）は、そのまま記事の URL とみなす。
    ///
    /// プロキシ（WARP）を通して 429 だったときは、家の回線から取り直し、この回の残りも家の回線で尋ねる（WARP の
    /// 出口の IP は大勢で分け合うので、Google に一時的に絞られることがある。2026-12-21 の本番で、RSS を取った
    /// 2 秒後に転送用ページが 429）。家の回線でも 429 なら、この回の残りは尋ねず [`Miss::Throttled`] にする（続けると
    /// 制限が延びる）。
    pub async fn resolve(&self, links: &[&str]) -> Vec<Result<String, Miss>> {
        let mut out: Vec<Result<String, Miss>> = vec![Err(Miss::Unavailable); links.len()];
        let mut asked: Vec<(usize, &str, DecodingParams)> = Vec::new();
        let mut first = true;
        // 何件目で断られたかを、ログから数えられるように。
        let total = links.iter().filter(|l| google_news_id(l).is_some()).count();
        let mut nth = 0;
        let mut refused = false;
        let mut route = Route::start(self.google_direct.is_some());
        for (i, link) in links.iter().enumerate() {
            let Some(id) = google_news_id(link) else {
                if is_http_url(link) {
                    out[i] = Ok((*link).to_string());
                }
                continue;
            };
            if refused {
                out[i] = Err(Miss::Throttled);
                continue;
            }
            nth += 1;
            if !first {
                tokio::time::sleep(self.config.spacing).await;
            }
            first = false;
            let mut fetched = self.decoding_params_for(self.client(route), id).await;
            if matches!(fetched, Err(FetchError::Throttled)) && route == Route::Warp {
                info!(
                    "Google News の転送用ページが 429 で断られました（WARP・{nth}/{total} 件目。家の回線で取り直します）"
                );
                route = Route::Direct;
                fetched = self.decoding_params_for(self.client(route), id).await;
            }
            match fetched {
                Ok(params) => asked.push((i, id, params)),
                Err(FetchError::Throttled) => {
                    warn!(
                        "Google News の転送用ページが 429 で断られました（{}・{nth}/{total} 件目。この回の残りは尋ねません）",
                        route.name()
                    );
                    out[i] = Err(Miss::Throttled);
                    refused = true;
                }
                Err(FetchError::Other(e)) => {
                    info!("Google News の転送用ページを読めませんでした id={id}: {e}");
                }
            }
        }
        if asked.is_empty() {
            return out;
        }
        if !first {
            tokio::time::sleep(self.config.spacing).await;
        }
        let items: Vec<(&str, &DecodingParams)> =
            asked.iter().map(|(_, id, params)| (*id, params)).collect();
        let mut answered = self.ask_original_urls(self.client(route), &items).await;
        if matches!(answered, Err(FetchError::Throttled)) && route == Route::Warp {
            info!(
                "Google News への問い合わせが 429 で断られました（WARP。家の回線で尋ね直します）"
            );
            route = Route::Direct;
            answered = self.ask_original_urls(self.client(route), &items).await;
        }
        match answered {
            Ok(urls) if urls.len() == asked.len() => {
                for ((i, _, _), url) in asked.iter().zip(urls) {
                    out[*i] = url.ok_or(Miss::Unavailable);
                }
            }
            Ok(urls) => warn!(
                "Google News の答えの数が合いません（送った {} 件・答え {} 件。この回は概要なしにします）",
                asked.len(),
                urls.len()
            ),
            Err(e) => {
                warn!(
                    "Google News に元の記事の URL を尋ねられませんでした（{}・{} 件）: {e:?}",
                    route.name(),
                    asked.len()
                );
                if e == FetchError::Throttled {
                    for (i, _, _) in &asked {
                        out[*i] = Err(Miss::Throttled);
                    }
                }
            }
        }
        out
    }

    /// その通り道で Google へ取りに行く口。
    fn client(&self, route: Route) -> &reqwest::Client {
        match (route, &self.google_direct) {
            (Route::Direct, Some(direct)) => direct,
            _ => &self.google,
        }
    }

    async fn decoding_params_for(
        &self,
        google: &reqwest::Client,
        id: &str,
    ) -> Result<DecodingParams, FetchError> {
        let url = format!(
            "{}/rss/articles/{id}",
            self.config.google_base.trim_end_matches('/')
        );
        let response = google
            .get(&url)
            .send()
            .await
            .map_err(|e| FetchError::Other(e.to_string()))?;
        match response.status().as_u16() {
            200 => {}
            429 => return Err(FetchError::Throttled),
            status => return Err(FetchError::Other(format!("status={status}"))),
        }
        let bytes = read_capped(response, GOOGLE_PAGE_MAX_BYTES)
            .await
            .map_err(FetchError::Other)?;
        decoding_params(&String::from_utf8_lossy(&bytes))
            .ok_or_else(|| FetchError::Other("署名か時刻が見つからない".into()))
    }

    async fn ask_original_urls(
        &self,
        google: &reqwest::Client,
        items: &[(&str, &DecodingParams)],
    ) -> Result<Vec<Option<String>>, FetchError> {
        let url = format!(
            "{}/_/DotsSplashUi/data/batchexecute",
            self.config.google_base.trim_end_matches('/')
        );
        let response = google
            .post(&url)
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded;charset=UTF-8",
            )
            .body(batchexecute_form(items))
            .send()
            .await
            .map_err(|e| FetchError::Other(e.to_string()))?;
        match response.status().as_u16() {
            200 => {}
            429 => return Err(FetchError::Throttled),
            status => return Err(FetchError::Other(format!("status={status}"))),
        }
        let text = response
            .text()
            .await
            .map_err(|e| FetchError::Other(e.to_string()))?;
        Ok(parse_batchexecute(&text))
    }

    /// 記事のページを取り、材料にする。転送は [`MAX_REDIRECTS`] 回まで、行き先ごとに安全確認をしてから追う。
    ///
    /// プロキシ（WARP）を通して媒体のサイトに断られたら（403・429）、家の回線から最初の URL で 1 回だけ取り直す
    /// （安全確認と転送の追い方は同じ）。
    pub async fn fetch_material(&self, start: &str) -> Result<Material, String> {
        let first = self.fetch_material_via(&self.article, start).await;
        let refused = match (&first, &self.article_direct) {
            (Err(ArticleError::Refused(status)), Some(direct)) => Some((*status, direct)),
            _ => None,
        };
        let Some((status, direct)) = refused else {
            return first.map_err(|e| e.to_string());
        };
        info!(
            "記事のページを WARP では断られました（status={status}）。家の回線で取り直します url={start}"
        );
        self.fetch_material_via(direct, start)
            .await
            .map_err(|e| format!("{e}（家の回線で取り直しても）"))
    }

    /// 1 つの通り道（`client`）で記事のページを取る。
    async fn fetch_material_via(
        &self,
        client: &reqwest::Client,
        start: &str,
    ) -> Result<Material, ArticleError> {
        let mut url = start.to_string();
        for _ in 0..=MAX_REDIRECTS {
            if !self.config.allow_private {
                url_safety::validate_public_http_url(&url, true)
                    .await
                    .map_err(|e| ArticleError::Other(format!("安全確認に通らない: {e}")))?;
            }
            let response = client
                .get(&url)
                .header("Accept-Language", "ja,en;q=0.5")
                .send()
                .await
                .map_err(|e| ArticleError::Other(e.to_string()))?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        ArticleError::Other(format!("status={} に行き先が無い", status.as_u16()))
                    })?;
                url = response
                    .url()
                    .join(location)
                    .map_err(|e| ArticleError::Other(format!("行き先を読めない: {e}")))?
                    .to_string();
                continue;
            }
            if matches!(status.as_u16(), 403 | 429) {
                return Err(ArticleError::Refused(status.as_u16()));
            }
            if !status.is_success() {
                return Err(ArticleError::Other(format!("status={}", status.as_u16())));
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !content_type.is_empty() && !content_type.contains("html") {
                return Err(ArticleError::Other(format!(
                    "HTML でない（{content_type}）"
                )));
            }
            let bytes = read_capped(response, ARTICLE_MAX_BYTES)
                .await
                .map_err(ArticleError::Other)?;
            // 文字コードの宣言は ASCII で書かれるので、頭を UTF-8 として（壊れた所は置き換えて）読めば見つかる。
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
            let Some(encoding) = page_encoding(&content_type, &head) else {
                return Err(ArticleError::Other("読めない文字コードのページ".into()));
            };
            // 頭に BOM があれば、そちらを信じる（encoding_rs の decode）。読めない並びは置き換える（UTF-8 も前から同じ）。
            let (html, _, _) = encoding.decode(&bytes);
            return Ok(extract_material(&url, &html));
        }
        Err(ArticleError::Other(format!(
            "転送が {MAX_REDIRECTS} 回を超えた"
        )))
    }
}

/// 記事のページを取れなかった理由。
#[derive(Debug, PartialEq, Eq)]
enum ArticleError {
    /// 媒体のサイトに断られた（403・429。WARP の出口を断るサイトがある）。家の回線なら取れることがある。
    Refused(u16),
    /// そのほか（理由）。
    Other(String),
}

impl std::fmt::Display for ArticleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArticleError::Refused(status) => write!(f, "status={status}"),
            ArticleError::Other(why) => f.write_str(why),
        }
    }
}

/// 本文を上限まで読む（上限より後ろは捨てる）。
async fn read_capped(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        let room = max.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if buf.len() >= max {
            break;
        }
    }
    Ok(buf)
}

/// プロセスの中の時刻（秒）。
fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 転送用の URL から ID を読む（RSS の形と、/articles/ の形）。ほかの URL は None。
    #[test]
    fn google_news_ids_are_read_from_the_link() {
        assert_eq!(
            google_news_id("https://news.google.com/rss/articles/CBMiAAA111?oc=5"),
            Some("CBMiAAA111")
        );
        assert_eq!(
            google_news_id("https://news.google.com/articles/CBMi_x-Y"),
            Some("CBMi_x-Y")
        );
        assert_eq!(
            google_news_id("https://example.com/rss/articles/CBMi"),
            None
        );
        assert_eq!(
            google_news_id("https://news.google.com/search?q=x&hl=ja"),
            None
        );
        assert_eq!(
            google_news_id("http://news.google.com/rss/articles/A"),
            None
        );
    }

    /// 転送用ページの終わり近くにある署名と時刻を読む（2026-12-21 の本物のページの形）。
    #[test]
    fn decoding_params_are_read_from_the_page() {
        let page = r#"<c-wiz><div jscontroller="aLI87" jsaction="rcuQ6b:npT2md" data-n-a-id="CBMiAAA" data-n-a-ts="1797806510" data-n-a-sg="AcrgZTDR0zpp-Jhy_z0bHftJOcKt" data-n-dnlg="false"></div></c-wiz>"#;
        assert_eq!(
            decoding_params(page),
            Some(DecodingParams {
                signature: "AcrgZTDR0zpp-Jhy_z0bHftJOcKt".into(),
                timestamp: 1_797_806_510,
            })
        );
        assert_eq!(decoding_params(r#"data-n-a-sg="x""#), None);
        assert_eq!(decoding_params("<html></html>"), None);
    }

    /// 送る本文は f.req= に、rpc Fbv4je の garturlreq を並べたもの（中身は文字列にした JSON）。
    #[test]
    fn the_batchexecute_form_carries_each_article() {
        let p = DecodingParams {
            signature: "SIG".into(),
            timestamp: 123,
        };
        let form = batchexecute_form(&[("ID1", &p), ("ID2", &p)]);
        let encoded = form.strip_prefix("f.req=").unwrap();
        let freq: Value = serde_json::from_str(
            &percent_encoding::percent_decode_str(encoded)
                .decode_utf8()
                .unwrap(),
        )
        .unwrap();
        let rpcs = freq[0].as_array().unwrap();
        assert_eq!(rpcs.len(), 2);
        assert_eq!(rpcs[0][0], "Fbv4je");
        assert_eq!(rpcs[0][3], "generic");
        let inner: Value = serde_json::from_str(rpcs[1][1].as_str().unwrap()).unwrap();
        assert_eq!(inner[0], "garturlreq");
        assert_eq!(inner[2], "ID2");
        assert_eq!(inner[3], 123);
        assert_eq!(inner[4], "SIG");
    }

    /// 答えから、送った順に元の URL を読む（2026-12-21 の本物の答えの形）。読めない項目は None。
    #[test]
    fn original_urls_are_read_in_order() {
        let text = concat!(
            ")]}'\n\n",
            r#"[["wrb.fr","Fbv4je","[\"garturlres\",\"https://news.yahoo.co.jp/pickup/6606910\",1]",null,null,null,"generic"],"#,
            r#"["wrb.fr","Fbv4je",null,null,null,[3],"generic"],"#,
            r#"["wrb.fr","Fbv4je","[\"garturlres\",\"javascript:alert(1)\",1]",null,null,null,"generic"],"#,
            r#"["wrb.fr","Fbv4je","[\"garturlres\",\"https://www.nikkei.com/article/X/\",1]",null,null,null,"generic"],"#,
            r#"["di",16],["af.httprm",15,"3523071445302109034",13]]"#
        );
        assert_eq!(
            parse_batchexecute(text),
            vec![
                Some("https://news.yahoo.co.jp/pickup/6606910".to_string()),
                None,
                None,
                Some("https://www.nikkei.com/article/X/".to_string()),
            ]
        );
        assert!(parse_batchexecute(")]}'\n\nnot json").is_empty());
    }

    const PAGE: &str = r#"<html><head><meta charset="utf-8">
<meta name="description" content="メタの説明です。">
<meta property="og:description" content="金価格が年初来高値から34%超下落し、3,680ドル台に沈んだ。&amp;利上げが重荷。">
<script>var p = "<p>スクリプトの中の段落は本文ではありません。長さは三十字を超えています。</p>";</script>
</head><body>
<header><p>ヘッダーの中の段落も本文ではありません。長さは三十字を超えています。</p></header>
<nav><p>ニュース</p></nav>
<article>
<p>短い</p>
<p>国際金価格が年初来高値から34%超下落し、トロイオンス当たり3,680ドル台に沈んだ。</p>
<p>米Fedが政策金利を年4.0～4.25%に引き上げ、<a href="/x">来年の追加利上げ</a>を示唆したことで、利息を生まない金の機会費用が増大した。</p>
<!-- <p>注釈の中の段落は本文ではありません。長さは三十字を超えています。</p> -->
</article>
<footer><p>フッターの段落も本文ではありません。長さは三十字を超えています。</p></footer>
</body></html>"#;

    /// 説明は og:description を先に。本文は article の中の段落を、短い行・スクリプト・ヘッダー・注釈を除いてつなぐ。
    #[test]
    fn material_is_the_publishers_description_and_the_body_head() {
        let m = extract_material("https://example.com/a", PAGE);
        assert_eq!(
            m.description,
            "金価格が年初来高値から34%超下落し、3,680ドル台に沈んだ。&利上げが重荷。"
        );
        assert_eq!(
            m.body,
            "国際金価格が年初来高値から34%超下落し、トロイオンス当たり3,680ドル台に沈んだ。\n\
             米Fedが政策金利を年4.0～4.25%に引き上げ、来年の追加利上げを示唆したことで、利息を生まない金の機会費用が増大した。"
        );
        assert!(m.is_enough());
        // og:description が無ければ description。
        let no_og = PAGE.replace("og:description", "og:title");
        assert_eq!(description_of(&no_og), "メタの説明です。");
    }

    /// article が無ければページ全体の段落。本文の頭は BODY_CHARS 字まで。説明と同じ段落は入れない。
    #[test]
    fn the_body_is_capped_and_skips_the_description() {
        // 段落は別々の文にする（同じ段落は 1 回しか入れないので）。
        let (a, i, u) = ("あ".repeat(500), "い".repeat(500), "う".repeat(500));
        let page = format!(
            "<p>説明と同じ段落なので本文には入れません。長さは三十字を超えています。</p><p>{a}。</p><p>{i}。</p><p>{u}。</p>"
        );
        let body = body_of(
            &page,
            "説明と同じ段落なので本文には入れません。長さは三十字を超えています。",
        );
        assert_eq!(body.chars().count(), BODY_CHARS);
        assert!(body.starts_with("あああ"));
        // 材料が足りなければ is_enough は偽。
        let thin = extract_material("https://example.com/b", "<p>短い本文</p>");
        assert!(!thin.is_enough());
    }

    /// 一覧のドメインと、その下のサブドメインだけを許す（似た名前・読めない URL は許さない）。
    #[test]
    fn trusted_domains_match_the_domain_and_its_subdomains() {
        let t = TrustedDomains::only(&["nikkei.com", ".GO.JP."]);
        assert!(t.allows_url("https://www.nikkei.com"));
        assert!(t.allows_url("https://nikkei.com/article/x"));
        assert!(t.allows_url("https://WWW.Nikkei.COM./x"));
        assert!(t.allows_url("https://www.mof.go.jp/"));
        assert!(!t.allows_url("https://nikkei.com.example.net/"));
        assert!(!t.allows_url("https://fakenikkei.com/"));
        assert!(!t.allows_url("https://news.yahoo.co.jp/articles/x"));
        assert!(!t.allows_url(""));
        assert!(!t.allows_url("https://[broken"));
        assert!(TrustedDomains::all().allows_url("https://anything.example/"));
    }

    /// 既定の一覧に、環境変数で足し引きする（`*` を足すと絞らない）。
    #[test]
    fn trusted_domains_come_from_the_defaults_and_the_environment() {
        let env = |add: &'static str, remove: &'static str| {
            sycs_core::env::Env::from_fn(move |k| match k {
                "NEWS_TRUSTED_DOMAINS_ADD" => Some(add.to_string()),
                "NEWS_TRUSTED_DOMAINS_REMOVE" => Some(remove.to_string()),
                _ => None,
            })
        };
        let plain = TrustedDomains::from_env(&env("", ""));
        assert!(plain.allows_url("https://www3.nhk.or.jp/news/"));
        assert!(plain.allows_url("https://jp.reuters.com/"));
        assert!(!plain.allows_url("https://news.yahoo.co.jp/"));
        let changed = TrustedDomains::from_env(&env("news.yahoo.co.jp, Example.org", "nhk.or.jp"));
        assert!(changed.allows_url("https://news.yahoo.co.jp/pickup/1"));
        assert!(changed.allows_url("https://www.example.org/"));
        assert!(!changed.allows_url("https://www3.nhk.or.jp/news/"));
        assert!(changed.allows_url("https://www.nikkei.com/"));
        assert!(TrustedDomains::from_env(&env("*", "")).allows_url("https://blog.example/"));
        // 既定の一覧は、どれも正しい形（小文字・前後に . が無い）。
        for d in DEFAULT_TRUSTED_DOMAINS {
            assert_eq!(normalize_domain(d), *d);
            assert!(d.contains('.'), "{d}");
        }
    }

    /// 概要は媒体の説明。見出し・RSS の説明と同じことしか書いていなければ空。
    #[test]
    fn the_summary_skips_a_description_that_repeats_the_headline() {
        let (title, desc) = ("金価格が急落", "市場は様子見。");
        assert_eq!(
            summary_from(
                title,
                desc,
                "  金価格が年初来高値から34%下落した。利上げが重荷。 "
            ),
            "金価格が年初来高値から34%下落した。利上げが重荷。"
        );
        assert_eq!(summary_from(title, desc, "金価格が急落。"), "");
        assert_eq!(summary_from(title, desc, " 金価格が急落 "), "");
        assert_eq!(summary_from(title, desc, "市場は様子見"), "");
        assert_eq!(summary_from(title, desc, "   "), "");
        // 見出しを含んでいても、足していることがあれば載せる。
        assert_eq!(
            summary_from(title, desc, "金価格が急落。ドル高が重荷。"),
            "金価格が急落。ドル高が重荷。"
        );
        // 上限で切る。
        let long = "あ".repeat(SUMMARY_MAX_CHARS + 10);
        assert_eq!(
            summary_from(title, desc, &long).chars().count(),
            SUMMARY_MAX_CHARS
        );
    }

    /// 文字コードは見出しの charset が先、無ければ <meta>、どちらも無ければ UTF-8。知らない名前は読まない。
    #[test]
    fn the_page_encoding_follows_the_declaration() {
        use encoding_rs::{EUC_JP, SHIFT_JIS, UTF_8};
        assert_eq!(page_encoding("text/html; charset=UTF-8", ""), Some(UTF_8));
        assert_eq!(
            page_encoding("text/html", r#"<meta charset="utf-8">"#),
            Some(UTF_8)
        );
        assert_eq!(page_encoding("text/html", "<html>"), Some(UTF_8));
        assert_eq!(
            page_encoding("text/html; charset=Shift_JIS", ""),
            Some(SHIFT_JIS)
        );
        assert_eq!(
            page_encoding(
                "text/html",
                r#"<meta http-equiv="Content-Type" content="text/html; charset=EUC-JP">"#
            ),
            Some(EUC_JP)
        );
        // 見出しが先（ページの <meta> と食い違っても）。Windows の名前も Shift_JIS の仲間。
        assert_eq!(
            page_encoding(
                "text/html; charset=windows-31j",
                r#"<meta charset="utf-8">"#
            ),
            Some(SHIFT_JIS)
        );
        // UTF-16 と書いてあっても UTF-8 として読む（HTML の決まり）。
        assert_eq!(page_encoding("text/html; charset=utf-16", ""), Some(UTF_8));
        assert_eq!(page_encoding("text/html; charset=x-no-such", ""), None);
    }
}
