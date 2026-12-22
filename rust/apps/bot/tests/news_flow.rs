//! ニュースの巡回の流れが、本物の Python と同じものを同じ順に送り、同じ設定を書き戻すこと。
//!
//! 基準（`fixtures/news/flow_expected.jsonl`）は、本物の Python の `run_news_feeds` を、偽物の配信元と偽物の
//! Groq に当てた結果（`generate.py flow`）。Discord への送信と設定の書き戻しは、記録するだけの偽物に
//! 差し替えてある。比べるのは、送った Embed・書き戻した設定・配信元に届いた行き先。
//!
//! **要約は比べない。** Python の頃の要約は、見出しだけを Groq に渡した文だった。2026-12-21 から、記事の媒体が
//! 書いた説明を「記事の概要」として載せる（Groq は使わない）。基準の「要約 (Groq)」と、こちらの「記事の概要」は、
//! どちらも外してから比べる。概要の中身は、下の別のテストで確かめる。
//!
//! 偽物の配信元（Google News の RSS・転送用ページ・batchexecute）と記事のサイトは、このテストの中に立てる。
//! `NEWS_FAKE_RSS` を設定すると、RSS はテストの中の偽物の代わりに外の偽物（Python の確かめに使ったものそのもの）に
//! 当てる。
//!
//! 壊れた設定は、Python では例外で巡回ごと止まる。こちらはそのフィードだけ飛ばすので、結果は「壊れた
//! フィードが無いとき」の Python の結果と同じになる（例の `rust_like`）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use serenity::all::CreateEmbed;
use sycs_bot::news::{self, NaiveZone, News, NewsConfig, Outlet};
use sycs_bot::news_source::TrustedDomains;
use sycs_core::settings::Settings;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const NOW: f64 = 1_795_565_100.25;

fn fixtures() -> &'static str {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/news")
}

/// 偽物が受けた要求。
#[derive(Default)]
struct Seen {
    /// 配信元に届いた行き先と名乗り。
    rss: Vec<(String, String)>,
    /// 転送用ページ・batchexecute・記事のページに届いた要求（方法と道）。
    google: Vec<String>,
    /// 真のあいだ、転送用ページを 429 で断る。
    refuse_pages: bool,
}

type Shared = Arc<Mutex<Seen>>;
/// 受けた要求のまとめ: (行き先, 名乗り, 転送用ページと記事への要求)。
type Log = (Vec<String>, Vec<String>, Vec<String>);

