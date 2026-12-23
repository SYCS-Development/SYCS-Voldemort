//! 開発者パネルのうち中で済むもの（`sycs_admin::dev`。概要・ログ・設定の書き出しと取り込み・DJAudio のキャッシュ・
//! Bot への依頼）が、本物の Python の管理画面と同じ答えを返すこと。
//!
//! 基準は `fixtures/dev_local/expected.json`（本物の管理画面を偽物の Discord に当て、Bot への依頼は本物の
//! `services.dev_signals` を、設定は本物の `settings_pg.PostgresSettings` を、どちらも使い捨ての SQLite に向けて回した
//! 答え）。ここでも同じ答え方の偽物の Discord（`support::FakeDiscord`）を立て、時刻・CSRF の印・インシデントの ID を
//! 同じ並びにし、例の設定（Postgres を使わない置き場 [`SettingsStore::memory`]）・依頼の置き場（[`MemorySignals`]）・
//! DJAudio のキャッシュ（一時ディレクトリに例のファイル）・ログ（答えにパスが出るので基準と同じ場所に例のファイル）・
//! 環境変数（基準の `import_env` と例の `env`）を用意して、同じ要求を [`AdminApp::respond`] に渡す。
//!
//! 比べるのは要求ごとの状態・見出しの全部・本文（バイトまで）・偽物の Discord に届いた要求・依頼の表の行
//! （番号・用途・畳む鍵・中身の文字）・書いたあとの設定（鍵の並びまで）と版番号と書くたびの版番号・キャッシュの
//! 置き場に残ったファイルと、例ごとに足した数と `incidents.jsonl` の行。

mod support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Bytes;
use axum::http::Method;
use serde_json::{Map, Value, json};
use sycs_admin::app::{AdminApp, Config, Deps, Incoming, Random, Reply};
use sycs_admin::apps::getters::DjaudioDefaults;
use sycs_admin::apps::store::{self, SettingsStore};
use sycs_admin::apps::voices::Voices;
use sycs_admin::apps::{self, Panels};
use sycs_admin::auth::{Discord, DiscordConfig};
use sycs_admin::dev::DevPanel;
use sycs_admin::dev::env_rows::{ConfigValues, EnvRows};
use sycs_admin::dev::signals::{MemorySignals, SignalStore};
use sycs_admin::metrics::INCIDENTS_FILE;
use sycs_admin::routes;
use sycs_admin::templates::{Pages, PagesConfig};
use sycs_admin::views::Site;
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};

use support::{FakeDiscord, compare_reply, finish, hex_bytes, incoming, sorted_requests};

fn expected() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/dev_local/expected.json"
    );
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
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

/// `[[16 進, 回数], …]` をバイトにする（generate.py の書き方）。
fn expand(runs: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for run in runs.as_array().into_iter().flatten() {
        let piece = hex_bytes(run[0].as_str().unwrap());
        for _ in 0..run[1].as_u64().unwrap() {
            out.extend_from_slice(&piece);
        }
    }
    out
}

/// 基準に書いた、Python が実際に送った要求を作り直す（本文はくり返しの書き方から）。
fn request_of(request: &Value) -> Incoming {
    let mut made = incoming(request);
    made.body = Bytes::from(expand(&request["body_runs"]));
    made
}

/// 例のファイルを置き場に作り直す（名前・中身・大きさ・更新時刻。ディレクトリも）。
fn write_files(dir: &Path, files: &Value) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    for file in files.as_array().into_iter().flatten() {
        let path = dir.join(file["name"].as_str().unwrap());
        if file["dir"].as_bool() == Some(true) {
            std::fs::create_dir_all(&path).unwrap();
            continue;
        }
        match file["size"].as_u64() {
            Some(size) => std::fs::File::create(&path).unwrap().set_len(size).unwrap(),
            None => std::fs::write(&path, expand(&file["runs"])).unwrap(),
        }
        if let Some(seconds) = file["mtime"].as_u64() {
            let when = UNIX_EPOCH + Duration::from_secs(seconds);
            let handle = std::fs::File::options().write(true).open(&path).unwrap();
            handle.set_modified(when).unwrap();
        }
    }
}

/// 置き場にいまある名前（名前の順）。
fn listing(dir: &Path) -> Value {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    json!(names)
}

/// 例の設定の置き場（`{"$raise": …}` なら読み込めない置き場。版番号は Python が取り込んだあとの版）。
fn settings_store(case: &Value, stamp: &str) -> SettingsStore {
    let spec = &case["settings"];
    if spec.get("$raise").is_some() {
        return SettingsStore::failing(&text(&spec["message"]));
    }
    let mut settings = store::settings_from_document(spec);
    settings.version = case["initial_version"].as_i64().unwrap();
    SettingsStore::memory(settings, stamp)
}

