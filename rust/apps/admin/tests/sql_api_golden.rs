//! SQL エディタの 5 本の経路（`/admin/api/sql/servers`・`objects`・`ddl`・`query`・`cancel`）が、本物の Python の
//! 管理画面と同じ答えを返すこと。
//!
//! 基準は `fixtures/sql_api/expected.json`（generate.py が、本物の `webapp_admin.app` に、接続先の DSN と
//! `_connect`〔つなぐ〕を偽物に差し替えて、セッション・確かめ・CSRF・回数の制限・エラーの答えごと通したもの。例は
//! cases.json）。ここでも、同じ例の偽物（[`Backend`]・[`Connection`] の実装）を差し込んだ app に、Python が送った
//! のと同じ要求を [`AdminApp::respond`] で渡す。署名の時計は基準の `now`。
//!
//! 比べるもの（要求ごとに）:
//!
//! - 状態・見出し・本文（バイトまで。`elapsedMs` だけは、Python が時計を止めて 0.0 にしているので、Rust の答えを
//!   0.0 に直してから）。繰り返す例（回数の制限）は、全部の状態
//! - 偽物の接続に届いた操作の並び（つなぐ・BEGIN の読み取り専用か・prepare・cursor・fetch・execute・commit・
//!   rollback・close。引数・打ち切りの秒・そのときの「実行中の印」まで）。**読み取り専用の宣言と、成功しても
//!   必ず巻き戻すこと・後始末（印を消す・接続を閉じる）・印を文の前に覚えること**は、ここで確かめる
//! - 要求のあとの「実行中の印」（`_RUNNING`）と、監査の記録（`SQL実行 …`）