fn http(status: u16, ctype: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// 転送用ページ・batchexecute・記事のページの答え（`news_source_fake.rs` の偽物と同じ形）。記事の説明は
/// 「「<ID>」の媒体の説明です。」。
fn google_answer(origin: &str, method: &str, path: &str, form: &str) -> Vec<u8> {
    let html = |body: String| http(200, "text/html; charset=utf-8", &[], body.as_bytes());
    if method == "GET"
        && let Some(id) = path.strip_prefix("/rss/articles/")
    {
        return html(format!(
            r#"<html><div data-n-a-id="{id}" data-n-a-ts="1797806510" data-n-a-sg="SIG-{id}"></div></html>"#
        ));
    }
    if method == "POST" && path == "/_/DotsSplashUi/data/batchexecute" {
        let decoded =
            percent_encoding::percent_decode_str(form.strip_prefix("f.req=").unwrap_or(""))
                .decode_utf8_lossy()
                .into_owned();
        let freq: Value = serde_json::from_str(&decoded).unwrap_or(Value::Null);
        let mut entries: Vec<Value> = Vec::new();
        for rpc in freq[0].as_array().into_iter().flatten() {
            let inner: Value = serde_json::from_str(rpc[1].as_str().unwrap_or("")).unwrap();
            let id = inner[2].as_str().unwrap_or("");
            let target = format!(r#"["garturlres","{origin}/article/{id}",1]"#);
            entries.push(json!([
                "wrb.fr", "Fbv4je", target, null, null, null, "generic"
            ]));
        }
        let text = format!(")]}}'\n\n{}\n", Value::Array(entries));
        return http(200, "application/json", &[], text.as_bytes());
    }
    if method == "GET"
        && let Some(id) = path.strip_prefix("/article/")
    {
        return html(format!(
            r#"<html><head><meta property="og:description" content="「{id}」の媒体の説明です。"></head><body></body></html>"#
        ));
    }
    http(404, "text/plain", &[], b"unknown")
}

/// 行き先の `q=` を読む（`+` は空白、`%XX` は戻す。Python の parse_qs と同じ）。
fn query_of(target: &str) -> String {
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let raw = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("q="))
        .unwrap_or("")
        .replace('+', " ");
    percent_encoding::percent_decode_str(&raw)
        .decode_utf8_lossy()
        .into_owned()
}

/// 配信元の答え。`None` は「何も返さずに切る」（Python の偽物 fake_b8.py と同じ決め方）。
async fn rss_answer(target: &str) -> Option<Vec<u8>> {
    let q = query_of(target);
    let (kind, name) = q.split_once(':').unwrap_or((q.as_str(), ""));
    match kind {
        "status" => Some(http(
            name.parse().unwrap_or(500),
            "text/plain",
            &[],
            b"nope",
        )),
        // 状態は 200 以外で、中身は正しい RSS（状態を見ずに読んでしまう作りを見分ける）。
        "errfeed" => {
            let body = std::fs::read(format!("{}/rss/basic.xml", fixtures())).unwrap_or_default();
            Some(http(
                name.parse().unwrap_or(500),
                "application/xml",
                &[],
                &body,
            ))
        }
        "redirect" => {
            let to = format!("/rss/search?q=feed:{name}&hl=ja&gl=JP&ceid=JP:ja");
            Some(http(302, "text/plain", &[("Location", to)], b""))
        }
        "close" => None,
        // 答えない（時間切れを確かめる。Python の偽物には無い）。
        "hang" => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            None
        }
        _ => {
            let name = if kind == "feed" { name } else { "basic" };
            match std::fs::read(format!("{}/rss/{name}.xml", fixtures())) {
                Ok(body) => Some(http(200, "application/xml", &[], &body)),
                Err(_) => Some(http(404, "text/plain", &[], b"no such feed")),
            }
        }
    }
}

async fn start_fake() -> (String, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Shared = Arc::default();
    let (shared, origin) = (Arc::clone(&seen), base.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (seen, origin) = (Arc::clone(&shared), origin.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let header = |name: &str| {
                    head.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                    })
                };
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let (method, target) = (
                    first.next().unwrap_or("").to_string(),
                    first.next().unwrap_or("").to_string(),
                );
                let length: usize = header("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while buf.len() < header_end + length {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let answer = if method == "GET" && target.starts_with("/rss/search") {
                    let ua = header("user-agent").unwrap_or_default();
                    seen.lock().unwrap().rss.push((target.clone(), ua));
                    rss_answer(&target).await
                } else {
                    let form = String::from_utf8_lossy(&buf[header_end..]).to_string();
                    let refused = {
                        let mut seen = seen.lock().unwrap();
                        seen.google.push(format!("{method} {target}"));
                        seen.refuse_pages && target.starts_with("/rss/articles/")
                    };
                    Some(if refused {
                        http(429, "text/plain", &[], b"slow down")
                    } else {
                        google_answer(&origin, &method, &target, &form)
                    })
                };
                if let Some(bytes) = answer {
                    let _ = sock.write_all(&bytes).await;
                }
            });
        }
    });
    (base, seen)
}

/// 偽物（テストの中のものか、外に立てたもの）。
enum Fakes {
    Inside {
        base: String,
        seen: Shared,
    },
    /// 外の偽物（Python の確かめに使ったもの。転送用ページと記事は答えないので、概要は付かない）。
    Outside {
        rss: String,
    },
}

impl Fakes {
    async fn start() -> Self {
        match std::env::var("NEWS_FAKE_RSS") {
            Ok(rss) if !rss.is_empty() => Self::Outside { rss },
            _ => {
                let (base, seen) = start_fake().await;
                Self::Inside { base, seen }
            }
        }
    }

    fn rss_base(&self) -> &str {
        match self {
            Self::Inside { base, .. } => base,
            Self::Outside { rss, .. } => rss,
        }
    }

    async fn reset(&self) {
        match self {
            Self::Inside { seen, .. } => *seen.lock().unwrap() = Seen::default(),
            Self::Outside { rss } => {
                let client = reqwest::Client::new();
                client
                    .post(format!("{rss}/_reset"))
                    .body("")
                    .send()
                    .await
                    .unwrap();
            }
        }
    }

