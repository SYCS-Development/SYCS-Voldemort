//! プッシュ通知の API（`/api/push/public-key`・`subscribe`・`unsubscribe`）と、その前後で効くもの（VAPID の設定と鍵の
//! ファイル・本文の JSON の読み方と pydantic の言葉・送り先の確かめ・購読の表の操作の順・405・404・500）が、本物の
//! Python の Web と同じ答えを返すこと。
//!
//! 基準は `fixtures/push_api/expected.json`（generate.py が本物の `webapp.app` を TestClient で叩いて作った。例は
//! cases.json）。比べ方は `support` の説明のとおりで、例ごとに次を足す:
//!
//! - 設定は基準の `env` に例の `env` を重ね、`VAPID_KEYS_DIR` はこのテストの一時ディレクトリ（例の `vapid_files` を
//!   同じ中身・0644 で置く）。VAPID の設定は app を組む前に読む（Python は最初の要求で読む。どちらも、比べる要求より前に
//!   ファイルを読み書きし終える）。鍵を作るときは、例の `generate_with` のテスト用の鍵を使う（乱数を使わない）
//! - 購読の表と名前の引き方は偽物（例の `table`・`race`・`extra_count`・`fail`・`dns`）。呼び出しは Python の道具と同じ
//!   名前と引数で、1 つの並びに控えて、要求ごとに比べる
//! - 例の終わりに、表（`table_after`）と鍵の置き場のファイル（`vapid_files_after`。中身と権限）も比べる

mod support;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use p256::SecretKey;
use serde_json::{Map, Value, json};
use sycs_webapp::app::WebApp;
use sycs_webapp::config::Config;
use sycs_webapp::errors::Crash;
use sycs_webapp::push::endpoint::{ResolveError, ResolveFuture, Resolver};
use sycs_webapp::push::store::{Inserted, PushStore, StoredSubscription, SubscriptionFields};
use sycs_webapp::push::vapid::{VapidError, load_vapid_config};
use sycs_webapp::push::{Push, PushSettings};
use sycs_webapp::shared::SharedCache;
use sycs_webapp::store::StoreFuture;

/// 呼び出しの控え（表と名前の引き方で 1 つ）。
type Calls = Arc<Mutex<Vec<Value>>>;

fn record(calls: &Calls, name: &str, args: Vec<Value>) {
    calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(json!({"fn": name, "args": args}));
}

/// 例の `fail` に書いた操作なら、その例外。
fn failure(fail: &Value, name: &str) -> Option<Crash> {
    let spec = fail.get(name)?;
    Some(Crash::new(
        spec["$raise"].as_str().unwrap_or("RuntimeError"),
        spec["message"].as_str().unwrap_or_default(),
    ))
}

fn row_of(id: i64, spec: &Value) -> StoredSubscription {
    StoredSubscription {
        id,
        endpoint: spec["endpoint"].as_str().unwrap().to_string(),
        p256dh_key: spec["p256dh_key"].as_str().unwrap().to_string(),
        auth_key: spec["auth_key"].as_str().unwrap().to_string(),
        user_agent: spec["user_agent"].as_str().map(str::to_string),
    }
}

fn next_id(rows: &[StoredSubscription]) -> i64 {
    rows.iter().map(|row| row.id).max().unwrap_or(0) + 1
}

/// generate.py の `PushTable` と同じ振る舞いの偽物の表。
struct FakeTable {
    rows: Mutex<Vec<StoredSubscription>>,
    race: Mutex<Vec<Value>>,
    extra: i64,
    fail: Value,
    calls: Calls,
}

impl FakeTable {
    fn from_case(case: &Value, calls: Calls) -> Self {
        let rows = case["table"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| row_of(row["id"].as_i64().unwrap(), row))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            rows: Mutex::new(rows),
            race: Mutex::new(case["race"].as_array().cloned().unwrap_or_default()),
            extra: case["extra_count"].as_i64().unwrap_or_default(),
            fail: case["fail"].clone(),
            calls,
        }
    }

    fn rows(&self) -> std::sync::MutexGuard<'_, Vec<StoredSubscription>> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 終わりの表（generate.py の `table_after` と同じ形）。
    fn rows_json(&self) -> Value {
        let rows: Vec<Value> = self
            .rows()
            .iter()
            .map(|row| {
                json!({
                    "id": row.id,
                    "endpoint": row.endpoint,
                    "p256dh_key": row.p256dh_key,
                    "auth_key": row.auth_key,
                    "user_agent": row.user_agent,
                })
            })
            .collect();
        Value::Array(rows)
    }

    fn fields_args(fields: &SubscriptionFields) -> Vec<Value> {
        vec![
            json!(fields.p256dh_key),
            json!(fields.auth_key),
            json!(fields.user_agent),
        ]
    }
}