mod sql_support;
mod support;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use axum::body::Bytes;
use regex::Regex;
use serde_json::{Value, json};
use sql_support::py_value;
use support::{compare_reply, incoming};
use sycs_admin::app::{AdminApp, Incoming, Reply};
use sycs_admin::errors::Crash;
use sycs_admin::sql::{
    Arg, Backend, BoxFuture, Column, ConnectError, Connection, DbError, PgError, Prepared, PyValue,
    Record, Server, SqlEditor,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sql_api");

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// 偽物の接続が共有するもの（届いた操作の控えと、「実行中の印」を読むための app）。
#[derive(Default)]
struct Shared {
    calls: Mutex<Vec<Value>>,
    app: OnceLock<Weak<AdminApp>>,
}

impl Shared {
    fn log(&self, entry: Value) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(entry);
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// いまの「実行中の印」（`[[token, server_id, database, pid], …]`。入れた順）。
    fn running(&self) -> Value {
        let app = self.app.get().and_then(Weak::upgrade).expect("app が無い");
        running_json(&app)
    }
}

fn running_json(app: &AdminApp) -> Value {
    let entries = app.sql().running_tokens();
    Value::Array(
        entries
            .into_iter()
            .map(|(token, (server_id, database, pid))| json!([token, server_id, database, pid]))
            .collect(),
    )
}

/// `$pg` の印（asyncpg の `PostgresError`。例外の引数〔str(exc) の頭〕は `args`、無ければ `message`）。
fn pg_error(fields: &Value) -> PgError {
    let text = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_string);
    let base = fields
        .get("args")
        .or_else(|| fields.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("None");
    let mut shown = base.to_string();
    if let Some(detail) = text("detail").filter(|detail| !detail.is_empty()) {
        shown.push_str(&format!("\nDETAIL:  {detail}"));
    }
    if let Some(hint) = text("hint").filter(|hint| !hint.is_empty()) {
        shown.push_str(&format!("\nHINT:  {hint}"));
    }
    PgError {
        message: text("message"),
        sqlstate: text("sqlstate"),
        detail: text("detail"),
        hint: text("hint"),
        position: text("position"),
        text: Some(shown),
    }
}

/// 失敗の印（`$pg`・`$timeout`・`$raise`）なら、その失敗（印でなければ `None`）。
fn failure(spec: &Value) -> Option<DbError> {
    let map = spec.as_object()?;
    if let Some(fields) = map.get("$pg") {
        return Some(DbError::Postgres(Box::new(pg_error(fields))));
    }
    if map.contains_key("$timeout") {
        return Some(DbError::Timeout);
    }
    if let Some(kind) = map.get("$raise") {
        let message = map.get("message").and_then(Value::as_str).unwrap_or("");
        return Some(DbError::Crash(Crash::new(kind.as_str().unwrap(), message)));
    }
    None
}

fn args_json(args: &[Arg]) -> Value {
    Value::Array(
        args.iter()
            .map(|arg| match arg {
                Arg::Text(text) => json!(text),
                Arg::Int(number) => json!(number),
                Arg::TextArray(items) => json!(items),
            })
            .collect(),
    )
}

fn queue(spec: &Value, key: &str) -> VecDeque<Value> {
    spec.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into()
}

/// 偽物の接続（例の答えを順に返し、操作を控える）。
struct FakeConnection {
    shared: Arc<Shared>,
    spec: Value,
    plan: VecDeque<Value>,
    fetch: VecDeque<Value>,
    fetchval: VecDeque<Value>,
    statements: Vec<Value>,
}

impl FakeConnection {
    fn new(spec: Value, shared: Arc<Shared>) -> Self {
        Self {
            shared,
            plan: queue(&spec, "plan"),
            fetch: queue(&spec, "fetch"),
            fetchval: queue(&spec, "fetchval"),
            statements: Vec::new(),
            spec,
        }
    }

    /// 例の `key`（`start_error` など）が失敗の印なら、その失敗。
    fn fail(&self, key: &str) -> Result<(), DbError> {
        match self.spec.get(key).and_then(failure) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn statement_fail(&self, id: usize, key: &str) -> Result<(), DbError> {
        match self.statements[id].get(key).and_then(failure) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Connection for FakeConnection {
    fn server_pid(&self) -> i64 {
        self.spec.get("pid").and_then(Value::as_i64).unwrap_or(4242)
    }

    fn transaction(&mut self, readonly: bool) {
        self.shared
            .log(json!({"fn": "transaction", "readonly": readonly}));
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move {
            self.shared.log(json!({"fn": "start"}));
            self.fail("start_error")
        })
    }

    fn commit(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move {
            self.shared.log(json!({"fn": "commit"}));
            self.fail("commit_error")
        })
    }

    fn rollback(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move {
            self.shared.log(json!({"fn": "rollback"}));
            self.fail("rollback_error")
        })
    }

    fn prepare<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Prepared, DbError>> {
        Box::pin(async move {
            let running = self.shared.running();
            self.shared
                .log(json!({"fn": "prepare", "sql": sql, "timeout": timeout, "running": running}));
            let item = self
                .plan
                .pop_front()
                .unwrap_or_else(|| panic!("偽物の答えが足りない: prepare（{sql}）"));
            if let Some(error) = failure(&item) {
                return Err(error);
            }
            let columns: Vec<Column> = item
                .get("columns")
                .and_then(Value::as_array)
                .map(|columns| {
                    columns
                        .iter()
                        .map(|pair| Column {
                            name: pair[0].as_str().unwrap().to_string(),
                            type_name: pair[1].as_str().unwrap().to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string);
            self.statements.push(item);
            Ok(Prepared {
                id: self.statements.len() - 1,
                columns,
                status,
            })
        })
    }

    fn cursor<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            self.shared.log(json!({"fn": "cursor", "timeout": timeout}));
            self.statement_fail(statement.id, "cursor_error")
        })
    }

    fn fetch_rows<'a>(
        &'a mut self,
        statement: &'a Prepared,
        n: i64,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Vec<PyValue>>, DbError>> {
        Box::pin(async move {
            self.shared
                .log(json!({"fn": "fetch_rows", "n": n, "timeout": timeout}));
            self.statement_fail(statement.id, "fetch_error")?;
            let rows = self.statements[statement.id]
                .get("rows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let take = usize::try_from(n).unwrap_or(usize::MAX);
            Ok(rows
                .iter()
                .take(take)
                .map(|row| row.as_array().unwrap().iter().map(py_value).collect())
                .collect())
        })
    }

    fn statement_fetch<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
        Box::pin(async move {
            self.shared
                .log(json!({"fn": "statement_fetch", "timeout": timeout}));
            self.statement_fail(statement.id, "fetch_error")?;
            Ok(self.statements[statement.id]
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string))
        })
    }

    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<String, DbError>> {
        Box::pin(async move {
            let running = self.shared.running();
            self.shared
                .log(json!({"fn": "execute", "sql": sql, "timeout": timeout, "running": running}));
            let item = self
                .plan
                .pop_front()
                .unwrap_or_else(|| panic!("偽物の答えが足りない: execute（{sql}）"));
            if let Some(error) = failure(&item) {
                return Err(error);
            }
            Ok(item.as_str().unwrap_or_default().to_string())
        })
    }

    fn fetch<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Record>, DbError>> {
        Box::pin(async move {
            let entry =
                json!({"fn": "fetch", "query": query, "args": args_json(args), "timeout": timeout});
            self.shared.log(entry);
            let item = self
                .fetch
                .pop_front()
                .unwrap_or_else(|| panic!("偽物の答えが足りない: fetch"));
            if let Some(error) = failure(&item) {
                return Err(error);
            }
            let rows = item
                .as_array()
                .unwrap_or_else(|| panic!("fetch の答えが並びでない: {item}"));
            Ok(rows
                .iter()
                .map(|row| {
                    row.as_object()
                        .unwrap()
                        .iter()
                        .map(|(key, value)| (key.clone(), py_value(value)))
                        .collect::<Record>()
                })
                .collect())
        })
    }

    fn fetchval<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<PyValue, DbError>> {
        Box::pin(async move {
            let entry = json!({"fn": "fetchval", "query": query, "args": args_json(args), "timeout": timeout});
            self.shared.log(entry);
            let item = self
                .fetchval
                .pop_front()
                .unwrap_or_else(|| panic!("偽物の答えが足りない: fetchval"));
            if let Some(error) = failure(&item) {
                return Err(error);
            }
            Ok(py_value(&item))
        })
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.shared.log(json!({"fn": "close"}));
        })
    }
}