    /// 受けた要求を、Python の基準と同じ形で返す: (行き先, 名乗り, 転送用ページと記事への要求)。
    async fn log(&self) -> Log {
        let (rss, google): (Vec<(String, String)>, Vec<String>) = match self {
            Self::Inside { seen, .. } => {
                let s = seen.lock().unwrap();
                (s.rss.clone(), s.google.clone())
            }
            Self::Outside { rss } => {
                let bytes = reqwest::get(format!("{rss}/_log"))
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap();
                let log: Value = serde_json::from_slice(&bytes).unwrap();
                let text = |v: &Value| v.as_str().unwrap_or("").to_string();
                (
                    log["rss"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| (text(&r["target"]), text(&r["ua"])))
                        .collect(),
                    Vec::new(),
                )
            }
        };
        let sorted = |items: Vec<String>| {
            let mut unique: Vec<String> = items
                .into_iter()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            unique.sort();
            unique
        };
        (
            // `'` は Python が生で、こちらが %27 で送る（意味は同じ）。比べるときはそろえる。
            rss.iter().map(|(t, _)| t.replace("%27", "'")).collect(),
            sorted(rss.iter().map(|(_, ua)| ua.clone()).collect()),
            google,
        )
    }
}

/// Python の `embed.to_dict()`（種類と flags を除いたもの）と同じ形。
fn embed_json(embed: &CreateEmbed) -> Value {
    let mut v = serde_json::to_value(embed).unwrap();
    drop_nulls(&mut v);
    let map = v.as_object_mut().unwrap();
    map.remove("type");
    if map
        .get("fields")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        map.remove("fields");
    }
    v
}

/// null の項目を落とす（serenity は、サムネイルの幅や高さなどを null で書き出す。Discord は無視する）。
fn drop_nulls(value: &mut Value) {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
        map.values_mut().for_each(drop_nulls);
    }
}

/// 記録するだけの出口。
struct Recorder {
    text_channels: HashMap<u64, HashSet<u64>>,
    send_fails: HashSet<u64>,
    state: Mutex<Settings>,
    sends: Mutex<Vec<Value>>,
    /// 送ったメッセージの編集。`edit_fails` が真なら、記録だけして失敗を返す。
    edits: Mutex<Vec<Value>>,
    edit_fails: bool,
    writes: Mutex<Vec<Value>>,
}

impl Outlet for Recorder {
    fn is_text_channel(&self, guild_id: u64, channel_id: u64) -> bool {
        self.text_channels
            .get(&guild_id)
            .is_some_and(|channels| channels.contains(&channel_id))
    }

    /// メッセージの ID は、送った順の番号に 1000 を足したもの。
    async fn send(&self, channel_id: u64, embed: CreateEmbed) -> Result<u64, String> {
        let mut sends = self.sends.lock().unwrap();
        let message_id = 1000 + sends.len() as u64;
        sends.push(json!({"channel": channel_id, "embed": embed_json(&embed)}));
        if self.send_fails.contains(&channel_id) {
            Err("400 Bad Request".into())
        } else {
            Ok(message_id)
        }
    }

    async fn edit(
        &self,
        channel_id: u64,
        message_id: u64,
        embed: CreateEmbed,
    ) -> Result<(), String> {
        self.edits.lock().unwrap().push(json!({
            "channel": channel_id,
            "message": message_id,
            "embed": embed_json(&embed),
        }));
        if self.edit_fails {
            Err("404 Unknown Message".into())
        } else {
            Ok(())
        }
    }

    async fn save_state(&self, guild_id: u64, feed_id: &str, last_run: f64, seen: &[Value]) {
        let mut state = self.state.lock().unwrap();
        let before = state.clone();
        news::apply_feed_state(&mut state, guild_id, feed_id, last_run, seen);
        let row = state
            .guild(guild_id)
            .and_then(|g| g.get("news_feeds"))
            .and_then(Value::as_object)
            .and_then(|feeds| feeds.get(feed_id))
            .cloned()
            .unwrap_or(Value::Null);
        self.writes.lock().unwrap().push(json!({
            "guild": guild_id,
            "feed": feed_id,
            "changed": *state != before,
            "row": row,
        }));
    }
}

fn settings(guilds: &Value) -> Settings {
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

fn channels(case: &Value, key: &str) -> HashMap<u64, HashSet<u64>> {
    case[key]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(guild, ids)| {
            let ids = ids
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_u64)
                .collect();
            (guild.parse().unwrap(), ids)
        })
        .collect()
}

