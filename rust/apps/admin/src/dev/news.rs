//! 開発者パネルのニュースの即時送信（`news_send`）が使う、記事の取得と要約。Python の `services/news_service.py` の
//! `_fetch_articles`・`_parse_rss`・`_strip_html`・`_format_pub_date`・`_normalize_summary_text`・`_summarize_article`。
//!
//! **Bot の `rust/apps/bot/src/news.rs` の、serenity を使わない部分の写し**（Bot の版は Python の基準
//! `rust/apps/bot/tests/fixtures/news/` で確かめてある。この写しも同じ基準で確かめる: `tests/dev_news_golden.rs`）。
//! Bot の `news.rs` は serenity（Embed・チャンネル）と設定の書き戻しも抱えているので、管理画面からはそのまま読めない。
//! Groq の呼び方（[`crate::groq`]）・日付の読み方（[`crate::email_date`]）・実体参照の戻し方（[`crate::html_unescape`]）
//! は、Bot と同じソースのファイルを読んでいる（写していない。`lib.rs` の説明）。共有の crate ができたら、この写しは
//! 消してそちらを使う（HANDBACK に書いた）。
//!
//! Bot の版と違うところ:
//!
//! - 時刻帯の書いていない日付は、渡した時差（本番は日本時間。[`jst`]）の時刻として読む。Bot は「その場の時刻帯」と
//!   「UTC」を選ぶ。本番の TZ（Asia/Tokyo）は夏時間が無いので、日本時間の固定の時差と同じ答えになる
//! - 要約を覚えておく鍵は「リンク|題|説明」の文字そのもの（Bot と Python はその md5。外からは見えない）
//! - RSS を取る口は環境変数のプロキシを使わない（Python の aiohttp の `trust_env=False` と同じ。Bot は使う）
//! - 送り先の Embed は作らない（管理画面の送り方は Python の `news_send` が組む辞書。[`crate::dev::remote`]）

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{
    Duration as ChronoDuration, FixedOffset, LocalResult, NaiveDateTime, Offset, TimeZone,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Value, json};
use sycs_core::env::Env;
use sycs_core::ttl_cache::TtlCache;
use tracing::{error, warn};

use crate::groq::{Groq, python_is_space};
use crate::{email_date, html_unescape};

/// 説明の上限（文字）。
pub const DESC_MAX_CHARS: usize = 300;
/// 要約の上限（文字）。
pub const SUMMARY_MAX_CHARS: usize = 400;
/// RSS を取るときの待ち時間（`aiohttp.ClientTimeout(total=15)`）。
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// RSS を取るときに名乗る名前（`_HEADERS`）。
pub const USER_AGENT: &str = "Mozilla/5.0 (compatible; DiscordBot/1.0)";
/// Google News の場所。
pub const RSS_BASE: &str = "https://news.google.com";
/// Groq の用途の名前（`_GROQ_BUCKET`）。
pub const BUCKET: &str = "news_summary";
/// 要約の 1 回の送信の上限（`get_groq_client(timeout=20.0, …)`）。
pub const SUMMARY_TIMEOUT: Duration = Duration::from_secs(20);
/// 要約に使うモデルの既定（`NEWS_SUMMARY_MODEL`）。
pub const DEFAULT_SUMMARY_MODEL: &str = "openai/gpt-oss-120b";
/// 要約を覚えておく長さ（6 時間）と件数（`_summary_cache`）。
const SUMMARY_CACHE_TTL_SECONDS: f64 = 6.0 * 3600.0;
const SUMMARY_CACHE_MAX: usize = 1000;
/// 日本時間の時差（秒。Python の `config.JST`）。
const JST_SECONDS: i32 = 9 * 3600;
/// 要約のシステムへの指示。
pub const SUMMARY_SYSTEM_PROMPT: &str = "あなたはニュース要約アシスタントです。事実のみを簡潔に日本語で要約してください。推測・断定・誇張表現は避け、400文字以内で出力してください。前置きや箇条書き記号は不要です。";

/// 日本時間（`config.JST`。時刻帯の書いていない日付の読み方にも使う。モジュールの説明）。
pub fn jst() -> FixedOffset {
    FixedOffset::east_opt(JST_SECONDS).expect("日本時間の時差")
}

