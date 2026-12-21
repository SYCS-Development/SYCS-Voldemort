//! 開発者パネルのうち外へ出るもの（`sycs_admin::dev::remote`。earthquakes・send-message・forward-message・news-send・
//! channels・user）が、本物の Python の管理画面と同じ答えを返し、外へ同じ要求を出すこと。
//!
//! 基準は `fixtures/dev_remote/expected.json`（本物の管理画面を 1 つの偽物〔Discord・P2P地震情報・ニュースの RSS・
//! Groq〕に当てて回した答え）。ここでも同じ答え方の偽物（`support::FakeDiscord`）を立て、時刻・CSRF の印・インシデントの
//! ID を同じ並びにし、外へ出るものの行き先を偽物に向けて（[`Remote::new`]。Groq は基準の `groq_env` と例の鍵で作る）、
//! 同じ要求を [`AdminApp::respond`] に渡す。
//!
//! 比べるのは、要求ごとの状態・見出しの全部・本文（バイトまで）・偽物に届いた要求（メソッド・パス・Authorization・
//! Content-Type・本文）と、例ごとに足した数と `incidents.jsonl` の行。例の数は `cases.json` と同じであること。
//!
//! **news-send の要約は比べない。** Python の頃は見出しだけを Groq に渡して要約させていた。2026-12-21 から、Bot の
//! 配信と同じく、信用できる媒体の記事に、媒体が書いた説明を「記事の概要」として付ける（Groq は使わない）。基準の
//! Groq への要求と「要約 (Groq)」の項目、こちらの Google の転送用ページへの要求と「記事の概要」の項目は、どちらも
//! 外してから比べる（ここでは媒体を絞らない。概要と絞り込みは `news_source` と Bot のテストで確かめる）。

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::Method;
use serde_json::{Value, json};
use sycs_admin::app::{AdminApp, Config, Deps, Random, Reply};
use sycs_admin::auth::{Discord, DiscordConfig};
use sycs_admin::dev::DevPanel;
use sycs_admin::dev::news::{self, News, NewsConfig};
use sycs_admin::dev::remote::{Remote, SUMMARY_FIELD};
use sycs_admin::metrics::INCIDENTS_FILE;
use sycs_admin::news_source::TrustedDomains;
use sycs_admin::routes;
use sycs_admin::templates::{Pages, PagesConfig};
use sycs_admin::views::Site;
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};

use support::{API_PREFIX, FakeDiscord, compare_reply, finish, incoming, sorted_requests};

/// Groq の API のパス（groq SDK が `GROQ_BASE_URL` の後ろに付けるもの）。
const GROQ_PATH: &str = "/openai/v1/chat/completions";

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/dev_remote/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "基準が読めません（{path}）: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

fn pages() -> Arc<Pages> {
    let config = PagesConfig {
        templates_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../webapp_admin/templates"),
        static_dir: PathBuf::from("/nonexistent-admin-fixture-static"),
        asset_version: "admin".to_string(),
    };
    Arc::new(Pages::load(&config).unwrap_or_else(|e| panic!("テンプレートを読めません: {e}")))
}

/// 例ごとに 1 から数える、決まった並びの乱数（generate.py の Sequence と同じ）。
struct Sequence {
    token_base: u64,
    id_base: u64,
    tokens: AtomicU64,
    ids: AtomicU64,
}

impl Random for Sequence {
    fn token_hex(&self, _nbytes: usize) -> String {
        let n = self.tokens.fetch_add(1, Ordering::SeqCst) + 1;
        format!("{:064x}", self.token_base + n)
    }

    fn uuid_hex(&self) -> String {
        let n = self.ids.fetch_add(1, Ordering::SeqCst) + 1;
        format!("{:032x}", self.id_base + n)
    }
}

