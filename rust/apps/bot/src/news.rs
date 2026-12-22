//! ニュースの配信。Python の `services/news_service.py`。
//!
//! 設定はギルドの `news_feeds`（フィードの ID → `channel_id`・`query`・`interval`〔分〕・`last_run`・
//! `seen_hashes`）。5 分ごと（と、管理画面からの依頼 `news_feeds`）に全ギルド・全フィードを巡回し、
//! `interval` が経ったフィードだけ Google News の RSS を取りに行く。まだ送っていない記事（リンクの md5 で
//! 覚える）を新しい方から 5 件まで選び、**古い順に** Embed で送る（RSS は新しい順なので、そのまま送ると
//! チャンネルの中で時系列が逆になる）。記事の媒体が自分で書いた説明（`og:description` など）を「記事の概要」として
//! 付ける（[`crate::news_source`]。Groq は使わない）。巡回のあと、
//! 取得に失敗していても `last_run` を書き、`seen_hashes` は直近 300 件だけ残す（[`SEEN_KEEP`]）。
//!
//! 送れなかった記事は「送った」に入れないので、次の巡回でまた送ろうとする（Python と同じ）。
//!
//! 概要を尋ねる先（Google）に回数の制限（429）で断られた記事は、概要なしで先に送り、10 分後・30 分後・1 時間後に
//! 取り直して、取れたら送ったメッセージを編集して付け足す（[`add_late_summaries`]。2026-12-22 に本人が決めた）。待っている
//! 記事はメモリの上だけで、Bot を起こし直すと消える（その記事は概要なしのまま）。
//!
//! # Python と揃えてあるもの
//!
//! - 行き先: `quote()` で作った URL を aiohttp が送り直す形まで同じ（`' ` だけ `%27` のまま送る。意味は同じ）
//! - RSS の読み方（`xml.etree`）: `channel` の直下の `item`、名前空間つきは読まない、子要素より前の文字だけ、
//!   題の最後の ` - ` から後ろを配信元にする、説明は実体参照とタグを落として 300 文字、題と同じ始まりなら消す
//! - 日付の読み方（`email.utils`）と書き方、要約の整え方、favicon の URL、Embed の形
//! - 概要の整え方（Python の要約の整え方と同じ。Python の頃は Groq の要約だった。下の「違うところ」）
//!
//! # Python と違うところ（どれも安全な側）
//!
//! - 設定が壊れている（`interval` が数でない、など）とき、Python は例外で**巡回ごと止まる**（ほかのギルドも
//!   送られない）。こちらはそのフィードだけ飛ばして警告する
//! - RSS の文字コード: UTF-8・US-ASCII・ISO-8859-1・UTF-16 だけ読む（Python はほかの 1 バイトの文字コードも
//!   読み、Shift_JIS などでは例外で巡回ごと止まる）。DTD のある XML は読まない（Python は内部の実体を展開する）
//! - 書き戻すとき、ギルドの設定が消えていたら何もしない（Python は空のギルドを作り直す）
//! - 要約: Python の頃は、RSS の見出し・配信元・説明だけを Groq に渡して要約させていた（記事の中身は渡っておらず、
//!   見出しから推し量った文になっていた）。2026-12-21 から、Google News の転送用の URL を元の記事に直し、媒体が
//!   書いた説明をそのまま載せる（本人が決めた。Groq の 1 日の上限も使わない）。取れなければ概要なしで送る

use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{
    Duration as ChronoDuration, Local, LocalResult, NaiveDateTime, Offset, TimeZone, Utc,
};
use md5::{Digest, Md5};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Value, json};
use serenity::all::{
    Cache, ChannelId, CreateEmbed, CreateEmbedAuthor, CreateEmbedFooter, CreateMessage,
    EditMessage, GuildId, Http, MessageId,
};
use sycs_core::env::Env;
use sycs_core::settings::{Settings, SettingsCache};
use sycs_core::url_safety;
use tracing::{error, info, warn};

use crate::groq::{python_float, python_is_space};
use crate::news_source::{self, ArticleSource, Miss, SourceConfig, TrustedDomains};
use crate::{email_date, html_unescape, log_channel};

/// 巡回の間隔（1 分。分の変わり目に合わせて回す。[`sleep_until_next_tick`]）。
///
/// 以前は Python の news_feed_task と同じ 5 分おきで、各フィードは「前に取った時刻から interval 分」で番が来た
/// ので、取りに行く時刻が Bot の起動した時刻に引きずられていた（19:39 に起動すると 20:39・21:39…）。いまは
/// 時計の区切り（[`feed_turn`]）で番を決めるので、区切りを過ぎた最初の 1 分で取りに行けるよう、1 分おきに見る。
pub const INTERVAL: Duration = Duration::from_secs(60);
/// 回数の制限（429）が来た回のあと、次の巡回まで待つ時間（同じ相手へすぐ取りに行かない）。
pub const THROTTLED_BACKOFF: Duration = Duration::from_secs(300);
/// 区切りを数える時刻帯（日本時間。夏時間は無い）。60 分なら毎時 0 分、120 分なら 0・2・4…時の 0 分、1440 分なら 0 時。
pub const SLOT_UTC_OFFSET_SECONDS: f64 = 9.0 * 3600.0;
/// 概要を取り直す時刻（記事を送ってからの秒数。10 分後・30 分後・1 時間後）。全部断られたら諦める。
pub const LATE_SUMMARY_AFTER_SECONDS: [f64; 3] = [600.0, 1800.0, 3600.0];
/// 1 回の巡回で 1 フィードから送る記事の上限。
pub const MAX_PER_RUN: usize = 5;
/// 覚えておく「送った記事」の数（Python の `NEWS_SEEN_HASHES_KEEP`）。
///
/// **フィードが一度に返す記事の数より多くなければならない。** 少ないと、古い記事の印から押し出されて
/// 「まだ送っていない」に戻り、巡回のたびに同じ記事を送り直し続ける。Google News の RSS は 1 回に
/// 100〜106 件ほど返すので、以前の 100 件では実際にこれが起きうる。余裕を持たせて 300 件。
pub const SEEN_KEEP: usize = 300;
/// `interval` が無いときの分数。
pub const DEFAULT_INTERVAL_MINUTES: i64 = 60;
/// 間隔の下限（分）。管理画面も 60〜1440 分しか受け付けない。以前の設定で短い（0 以下も含む）フィードは、
/// 60 分として回す（巡回は 1 分おきなので、短いままだと Google News を叩きすぎて 429 に当たる）。
pub const MIN_INTERVAL_MINUTES: i64 = 60;
/// 説明の上限（文字）。
pub const DESC_MAX_CHARS: usize = 300;
/// 記事の概要の上限（文字）。
pub const SUMMARY_MAX_CHARS: usize = 400;
/// RSS を取るときの待ち時間。
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// RSS を取るときに名乗る名前（ふつうのブラウザの名前）。
///
/// 以前は Python の頃と同じ `Mozilla/5.0 (compatible; DiscordBot/1.0)` だった。Google News はボットと名乗る取り方を
/// 厳しく数え、本番で 429 が出た（2026-12-02）ので、ブラウザの名前にした。
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// 1 回の巡回で、フィードとフィードのあいだに空ける時間（同じ相手〔Google News〕へ続けて取りに行かない）。
pub const FETCH_SPACING: Duration = Duration::from_secs(5);
/// フィードごとに、区切りから取りに行く時刻をずらす幅（分）。
///
/// 区切り（毎時 0 分など）にそろえると、全部のフィードが同じ 1 分に番になり、[`FETCH_SPACING`] おきに続けて
/// Google News を取りに行くので 429 に当たった（2026-12-02）。フィードごとに 0〜9 分のどれかへ散らす
/// （どの分かはギルドとフィードの ID で決まり、毎回同じ。[`stagger_seconds`]）。間隔の下限（60 分）より短いこと。
pub const STAGGER_MINUTES: i64 = 10;
// ずらしは間隔の下限より短くないと、次の区切りの番を飛ばす（コンパイルのときに確かめる）。
const _: () = assert!(STAGGER_MINUTES < MIN_INTERVAL_MINUTES);
/// Google News の場所。
pub const RSS_BASE: &str = "https://news.google.com";
/// 記事の概要の項目の名前（媒体が自分で書いた説明。以前は Groq の要約で「要約 (Groq)」）。
pub const SUMMARY_FIELD_NAME: &str = "記事の概要";
/// Embed の色（discord.py の `Color.blue()`）。
pub const BLUE: u32 = 0x34_98_DB;
/// フッターに付ける Bot のアイコン。Python の `config.BOT_ICON_URL`。
pub const BOT_ICON_URL: &str = "https://cdn.discordapp.com/avatars/1350672236612288633/9d80744c9723eba8795a7eb3659552b3.webp?size=1024";