impl PushStore for FakeTable {
    fn find_subscription<'a>(
        &'a self,
        endpoint: &'a str,
    ) -> StoreFuture<'a, Option<StoredSubscription>> {
        record(&self.calls, "find_subscription", vec![json!(endpoint)]);
        let answer = match failure(&self.fail, "find_subscription") {
            Some(crash) => Err(crash),
            None => {
                let mut rows = self.rows();
                let found = rows.iter().find(|row| row.endpoint == endpoint).cloned();
                // 最初に探した直後に、別の要求が入れた行（generate.py と同じ）。
                let race =
                    std::mem::take(&mut *self.race.lock().unwrap_or_else(PoisonError::into_inner));
                for spec in &race {
                    let id = next_id(&rows);
                    rows.push(row_of(id, spec));
                }
                Ok(found)
            }
        };
        Box::pin(async move { answer })
    }

    fn count_subscriptions(&self) -> StoreFuture<'_, i64> {
        record(&self.calls, "count_subscriptions", Vec::new());
        let answer = match failure(&self.fail, "count_subscriptions") {
            Some(crash) => Err(crash),
            None => Ok(i64::try_from(self.rows().len()).unwrap() + self.extra),
        };
        Box::pin(async move { answer })
    }

    fn update_subscription<'a>(
        &'a self,
        id: i64,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, ()> {
        let mut args = vec![json!(id)];
        args.extend(Self::fields_args(fields));
        record(&self.calls, "update_subscription", args);
        let answer = match failure(&self.fail, "update_subscription") {
            Some(crash) => Err(crash),
            None => {
                for row in self.rows().iter_mut().filter(|row| row.id == id) {
                    row.p256dh_key = fields.p256dh_key.clone();
                    row.auth_key = fields.auth_key.clone();
                    row.user_agent = fields.user_agent.clone();
                }
                Ok(())
            }
        };
        Box::pin(async move { answer })
    }

    fn insert_subscription<'a>(
        &'a self,
        fields: &'a SubscriptionFields,
    ) -> StoreFuture<'a, Inserted> {
        let mut args = vec![json!(fields.endpoint)];
        args.extend(Self::fields_args(fields));
        record(&self.calls, "insert_subscription", args);
        let answer = match failure(&self.fail, "insert_subscription") {
            Some(crash) => Err(crash),
            None => {
                let mut rows = self.rows();
                if rows.iter().any(|row| row.endpoint == fields.endpoint) {
                    Ok(Inserted::Duplicate)
                } else {
                    let id = next_id(&rows);
                    rows.push(StoredSubscription {
                        id,
                        endpoint: fields.endpoint.clone(),
                        p256dh_key: fields.p256dh_key.clone(),
                        auth_key: fields.auth_key.clone(),
                        user_agent: fields.user_agent.clone(),
                    });
                    Ok(Inserted::Added)
                }
            }
        };
        Box::pin(async move { answer })
    }

    fn delete_subscription<'a>(&'a self, endpoint: &'a str) -> StoreFuture<'a, u64> {
        record(&self.calls, "delete_subscription", vec![json!(endpoint)]);
        let answer = match failure(&self.fail, "delete_subscription") {
            Some(crash) => Err(crash),
            None => {
                let mut rows = self.rows();
                let before = rows.len();
                rows.retain(|row| row.endpoint != endpoint);
                Ok(u64::try_from(before - rows.len()).unwrap())
            }
        };
        Box::pin(async move { answer })
    }
}

/// generate.py の `FakeLoop` と同じ答えの、名前の引き方。
struct FakeResolver {
    dns: Value,
    calls: Calls,
}

impl Resolver for FakeResolver {
    fn getaddrinfo<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        record(&self.calls, "getaddrinfo", vec![json!(host)]);
        let answer = match self.dns.get(host) {
            None => Err(ResolveError::Gai(
                "[Errno -2] Name or service not known".to_string(),
            )),
            Some(Value::Array(list)) => Ok(list
                .iter()
                .map(|ip| ip.as_str().unwrap().parse::<IpAddr>().unwrap())
                .collect()),
            Some(spec) => {
                let pair = &spec["$gaierror"];
                let message = pair[1].as_str().unwrap();
                Err(ResolveError::Gai(format!("[Errno {}] {message}", pair[0])))
            }
        };
        Box::pin(async move { answer })
    }
}

/// 16 進の文字をバイトに（テスト用の鍵）。
fn hex_bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// 基準の `test_keys` のテスト用の鍵。
fn test_key(data: &Value, name: &str) -> SecretKey {
    let hex = data["test_keys"][name].as_str().unwrap();
    SecretKey::from_slice(&hex_bytes(hex)).unwrap()
}