/// 設定。
#[derive(Clone, Debug)]
pub struct NewsConfig {
    /// 要約に使うモデル（`NEWS_SUMMARY_MODEL`）。
    pub summary_model: String,
    /// RSS を取りに行く場所（本番は Google News。テストで偽物に向ける）。
    pub rss_base: String,
    /// RSS を取るときの待ち時間。
    pub fetch_timeout: Duration,
    /// 時刻帯の書いていない日付を、どの時差の時刻として読むか（本番は [`jst`]）。
    pub naive_offset: FixedOffset,
}

impl NewsConfig {
    /// 環境変数から読む（空の `NEWS_SUMMARY_MODEL` は既定のモデルにする。Bot と同じ。Python は空のまま送って失敗する）。
    pub fn from_env(env: &Env) -> Self {
        Self {
            summary_model: env.string("NEWS_SUMMARY_MODEL", DEFAULT_SUMMARY_MODEL),
            rss_base: RSS_BASE.into(),
            fetch_timeout: FETCH_TIMEOUT,
            naive_offset: jst(),
        }
    }
}

/// RSS の記事 1 件。Python の `_parse_rss` が作る辞書と同じ中身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Article {
    /// 題（最後の ` - 配信元` を除いたもの）。
    pub title: String,
    /// 記事へのリンク。
    pub link: String,
    /// 公開日時（書いてあるまま）。
    pub pub_date: String,
    /// 説明（タグを落としたもの。題と同じ始まりなら空）。
    pub desc: String,
    /// 配信元の名前。
    pub source: String,
    /// 配信元のサイト（`sourceUrl`。管理画面の送り方では使わない）。
    pub source_url: String,
}

/// Python の `urllib.parse.quote`（英数字と `_.-~/` 以外を `%XX` にする）。
const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~')
    .remove(b'/');

/// 行き先の `q=` の値。Python は `quote()` で作り、aiohttp（yarl）が送るときに `?:@!$'()*,` を元の文字に
/// 戻す。こちらは `'` だけ `%27` のまま送る（reqwest が `'` を `%27` に直すため。意味は同じ）。
const RSS_QUERY: &AsciiSet = &QUOTE
    .remove(b'?')
    .remove(b':')
    .remove(b'@')
    .remove(b'!')
    .remove(b'$')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b',');

/// RSS の行き先。Python の `_RSS_BASE.format(query=quote(query))`（を aiohttp が送る形）。
pub fn rss_url(base: &str, query: &str) -> String {
    format!(
        "{}/rss/search?q={}&hl=ja&gl=JP&ceid=JP:ja",
        base.trim_end_matches('/'),
        utf8_percent_encode(query, RSS_QUERY)
    )
}

/// Python の `\s`（文字列の正規表現）。Rust の `\s` に区切りの制御文字（U+001C〜U+001F）を足したもの。
const PY_SPACE: &str = r"[\s\x1C-\x1F]";

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").expect("正しい正規表現"));
static SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{PY_SPACE}+")).expect("正しい正規表現"));
static BLANKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").expect("正しい正規表現"));
static EMPTY_LINES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n{3,}").expect("正しい正規表現"));
static SUMMARY_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("^要約[:：]{PY_SPACE}*")).expect("正しい正規表現"));

fn strip(text: &str) -> &str {
    text.trim_matches(python_is_space)
}

fn first_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// HTML のタグと実体参照を落として、ただの文にする。Python の `_strip_html`。
///
/// 上限を超えたら、上限までの最後の空白で切って「…」を付ける（空白が無ければ上限で切る）。
pub fn strip_html(raw: &str, max_chars: usize) -> String {
    let text = html_unescape::unescape(raw);
    let text = TAG.replace_all(&text, " ");
    let text = SPACES.replace_all(&text, " ");
    let text = strip(&text);
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head = first_chars(text, max_chars);
    let head = head.rsplit_once(' ').map_or(head, |(before, _)| before);
    format!("{head}…")
}

/// 公開日時を「2026年11月27日 10:23」（日本時間）にする。読めなければそのまま返す。Python の `_format_pub_date`。
/// `naive` は時刻帯の書いていない日付の時差（本番は [`jst`]）。
pub fn format_pub_date(raw: &str, naive: FixedOffset) -> String {
    jst_of(raw, naive).map_or_else(
        || raw.to_string(),
        |at| {
            use chrono::{Datelike, Timelike};
            format!(
                "{}年{}月{}日 {}:{:02}",
                at.year(),
                at.month(),
                at.day(),
                at.hour(),
                at.minute()
            )
        },
    )
}