/// いまの手元の設定のギルド（鍵の順）と版番号。読み込めない置き場は null と 0。
fn current(store: &SettingsStore) -> (Value, i64) {
    match store.try_snapshot() {
        Ok(settings) => {
            let guilds: Map<String, Value> = settings
                .guilds
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            (Value::Object(guilds), settings.version)
        }
        Err(_) => (Value::Null, 0),
    }
}

/// 鍵の並びまで同じか（serde_json の文字にして比べる）。
fn same(want: &Value, got: &Value) -> bool {
    serde_json::to_string(want).unwrap() == serde_json::to_string(got).unwrap()
}

/// 例の環境変数（基準の `import_env` に、例の `env` を重ねる。null は消す）と、`config.py` が起動のときに決めた値
/// （`import_env` だけから）。
fn env_rows(data: &Value, case: &Value) -> EnvRows {
    let base: HashMap<String, String> = data["import_env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), text(value)))
        .collect();
    let config = ConfigValues::from_lookup(&|key: &str| base.get(key).cloned());
    let mut now = base.clone();
    for (key, value) in case["env"].as_object().into_iter().flatten() {
        match value.as_str() {
            Some(value) => now.insert(key.clone(), value.to_string()),
            None => now.remove(key),
        };
    }
    EnvRows::new(Arc::new(move |key: &str| now.get(key).cloned()), config)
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

/// 依頼の表の行（`[番号, 用途, 畳む鍵, 中身]`）。
fn signal_rows(signals: &MemorySignals) -> Value {
    let rows: Vec<Value> = signals
        .rows()
        .into_iter()
        .map(|row| json!([row.id, row.task, row.dedupe_key, row.payload]))
        .collect();
    Value::Array(rows)
}

/// 1 つの例の要求を順に送り、違うところを並べる。
async fn run_case(
    data: &Value,
    case: &Value,
    pages: &Arc<Pages>,
    fake: &FakeDiscord,
) -> Vec<String> {
    let name = case["name"].as_str().unwrap();
    let monitor = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let log_dir = PathBuf::from(text(&data["log_dir"]));
    write_files(cache.path(), &case["cache_files"]);
    write_files(&log_dir, &case["log_files"]);
    let clock = Clock::new(data["now"].as_f64().unwrap());
    let settings = Arc::new(settings_store(case, data["stamp"].as_str().unwrap()));
    let failing = |key: &str| case["signals"][key].as_str() == Some("fail");
    let signals = Arc::new(MemorySignals::failing(failing("write"), failing("pending")));
    let dev = DevPanel::new(
        Arc::clone(&signals) as Arc<dyn SignalStore>,
        cache.path().to_path_buf(),
        log_dir.clone(),
        env_rows(data, case),
    );
    let panels = Panels::new(
        Arc::clone(&settings),
        Voices::disabled(),
        DjaudioDefaults::PYTHON,
    );
    let config = DiscordConfig {
        client_id: text(&data["discord"]["client_id"]),
        bot_token: text(&case["bot_token"]),
        ..DiscordConfig::from_lookup(|_| None)
    };
    let site = Arc::new(
        Site::new(
            Arc::clone(pages),
            Arc::new(Discord::new(config, fake.api_base()).unwrap()),
            apps::stored_guild_count(&settings),
            Arc::new(|| "unused-state".to_string()),
        )
        .with_panels(Arc::new(panels))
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
        admin_config(monitor.path(), case["dev_user_id"].as_str().unwrap()),
        data["secret"].as_str().unwrap(),
        deps,
        routes::default_routes(&site),
    ));
    let mut wrong = Vec::new();
    for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        clock.set(step["now"].as_f64().unwrap());
        fake.script(&step["discord_responses"]);
        let request = request_of(&step["request"]);
        let label = format!(
            "「{name}」の {i} 番目（{} {}）",
            request.method, step["request"]["target"]
        );
        let reply: Reply = app.respond(request.clone()).await;
        for problem in compare_reply(&step["response"], &reply, request.method == Method::HEAD) {
            wrong.push(format!("{label}: {problem}"));
        }
        let want = sorted_requests(step["discord"].as_array().unwrap());
        let got = sorted_requests(&fake.take());
        if got != want {
            wrong.push(format!(
                "{label}: Discord に届いた要求:\n    Python {want:?}\n    Rust   {got:?}"
            ));
        }
        let rows = signal_rows(&signals);
        if rows != step["signals"] {
            wrong.push(format!(
                "{label}: Bot への依頼の表:\n    Python {}\n    Rust   {rows}",
                step["signals"]
            ));
        }
        let (guilds, version) = current(&settings);
        if !same(&step["settings"], &guilds) {
            wrong.push(format!(
                "{label}: 書いたあとの設定:\n    Python {}\n    Rust   {guilds}",
                step["settings"]
            ));
        }
        if step["version"].as_i64() != Some(version) {
            wrong.push(format!(
                "{label}: 版番号: Python {} / Rust {version}",
                step["version"]
            ));
        }
        let writes = json!(settings.take_writes());
        if writes != step["writes"] {
            wrong.push(format!(
                "{label}: 書くたびの版番号: Python {} / Rust {writes}",
                step["writes"]
            ));
        }
        let files = listing(cache.path());
        if files != step["cache"] {
            wrong.push(format!(
                "{label}: キャッシュの置き場:\n    Python {}\n    Rust   {files}",
                step["cache"]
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
    let lines = incident_lines(monitor.path());
    if lines != case["incidents"] {
        wrong.push(format!(
            "「{name}」のインシデント:\n    Python {}\n    Rust   {lines}",
            case["incidents"]
        ));
    }
    wrong
}

/// 基準の概要の例から作る、Rust だけの例。
///
/// - Discord がサーバーの一覧を 429 で断ったら、前に取れた一覧で同じ答えを返す（基準の `overview_full` のあとに、
///   同じ要求をもう 1 回送る）
/// - Access の確かめの道（`/admin/api/dev/access`）は、Discord に何も尋ねずに答え、開発者でなければ概要と同じに断る
fn cases_added_in_rust(cases: &[Value]) -> Vec<Value> {
    let named = |name: &str| {
        let found = cases.iter().find(|case| case["name"] == name);
        found
            .unwrap_or_else(|| panic!("基準に {name} が無い"))
            .clone()
    };
    let add = |case: &mut Value, step: Value| {
        case["steps"].as_array_mut().unwrap().push(step);
        for row in case["counters"].as_array_mut().unwrap() {
            row[2] = json!(row[2].as_u64().unwrap() + 1);
        }
    };
    let guilds = "GET /users/@me/guilds?limit=200 Bot";

    let mut refused = named("overview_full");
    refused["name"] = json!("overview_guilds_429_after_success");
    let mut again = refused["steps"][1].clone();
    assert!(again["discord_responses"].get(guilds).is_some());
    again["discord_responses"][guilds] = json!({
        "status": 429,
        "json": {"message": "You are being rate limited.", "retry_after": 0.4, "global": false},
        "headers": {"Retry-After": "1"}
    });
    add(&mut refused, again);

    let mut probe = named("overview_full");
    probe["name"] = json!("access_asks_discord_nothing");
    let mut step = probe["steps"][1].clone();
    let body = r#"{"ok":true}"#;
    step["request"]["target"] = json!("/admin/api/dev/access");
    step["discord_responses"] = json!({});
    step["discord"] = json!([]);
    step["response"]["body"] = json!(body);
    for header in step["response"]["headers"].as_array_mut().unwrap() {
        if header[0] == "content-length" {
            header[1] = json!(body.len().to_string());
        }
    }
    add(&mut probe, step);

    let mut added = vec![refused, probe];
    for name in [
        "overview_without_session",
        "overview_other_user",
        "overview_dev_disabled",
    ] {
        let mut case = named(name);
        case["name"] = json!(name.replace("overview", "access"));
        case["steps"][0]["request"]["target"] = json!("/admin/api/dev/access");
        added.push(case);
    }
    added
}

/// 概要・ログ・設定の書き出しと取り込み・キャッシュの一覧と削除と掃除・定期の処理・通知のテスト・地震のリプレイが、
/// 確かめ・検証・回数の制限・断る文・依頼の表の行・書いたあとの設定まで、Python と同じであること。Rust で足した
/// 振る舞い（[`cases_added_in_rust`]）も同じ比べ方で確かめる（ログの置き場が 1 つなので、同じテストの中で順に回す）。
#[tokio::test]
async fn the_developer_panel_answers_like_python() {
    let data = expected();
    let cases = data["cases"].as_array().unwrap();
    assert!(cases.len() >= 50, "基準の例が足りない（{}）", cases.len());
    let pages = pages();
    let fake = FakeDiscord::start().await;
    let mut wrong = Vec::new();
    for case in cases.iter().chain(&cases_added_in_rust(cases)) {
        wrong.extend(run_case(&data, case, &pages, &fake).await);
    }
    finish(&wrong);
}