fn recorder(case: &Value) -> Recorder {
    Recorder {
        text_channels: channels(case, "text_channels"),
        send_fails: case["send_fails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect(),
        state: Mutex::new(settings(&case["guilds"])),
        sends: Mutex::default(),
        edits: Mutex::default(),
        edit_fails: false,
        writes: Mutex::default(),
    }
}

/// テストの巡回。媒体は絞らない（`trusted` を渡したときだけ絞る）。
fn news_for(fakes: &Fakes, fetch_timeout: Duration, trusted: Option<TrustedDomains>) -> News {
    let config = NewsConfig {
        rss_base: fakes.rss_base().into(),
        fetch_timeout,
        naive_zone: NaiveZone::Utc,
        fetch_spacing: Duration::ZERO,
        stagger_minutes: 0,
        proxy: None,
        // 偽物は 127.0.0.1 にいる（本番は内向きの記事を取らない）。
        allow_private_articles: true,
        trusted_domains: trusted.unwrap_or_else(TrustedDomains::all),
    };
    News::new(config)
}

/// 1 つの例を回して、Python の基準と同じ形にまとめる。
async fn run(fakes: &Fakes, case: &Value) -> Value {
    fakes.reset().await;
    // 概要の覚えは、例ごとに空から始める（Python の基準も例ごとに作り直している）。
    let news = news_for(fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(case);
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    let (rss, ua, _) = fakes.log().await;
    json!({
        "sends": *outlet.sends.lock().unwrap(),
        "writes": *outlet.writes.lock().unwrap(),
        "rss": rss,
        "ua": ua,
    })
}

/// 送った Embed から、要約・概要の項目を外す（基準の「要約 (Groq)」と、こちらの「記事の概要」。モジュールの説明）。
fn without_summaries(sends: &Value) -> Value {
    let mut sends = sends.clone();
    for send in sends.as_array_mut().into_iter().flatten() {
        let embed = &mut send["embed"];
        if let Some(fields) = embed.get_mut("fields").and_then(Value::as_array_mut) {
            fields.retain(|f| f["name"] != "要約 (Groq)" && f["name"] != news::SUMMARY_FIELD_NAME);
            if fields.is_empty()
                && let Some(map) = embed.as_object_mut()
            {
                map.remove("fields");
            }
        }
    }
    sends
}

/// 全部の例で、送るもの（要約・概要を除く）・書き戻すもの・配信元に届くものが Python と同じであること。
#[tokio::test(flavor = "multi_thread")]
async fn the_rounds_agree_with_python() {
    let read = |name: &str| std::fs::read_to_string(format!("{}/{name}", fixtures())).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&read("flow_cases.json")).unwrap();
    let expected: HashMap<String, Value> = read("flow_expected.jsonl")
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|v| (v["id"].as_str().unwrap().to_string(), v))
        .collect();
    assert_eq!(cases.len(), expected.len(), "基準と例の数が違う");
    let fakes = Fakes::start().await;
    let mut wrong = Vec::new();
    let mut pinned = 0;
    for case in &cases {
        let id = case["id"].as_str().unwrap();
        let python = &expected[id];
        // 壊れた設定: Python は例外で巡回ごと止まる。こちらは、壊れたフィードが無いときの Python と同じ。
        let like = match case["rust_like"].as_str() {
            Some(other) => {
                pinned += 1;
                assert!(
                    !python["aborted"].is_null(),
                    "{id}: Python が止まらなくなった（違えてあるところを見直す）"
                );
                &expected[other]
            }
            None => {
                assert!(python["aborted"].is_null(), "{id}: Python が止まった");
                python
            }
        };
        let got = run(&fakes, case).await;
        for key in ["sends", "writes", "rss", "ua"] {
            let (mut rs, mut py) = (got[key].clone(), like[key].clone());
            if key == "sends" {
                (rs, py) = (without_summaries(&rs), without_summaries(&py));
            }
            // 読めない文字コードの例は、壊れたフィードも取りには行く（中身が空になるだけ）。行き先と書き戻しは、
            // 最後の 1 つ（良いフィードのぶん）だけを比べる。
            if case["rust_like_tail"].as_bool().unwrap_or(false) && matches!(key, "rss" | "writes")
            {
                let last = |v: &Value| v.as_array().and_then(|a| a.last()).cloned();
                (rs, py) = (json!(last(&rs)), json!(last(&py)));
            }
            if rs != py {
                wrong.push(format!("{id} の {key}\n  py {py}\n  rs {rs}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} 件が Python と違う:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(pinned >= 8, "壊れた設定の例が減っている: {pinned}");
}

fn one_feed(query: &str) -> Value {
    json!({
        "guilds": {"1": {"news_feeds": {"f1": {"channel_id": 10, "query": query, "interval": 30}}}},
        "text_channels": {"1": [10]},
    })
}

/// `BOT_ONLY_GUILD_ID` で外したギルドは、取りにも行かず書き戻しもしないこと。
#[tokio::test(flavor = "multi_thread")]
async fn guilds_that_are_not_handled_are_left_alone() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(&one_feed("feed:basic"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |guild| guild != 1, NOW).await;
    let (rss, _, google) = fakes.log().await;
    assert!(
        rss.is_empty() && google.is_empty(),
        "外したギルドの RSS を取りに行った"
    );
    assert!(outlet.sends.lock().unwrap().is_empty());
    assert!(outlet.writes.lock().unwrap().is_empty());
    // 外していなければ送る。
    news::run_news_feeds(&news, &outlet, snapshot, |guild| guild == 1, NOW).await;
    assert_eq!(outlet.sends.lock().unwrap().len(), 3);
}

/// 配信元が答えなければ時間切れで諦め、送らずに時刻だけ書き戻すこと（送り直しはしない）。
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_source_times_out() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    let news = news_for(&fakes, Duration::from_millis(1500), None);
    let outlet = recorder(&one_feed("hang"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    let started = Instant::now();
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1400),
        "待たずに諦めた"
    );
    let (rss, _, _) = fakes.log().await;
    assert_eq!(rss.len(), 1, "時間切れのあとで送り直した");
    assert!(outlet.sends.lock().unwrap().is_empty());
    let writes = outlet.writes.lock().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["row"]["last_run"], NOW);
}

/// 概要（記事の材料）は覚えておき、同じ記事を次の巡回で送り直すときは取り直さないこと。
#[tokio::test(flavor = "multi_thread")]
async fn summaries_are_remembered_between_rounds() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    // 送信が失敗するチャンネル: 記事は「送った」にならず、次の巡回でまた送ろうとする。
    let mut case = one_feed("feed:basic");
    case["send_fails"] = json!([10]);
    let outlet = recorder(&case);
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    // 2 回目は次の区切り（interval は下限の 60 分。日本時間の毎時 0 分）を過ぎてから。
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW + 3600.0).await;
    let (rss, _, google) = fakes.log().await;
    assert_eq!(rss.len(), 2);
    assert_eq!(outlet.sends.lock().unwrap().len(), 6, "送り直していない");
    // 1 回目: 転送用ページ 3 回・batchexecute 1 回・記事のページ 3 回。2 回目は覚えた材料を使う。
    assert_eq!(
        google.len(),
        7,
        "覚えた概要を使わずに取り直した: {google:?}"
    );
    // 区切りを過ぎていなければ走らない（NOW は毎時 0 分の 5 分後。+3600+1799 は同じ時の 34 分 59 秒）。
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW + 3600.0 + 1799.0).await;
    assert_eq!(fakes.log().await.0.len(), 2, "interval の前に取りに行った");
}