/// Python の datetime が表せる範囲（1〜9999 年）か。
fn in_python_range(at: &NaiveDateTime) -> bool {
    use chrono::Datelike;
    (1..=9999).contains(&at.year())
}

fn jst_of(raw: &str, naive: FixedOffset) -> Option<NaiveDateTime> {
    let parsed = email_date::parse(raw)?;
    let utc = match parsed.offset_seconds {
        Some(offset) => parsed
            .local
            .checked_sub_signed(ChronoDuration::seconds(i64::from(offset)))?,
        // 時刻帯が書いていなければ、渡した時差の時刻として読む（Python の astimezone は地方時。本番は日本時間）。
        None => naive_to_utc(&naive, parsed.local)?,
    };
    let at = utc.checked_add_signed(ChronoDuration::seconds(i64::from(JST_SECONDS)))?;
    (in_python_range(&utc) && in_python_range(&at)).then_some(at)
}

/// 時刻帯の書いていない日時を、その時刻帯の時刻として UTC に直す。Python の `datetime.astimezone`
/// （時刻帯なしの日時に対するもの）と同じ決め方（Bot の `naive_to_utc` の写し）:
///
/// - まず「書いてある日時を UTC とみなした時刻」をその時刻帯の時刻に直す。それが 9999 年を超えると失敗する
/// - 2 回ある時刻（夏時間の終わり）は、先に来る方
/// - 無い時刻（夏時間の始まりで飛ばされた時刻）は、飛ぶ前の時刻帯で読む
fn naive_to_utc<Tz: TimeZone>(zone: &Tz, local: NaiveDateTime) -> Option<NaiveDateTime> {
    let seconds =
        |offset: Tz::Offset| ChronoDuration::seconds(i64::from(offset.fix().local_minus_utc()));
    let probe = local.checked_add_signed(seconds(zone.offset_from_utc_datetime(&local)))?;
    if !in_python_range(&probe) {
        return None;
    }
    let offset = match zone.offset_from_local_datetime(&local) {
        LocalResult::Single(offset) => offset,
        // 先に来る方は、UTC からのずれが大きい方（chrono が返す 2 つの並びは、時間の順とは限らない）。
        LocalResult::Ambiguous(a, b) => {
            if a.fix().local_minus_utc() >= b.fix().local_minus_utc() {
                a
            } else {
                b
            }
        }
        LocalResult::None => {
            zone.offset_from_utc_datetime(&local.checked_sub_signed(ChronoDuration::days(1))?)
        }
    };
    local.checked_sub_signed(seconds(offset))
}

/// 要約を表示用に整える。Python の `_normalize_summary_text`。
///
/// 空白の並びを 1 つに、3 行以上の空行を 2 行に、先頭の「要約:」を落とす。上限を超えたら「…」で切る
/// （指示しても守らないことがあるので、必ず Embed の項目に収める）。
pub fn normalize_summary(text: &str, max_chars: usize) -> String {
    let clean = strip(text);
    let clean = BLANKS.replace_all(clean, " ");
    let clean = EMPTY_LINES.replace_all(&clean, "\n\n");
    let clean = SUMMARY_PREFIX.replace(&clean, "");
    if clean.chars().count() <= max_chars {
        return clean.into_owned();
    }
    let head = first_chars(&clean, max_chars.saturating_sub(1));
    format!("{}…", head.trim_end_matches(python_is_space))
}