/// 前に取った時刻のあとに、時計の区切りを 1 つ以上またいだか（番が来たか）。
///
/// 区切りは日本時間で interval 分ごと（60 分なら毎時 0 分、120 分なら 0・2・4…時の 0 分、1440 分なら 0 時。日の長さで
/// 割り切れない分数は、1970-01-01 0 時（日本時間）から数えた区切り）。19:39 に取ったら、次は 20:00 の区切りを
/// 過ぎたとき。止まっていて区切りを飛ばしたフィードは、動き出した最初の巡回で 1 回取る（抜けた回の分を取り戻す）。
/// interval が 0 以下は毎回（Python の `now - last_run < interval * 60` が偽になる）。巡回では [`feed_turn`] が
/// 下限（[`MIN_INTERVAL_MINUTES`]）まで上げてから呼ぶので、0 以下では呼ばれない。
pub fn slot_passed(interval_minutes: i64, last_run: f64, now: f64) -> bool {
    if interval_minutes <= 0 {
        return now - last_run >= (interval_minutes as f64) * 60.0;
    }
    let width = (interval_minutes as f64) * 60.0;
    let slot = |t: f64| ((t + SLOT_UTC_OFFSET_SECONDS) / width).floor();
    slot(now) > slot(last_run)
}

/// フィードの番を、区切りから何秒遅らせるか（[`STAGGER_MINUTES`]）。分の単位で、`0..spread_minutes` 分。
///
/// ギルドとフィードの ID の md5 で決めるので、Bot を起こし直しても同じ。`spread_minutes` が 0 以下なら 0（テスト）。
pub fn stagger_seconds(guild_id: u64, feed_id: &str, spread_minutes: i64) -> f64 {
    let Ok(spread) = u64::try_from(spread_minutes) else {
        return 0.0;
    };
    if spread == 0 {
        return 0.0;
    }
    let digest = Md5::digest(format!("{guild_id}:{feed_id}").as_bytes());
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    ((u64::from_be_bytes(head) % spread) * 60) as f64
}

/// 次の巡回まで寝る（分の変わり目まで。区切りの 0 分を過ぎた最初の巡回で取りに行けるように）。
pub async fn sleep_until_next_tick(throttled: bool) {
    if throttled {
        tokio::time::sleep(THROTTLED_BACKOFF).await;
        return;
    }
    let now = unix_now();
    let step = INTERVAL.as_secs_f64();
    // 変わり目のちょうどに起きると、時計のずれで前の分のまま見ることがあるので、1 秒遅らせる。
    let wait = (step - now.rem_euclid(step)) + 1.0;
    tokio::time::sleep(Duration::from_secs_f64(wait)).await;
}

/// 時刻帯の書いていない日付を、どの時刻帯の時刻として読むか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NaiveZone {
    /// その場の時刻帯（Python の `astimezone` と同じ。本番は `TZ=Asia/Tokyo`）。
    System,
    /// UTC（テストで固定する）。
    Utc,
}

/// 設定。
#[derive(Clone, Debug)]
pub struct NewsConfig {
    /// RSS を取りに行く場所（本番は Google News。テストで偽物に向ける）。
    pub rss_base: String,
    /// RSS を取るときの待ち時間。
    pub fetch_timeout: Duration,
    /// 時刻帯の書いていない日付の読み方。
    pub naive_zone: NaiveZone,
    /// フィードとフィードのあいだに空ける時間（[`FETCH_SPACING`]。テストは 0）。
    pub fetch_spacing: Duration,
    /// 区切りから番をずらす幅（分。[`STAGGER_MINUTES`]。テストは 0）。
    pub stagger_minutes: i64,
    /// RSS を取るときだけ通すプロキシ（`NEWS_PROXY`、`http://ホスト:ポート`。無ければ直に取る）。本番は Groq と同じ
    /// warp-proxy（Cloudflare WARP）を通す。出口の IP が Google News に 429 で断られたため。
    pub proxy: Option<String>,
    /// 内向きのアドレスの記事のページも取るか（テストの偽物だけ。本番は偽）。
    pub allow_private_articles: bool,
    /// 信用できる媒体（`NEWS_TRUSTED_DOMAINS_ADD`・`NEWS_TRUSTED_DOMAINS_REMOVE`。既定は
    /// [`crate::news_source::DEFAULT_TRUSTED_DOMAINS`]）。配信元（RSS の `<source url>`）がここに無い記事は送らない。
    pub trusted_domains: TrustedDomains,
}

impl NewsConfig {
    /// 環境変数から読む。
    pub fn from_env(env: &Env) -> Self {
        Self {
            rss_base: RSS_BASE.into(),
            fetch_timeout: FETCH_TIMEOUT,
            naive_zone: NaiveZone::System,
            fetch_spacing: FETCH_SPACING,
            stagger_minutes: STAGGER_MINUTES,
            proxy: env.raw("NEWS_PROXY"),
            allow_private_articles: false,
            trusted_domains: TrustedDomains::from_env(env),
        }
    }
}

/// RSS を取った結果（[`News::fetch`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    /// 取れた記事（取れなかった・読めなかったときは空。その回は時刻を進める。Python と同じ）。
    Articles(Vec<Article>),
    /// 回数の制限（429）。その回の巡回を打ち切り、時刻を進めない（次の巡回で取り直す）。
    Throttled,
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
    /// 配信元のサイト（favicon を引くのに使う）。
    pub source_url: String,
}

/// 記事のリンクを、送った記事の印と要約の鍵にする（md5 の 16 進）。Python の `_url_hash`。
pub fn url_hash(url: &str) -> String {
    hex::encode(Md5::digest(url.as_bytes()))
}

/// Python の `urllib.parse.quote`（英数字と `_.-~/` 以外を `%XX` にする）。
const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~')
    .remove(b'/');

/// Python の `urllib.parse.quote(text)`。
pub fn quote(text: &str) -> String {
    utf8_percent_encode(text, QUOTE).to_string()
}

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