/// 回数の制限（429）が来たら、その回の巡回を打ち切り、時刻を書かない（次の巡回で取り直す）。残りのフィードにも
/// 取りに行かない（同じ相手なので、続けると制限が延びる）。2026-12-02 に本番で Google News の 429 が出た。
#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limited_round_stops_and_keeps_the_time() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(&json!({
        "guilds": {"1": {"news_feeds": {
            "a": {"channel_id": 10, "query": "status:429", "interval": 30},
            "b": {"channel_id": 10, "query": "feed:basic", "interval": 30},
        }}},
        "text_channels": {"1": [10]},
    }));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    let (rss, _, google) = fakes.log().await;
    assert_eq!(
        rss.len(),
        1,
        "429 のあとに残りのフィードへ取りに行った: {rss:?}"
    );
    assert!(
        rss[0].contains("status:429") || rss[0].contains("status%3A429"),
        "{rss:?}"
    );
    assert!(google.is_empty());
    assert!(outlet.sends.lock().unwrap().is_empty());
    assert!(
        outlet.writes.lock().unwrap().is_empty(),
        "429 の回に時刻を書いた（次の巡回まで番が来なくなる）"
    );
}

/// 送った Embed の「記事の概要」の値（無ければ None）。
fn summary_of(send: &Value) -> Option<String> {
    send["embed"]["fields"]
        .as_array()?
        .iter()
        .find(|f| f["name"] == news::SUMMARY_FIELD_NAME)
        .and_then(|f| f["value"].as_str())
        .map(str::to_string)
}