/// 文字コードに合わせて文字にする。読めない文字コードなら `None`。
///
/// XML の読み手（expat）がそのまま読める UTF-8・US-ASCII・ISO-8859-1・UTF-16 だけを読む。
fn decode_xml(raw: &[u8]) -> Option<String> {
    let utf16 = |bytes: &[u8], big: bool| {
        let (pairs, rest) = bytes.as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|p| {
                if big {
                    u16::from_be_bytes(*p)
                } else {
                    u16::from_le_bytes(*p)
                }
            })
            .collect();
        rest.is_empty()
            .then(|| String::from_utf16(&units).ok())
            .flatten()
    };
    match raw {
        [0xEF, 0xBB, 0xBF, rest @ ..] => return String::from_utf8(rest.to_vec()).ok(),
        [0xFF, 0xFE, rest @ ..] => return utf16(rest, false),
        [0xFE, 0xFF, rest @ ..] => return utf16(rest, true),
        [b'<', 0, ..] => return utf16(raw, false),
        [0, b'<', ..] => return utf16(raw, true),
        _ => {}
    }
    static DECLARED: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(r#"^<\?xml[^>]*?encoding\s*=\s*["']([A-Za-z0-9._-]+)["']"#)
            .expect("正しい正規表現")
    });
    let declared = DECLARED
        .captures(raw)
        .and_then(|c| c.get(1))
        .map(|m| String::from_utf8_lossy(m.as_bytes()).to_ascii_lowercase());
    match declared.as_deref() {
        None | Some("utf-8") => String::from_utf8(raw.to_vec()).ok(),
        Some("us-ascii") => raw
            .is_ascii()
            .then(|| String::from_utf8(raw.to_vec()).ok())
            .flatten(),
        Some("iso-8859-1") => Some(raw.iter().map(|b| char::from(*b)).collect()),
        Some(_) => None,
    }
}

/// 要素の文字（最初の子要素より前）。Python の `Element.text`（コメントは飛ばす）。
fn text_of(node: roxmltree::Node<'_, '_>) -> String {
    let mut text = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            text.push_str(child.text().unwrap_or(""));
        }
    }
    text
}

/// 名前空間の無い、その名前の要素か（Python の `find("item")` は、名前空間つきの要素には当たらない）。
fn is_named(node: &roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

/// その名前の最初の子要素。Python の `Element.find(name)`。
fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|n| is_named(n, name))
}

/// RSS のバイト列から記事の一覧を作る。読めなければ空。Python の `_parse_rss`。
pub fn parse_rss(raw: &[u8]) -> Vec<Article> {
    let Some(text) = decode_xml(raw) else {
        error!("[news_service] RSS parse error: 読めない文字コードです");
        return Vec::new();
    };
    let doc = match roxmltree::Document::parse(&text) {
        Ok(doc) => doc,
        Err(e) => {
            error!("[news_service] RSS parse error: {e}");
            return Vec::new();
        }
    };
    let Some(channel) = child(doc.root_element(), "channel") else {
        return Vec::new();
    };
    let mut articles = Vec::new();
    for item in channel.children().filter(|n| is_named(n, "item")) {
        let (Some(title_el), Some(link_el)) = (child(item, "title"), child(item, "link")) else {
            continue;
        };
        // 題に「 - 配信元」が付いていることがあるので、最後の区切りで分ける。
        let full_title = text_of(title_el);
        let full_title = strip(&full_title);
        let (title, source_from_title) = full_title.rsplit_once(" - ").unwrap_or((full_title, ""));
        let source_el = child(item, "source");
        let source = match source_el {
            Some(el) => strip(&text_of(el)).to_string(),
            None => source_from_title.to_string(),
        };
        // <source url="https://..."> に配信元のサイトが入っている（記事へのリンクとは別物）。
        let source_url = source_el
            .and_then(|el| el.attribute("url"))
            .map(|u| strip(u).to_string())
            .unwrap_or_default();
        let desc_raw = child(item, "description").map(text_of).unwrap_or_default();
        let mut desc = strip_html(&desc_raw, DESC_MAX_CHARS);
        // 題と同じ始まりなら説明にしない（Google News の説明は題の繰り返しであることが多い）。
        let title_head: String = title.to_lowercase().chars().take(30).collect();
        if desc.to_lowercase().starts_with(&title_head) {
            desc.clear();
        }
        articles.push(Article {
            title: title.to_string(),
            link: strip(&text_of(link_el)).to_string(),
            pub_date: child(item, "pubDate").map(text_of).unwrap_or_default(),
            desc,
            source,
            source_url,
        });
    }
    articles
}