/// 偽物のつなぐもの（例の `connect` を 1 つずつ使う）。
struct FakeBackend {
    shared: Arc<Shared>,
    connects: Mutex<VecDeque<Value>>,
}

impl Backend for FakeBackend {
    fn connect<'a>(
        &'a self,
        server: &'a Server,
        database: Option<&'a str>,
        timeout_ms: Option<i64>,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, ConnectError>> {
        Box::pin(async move {
            let entry = json!({"fn": "connect", "server": server.id, "database": database, "timeout_ms": timeout_ms});
            self.shared.log(entry);
            let spec = self
                .connects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| panic!("偽物の答えが足りない: connect"));
            if let Some(detail) = spec.get("$http").and_then(Value::as_str) {
                return Err(ConnectError::Unavailable(detail.to_string()));
            }
            if let Some(error) = failure(&spec) {
                return match error {
                    DbError::Crash(crash) => Err(ConnectError::Crash(crash)),
                    other => panic!("connect に書けない失敗: {other:?}"),
                };
            }
            let connection: Box<dyn Connection> =
                Box::new(FakeConnection::new(spec, Arc::clone(&self.shared)));
            Ok(connection)
        })
    }
}

fn pairs(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().unwrap().to_string(),
                pair[1].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// 1 つの例のための app（偽物の接続先・初めの「実行中の印」・監査の控え）。
fn build_app(
    data: &Value,
    document: &Value,
    case: &Value,
    shared: &Arc<Shared>,
    dir: &Path,
) -> Arc<AdminApp> {
    let sources = pairs(case.get("sources").unwrap_or(&document["sources"]));
    let dev_user_id = case
        .get("dev_user_id")
        .unwrap_or(&document["dev_user_id"])
        .as_str()
        .unwrap()
        .to_string();
    let backend = FakeBackend {
        shared: Arc::clone(shared),
        connects: Mutex::new(queue(case, "connect")),
    };
    let editor = SqlEditor::new(sources, Arc::new(backend));
    editor.capture_audit();
    for entry in case
        .get("running")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (token, server_id, database) = (
            entry[0].as_str().unwrap(),
            entry[1].as_str().unwrap(),
            entry[2].as_str().unwrap(),
        );
        editor.remember(token, server_id, database, entry[3].as_i64().unwrap());
    }
    let now = data["now"].as_f64().unwrap();
    let secret = data["secret"].as_str().unwrap();
    let admin = sql_support::admin_app(secret, now, &dev_user_id, dir, editor);
    shared.app.set(Arc::downgrade(&admin)).ok();
    admin
}