/// 記事の概要は、元の記事の媒体が書いた説明（og:description）。Google News の転送用の URL を直して取る。
#[tokio::test(flavor = "multi_thread")]
async fn the_summary_is_the_publishers_description() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(&one_feed("feed:basic"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    let sends = outlet.sends.lock().unwrap().clone();
    // 古い順に送る（basic.xml の 3 件目・2 件目・1 件目）。
    let summaries: Vec<Option<String>> = sends.iter().map(summary_of).collect();
    assert_eq!(
        summaries,
        [
            Some("「CBMiCCC333」の媒体の説明です。".to_string()),
            Some("「CBMiBBB222」の媒体の説明です。".to_string()),
            Some("「CBMiAAA111」の媒体の説明です。".to_string()),
        ]
    );
    // 転送用ページは記事ごと、元の URL を尋ねるのはまとめて 1 回。
    let (_, _, google) = fakes.log().await;
    let asks = google.iter().filter(|r| r.contains("batchexecute")).count();
    assert_eq!(asks, 1, "{google:?}");
}

/// Google に 429 で断られた記事は、概要なしで先に送り、10 分後・30 分後・1 時間後に取り直して、取れたら送った
/// メッセージに付け足すこと（本番で、1 件目から断られて概要の無い記事が並ぶことがあった）。
#[tokio::test(flavor = "multi_thread")]
async fn refused_summaries_are_added_later() {
    let (base, seen) = start_fake().await;
    seen.lock().unwrap().refuse_pages = true;
    let fakes = Fakes::Inside {
        base,
        seen: Arc::clone(&seen),
    };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(&one_feed("feed:basic"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    let asked = || seen.lock().unwrap().google.len();
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    let sends = outlet.sends.lock().unwrap().clone();
    assert_eq!(sends.len(), 3, "断られた記事を送っていない");
    assert!(sends.iter().all(|s| summary_of(s).is_none()));
    assert_eq!(asked(), 1, "断られたあとも尋ねた");
    // 10 分たつまでは尋ねない。10 分後はまだ断られる（1 件目だけ尋ねて、残りは次へ回す）。
    news::add_late_summaries(&news, &outlet, NOW + 599.0).await;
    assert_eq!(asked(), 1);
    news::add_late_summaries(&news, &outlet, NOW + 600.0).await;
    assert_eq!(asked(), 2);
    assert!(outlet.edits.lock().unwrap().is_empty());
    // 次は 30 分後。取れたので、送った 3 件に付け足す。
    seen.lock().unwrap().refuse_pages = false;
    news::add_late_summaries(&news, &outlet, NOW + 1799.0).await;
    assert_eq!(asked(), 2);
    news::add_late_summaries(&news, &outlet, NOW + 1800.0).await;
    let edits = outlet.edits.lock().unwrap().clone();
    assert_eq!(edits.len(), 3, "{edits:?}");
    for (i, id) in ["CBMiCCC333", "CBMiBBB222", "CBMiAAA111"]
        .iter()
        .enumerate()
    {
        assert_eq!(edits[i]["channel"], sends[i]["channel"]);
        assert_eq!(edits[i]["message"], json!(1000 + i));
        assert_eq!(
            summary_of(&edits[i]),
            Some(format!("「{id}」の媒体の説明です。"))
        );
        // 概要のほかは、送ったときのまま。
        assert_eq!(edits[i]["embed"]["title"], sends[i]["embed"]["title"]);
        assert_eq!(edits[i]["embed"]["footer"], sends[i]["embed"]["footer"]);
    }
    // 付け足した記事は、もう尋ねない。
    let before = asked();
    news::add_late_summaries(&news, &outlet, NOW + 3600.0).await;
    assert_eq!(asked(), before);
    assert_eq!(outlet.edits.lock().unwrap().len(), 3);
}

/// 3 回取り直して全部断られたら、諦めること。
#[tokio::test(flavor = "multi_thread")]
async fn late_summaries_give_up_after_an_hour() {
    let (base, seen) = start_fake().await;
    seen.lock().unwrap().refuse_pages = true;
    let fakes = Fakes::Inside {
        base,
        seen: Arc::clone(&seen),
    };
    let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
    let outlet = recorder(&one_feed("feed:basic"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    // 送ったときに 1 回、10 分後・30 分後・1 時間後に 1 回ずつ。そのあとは尋ねない。
    for (after, want) in [(600.0, 2), (1800.0, 3), (3600.0, 4), (7200.0, 4)] {
        news::add_late_summaries(&news, &outlet, NOW + after).await;
        assert_eq!(seen.lock().unwrap().google.len(), want, "{after} 秒後");
    }
    assert!(outlet.edits.lock().unwrap().is_empty());
}

/// 送れなかった記事は待たないこと（付け足す先が無い）。消されたメッセージの記事は、1 回で諦めること。
#[tokio::test(flavor = "multi_thread")]
async fn messages_that_are_not_there_are_not_edited_again() {
    for (send_fails, edits) in [(true, 0), (false, 3)] {
        let (base, seen) = start_fake().await;
        seen.lock().unwrap().refuse_pages = true;
        let fakes = Fakes::Inside {
            base,
            seen: Arc::clone(&seen),
        };
        let news = news_for(&fakes, news::FETCH_TIMEOUT, None);
        let mut case = one_feed("feed:basic");
        if send_fails {
            case["send_fails"] = json!([10]);
        }
        let mut outlet = recorder(&case);
        outlet.edit_fails = true;
        let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
        news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
        seen.lock().unwrap().refuse_pages = false;
        for after in [600.0, 1800.0, 3600.0] {
            news::add_late_summaries(&news, &outlet, NOW + after).await;
        }
        assert_eq!(
            outlet.edits.lock().unwrap().len(),
            edits,
            "send_fails={send_fails}"
        );
    }
}

/// 信用できる媒体の一覧に無い配信元の記事は、送らず「送った」にも入れないこと（一覧を足せば、次の番から送る）。
#[tokio::test(flavor = "multi_thread")]
async fn untrusted_sources_are_not_sent() {
    let (base, seen) = start_fake().await;
    let fakes = Fakes::Inside { base, seen };
    // basic.xml の配信元: 1 件目 space.example.jp・2 件目 www.local-times.example.com・3 件目は無し。
    let trusted = TrustedDomains::only(&["space.example.jp"]);
    let news = news_for(&fakes, news::FETCH_TIMEOUT, Some(trusted));
    let outlet = recorder(&one_feed("feed:basic"));
    let snapshot = || Arc::new(outlet.state.lock().unwrap().clone());
    news::run_news_feeds(&news, &outlet, snapshot, |_| true, NOW).await;
    let sends = outlet.sends.lock().unwrap().clone();
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["embed"]["title"], "新しい観測衛星の打ち上げに成功");
    let writes = outlet.writes.lock().unwrap().clone();
    assert_eq!(
        writes[0]["row"]["seen_hashes"],
        json!([news::url_hash(
            "https://news.google.com/rss/articles/CBMiAAA111?oc=5"
        )])
    );
    // 元の記事の URL（127.0.0.1）は一覧に無いので、記事のページは取りに行かない（概要なしで送る）。
    assert_eq!(summary_of(&sends[0]), None);
    let (_, _, google) = fakes.log().await;
    assert!(
        !google.iter().any(|r| r.contains("/article/")),
        "{google:?}"
    );
    // 429 のほかのわけで概要が無い記事は、あとから取り直さない。
    news::add_late_summaries(&news, &outlet, NOW + 3600.0).await;
    assert_eq!(fakes.log().await.2.len(), google.len());
}

/// RSS はブラウザの名前で取りに行く（ボットと名乗ると Google News が厳しく数える）。
#[test]
fn the_fetcher_does_not_call_itself_a_bot() {
    let ua = news::USER_AGENT.to_ascii_lowercase();
    assert!(!ua.contains("bot") && !ua.contains("compatible"), "{ua}");
    assert!(news::FETCH_SPACING >= Duration::from_secs(1));
}