/// Groq に渡す記事の文。渡すものが無ければ `None`。Python の `_summarize_article` の前半。
///
/// 中身が空の行（「配信元:」だけ）は落とす。行が `:` で終わるかで見ているので、題が `:` で終わる記事は
/// 題の行も落ちる（Python と同じ）。
pub fn source_text(article: &Article) -> Option<String> {
    let lines = [
        format!("タイトル: {}", article.title),
        format!("配信元: {}", article.source),
        format!("本文抜粋: {}", article.desc),
        format!("URL: {}", article.link),
    ];
    let kept: Vec<&str> = lines
        .iter()
        .map(|l| strip(l))
        .filter(|l| !l.is_empty() && !l.ends_with(':'))
        .collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

/// 要約を覚えておく鍵（リンク・題・説明のどれが違っても別の要約。Python は `_url_hash` で md5 にする）。
pub fn summary_key(article: &Article) -> String {
    format!("{}|{}|{}", article.link, article.title, article.desc)
}

/// Groq へ送る本文。
pub fn summary_request(model: &str, text: &str) -> Value {
    json!({
        "model": model,
        "temperature": 0.2,
        "messages": [
            {"role": "system", "content": SUMMARY_SYSTEM_PROMPT},
            {"role": "user", "content": text},
        ],
    })
}

/// プロセスの中の時刻（秒）。Python の `time.monotonic()`。
fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// ニュースを取って要約する口。1 つを使い回す（要約を覚えておくため。Python の `_summary_cache` はプロセスに 1 つ）。
pub struct News {
    config: NewsConfig,
    http: reqwest::Client,
    groq: Arc<Groq>,
    summaries: Mutex<TtlCache<String, String>>,
}

impl std::fmt::Debug for News {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("News")
            .field("config", &self.config)
            .field("groq_key", &self.groq.has_key())
            .finish_non_exhaustive()
    }
}