/// 要求ごとに決める時刻。
#[derive(Clone)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn new(now: f64) -> Self {
        Self(Arc::new(AtomicU64::new(now.to_bits())))
    }

    fn set(&self, now: f64) {
        self.0.store(now.to_bits(), Ordering::SeqCst);
    }

    fn source(&self) -> Arc<dyn Fn() -> f64 + Send + Sync> {
        let bits = Arc::clone(&self.0);
        Arc::new(move || f64::from_bits(bits.load(Ordering::SeqCst)))
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_string()
}

fn admin_config(monitor_dir: &Path, dev_user_id: &str) -> Config {
    Config {
        secure_cookies: false,
        trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
        dev_user_id: dev_user_id.to_string(),
        monitor_dir: monitor_dir.to_path_buf(),
    }
}

/// 足した数（名前とラベルの順）。
fn counters(app: &AdminApp) -> Value {
    let mut drained = app.metrics().http().reporter().counters().drain();
    drained.sort();
    Value::Array(
        drained
            .into_iter()
            .map(|(name, labels, amount)| json!([name, labels, amount]))
            .collect(),
    )
}

fn incident_lines(dir: &Path) -> Value {
    let text = std::fs::read_to_string(dir.join(INCIDENTS_FILE)).unwrap_or_default();
    Value::Array(
        text.split('\n')
            .filter(|line| !line.is_empty())
            .map(|line| json!(line))
            .collect(),
    )
}

/// 鍵の順に頼らない書き方（辞書の鍵を並べ直す）。
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> = map
                .iter()
                .map(|(key, item)| (key, canonical(item)))
                .collect();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, item)| (key.clone(), item))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// 記事の概要のための要求か（基準の Groq・こちらの Google の転送用ページと batchexecute）。比べない（モジュールの説明）。
fn is_summary_request(request: &Value) -> bool {
    let path = request["path"].as_str().unwrap_or("");
    path == GROQ_PATH || path.starts_with("/rss/articles/") || path.contains("/_/DotsSplashUi/")
}

/// Discord へ送った Embed から、要約・概要の項目を外す（基準の「要約 (Groq)」とこちらの「記事の概要」）。外したときは、
/// 両方を同じ書き方（鍵の順）に揃える。
fn without_summary_fields(request: &mut Value) {
    let Ok(mut body) = serde_json::from_str::<Value>(request["body"].as_str().unwrap_or("")) else {
        return;
    };
    if !body["embeds"].is_array() {
        return;
    }
    for embed in body["embeds"].as_array_mut().into_iter().flatten() {
        let Some(fields) = embed.get_mut("fields").and_then(Value::as_array_mut) else {
            continue;
        };
        fields.retain(|f| f["name"] != "要約 (Groq)" && f["name"] != SUMMARY_FIELD);
        if fields.is_empty()
            && let Some(map) = embed.as_object_mut()
        {
            map.remove("fields");
        }
    }
    // 項目を外したものも外さなかったものも、同じ書き方にする。
    request["body"] = Value::String(canonical(&body).to_string());
}

/// 偽物に届いた要求を比べられる形にする（記事の概要のための要求を落とし、Embed から要約・概要の項目を外す）。
fn normalized(requests: &[Value]) -> Vec<Value> {
    requests
        .iter()
        .filter(|request| !is_summary_request(request))
        .map(|request| {
            let mut request = request.clone();
            without_summary_fields(&mut request);
            request
        })
        .collect()
}

/// 例の外へ出るものの行き先（偽物）。ニュースの媒体は絞らない（基準と同じ 1 件目を送るため）。記事の材料は取りに
/// 行くが、偽物の Google は答えず（例に無い要求には 500）、基準の記事のリンクは名前を引けない `example.test` なので、
/// 概要は付かない（外へは出ない）。
fn remote(data: &Value, root: &str) -> Remote {
    let config = NewsConfig {
        rss_base: root.to_string(),
        fetch_timeout: news::FETCH_TIMEOUT,
        naive_offset: news::jst(),
        proxy: None,
        trusted_domains: TrustedDomains::all(),
    };
    let quake_api = format!("{root}{}", text(&data["quake_path"]));
    Remote::new(&quake_api, News::new(config))
}