/// 基準の env に例の env を重ね、鍵の置き場をこのテストのディレクトリにした引き方。
fn case_lookup(
    data: &Value,
    case: &Value,
    keys_dir: &Path,
) -> impl Fn(&str) -> Option<String> + Clone + Send + Sync + 'static {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for source in [&data["env"], &case["env"]] {
        for (key, value) in source.as_object().into_iter().flatten() {
            env.insert(key.clone(), value.as_str().unwrap().to_string());
        }
    }
    env.insert(
        "VAPID_KEYS_DIR".to_string(),
        keys_dir.to_string_lossy().into_owned(),
    );
    let env = Arc::new(env);
    move |key: &str| env.get(key).cloned()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(unix)]
fn mode_text(path: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    format!("0o{mode:o}")
}

#[cfg(not(unix))]
fn mode_text(_path: &Path) -> String {
    String::new()
}

/// 鍵の置き場のファイル（名前の順。generate.py の `read_files` と同じ形）。
fn read_files(dir: &Path) -> Value {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    names.sort();
    let mut files = Map::new();
    for path in names {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        files.insert(name, json!({"text": text, "mode": mode_text(&path)}));
    }
    Value::Object(files)
}

/// 1 つの例を回し、違うところを並べる。答えは（違うところ、回した要求の数）。
async fn run_case(data: &Value, case: &Value) -> (Vec<String>, usize) {
    let name = case["name"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in case["vapid_files"].as_object().into_iter().flatten() {
        let path = dir.path().join(file);
        std::fs::write(&path, text.as_str().unwrap()).unwrap();
        set_mode(&path, 0o644);
    }
    let lookup = case_lookup(data, case, dir.path());
    let generate_with = case["generate_with"].as_str().map(str::to_string);
    let generate = || -> Result<SecretKey, VapidError> {
        let key = generate_with.unwrap_or_else(|| panic!("「{name}」: 例に書いていない鍵の生成"));
        Ok(test_key(data, &key))
    };
    let vapid = load_vapid_config(&lookup, generate).unwrap();
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let table = Arc::new(FakeTable::from_case(case, Arc::clone(&calls)));
    let resolver = Arc::new(FakeResolver {
        dns: case["dns"].clone(),
        calls: Arc::clone(&calls),
    });
    let push = Push::new(
        PushSettings::from_lookup(lookup.clone()),
        vapid,
        Arc::clone(&table) as Arc<dyn PushStore>,
        resolver,
    );
    let config = Config::from_lookup(lookup).unwrap();
    let app = WebApp::new(
        config,
        Arc::new(support::clock(data)),
        Arc::new(SharedCache::disabled()),
    );
    let app = Arc::new(app.with_push(Arc::new(push)));
    let note = case["note"].as_str().unwrap_or_default();
    let mut wrong = Vec::new();
    let steps = case["steps"].as_array().unwrap();
    for (index, step) in steps.iter().enumerate() {
        let request = &step["request"];
        let head = request["method"] == "HEAD";
        let reply = app.respond(support::incoming(data, request)).await;
        let mut problems = support::compare_reply(&step["response"], &reply, head);
        let want_calls = step["calls"].clone();
        let got_calls = Value::Array(std::mem::take(
            &mut *calls.lock().unwrap_or_else(PoisonError::into_inner),
        ));
        if got_calls != want_calls {
            problems.push(format!(
                "表と名前の引き方への呼び出し:\n    Python {want_calls}\n    Rust   {got_calls}"
            ));
        }
        for problem in problems {
            wrong.push(format!(
                "「{name}」の {} 回目（{} {}）{note}\n  {problem}",
                index + 1,
                request["method"].as_str().unwrap(),
                request["target"].as_str().unwrap()
            ));
        }
    }
    let table_after = table.rows_json();
    if table_after != case["table_after"] {
        wrong.push(format!(
            "「{name}」の終わりの表:\n    Python {}\n    Rust   {table_after}",
            case["table_after"]
        ));
    }
    let files_after = read_files(dir.path());
    if files_after != case["vapid_files_after"] {
        wrong.push(format!(
            "「{name}」の終わりの鍵のファイル:\n    Python {}\n    Rust   {files_after}",
            case["vapid_files_after"]
        ));
    }
    (wrong, steps.len())
}

/// 基準の例を 1 つ残らず回して、Python と同じ答え（状態・見出し・本文・呼び出し・終わりの表と鍵のファイル）になること。
#[tokio::test]
async fn push_api_answers_like_python() {
    let data = support::expected("push_api");
    assert_eq!(
        support::case_names(&data),
        support::document_names("push_api"),
        "基準が例の文書（cases.json）と違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let mut wrong = Vec::new();
    let mut cases = 0;
    let mut steps = 0;
    for case in data["cases"].as_array().unwrap() {
        let (problems, count) = run_case(&data, case).await;
        wrong.extend(problems);
        cases += 1;
        steps += count;
    }
    assert_eq!((cases, steps), support::counts(&data));
    assert!(cases > 0 && steps >= cases, "基準に例が無い");
    support::finish(&wrong);
}