impl News {
    /// 作る。Groq は 1 つを使い回す（用途ごとの枠を共有するため）。
    pub fn new(config: NewsConfig, groq: Arc<Groq>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.fetch_timeout)
            .user_agent(USER_AGENT)
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            groq,
            summaries: Mutex::new(TtlCache::new(SUMMARY_CACHE_TTL_SECONDS, SUMMARY_CACHE_MAX)),
        }
    }

    /// 時刻帯の書いていない日付の時差。
    pub fn naive_offset(&self) -> FixedOffset {
        self.config.naive_offset
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, TtlCache<String, String>> {
        self.summaries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Google News の RSS を取って読む。通信の失敗も読めない XML も空にする。Python の `_fetch_articles`。
    pub async fn fetch_articles(&self, query: &str) -> Vec<Article> {
        let url = rss_url(&self.config.rss_base, query);
        let mut sent = self.http.get(&url).send().await;
        // 応答の前に接続が切れたら、もう 1 回だけ送り直す（Bot と同じ。Python が使う aiohttp と同じ）。
        let dropped = |e: &reqwest::Error| !e.is_timeout() && (e.is_connect() || e.is_request());
        if sent.as_ref().is_err_and(dropped) {
            sent = self.http.get(&url).send().await;
        }
        let raw = match sent {
            Ok(response) if response.status().as_u16() != 200 => {
                warn!(
                    "[news_service] RSS fetch status={} query={query}",
                    response.status().as_u16()
                );
                return Vec::new();
            }
            Ok(response) => match response.bytes().await {
                Ok(raw) => raw,
                Err(e) => {
                    error!("[news_service] RSS fetch error query={query}: {e}");
                    return Vec::new();
                }
            },
            Err(e) => {
                error!("[news_service] RSS fetch error query={query}: {e}");
                return Vec::new();
            }
        };
        // 読むのは CPU の仕事なので、別のスレッドでする（Python の asyncio.to_thread）。
        tokio::task::spawn_blocking(move || parse_rss(&raw))
            .await
            .unwrap_or_else(|e| {
                error!("[news_service] RSS parse error: {e}");
                Vec::new()
            })
    }

    /// Groq で 400 文字までの要約を作る。鍵が無い・失敗したときは空（要約なしで送る）。
    /// Python の `_summarize_article`。
    pub async fn summarize(&self, article: &Article) -> String {
        let Some(text) = source_text(article) else {
            return String::new();
        };
        let key = summary_key(article);
        if let Some(cached) = self.cache().get(&key, monotonic()) {
            return cached;
        }
        if !self.groq.has_key() {
            return String::new();
        }
        let body = summary_request(&self.config.summary_model, &text);
        let response = match self
            .groq
            .chat_completion(BUCKET, SUMMARY_TIMEOUT, &body)
            .await
        {
            Ok(response) => response,
            Err(e) => {
                warn!("[news_service] summarize failed url={}: {e}", article.link);
                return String::new();
            }
        };
        // 答えの文が無い（null）ときは空。文字列でないものも空にする。
        let content = response["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("");
        let summary = normalize_summary(content, SUMMARY_MAX_CHARS);
        if !summary.is_empty() {
            self.cache().set(key, summary.clone(), monotonic());
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 写しの元（Bot の news.rs）と、定数と問いの文が同じであること（片方だけ直すと答えが割れる）。
    #[test]
    fn the_copy_matches_the_bot() {
        let bot = include_str!("../../../bot/src/news.rs");
        for line in [
            "pub const DESC_MAX_CHARS: usize = 300;",
            "pub const SUMMARY_MAX_CHARS: usize = 400;",
            "pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);",
            "pub const USER_AGENT: &str = \"Mozilla/5.0 (compatible; DiscordBot/1.0)\";",
            "pub const BUCKET: &str = \"news_summary\";",
            "pub const SUMMARY_TIMEOUT: Duration = Duration::from_secs(20);",
            "pub const DEFAULT_SUMMARY_MODEL: &str = \"openai/gpt-oss-120b\";",
            "const SUMMARY_CACHE_TTL_SECONDS: f64 = 6.0 * 3600.0;",
            "const SUMMARY_CACHE_MAX: usize = 1000;",
        ] {
            assert!(bot.contains(line), "Bot の news.rs と違う: {line}");
        }
        assert!(bot.contains(&format!(
            "pub const SUMMARY_SYSTEM_PROMPT: &str = \"{SUMMARY_SYSTEM_PROMPT}\";"
        )));
        let python = include_str!("../../../../../services/news_service.py");
        assert!(python.contains("_NEWS_SUMMARY_CACHE_TTL_SEC = 6 * 3600"));
        assert!(python.contains("max_entries=1000"));
        assert!(python.contains("timeout=aiohttp.ClientTimeout(total=15)"));
        assert!(python.contains("get_groq_client(timeout=20.0, bucket=_GROQ_BUCKET)"));
    }

    /// 時刻帯の書いていない日付は、渡した時差の時刻として読むこと（本番は日本時間）。
    #[test]
    fn naive_dates_use_the_given_offset() {
        let utc = FixedOffset::east_opt(0).unwrap();
        assert_eq!(
            format_pub_date("Fri, 27 Nov 2026 01:23:45 GMT", jst()),
            "2026年11月27日 10:23"
        );
        assert_eq!(
            format_pub_date("Fri, 27 Nov 2026 10:00:00", jst()),
            "2026年11月27日 10:00"
        );
        assert_eq!(
            format_pub_date("Fri, 27 Nov 2026 01:00:00", utc),
            "2026年11月27日 10:00"
        );
        assert_eq!(format_pub_date("あとで", jst()), "あとで");
        // 日本時間で 9999 年を超えるものは、そのまま返す（Python は OverflowError）。
        let late = "Fri, 31 Dec 9999 20:00:00";
        assert_eq!(format_pub_date(late, jst()), late);
    }

    /// 要約の鍵は、リンク・題・説明のどれが違っても変わり、配信元では変わらないこと。
    #[test]
    fn the_summary_key_covers_link_title_and_description() {
        let base = Article {
            title: "t".into(),
            link: "l".into(),
            pub_date: String::new(),
            desc: String::new(),
            source: String::new(),
            source_url: String::new(),
        };
        assert_eq!(summary_key(&base), "l|t|");
        let mut other = base.clone();
        other.source = "s".into();
        assert_eq!(summary_key(&other), summary_key(&base));
        other.desc = "d".into();
        assert_ne!(summary_key(&other), summary_key(&base));
    }

    /// 既定の設定（環境変数が無いとき・空のとき）。
    #[test]
    fn the_defaults_match_python() {
        let c = NewsConfig::from_env(&Env::from_fn(|_| None));
        assert_eq!(c.summary_model, "openai/gpt-oss-120b");
        assert_eq!(c.rss_base, "https://news.google.com");
        assert_eq!(c.fetch_timeout, Duration::from_secs(15));
        assert_eq!(c.naive_offset.local_minus_utc(), 9 * 3600);
        let c = NewsConfig::from_env(&Env::from_fn(|k| {
            (k == "NEWS_SUMMARY_MODEL").then(|| "other/model".to_string())
        }));
        assert_eq!(c.summary_model, "other/model");
    }
}