/// 公開日時を「2026年11月27日 10:23」（日本時間）にする。読めなければそのまま返す。Python の
/// `_format_pub_date`。
pub fn format_pub_date(raw: &str, naive_zone: NaiveZone) -> String {
    jst_of(raw, naive_zone).map_or_else(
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

fn jst_of(raw: &str, naive_zone: NaiveZone) -> Option<NaiveDateTime> {
    let parsed = email_date::parse(raw)?;
    let utc = match parsed.offset_seconds {
        Some(offset) => parsed
            .local
            .checked_sub_signed(ChronoDuration::seconds(i64::from(offset)))?,
        // 時刻帯が書いていなければ、その場の時刻帯の時刻として読む（Python の astimezone と同じ）。
        None => match naive_zone {
            NaiveZone::Utc => naive_to_utc(&Utc, parsed.local)?,
            NaiveZone::System => naive_to_utc(&Local, parsed.local)?,
        },
    };
    let jst = utc.checked_add_signed(ChronoDuration::hours(9))?;
    (in_python_range(&utc) && in_python_range(&jst)).then_some(jst)
}

/// 時刻帯の書いていない日時を、その時刻帯の時刻として UTC に直す。Python の `datetime.astimezone`
/// （時刻帯なしの日時に対するもの）と同じ決め方:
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

/// 配信元の favicon の URL。配信元のサイトが分からなければ `None`。Python の `_favicon_url`。
///
/// 分解できない URL（`https://[broken` など）は `Err`（Python では ValueError になり、その記事は送られない）。
pub fn favicon_url(source_url: &str) -> Result<Option<String>, String> {
    let netloc = url_safety::netloc(source_url).map_err(|e| e.to_string())?;
    Ok((!netloc.is_empty()).then(|| {
        format!(
            "https://www.google.com/s2/favicons?sz=128&domain={}",
            quote(&netloc)
        )
    }))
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

/// RSS のバイト列から記事の一覧を作る。読めなければ空（1 つのフィードの失敗で巡回を止めない）。
/// Python の `_parse_rss`。
pub fn parse_rss(raw: &[u8]) -> Vec<Article> {
    let Some(text) = decode_xml(raw) else {
        warn!("RSS を読めませんでした（この回は記事なしにします）: 読めない文字コードです");
        return Vec::new();
    };
    let doc = match roxmltree::Document::parse(&text) {
        Ok(doc) => doc,
        Err(e) => {
            warn!("RSS を読めませんでした（この回は記事なしにします）: {e}");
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

/// 記事を送る Embed。Python の `run_news_feeds` の中の組み立て。
///
/// 記事の写真は取れない（Google News のリンクは配信元へ直接は飛ばない）ので、配信元の favicon を出す。
/// 配信元の URL が分解できなければ `Err`（その記事は送らない。Python と同じ）。
pub fn article_embed(
    article: &Article,
    summary: &str,
    naive_zone: NaiveZone,
) -> Result<CreateEmbed, String> {
    let mut embed = CreateEmbed::new().colour(BLUE);
    // discord.py は、空の題・URL・説明を送らない。
    if !article.title.is_empty() {
        embed = embed.title(&article.title);
    }
    if !article.link.is_empty() {
        embed = embed.url(&article.link);
    }
    if !article.desc.is_empty() {
        embed = embed.description(&article.desc);
    }
    if !summary.is_empty() {
        embed = embed.field(SUMMARY_FIELD_NAME, summary, false);
    }
    let favicon = favicon_url(&article.source_url)?;
    if !article.source.is_empty() {
        let mut author = CreateEmbedAuthor::new(&article.source);
        if let Some(icon) = &favicon {
            author = author.icon_url(icon);
        }
        embed = embed.author(author);
    }
    if let Some(icon) = favicon {
        embed = embed.thumbnail(icon);
    }
    if !article.pub_date.is_empty() {
        let footer = CreateEmbedFooter::new(format_pub_date(&article.pub_date, naive_zone))
            .icon_url(BOT_ICON_URL);
        embed = embed.footer(footer);
    }
    Ok(embed)
}

/// 1 フィードぶんの設定（巡回する番のもの）。
#[derive(Clone, Debug, PartialEq)]
pub struct Feed {
    /// 送る先のチャンネル。
    pub channel_id: u64,
    /// 検索の語。
    pub query: String,
    /// 送った記事の印（設定に入っているまま。文字列でないものが混じっていても残す）。
    pub seen: Vec<Value>,
}

/// フィードの設定を読んだ結果。
#[derive(Clone, Debug, PartialEq)]
pub enum FeedTurn {
    /// 巡回する。
    Due(Feed),
    /// まだ `interval` が経っていない。
    NotDue,
    /// 検索の語かチャンネルが未設定。
    Incomplete,
    /// 設定が読めない（Python は例外で巡回ごと止まる。こちらはこのフィードだけ飛ばす）。
    Unreadable(&'static str),
}

/// Python の `float(value)`（設定に入りうるもの）。
fn python_float_value(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => python_float(s),
        _ => None,
    }
}

/// フィードの設定を読み、巡回する番かを決める。Python の `run_news_feeds` の先頭と同じ順に読む
/// （`interval` と `last_run` を見て、番でなければほかは読まない）。
pub fn feed_turn(feed: &Value, now: f64) -> FeedTurn {
    let Some(feed) = feed.as_object() else {
        return FeedTurn::Unreadable("フィードの設定が辞書ではありません");
    };
    let interval = match feed.get("interval") {
        None => Some(DEFAULT_INTERVAL_MINUTES),
        Some(v) => log_channel::python_int(v),
    };
    let Some(interval) = interval else {
        return FeedTurn::Unreadable("interval が数ではありません");
    };
    let last_run = match feed.get("last_run") {
        None => Some(0.0),
        Some(v) => python_float_value(v),
    };
    let Some(last_run) = last_run else {
        return FeedTurn::Unreadable("last_run が数ではありません");
    };
    if !slot_passed(interval.max(MIN_INTERVAL_MINUTES), last_run, now) {
        return FeedTurn::NotDue;
    }
    let query = match feed.get("query") {
        None => "",
        Some(Value::String(q)) => q.as_str(),
        // Python の「偽」（null・0・false・空の並び）は未設定と同じ。それ以外は URL にできずに失敗する。
        Some(Value::Null) => "",
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => "",
        Some(Value::Bool(false)) => "",
        Some(Value::Array(a)) if a.is_empty() => "",
        Some(Value::Object(o)) if o.is_empty() => "",
        Some(_) => return FeedTurn::Unreadable("query が文字列ではありません"),
    };
    let channel = match feed.get("channel_id") {
        None => Some(0),
        Some(v) => log_channel::python_int(v),
    };
    let Some(channel) = channel else {
        return FeedTurn::Unreadable("channel_id が数ではありません");
    };
    // Python の list(value): 並びはそのまま、文字列は 1 文字ずつ、辞書は鍵。
    let seen = match feed.get("seen_hashes") {
        None => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) => s.chars().map(|c| json!(c.to_string())).collect(),
        Some(Value::Object(o)) => o.keys().map(|k| json!(k)).collect(),
        Some(_) => return FeedTurn::Unreadable("seen_hashes が並びではありません"),
    };
    if query.is_empty() || channel == 0 {
        return FeedTurn::Incomplete;
    }
    // 負の ID などは、どのチャンネルにも当たらない（Python は get_channel が None を返して飛ばす）。
    FeedTurn::Due(Feed {
        channel_id: u64::try_from(channel).unwrap_or(0),
        query: query.to_string(),
        seen,
    })
}

/// まだ送っていない記事を、送る順（古い順）に並べる。新しい方から [`MAX_PER_RUN`] 件まで。
///
/// 「送ったか」は巡回の始めの印で決める（同じ RSS に同じリンクが 2 回あれば 2 回送る。Python と同じ）。
pub fn articles_to_send<'a>(articles: &'a [Article], seen: &[Value]) -> Vec<&'a Article> {
    let is_seen = |hash: &str| seen.iter().any(|s| s.as_str() == Some(hash));
    let mut fresh: Vec<&Article> = articles
        .iter()
        .filter(|a| !is_seen(&url_hash(&a.link)))
        .take(MAX_PER_RUN)
        .collect();
    fresh.reverse();
    fresh
}

/// 巡回の結果を設定へ書く。Python の `_news_feed_state_mutator`。
///
/// フィードが無くなっていたら何もしない（消したフィードを作り直さない）。`seen` は直近 [`SEEN_KEEP`] 件だけ残す。
pub fn apply_feed_state(
    settings: &mut Settings,
    guild_id: u64,
    feed_id: &str,
    last_run: f64,
    seen: &[Value],
) {
    let Some(row) = settings
        .guilds
        .get_mut(&guild_id.to_string())
        .and_then(|g| g.get_mut("news_feeds"))
        .and_then(Value::as_object_mut)
        .and_then(|feeds| feeds.get_mut(feed_id))
    else {
        return;
    };
    if !row.is_object() {
        *row = json!({});
    }
    let kept = &seen[seen.len().saturating_sub(SEEN_KEEP)..];
    if let Some(row) = row.as_object_mut() {
        row.insert("last_run".into(), json!(last_run));
        row.insert("seen_hashes".into(), json!(kept));
    }
}

/// 概要を待っている記事（概要なしで先に送ったもの）。
struct Late {
    channel_id: u64,
    message_id: u64,
    article: Article,
    /// 送った時刻（UNIX 秒）。
    sent_at: f64,
    /// 取り直した回数。
    tries: usize,
}

impl Late {
    /// 次に取り直す時刻（もう取り直さないなら `None`）。
    fn next_at(&self) -> Option<f64> {
        LATE_SUMMARY_AFTER_SECONDS
            .get(self.tries)
            .map(|after| self.sent_at + after)
    }
}

/// ニュースを取って要約する口。1 つを使い回す（要約を覚えておくため）。
pub struct News {
    config: NewsConfig,
    http: reqwest::Client,
    /// プロキシを通さない取り方（`NEWS_PROXY` があるときだけ）。WARP の出口で 429 のとき、家の回線から 1 回取り直す。
    direct: Option<reqwest::Client>,
    /// 記事の概要（媒体が書いた説明）を取る口。
    source: ArticleSource,
    /// 概要を待っている記事。
    late: Mutex<Vec<Late>>,
}

impl News {
    /// 作る。
    pub fn new(config: NewsConfig) -> Self {
        let base = || {
            reqwest::Client::builder()
                .timeout(config.fetch_timeout)
                .user_agent(USER_AGENT)
        };
        let mut builder = base();
        let mut direct = None;
        if let Some(url) = config.proxy.as_deref() {
            // 決めたプロキシを足すと、環境変数のプロキシ（HTTPS_PROXY など）は見なくなる。
            match reqwest::Proxy::all(url) {
                Ok(proxy) => {
                    builder = builder.proxy(proxy);
                    direct = Some(base().no_proxy().build().unwrap_or_default());
                }
                // 読めなければ直に取る。URL は認証を含みうるので出さない。
                Err(_) => warn!(
                    "NEWS_PROXY を読めないので、プロキシを通さずに取ります（http://ホスト:ポート の形で書く）"
                ),
            }
        }
        let http = builder.build().unwrap_or_default();
        let source = ArticleSource::new(SourceConfig {
            google_base: config.rss_base.clone(),
            proxy: config.proxy.clone(),
            // Google へ続けて取りに行くときは 1 秒空ける（テストはフィードの間と同じく 0）。
            spacing: config.fetch_spacing.min(Duration::from_secs(1)),
            allow_private: config.allow_private_articles,
            trusted: config.trusted_domains.clone(),
        });
        Self {
            config,
            http,
            direct,
            source,
            late: Mutex::default(),
        }
    }

    fn late(&self) -> std::sync::MutexGuard<'_, Vec<Late>> {
        self.late.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 取り直す時刻が来た記事を、待っている一覧から取り出す。
    fn take_due(&self, now: f64) -> Vec<Late> {
        let mut late = self.late();
        let (due, rest) = std::mem::take(&mut *late)
            .into_iter()
            .partition(|l| l.next_at().is_none_or(|at| now >= at));
        *late = rest;
        due
    }

    /// 時刻帯の書いていない日付の読み方。
    pub fn naive_zone(&self) -> NaiveZone {
        self.config.naive_zone
    }

    /// 記事を送ってよいか（配信元のサイトが信用できる媒体の一覧にあるか）。
    pub fn trusts(&self, article: &Article) -> bool {
        self.config.trusted_domains.allows_url(&article.source_url)
    }

    /// Google News の RSS を取って読む。通信の失敗も読めない XML も空にする（1 つのフィードの失敗で、
    /// ほかのギルド・ほかのフィードを止めない）。Python の `_fetch_articles`。回数の制限（429）も空。
    pub async fn fetch_articles(&self, query: &str) -> Vec<Article> {
        match self.fetch(query).await {
            Fetched::Articles(articles) => articles,
            Fetched::Throttled => Vec::new(),
        }
    }

    /// RSS を取る。回数の制限（429）だけは、空と分けて返す（巡回はその回を打ち切り、時刻を進めない）。
    ///
    /// プロキシ（WARP）を通して 429 だったときは、家の回線から 1 回だけ取り直す。WARP の出口の IP は大勢で
    /// 分け合うので、Google News に一時的に絞られることがある（2026-12-02、1 件目で 429）。
    pub async fn fetch(&self, query: &str) -> Fetched {
        let route = if self.direct.is_some() {
            "WARP"
        } else {
            "直接"
        };
        let fetched = match self.fetch_with(&self.http, query, route).await {
            Fetched::Throttled => match &self.direct {
                Some(direct) => self.fetch_with(direct, query, "家の回線").await,
                None => Fetched::Throttled,
            },
            fetched => fetched,
        };
        if fetched == Fetched::Throttled {
            warn!(
                "RSS が 429 で取れませんでした query={query}（この回の巡回を打ち切り、次の巡回で取り直します）"
            );
        }
        fetched
    }

    /// 1 つの通り道（`route` はログに出す名前）で RSS を取る。
    async fn fetch_with(&self, http: &reqwest::Client, query: &str, route: &str) -> Fetched {
        let url = rss_url(&self.config.rss_base, query);
        let mut sent = http.get(&url).send().await;
        // 応答の前に接続が切れたら、もう 1 回だけ送り直す（Python が使う aiohttp と同じ。時間切れや、
        // リダイレクトが終わらないときは送り直さない）。つなげなかったときも 1 回だけやり直す
        // （相手には届かないので、aiohttp が同じことをしているかは外からは見分けられない）。
        let dropped = |e: &reqwest::Error| !e.is_timeout() && (e.is_connect() || e.is_request());
        if sent.as_ref().is_err_and(dropped) {
            sent = http.get(&url).send().await;
        }
        let raw = match sent {
            Ok(response) if response.status().as_u16() == 429 => {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_string();
                // ここでは INFO。取り直しても 429 なら、fetch が WARN を出す。
                info!(
                    "RSS の取得が status=429 で断られました（{route}） query={query} retry-after={retry_after}"
                );
                return Fetched::Throttled;
            }
            Ok(response) if response.status().as_u16() != 200 => {
                warn!(
                    "RSS の取得が status={} で断られました（このフィードは次の番で取り直します） query={query}",
                    response.status().as_u16()
                );
                return Fetched::Articles(Vec::new());
            }
            Ok(response) => match response.bytes().await {
                Ok(raw) => raw,
                Err(e) => {
                    warn!(
                        "RSS を取れませんでした（このフィードは次の番で取り直します） query={query}: {e}"
                    );
                    return Fetched::Articles(Vec::new());
                }
            },
            Err(e) => {
                warn!(
                    "RSS を取れませんでした（このフィードは次の番で取り直します） query={query}: {e}"
                );
                return Fetched::Articles(Vec::new());
            }
        };
        // 読むのは CPU の仕事なので、別のスレッドでする（記事 100 件ぶんがまとめて走る）。
        let articles = tokio::task::spawn_blocking(move || parse_rss(&raw))
            .await
            .unwrap_or_else(|e| {
                error!("RSS を読む処理が落ちました（この回は記事なしにします）: {e}");
                Vec::new()
            });
        // 1 時間に数回なので INFO（429 が何件目で出たかを、あとでログから数えられるように）。
        info!(
            "RSS を取りました（{route}） query={query} 記事={}",
            articles.len()
        );
        Fetched::Articles(articles)
    }

    /// 記事ごとの概要（媒体が自分で書いた説明を整えたもの。見出しと同じだけなら空。取れなければ、そのわけ）。並びは
    /// `articles` と同じ。
    ///
    /// Google News の転送用の URL を元の記事に直し、記事のページの `og:description` などを読む
    /// （[`ArticleSource::lookup`]。何件かまとめて Google に尋ね、取れた材料は 6 時間覚える）。
    pub async fn summaries(&self, articles: &[&Article]) -> Vec<Result<String, Miss>> {
        if articles.is_empty() {
            return Vec::new();
        }
        let links: Vec<&str> = articles.iter().map(|a| a.link.as_str()).collect();
        let summaries: Vec<Result<String, Miss>> = self
            .source
            .lookup(&links)
            .await
            .into_iter()
            .zip(articles)
            .map(|(material, article)| {
                material.map(|m| {
                    let summary =
                        news_source::summary_from(&article.title, &article.desc, &m.description);
                    normalize_summary(&summary, SUMMARY_MAX_CHARS)
                })
            })
            .collect();
        let count =
            |f: fn(&Result<String, Miss>) -> bool| summaries.iter().filter(|s| f(s)).count();
        info!(
            "記事の概要を尋ねました 記事={} 取れた={} 429={} 取れない={}",
            summaries.len(),
            count(|s| s.as_ref().is_ok_and(|text| !text.is_empty())),
            count(|s| *s == Err(Miss::Throttled)),
            count(|s| *s == Err(Miss::Unavailable) || s.as_ref().is_ok_and(String::is_empty)),
        );
        summaries
    }
}

/// 巡回の出口（Discord への送信と、設定の書き戻し）。テストでは記録するだけの偽物に差し替える。
pub trait Outlet: Sync {
    /// そのギルドのテキストチャンネル（お知らせを含む）か。ギルドやチャンネルが見えなければ偽。
    fn is_text_channel(&self, guild_id: u64, channel_id: u64) -> bool;
    /// Embed を送る。送ったメッセージの ID を返す。
    fn send(
        &self,
        channel_id: u64,
        embed: CreateEmbed,
    ) -> impl Future<Output = Result<u64, String>> + Send;
    /// 送ったメッセージの Embed を差し替える。
    fn edit(
        &self,
        channel_id: u64,
        message_id: u64,
        embed: CreateEmbed,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// 巡回の結果（時刻と、送った記事の印）を設定へ書く。
    fn save_state(
        &self,
        guild_id: u64,
        feed_id: &str,
        last_run: f64,
        seen: &[Value],
    ) -> impl Future<Output = ()> + Send;
}

/// 1 回の巡回の終わり方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// 最後まで回った。
    Done,
    /// 回数の制限（429）で打ち切った（次の巡回まで [`THROTTLED_BACKOFF`] 待つ）。
    Throttled,
}

/// 全ギルド・全フィードを巡回する。Python の `run_news_feeds`。
///
/// `snapshot` はいまの設定（ギルドごとに取り直す。Python もギルドごとに読む）。`handles` が偽のギルドは
/// 飛ばす（`BOT_ONLY_GUILD_ID`）。`now` は巡回の始めの時刻（UNIX 秒。全フィードに同じ値を書く）。
pub async fn run_news_feeds<O, S, H>(
    news: &News,
    outlet: &O,
    snapshot: S,
    handles: H,
    now: f64,
) -> Round
where
    O: Outlet,
    S: Fn() -> Arc<Settings> + Sync,
    H: Fn(u64) -> bool + Sync,
{
    let guild_ids: Vec<u64> = snapshot()
        .guilds
        .keys()
        .filter_map(|k| k.parse().ok())
        .collect();
    let mut fetched_any = false;
    for guild_id in guild_ids {
        if !handles(guild_id) {
            continue;
        }
        let settings = snapshot();
        let Some(feeds) = settings.guild(guild_id).and_then(|g| g.get("news_feeds")) else {
            continue;
        };
        let Some(feeds) = feeds.as_object() else {
            warn!(
                guild_id,
                "news_feeds が辞書ではないので、このギルドを飛ばします"
            );
            continue;
        };
        for (feed_id, value) in feeds {
            // 番はフィードごとにずらした区切りで決める（同じ 1 分に全部が取りに行かないように）。前に取った時刻は
            // ずらさずに比べるので、ずらしを入れた直後に同じ時の中で取り直すことは無い。
            let offset = stagger_seconds(guild_id, feed_id, news.config.stagger_minutes);
            let feed = match feed_turn(value, now - offset) {
                FeedTurn::Due(feed) => feed,
                FeedTurn::NotDue | FeedTurn::Incomplete => continue,
                FeedTurn::Unreadable(why) => {
                    warn!(
                        guild_id,
                        feed = %feed_id,
                        "フィードの設定を読めないので飛ばします: {why}"
                    );
                    continue;
                }
            };
            if !outlet.is_text_channel(guild_id, feed.channel_id) {
                continue;
            }
            // 同じ相手（Google News）へ続けて取りに行かないよう、2 つ目からは間を空ける。
            if fetched_any && !news.config.fetch_spacing.is_zero() {
                tokio::time::sleep(news.config.fetch_spacing).await;
            }
            fetched_any = true;
            let articles = match news.fetch(&feed.query).await {
                Fetched::Articles(articles) => articles,
                // 回数の制限: この回はここで打ち切る（残りのフィードも同じ相手なので、続けると制限が延びる）。
                // 時刻を書かないので、このフィードと残りは次の巡回（5 分後）に番が来る。
                Fetched::Throttled => return Round::Throttled,
            };
            let mut seen = feed.seen;
            // 信用できる媒体の記事だけを送る（ほかは「送った」にも入れない。一覧を足せば、次の番から送る）。
            let trusted: Vec<Article> = articles
                .iter()
                .filter(|a| news.trusts(a))
                .cloned()
                .collect();
            let to_send = articles_to_send(&trusted, &seen);
            let summaries = news.summaries(&to_send).await;
            for (article, summary) in to_send.into_iter().zip(summaries) {
                let text = summary.as_deref().unwrap_or("");
                let sent = match article_embed(article, text, news.naive_zone()) {
                    Ok(embed) => outlet.send(feed.channel_id, embed).await,
                    Err(e) => Err(e),
                };
                match sent {
                    Ok(message_id) => {
                        seen.push(json!(url_hash(&article.link)));
                        if summary == Err(Miss::Throttled) {
                            news.late().push(Late {
                                channel_id: feed.channel_id,
                                message_id,
                                article: article.clone(),
                                sent_at: now,
                                tries: 0,
                            });
                        }
                    }
                    Err(e) => {
                        warn!(
                            "記事を送れませんでした（この記事は次の番で送り直します） feed={feed_id}: {e}"
                        )
                    }
                }
            }
            outlet.save_state(guild_id, feed_id, now, &seen).await;
        }
    }
    Round::Done
}

/// 概要を待っている記事のうち、取り直す時刻（[`LATE_SUMMARY_AFTER_SECONDS`]）が来たものを取り直し、取れたら
/// 送ったメッセージを編集して付け足す。
///
/// また 429 なら次の時刻まで待つ。ほかのわけで取れない記事と、編集できない（メッセージが消されたなど）記事は、そこで
/// 諦める。`now` は [`run_news_feeds`] と同じ巡回の時刻（UNIX 秒）。
pub async fn add_late_summaries<O: Outlet>(news: &News, outlet: &O, now: f64) {
    let due = news.take_due(now);
    if due.is_empty() {
        return;
    }
    let articles: Vec<&Article> = due.iter().map(|l| &l.article).collect();
    let summaries = news.summaries(&articles).await;
    let (mut added, mut waiting, mut gave_up) = (0, 0, 0);
    for (mut late, summary) in due.into_iter().zip(summaries) {
        let summary = match summary {
            Ok(summary) if !summary.is_empty() => summary,
            Err(Miss::Throttled) => {
                late.tries += 1;
                if late.next_at().is_some() {
                    waiting += 1;
                    news.late().push(late);
                } else {
                    gave_up += 1;
                }
                continue;
            }
            Ok(_) | Err(Miss::Unavailable) => {
                gave_up += 1;
                continue;
            }
        };
        let edited = match article_embed(&late.article, &summary, news.naive_zone()) {
            Ok(embed) => outlet.edit(late.channel_id, late.message_id, embed).await,
            Err(e) => Err(e),
        };
        match edited {
            Ok(()) => added += 1,
            Err(e) => {
                gave_up += 1;
                info!(
                    "送った記事に概要を付け足せませんでした（そのままにします） channel={} message={}: {e}",
                    late.channel_id, late.message_id
                );
            }
        }
    }
    info!(
        "あとから概要を付け足しました 付けた={added} また待つ={waiting} 概要なしのまま={gave_up}"
    );
}

/// 本物の Discord と設定への出口。
pub struct DiscordOutlet<'a> {
    /// serenity のキャッシュ（チャンネルを確かめる）。
    pub cache: &'a Cache,
    /// Discord へ送る口。
    pub http: &'a Http,
    /// ギルドごとの設定（巡回の結果を書く）。
    pub settings: &'a SettingsCache,
}

impl Outlet for DiscordOutlet<'_> {
    fn is_text_channel(&self, guild_id: u64, channel_id: u64) -> bool {
        guild_id > 0
            && channel_id > 0
            && log_channel::text_channel(self.cache, GuildId::new(guild_id), Some(channel_id))
                .is_some()
    }

    async fn send(&self, channel_id: u64, embed: CreateEmbed) -> Result<u64, String> {
        ChannelId::new(channel_id)
            .send_message(self.http, CreateMessage::new().embed(embed))
            .await
            .map(|message| message.id.get())
            .map_err(|e| e.to_string())
    }

    async fn edit(
        &self,
        channel_id: u64,
        message_id: u64,
        embed: CreateEmbed,
    ) -> Result<(), String> {
        ChannelId::new(channel_id)
            .edit_message(
                self.http,
                MessageId::new(message_id),
                EditMessage::new().embed(embed),
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn save_state(&self, guild_id: u64, feed_id: &str, last_run: f64, seen: &[Value]) {
        let written = self
            .settings
            .transact(|s| apply_feed_state(s, guild_id, feed_id, last_run, seen))
            .await;
        if let Err(e) = written {
            warn!(
                guild_id,
                feed = %feed_id,
                "巡回の結果を書けませんでした（次の巡回で同じ記事を送り直すことがあります）: {e}"
            );
        }
    }
}

/// いまの時刻（UNIX 秒）。Python の `time.time()`。
pub fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn article(title: &str, link: &str) -> Article {
        Article {
            title: title.into(),
            link: link.into(),
            pub_date: String::new(),
            desc: String::new(),
            source: String::new(),
            source_url: String::new(),
        }
    }

    /// フッターのアイコンが、地震の通知と同じ Bot のアイコンであること（Python の頃は `config.BOT_ICON_URL` の 1 つを
    /// 両方が読んでいた。片方だけ直すと、通知ごとにアイコンが割れる）。
    #[test]
    fn the_footer_icon_is_the_same_as_the_earthquake_notice() {
        assert_eq!(BOT_ICON_URL, crate::earthquake::BOT_ICON_URL);
    }

    /// 行き先: quote() と同じ符号化で、aiohttp が戻す文字は戻した形。
    #[test]
    fn the_rss_url_is_what_aiohttp_sends() {
        assert_eq!(
            rss_url("https://news.google.com", "AI ニュース"),
            "https://news.google.com/rss/search?q=AI%20%E3%83%8B%E3%83%A5%E3%83%BC%E3%82%B9&hl=ja&gl=JP&ceid=JP:ja"
        );
        let q = |query: &str| {
            let url = rss_url("http://x/", query);
            url["http://x/rss/search?q=".len()..url.len() - "&hl=ja&gl=JP&ceid=JP:ja".len()]
                .to_string()
        };
        assert_eq!(q("C++ a&b=c;d"), "C%2B%2B%20a%26b%3Dc%3Bd");
        assert_eq!(q("a/b?c:d@e!$()*,"), "a/b?c:d@e!$()*,");
        assert_eq!(q("50% #x 'y'"), "50%25%20%23x%20%27y%27");
        assert_eq!(quote("a/b?c:d@e ~_.-"), "a/b%3Fc%3Ad%40e%20~_.-");
    }

    /// 巡回する番の決め方: interval（分）が経ったら。番でなければほかの値は読まない。
    #[test]
    fn a_feed_is_due_after_its_interval() {
        let feed = |extra: Value| {
            let mut v = json!({"channel_id": 5, "query": "q", "interval": 30, "last_run": 1000.0});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let due = |v: &Value, now: f64| matches!(feed_turn(v, now), FeedTurn::Due(_));
        // 区切り（ここでは 60 分。interval 30 は下限の 60 分に上がる）の 100 秒後に取ったら、次の区切りまでは番が来ない。
        let b = 3600.0 * 30.0 - SLOT_UTC_OFFSET_SECONDS; // 区切りちょうどの時刻
        let at = |last: f64| feed(json!({"last_run": last}));
        assert!(!due(&at(b + 100.0), b + 3599.9));
        assert!(due(&at(b + 100.0), b + 3600.0));
        // 19:39（日本時間）に取ったら、次は 20:00（60 分）。20:39 まで待たない。
        let hourly = |last: f64| feed(json!({"interval": 60, "last_run": last}));
        let jst = |h: f64, m: f64| (h * 3600.0 + m * 60.0) - SLOT_UTC_OFFSET_SECONDS + 86400.0;
        assert!(!due(&hourly(jst(19.0, 39.0)), jst(19.0, 59.0) + 59.9));
        assert!(due(&hourly(jst(19.0, 39.0)), jst(20.0, 0.0)));
        // 止まっていて区切りを飛ばしたら、動いた最初の巡回で取る。
        assert!(due(&hourly(jst(17.0, 0.0)), jst(19.0, 39.0)));
        // 60 分より短い（0 以下も）は 60 分として回す。
        let short = |iv: Value, last: f64| feed(json!({"interval": iv, "last_run": last}));
        assert!(!due(&short(json!(30), jst(19.0, 39.0)), jst(19.0, 59.0)));
        assert!(due(&short(json!(30), jst(19.0, 39.0)), jst(20.0, 0.0)));
        assert!(!due(&short(json!(0), jst(19.0, 39.0)), jst(19.0, 40.0)));
        assert!(!due(&short(json!(-5), jst(19.0, 39.0)), jst(19.0, 40.0)));
        // 1440 分は日本時間の 0 時。
        let daily = |last: f64| feed(json!({"interval": 1440, "last_run": last}));
        assert!(!due(&daily(jst(0.0, 5.0)), jst(23.0, 59.0)));
        assert!(due(&daily(jst(23.0, 59.0)), jst(24.0, 0.0)));
        // interval の既定は 60 分、last_run の既定は 0。
        assert_eq!(
            feed_turn(&json!({"channel_id": 5, "query": "q"}), 3599.0),
            FeedTurn::NotDue
        );
        assert!(due(&json!({"channel_id": 5, "query": "q"}), 3600.0));
        // 文字列の数も読む（Python の int()・float()）。
        assert!(due(
            &feed(json!({"interval": "90", "last_run": "940", "channel_id": " 5 "})),
            940.0 + 5400.0
        ));
        // 番でなければ、壊れたチャンネルも読まない。
        assert_eq!(
            feed_turn(&feed(json!({"channel_id": "x"})), 1000.0),
            FeedTurn::NotDue
        );
        assert!(matches!(
            feed_turn(&feed(json!({"channel_id": "x"})), 9999.0),
            FeedTurn::Unreadable(_)
        ));
    }

    /// 検索の語かチャンネルが無ければ巡回しない。読めない設定はそのフィードだけ飛ばす。
    #[test]
    fn incomplete_and_unreadable_feeds_are_skipped() {
        for v in [
            json!({"query": "q"}),
            json!({"channel_id": 5}),
            json!({"channel_id": 0, "query": "q"}),
            json!({"channel_id": 5, "query": ""}),
            json!({"channel_id": 5, "query": 0}),
            json!({"channel_id": 5, "query": []}),
        ] {
            assert_eq!(feed_turn(&v, 1e9), FeedTurn::Incomplete, "{v}");
        }
        for v in [
            json!("feed"),
            json!({"channel_id": 5, "query": "q", "interval": "soon"}),
            json!({"channel_id": 5, "query": "q", "last_run": []}),
            json!({"channel_id": 5, "query": 7}),
            json!({"channel_id": 5, "query": "q", "seen_hashes": 3}),
        ] {
            assert!(matches!(feed_turn(&v, 1e9), FeedTurn::Unreadable(_)), "{v}");
        }
        // 負のチャンネルは、どのチャンネルにも当たらない ID（0）にする。
        let FeedTurn::Due(feed) = feed_turn(&json!({"channel_id": -5, "query": "q"}), 1e9) else {
            panic!("巡回する番のはず");
        };
        assert_eq!(feed.channel_id, 0);
        // 送った記事の印: 文字列は 1 文字ずつ、辞書は鍵（Python の list()）。
        let FeedTurn::Due(feed) = feed_turn(
            &json!({"channel_id": 5, "query": "q", "seen_hashes": "ab"}),
            1e9,
        ) else {
            panic!("巡回する番のはず");
        };
        assert_eq!(feed.seen, [json!("a"), json!("b")]);
    }

    /// 新しい方から 5 件までを、古い順に送ること。送った記事は選ばないこと。
    #[test]
    fn up_to_five_new_articles_go_out_oldest_first() {
        let articles: Vec<Article> = (1..=8)
            .map(|i| article(&format!("t{i}"), &format!("https://x/{i}")))
            .collect();
        let titles = |seen: &[Value]| -> Vec<String> {
            articles_to_send(&articles, seen)
                .iter()
                .map(|a| a.title.clone())
                .collect()
        };
        assert_eq!(titles(&[]), ["t5", "t4", "t3", "t2", "t1"]);
        let seen = [
            json!(url_hash("https://x/1")),
            json!(url_hash("https://x/3")),
            json!(7),
        ];
        assert_eq!(titles(&seen), ["t7", "t6", "t5", "t4", "t2"]);
        assert_eq!(MAX_PER_RUN, 5);
    }

    fn settings(guilds: Value) -> Settings {
        Settings {
            version: 1,
            root: Default::default(),
            guilds: guilds
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    /// 書き戻し: 時刻と、直近 300 件の印。ほかの値は触らない。無いフィードは作らない。
    #[test]
    fn the_state_keeps_the_last_hashes() {
        let mut s = settings(json!({"1": {"news_feeds": {
            "a": {"channel_id": 5, "query": "q", "interval": 30, "last_run": 0.0, "seen_hashes": []},
            "broken": "x",
        }}}));
        let seen: Vec<Value> = (0..330).map(|i| json!(format!("h{i}"))).collect();
        apply_feed_state(&mut s, 1, "a", 123.5, &seen);
        let row = &s.guilds["1"]["news_feeds"]["a"];
        assert_eq!(row["last_run"], 123.5);
        assert_eq!(row["seen_hashes"].as_array().unwrap().len(), SEEN_KEEP);
        assert_eq!(row["seen_hashes"][0], "h30");
        assert_eq!(row["seen_hashes"][299], "h329");
        assert_eq!(
            (&row["channel_id"], &row["query"], &row["interval"]),
            (&json!(5), &json!("q"), &json!(30))
        );
        // 辞書でない行は、時刻と印だけの辞書にする（Python と同じ）。
        apply_feed_state(&mut s, 1, "broken", 1.0, &[]);
        assert_eq!(
            s.guilds["1"]["news_feeds"]["broken"],
            json!({"last_run": 1.0, "seen_hashes": []})
        );
        let before = s.clone();
        apply_feed_state(&mut s, 1, "gone", 9.0, &seen);
        apply_feed_state(&mut s, 2, "a", 9.0, &seen);
        assert_eq!(s, before, "無いフィード・無いギルドを作った");
    }

    /// 記事の材料を取る部品（管理画面も読むので Bot の news.rs を読まない）の決まりが、RSS と同じであること。
    #[test]
    fn the_article_source_uses_the_same_rules_as_the_feed() {
        assert_eq!(news_source::USER_AGENT, USER_AGENT);
        assert_eq!(news_source::GOOGLE_NEWS_BASE, RSS_BASE);
        assert_eq!(news_source::GOOGLE_TIMEOUT, FETCH_TIMEOUT);
        assert_eq!(news_source::SUMMARY_MAX_CHARS, SUMMARY_MAX_CHARS);
    }

    /// 時刻帯の書いていない日付は、渡した時刻帯の時刻として読むこと。
    #[test]
    fn naive_dates_use_the_given_zone() {
        assert_eq!(
            format_pub_date("Fri, 27 Nov 2026 01:23:45 GMT", NaiveZone::Utc),
            "2026年11月27日 10:23"
        );
        assert_eq!(
            format_pub_date("Fri, 27 Nov 2026 01:23:45", NaiveZone::Utc),
            "2026年11月27日 10:23"
        );
        assert_eq!(format_pub_date("あとで", NaiveZone::Utc), "あとで");
        // 日本時間にしたときに 9999 年を超えるものは、そのまま返す（Python は OverflowError）。
        let late = "Fri, 31 Dec 9999 23:59:59 GMT";
        assert_eq!(format_pub_date(late, NaiveZone::Utc), late);
    }

    /// 時刻帯の書いていない日時は、その時刻帯のずれを引いて UTC にすること。その時刻帯の時刻に直して
    /// 9999 年を超えるものは失敗にすること（Python と同じ。本番は TZ=Asia/Tokyo）。
    #[test]
    fn naive_times_are_read_in_the_zone() {
        let tokyo = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        let at = |text: &str| email_date::parse(text).unwrap().local;
        assert_eq!(
            naive_to_utc(&tokyo, at("27 Nov 2026 09:00:00")),
            Some(at("27 Nov 2026 00:00:00"))
        );
        assert_eq!(
            naive_to_utc(&Utc, at("27 Nov 2026 09:00:00")),
            Some(at("27 Nov 2026 09:00:00"))
        );
        // 15:00 を足すと 10000 年になる。UTC に直した結果（14:59）は範囲の中でも、失敗にする。
        assert_eq!(naive_to_utc(&tokyo, at("31 Dec 9999 23:59:59")), None);
        assert_eq!(
            naive_to_utc(&tokyo, at("31 Dec 9999 14:59:59")),
            Some(at("31 Dec 9999 05:59:59"))
        );
    }

    /// 夏時間のある時刻帯の代わり（単体テスト用）。X から Y の間だけ 1 時間進む。
    ///
    /// chrono の決まりに合わせて、2 回ある時刻では「標準時・夏時間」の順に返す（時間の順ではない）。
    #[derive(Clone)]
    struct Summer;

    impl Summer {
        fn starts() -> NaiveDateTime {
            email_date::parse("28 Mar 2027 01:00:00").unwrap().local
        }

        fn ends() -> NaiveDateTime {
            email_date::parse("31 Oct 2027 01:00:00").unwrap().local
        }

        fn offset(hours: i32) -> chrono::FixedOffset {
            chrono::FixedOffset::east_opt(hours * 3600).unwrap()
        }
    }

    impl TimeZone for Summer {
        type Offset = chrono::FixedOffset;

        fn from_offset(_: &Self::Offset) -> Self {
            Summer
        }

        fn offset_from_local_date(&self, _: &chrono::NaiveDate) -> LocalResult<Self::Offset> {
            LocalResult::Single(Self::offset(0))
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset> {
            let hour = ChronoDuration::hours(1);
            // 始まり: 01:00 が 02:00 に飛ぶ（01:00〜01:59 は無い）。終わり: 02:00 が 01:00 に戻る（01:00〜01:59 が 2 回）。
            if *local >= Self::starts() && *local < Self::starts() + hour {
                LocalResult::None
            } else if *local >= Self::ends() && *local < Self::ends() + hour {
                LocalResult::Ambiguous(Self::offset(0), Self::offset(1))
            } else if *local >= Self::starts() + hour && *local < Self::ends() {
                LocalResult::Single(Self::offset(1))
            } else {
                LocalResult::Single(Self::offset(0))
            }
        }

        fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> Self::Offset {
            Self::offset(0)
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset {
            Self::offset(i32::from(*utc >= Self::starts() && *utc < Self::ends()))
        }
    }

    /// 夏時間の境: 2 回ある時刻は先に来る方（夏時間）、無い時刻は飛ぶ前の時刻帯（標準時）で読むこと。
    /// Python の astimezone と同じ（6 つの時刻帯で突き合わせた。本番は夏時間の無い Asia/Tokyo）。
    #[test]
    fn summer_time_edges_are_read_like_python() {
        let at = |text: &str| email_date::parse(text).unwrap().local;
        // ふつうの時刻: 夏は 1 時間引く、冬は引かない。
        assert_eq!(
            naive_to_utc(&Summer, at("1 Jul 2027 12:00:00")),
            Some(at("1 Jul 2027 11:00:00"))
        );
        assert_eq!(
            naive_to_utc(&Summer, at("1 Dec 2027 12:00:00")),
            Some(at("1 Dec 2027 12:00:00"))
        );
        // 2 回ある 01:30: 先に来るのは夏時間の 01:30（UTC 00:30）。
        assert_eq!(
            naive_to_utc(&Summer, at("31 Oct 2027 01:30:00")),
            Some(at("31 Oct 2027 00:30:00"))
        );
        // 無い 01:30: 飛ぶ前（標準時）の 01:30 として読む。
        assert_eq!(
            naive_to_utc(&Summer, at("28 Mar 2027 01:30:00")),
            Some(at("28 Mar 2027 01:30:00"))
        );
    }

    /// プロキシがあるときだけ、取り直しに使う直の取り方を持つ。
    #[test]
    fn a_direct_client_exists_only_behind_a_proxy() {
        let empty = Env::from_fn(|_| None);
        let with = |proxy: Option<&str>| NewsConfig {
            proxy: proxy.map(str::to_string),
            ..NewsConfig::from_env(&empty)
        };
        assert!(News::new(with(Some("http://127.0.0.1:9"))).direct.is_some());
        assert!(News::new(with(None)).direct.is_none());
    }

    /// ずらしは 0〜9 分の分の単位で、ID で決まる（毎回同じ）。幅が 0 ならずらさない。
    #[test]
    fn feeds_are_spread_over_the_first_minutes() {
        let mut minutes = std::collections::BTreeSet::new();
        for guild in 0..50u64 {
            for feed in ["a", "b", "c"] {
                let s = stagger_seconds(guild, feed, STAGGER_MINUTES);
                assert_eq!(s, stagger_seconds(guild, feed, STAGGER_MINUTES));
                assert!((0.0..600.0).contains(&s) && s % 60.0 == 0.0, "{s}");
                minutes.insert(s as i64 / 60);
            }
        }
        assert_eq!(minutes.len(), 10, "散っていない: {minutes:?}");
        assert_eq!(stagger_seconds(1, "a", 0), 0.0);
        assert_eq!(stagger_seconds(1, "a", -5), 0.0);
    }

    /// ずらした区切り: 3 分ずらしのフィードは、毎時 3 分に番が来る（0 分には来ない）。
    #[test]
    fn a_staggered_feed_is_due_at_its_own_minute() {
        // 2026-12-02 20:03:05 JST（= 11:03:05 UTC）に取った。
        let last = 1_796_209_385.0;
        let off = 180.0;
        let due = |now: f64| {
            matches!(
                feed_turn(
                    &json!({"channel_id": 5, "query": "q", "interval": 60, "last_run": last}),
                    now - off
                ),
                FeedTurn::Due(_)
            )
        };
        assert!(!due(last + 3600.0 - 185.0), "21:00 に番が来た");
        assert!(!due(last + 3600.0 - 6.0), "21:02:59 に番が来た");
        assert!(due(last + 3600.0 - 5.0), "21:03 に番が来ない");
        // ずらしを入れる前に 20:00:30 に取っていても、同じ時の 20:03 にもう一度は取らない。
        let before = 1_796_209_230.0;
        let again = feed_turn(
            &json!({"channel_id": 5, "query": "q", "interval": 60, "last_run": before}),
            before + 155.0 - off,
        );
        assert_eq!(again, FeedTurn::NotDue);
    }

    /// 既定値（Python の頃と同じ値。覚える印の数 300 は、Python の頃の `settings_store.NEWS_SEEN_HASHES_KEEP` と同じ）。
    #[test]
    fn the_defaults_are_fixed() {
        let c = NewsConfig::from_env(&Env::from_fn(|_| None));
        assert_eq!(c.rss_base, "https://news.google.com");
        assert!(!c.allow_private_articles, "本番は内向きの記事を取らない");
        assert_eq!(
            c.trusted_domains,
            TrustedDomains::from_env(&Env::from_fn(|_| None))
        );
        assert_eq!(c.fetch_timeout, Duration::from_secs(15));
        assert_eq!(c.naive_zone, NaiveZone::System);
        assert_eq!(
            (c.fetch_spacing, c.stagger_minutes),
            (Duration::from_secs(5), 10)
        );
        assert_eq!(
            (INTERVAL, MAX_PER_RUN, SEEN_KEEP),
            (Duration::from_secs(60), 5, 300)
        );
        assert_eq!(
            (DESC_MAX_CHARS, SUMMARY_MAX_CHARS, BLUE),
            (300, 400, 0x3498DB)
        );
    }
}