/// 基準に書いた、Python が実際に送った要求（本文は文字か 16 進）。
fn request_of(recorded: &Value) -> Incoming {
    let mut request = incoming(recorded);
    if let Some(body) = recorded["body"].as_str() {
        request.body = Bytes::from(body.as_bytes().to_vec());
    }
    request
}

/// 答えの `elapsedMs`（Python は時計を止めて 0.0。Rust は実際に測る）を 0.0 にそろえる（`content-length` も直す）。
fn zero_elapsed(reply: &mut Reply) {
    let pattern = Regex::new(r#""elapsedMs":[0-9.eE+-]+"#).unwrap();
    let text = String::from_utf8_lossy(&reply.body).into_owned();
    let fixed = pattern.replace_all(&text, "\"elapsedMs\":0.0").into_owned();
    reply.body = fixed.into_bytes();
    let length = reply.body.len().to_string();
    for (name, value) in &mut reply.headers {
        if name == "content-length" {
            *value = length.clone();
        }
    }
}

fn names(document: &Value) -> Vec<String> {
    document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn the_sql_api_answers_like_python() {
    let data = read("expected.json");
    let document = read("cases.json");
    assert_eq!(
        names(&data),
        names(&document),
        "基準が例の文書と食い違う。どちらも固定してあるので、手で直したときに片方だけを変えていないかを見ること（docs/CI.ja.md の 3.）"
    );
    let sources: HashMap<String, &Value> = document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| (case["name"].as_str().unwrap().to_string(), case))
        .collect();
    let mut wrong = Vec::new();
    let mut compared = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let source = sources[name];
        let shared = Arc::new(Shared::default());
        let dir = tempfile::tempdir().unwrap();
        let app = build_app(&data, &document, source, &shared, dir.path());
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let want_statuses = step["statuses"].as_array().unwrap();
            let mut statuses = Vec::new();
            let mut last = None;
            for _ in 0..want_statuses.len() {
                shared.take();
                app.sql().take_audit();
                let reply = app.respond(request_of(&step["request"])).await;
                statuses.push(json!(reply.status));
                last = Some(reply);
            }
            let mut reply = last.expect("要求が無い");
            compared += 1;
            if statuses != *want_statuses {
                wrong.push(format!(
                    "「{name}」{index} の状態: Python {want_statuses:?} / Rust {statuses:?}"
                ));
            }
            zero_elapsed(&mut reply);
            for problem in compare_reply(&step["response"], &reply, false) {
                wrong.push(format!("「{name}」{index}: {problem}"));
            }
            let calls = Value::Array(shared.take());
            if calls != step["calls"] {
                let want = &step["calls"];
                wrong.push(format!(
                    "「{name}」{index} の操作:\n    Python {want}\n    Rust   {calls}"
                ));
            }
            let running = running_json(&app);
            if running != step["running"] {
                let want = &step["running"];
                wrong.push(format!(
                    "「{name}」{index} の実行中の印:\n    Python {want}\n    Rust   {running}"
                ));
            }
            let log = json!(app.sql().take_audit());
            if log != step["log"] {
                let want = &step["log"];
                wrong.push(format!(
                    "「{name}」{index} の監査の記録:\n    Python {want}\n    Rust   {log}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // 例の文書（cases.json）に書いた要求を、1 つ残らず比べたこと（基準が短く作られていたら、ここで落ちる）。
    let planned: usize = document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["steps"].as_array().unwrap().len())
        .sum();
    assert!(planned > 0, "例の文書に要求が無い");
    assert_eq!(
        compared, planned,
        "比べた要求の数が、例の文書の要求の数と違う"
    );
}