/// 1 つの例の要求を順に送り、違うところを並べる。
async fn run_case(
    data: &Value,
    case: &Value,
    pages: &Arc<Pages>,
    fake: &FakeDiscord,
) -> Vec<String> {
    let name = case["name"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let clock = Clock::new(data["now"].as_f64().unwrap());
    let root = fake.api_base().strip_suffix(API_PREFIX).unwrap();
    let dev = DevPanel::unconfigured().with_remote(remote(data, root));
    let config = DiscordConfig {
        client_id: text(&data["discord"]["client_id"]),
        bot_token: text(&case["bot_token"]),
        ..DiscordConfig::from_lookup(|_| None)
    };
    let site = Arc::new(
        Site::new(
            Arc::clone(pages),
            Arc::new(Discord::new(config, fake.api_base()).unwrap()),
            Arc::new(|| Ok(0)),
            Arc::new(|| "unused-state".to_string()),
        )
        .with_dev(Arc::new(dev)),
    );
    let deps = Deps {
        clock: clock.source(),
        random: Arc::new(Sequence {
            token_base: data["token_base"].as_u64().unwrap(),
            id_base: data["id_base"].as_u64().unwrap(),
            tokens: AtomicU64::new(0),
            ids: AtomicU64::new(0),
        }),
        pages: pages.clone(),
        reporter: Arc::new(Reporter::new("test", None)),
    };
    let app = Arc::new(AdminApp::new(
        admin_config(dir.path(), case["dev_user_id"].as_str().unwrap()),
        data["secret"].as_str().unwrap(),
        deps,
        routes::default_routes(&site),
    ));
    let mut wrong = Vec::new();
    for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        clock.set(step["now"].as_f64().unwrap());
        fake.script(&step["fake_responses"]);
        let request = incoming(&step["request"]);
        let label = format!(
            "「{name}」の {i} 番目（{} {}）",
            request.method, step["request"]["target"]
        );
        let reply: Reply = app.respond(request.clone()).await;
        for problem in compare_reply(&step["response"], &reply, request.method == Method::HEAD) {
            wrong.push(format!("{label}: {problem}"));
        }
        let want = sorted_requests(&normalized(step["fake"].as_array().unwrap()));
        let got = sorted_requests(&normalized(&fake.take()));
        if got != want {
            wrong.push(format!(
                "{label}: 外に届いた要求:\n    Python {want:?}\n    Rust   {got:?}"
            ));
        }
    }
    let got = counters(&app);
    if got != case["counters"] {
        wrong.push(format!(
            "「{name}」の数:\n    Python {}\n    Rust   {got}",
            case["counters"]
        ));
    }
    let lines = incident_lines(dir.path());
    if lines != case["incidents"] {
        wrong.push(format!(
            "「{name}」のインシデント:\n    Python {}\n    Rust   {lines}",
            case["incidents"]
        ));
    }
    wrong
}

/// 直近の地震・送信・転記・ニュースの即時送信・チャンネルと利用者の参照が、確かめ・検証・回数の制限・断る文・外へ出す
/// 要求・使い回し（チャンネルの一覧と要約）まで、Python と同じであること。
#[tokio::test]
async fn the_remote_developer_panel_answers_like_python() {
    let data = fixture("expected.json");
    let document = fixture("cases.json");
    let cases = data["cases"].as_array().unwrap();
    assert_eq!(
        cases.len(),
        document["cases"].as_array().unwrap().len(),
        "基準の例の数が cases.json と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let pages = pages();
    let fake = FakeDiscord::start().await;
    let mut wrong = Vec::new();
    for case in cases {
        wrong.extend(run_case(&data, case, &pages, &fake).await);
    }
    finish(&wrong);
}
