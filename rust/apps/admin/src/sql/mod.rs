//! SQL エディタの API（rust-06 の A10）。Python の `webapp_admin/api/sql.py`（開発者専用）。
//!
//! | 経路 | 確かめ | 制限 | 入力 → 出力 |
//! |---|---|---|---|
//! | `GET /admin/api/sql/servers` | `check_dev` | 30/分 | 接続先（同じ host:port/user は 1 つ）とデータベースの一覧・版 |
//! | `GET /admin/api/sql/objects` | `check_dev` | 60/分 | `server`・`database` → スキーマ → 表 → 列の木 |
//! | `GET /admin/api/sql/ddl` | `check_dev` | 30/分 | `server`・`database`・`schema`・`table` → CREATE TABLE 相当の文 |
//! | `POST /admin/api/sql/query` | `check_dev`・`check_csrf` | 60/分 | JSON → 文に分けて、読み取り専用（か書き込み）のトランザクションで流す |
//! | `POST /admin/api/sql/cancel` | `check_dev`・`check_csrf` | 30/分 | JSON `token` → 別の接続から `pg_cancel_backend` |
//!
//! どれもルーターの中の経路（既定の回数の制限は掛からない）。順は Python と同じ: 確かめ（404・303・403・CSRF の
//! 403）→ 引数の検証（422）→ デコレータの回数の制限（429）→ 本文（400）→ 接続先（404）→ つなぐ（502）。
//!
//! **安全にかかわるところは、Python と同じ手順をそのまま写した**:
//!
//! - 読み取り専用は Postgres の `BEGIN READ ONLY;` で宣言し、成功しても必ず `ROLLBACK;`（SQL の文字を見て弾くの
//!   ではない）。`write` が真のときだけ `BEGIN;` と `COMMIT;`
//! - トランザクションの外で流すのは、書き込みで 1 文だけ、かつ `VACUUM` などのとき（[`split::is_non_transactional`]）
//! - 打ち切りは 2 つ: 起動の設定の `statement_timeout`（Postgres が止める。`57014` のエラー）と、手元の時間切れ
//!   （asyncpg の `timeout`。Postgres に止める依頼を送ってから「N 秒で打ち切りました。」）
//! - 止める（`cancel`）ための印（token）は、文を流す前に覚え、終わったら（失敗・打ち切りでも）消す
//! - 1 回の要求ごとに接続を開いて閉じる（管理画面の束とは別）
//!
//! 接続先と Postgres とのやりとりは [`Backend`]・[`Connection`] の向こう（本番は [`pg::PgBackend`]。テストは基準の
//! 偽物）。[`Connection`] の操作は、Python が asyncpg に対して呼ぶ操作と 1 つずつ同じ（基準 `sql_api` が、偽物に
//! 届いた操作の並びまで比べる）。

pub mod cell;
pub mod pg;
pub mod queries;
pub mod split;
pub mod types;
pub mod wire;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use axum::http::Method;
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::app::{AdminApp, Reply, Req, handler};
use crate::errors::{Crash, Failure, HttpError};
use crate::jsonsafe;
use crate::params::{self, Field, QueryParams};
use crate::python;
use crate::routing::Route;

pub use cell::PyValue;

/// 接続先の経路。
pub const SERVERS_PATH: &str = "/admin/api/sql/servers";
/// オブジェクトの木の経路。
pub const OBJECTS_PATH: &str = "/admin/api/sql/objects";
/// 定義文の経路。
pub const DDL_PATH: &str = "/admin/api/sql/ddl";
/// 実行の経路。
pub const QUERY_PATH: &str = "/admin/api/sql/query";
/// 止める経路。
pub const CANCEL_PATH: &str = "/admin/api/sql/cancel";
/// SQL の長さの上限（文字）。
pub const MAX_SQL_CHARS: usize = 100_000;
/// 文の数の上限。
pub const MAX_STATEMENTS: usize = 50;
/// 行の上限の上限。
pub const MAX_ROWS: i64 = 5_000;
/// 行の上限の既定。
pub const DEFAULT_ROWS: i64 = 500;
/// 打ち切りの秒の上限。
pub const MAX_TIMEOUT_SECONDS: i64 = 120;
/// 打ち切りの秒の既定。
pub const DEFAULT_TIMEOUT_SECONDS: i64 = 15;
/// つなぐときの時間の上限（秒）。
pub const CONNECT_TIMEOUT_SECONDS: u64 = 8;
/// 木に出さないスキーマ。
pub const SYSTEM_SCHEMAS: [&str; 3] = ["pg_catalog", "information_schema", "pg_toast"];
/// 覚えておく実行中の印の数の上限。
pub const MAX_RUNNING: usize = 32;
/// 接続の `application_name`。
pub const APPLICATION_NAME: &str = "sycs-admin-sql";
/// 監査の記録に残す SQL の長さ（文字。`%.500s`）。
pub const AUDIT_SQL_CHARS: usize = 500;

/// 返す future。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Postgres のエラー（asyncpg の `PostgresError` の属性。`message` は無いこともある）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PgError {
    /// `exc.message`。
    pub message: Option<String>,
    /// `exc.sqlstate`。
    pub sqlstate: Option<String>,
    /// `exc.detail`。
    pub detail: Option<String>,
    /// `exc.hint`。
    pub hint: Option<String>,
    /// `exc.position`（文字のまま）。
    pub position: Option<String>,
    /// `str(exc)`（無ければ、文 ＋ DETAIL ＋ HINT から作る）。
    pub text: Option<String>,
}

impl PgError {
    /// Postgres が返したエラーから。
    pub fn from_server(error: &wire::ServerError) -> Self {
        let field = |code: u8| error.field(code).map(str::to_string);
        Self {
            message: field(b'M'),
            sqlstate: field(b'C'),
            detail: field(b'D'),
            hint: field(b'H'),
            position: field(b'P'),
            text: Some(error.python_str()),
        }
    }

    /// `str(exc)`（asyncpg の `PostgresError.__str__`）。
    pub fn python_str(&self) -> String {
        if let Some(text) = &self.text {
            return text.clone();
        }
        let mut text = self.message.clone().unwrap_or_default();
        if let Some(detail) = self.detail.as_deref().filter(|d| !d.is_empty()) {
            text.push_str(&format!("\nDETAIL:  {detail}"));
        }
        if let Some(hint) = self.hint.as_deref().filter(|h| !h.is_empty()) {
            text.push_str(&format!("\nHINT:  {hint}"));
        }
        text
    }
}

/// Postgres とのやりとりの失敗（Python の `except` の分け方）。
#[derive(Clone, Debug, PartialEq)]
pub enum DbError {
    /// `asyncpg.PostgresError`。
    Postgres(Box<PgError>),
    /// `asyncio.TimeoutError`（手元の時間切れ）。
    Timeout,
    /// ほかの例外（拾われずに 500）。
    Crash(Crash),
}

impl DbError {
    /// 拾われない例外としての形（500）。
    pub fn into_crash(self) -> Crash {
        match self {
            Self::Postgres(error) => Crash::new("PostgresError", error.python_str()),
            Self::Timeout => Crash::new("TimeoutError", ""),
            Self::Crash(crash) => crash,
        }
    }
}

/// つなぐときの失敗（Python の `_connect`）。
#[derive(Clone, Debug, PartialEq)]
pub enum ConnectError {
    /// `HTTPException(502, detail=…)`（つなげなかった。`接続できませんでした（…）`）。
    Unavailable(String),
    /// ほかの例外（500）。
    Crash(Crash),
}

/// 結果の列（`Attribute` の名前と型の名前）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// 列の名前。
    pub name: String,
    /// 型の名前（`attribute.type.name`）。
    pub type_name: String,
}

/// 準備した文（`conn.prepare()` の答え）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// 接続の中の番号。
    pub id: usize,
    /// 列（行を返さない文なら空。`get_attributes()`）。
    pub columns: Vec<Column>,
    /// `get_statusmsg()`（行を返す文では、asyncpg は実行の文を持たないので `None`）。
    pub status: Option<String>,
}

/// `conn.fetch()` の 1 行（列の名前と値）。
pub type Record = Vec<(String, PyValue)>;

/// 問い合わせの引数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    /// 文字。
    Text(String),
    /// 整数。
    Int(i64),
    /// 文字の並び。
    TextArray(Vec<String>),
}

/// 1 回の要求のための接続（asyncpg の `Connection` のうち、SQL エディタが使う操作）。
pub trait Connection: Send {
    /// `get_server_pid()`。
    fn server_pid(&self) -> i64;
    /// `conn.transaction(readonly=…)`（作るだけ。送るのは [`Connection::start`]）。
    fn transaction(&mut self, readonly: bool);
    /// `transaction.start()`。
    fn start(&mut self) -> BoxFuture<'_, Result<(), DbError>>;
    /// `transaction.commit()`。
    fn commit(&mut self) -> BoxFuture<'_, Result<(), DbError>>;
    /// `transaction.rollback()`。
    fn rollback(&mut self) -> BoxFuture<'_, Result<(), DbError>>;
    /// `conn.prepare(sql, timeout=…)`。
    fn prepare<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Prepared, DbError>>;
    /// `statement.cursor(timeout=…)`。
    fn cursor<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<(), DbError>>;
    /// `cursor.fetch(n, timeout=…)`。
    fn fetch_rows<'a>(
        &'a mut self,
        statement: &'a Prepared,
        n: i64,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Vec<PyValue>>, DbError>>;
    /// `statement.fetch(timeout=…)` のあとの `statement.get_statusmsg()`。
    fn statement_fetch<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>>;
    /// `conn.execute(sql, timeout=…)`（トランザクションの外の 1 文。状態の文を返す）。
    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<String, DbError>>;
    /// `conn.fetch(query, *args, timeout=…)`。
    fn fetch<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Record>, DbError>>;
    /// `conn.fetchval(query, *args, timeout=…)`。
    fn fetchval<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<PyValue, DbError>>;
    /// `conn.close()`。
    fn close(&mut self) -> BoxFuture<'_, ()>;
}

/// 接続先（`_servers()` の 1 つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    /// `host:port/user`。
    pub id: String,
    /// `user@host:port`。
    pub label: String,
    /// ホスト（`urlsplit` の `hostname`。小文字）。
    pub host: String,
    /// ポート。
    pub port: i64,
    /// 利用者（`urlsplit` の `username`。戻さない）。
    pub user: String,
    /// 最初に見つけた DSN。
    pub url: String,
    /// DSN のデータベースの部分（戻さない）。無ければ `postgres`。
    pub default_database: String,
    /// 使っている用途のラベル。
    pub used_by: Vec<String>,
}

/// つなぐもの（`_connect`）。
pub trait Backend: Send + Sync {
    /// `_connect(server, database, timeout_ms=…)`。`database` が空か `None` なら DSN のデータベース。
    fn connect<'a>(
        &'a self,
        server: &'a Server,
        database: Option<&'a str>,
        timeout_ms: Option<i64>,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, ConnectError>>;
}

/// つなぐものを差し込んでいないとき（つなぐたびに 500。[`AdminApp::with_sql`] の書き忘れに気づくため）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Unconfigured;

impl Backend for Unconfigured {
    fn connect<'a>(
        &'a self,
        _server: &'a Server,
        _database: Option<&'a str>,
        _timeout_ms: Option<i64>,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, ConnectError>> {
        Box::pin(async {
            let message = "SQL エディタの接続の口がつながっていません（AdminApp::with_sql）";
            Err(ConnectError::Crash(Crash::new("RuntimeError", message)))
        })
    }
}

/// 実行中の印（`_RUNNING`。token → (server_id, database, backend の pid)。入れた順）。
type Running = Vec<(String, (String, String, i64))>;

/// SQL エディタ（接続先・つなぐもの・実行中の印）。
pub struct SqlEditor {
    sources: Vec<(String, String)>,
    backend: Arc<dyn Backend>,
    running: Mutex<Running>,
    /// テストが監査の記録を受け取るための控え（[`SqlEditor::capture_audit`] の後だけ入れる）。
    audit_log: Mutex<Option<Vec<String>>>,
}

impl std::fmt::Debug for SqlEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlEditor")
            .field("sources", &self.sources.len())
            .finish_non_exhaustive()
    }
}

impl SqlEditor {
    /// 作る。`sources` は `_sources()`（用途のラベルと DSN）。
    pub fn new(sources: Vec<(String, String)>, backend: Arc<dyn Backend>) -> Self {
        Self {
            sources,
            backend,
            running: Mutex::new(Vec::new()),
            audit_log: Mutex::new(None),
        }
    }

    /// 監査の記録（`logger.warning("SQL実行 …")`）を残す。テストが、記録が必ず残ることを確かめるために、控えも取る。
    pub fn audit(&self, message: &str) {
        warn!("{message}");
        let mut log = self
            .audit_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entries) = log.as_mut() {
            entries.push(message.to_string());
        }
    }

    /// 監査の記録の控えを取り始める（テスト用）。
    pub fn capture_audit(&self) {
        let mut log = self
            .audit_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *log = Some(Vec::new());
    }

    /// 控えた監査の記録を取り出す（控えは空にする。テスト用）。
    pub fn take_audit(&self) -> Vec<String> {
        let mut log = self
            .audit_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        log.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// 接続先が無く、つなぐたびに 500 のもの（[`AdminApp::new`] の既定）。
    pub fn unconfigured() -> Self {
        Self::new(Vec::new(), Arc::new(Unconfigured))
    }

    /// 本番（環境変数から `_sources()` を組み、[`pg::PgBackend`] でつなぐ）。
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::new(pg::sources(&lookup), Arc::new(pg::PgBackend))
    }

    /// `_servers()`（ポートが読めなければ Python と同じ `ValueError`）。
    pub fn servers(&self) -> Result<Vec<Server>, Crash> {
        pg::servers(&self.sources)
    }

    /// `_server_or_404(server_id)`。
    pub fn server_or_404(&self, server_id: &str) -> Result<Server, Failure> {
        let found = self
            .servers()?
            .into_iter()
            .find(|server| server.id == server_id);
        found.ok_or_else(|| HttpError::with_detail(404, "その接続先は登録されていません。").into())
    }

    fn with_running<R>(&self, f: impl FnOnce(&mut Running) -> R) -> R {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut running)
    }

    /// `_remember_running`（空の token は覚えない。上限なら入れた順で最も古いものを無条件に追い出す）。
    pub fn remember(&self, token: &str, server_id: &str, database: &str, pid: i64) {
        if token.is_empty() {
            return;
        }
        self.with_running(|running| {
            if running.len() >= MAX_RUNNING {
                running.remove(0);
            }
            let value = (server_id.to_string(), database.to_string(), pid);
            match running.iter_mut().find(|(key, _)| key == token) {
                Some(entry) => entry.1 = value,
                None => running.push((token.to_string(), value)),
            }
        });
    }

    /// `_RUNNING.pop(token, None)`。
    pub fn forget(&self, token: &str) {
        self.with_running(|running| running.retain(|(key, _)| key != token));
    }

    /// `_RUNNING.get(token)`。
    pub fn running(&self, token: &str) -> Option<(String, String, i64)> {
        self.with_running(|running| {
            running
                .iter()
                .find(|(key, _)| key == token)
                .map(|(_, value)| value.clone())
        })
    }

    /// 実行中の印の全部（入れた順。テストが見る）。
    pub fn running_tokens(&self) -> Vec<(String, (String, String, i64))> {
        self.with_running(|running| running.clone())
    }
}

/// この塊の経路（Python の `api/sql.py` の登録の順）。[`crate::routes::default_routes`] のルーターの中に入れる。
pub fn routes() -> Vec<Route> {
    vec![
        Route::new(SERVERS_PATH, &[Method::GET], handler(list_servers)),
        Route::new(OBJECTS_PATH, &[Method::GET], handler(list_objects)),
        Route::new(DDL_PATH, &[Method::GET], handler(table_ddl)),
        Route::new(QUERY_PATH, &[Method::POST], handler(run_query)),
        Route::new(CANCEL_PATH, &[Method::POST], handler(cancel_query)),
    ]
}

/// 経過のミリ秒（`round(x, 1)`）。
fn elapsed_ms(started: Instant) -> Value {
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    Value::from((ms * 10.0).round_ties_even() / 10.0)
}

/// Postgres から読んだ値を、そのまま JSON に（`_cell` を通さない木・一覧の値。Python の `json.dumps` が書けない
/// バイト列と、`allow_nan=False` の小数の `NaN` は 500）。
fn plain_json(value: &PyValue) -> Result<Value, Crash> {
    Ok(match value {
        PyValue::None => Value::Null,
        PyValue::Bool(flag) => Value::Bool(*flag),
        PyValue::Int(number) => cell::cell(&PyValue::Int(*number)),
        PyValue::Float(number) => {
            if !number.is_finite() {
                let message = "Out of range float values are not JSON compliant";
                return Err(Crash::new("ValueError", message));
            }
            cell::cell(&PyValue::Float(*number))
        }
        PyValue::Str(text) | PyValue::Text(text) | PyValue::Object(text) => {
            Value::String(text.clone())
        }
        PyValue::Bytes(_) => {
            let message = "Object of type bytes is not JSON serializable";
            return Err(Crash::new("TypeError", message));
        }
        PyValue::List(items) => {
            Value::Array(items.iter().map(plain_json).collect::<Result<_, _>>()?)
        }
        PyValue::Dict(pairs) => {
            let mut map = Map::new();
            for (key, item) in pairs {
                map.insert(key.clone(), plain_json(item)?);
            }
            Value::Object(map)
        }
    })
}

/// Python の真偽（`if value:`）。
fn truthy(value: &PyValue) -> bool {
    match value {
        PyValue::None => false,
        PyValue::Bool(flag) => *flag,
        PyValue::Int(number) => *number != 0,
        PyValue::Float(number) => *number != 0.0,
        PyValue::Str(text) | PyValue::Text(text) | PyValue::Object(text) => !text.is_empty(),
        PyValue::Bytes(raw) => !raw.is_empty(),
        PyValue::List(items) => !items.is_empty(),
        PyValue::Dict(pairs) => !pairs.is_empty(),
    }
}

/// Python の `str(value)`（f-string に入れたときの形）。
fn py_str(value: &PyValue) -> String {
    match value {
        PyValue::None => "None".to_string(),
        PyValue::Bool(true) => "True".to_string(),
        PyValue::Bool(false) => "False".to_string(),
        PyValue::Int(number) => number.to_string(),
        PyValue::Float(number) => python::float_repr(*number),
        PyValue::Str(text) | PyValue::Text(text) | PyValue::Object(text) => text.clone(),
        other => python::dumps(&cell::cell(other), python::DEFAULT),
    }
}

/// `int(value)`（Python の読み方。読めなければ例外）。
fn py_int(value: &PyValue) -> Result<i128, Crash> {
    match value {
        PyValue::Bool(flag) => Ok(i128::from(*flag)),
        PyValue::Int(number) => Ok(*number),
        PyValue::Float(number) if number.is_finite() => Ok(number.trunc() as i128),
        PyValue::Float(number) if number.is_nan() => Err(Crash::new(
            "ValueError",
            "cannot convert float NaN to integer",
        )),
        PyValue::Float(_) => Err(Crash::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        PyValue::Str(text) | PyValue::Text(text) => python::int_text(&Value::String(text.clone()))
            .and_then(|digits| digits.parse::<i128>().ok())
            .ok_or_else(|| {
                let shown = python::repr(&Value::String(text.clone()));
                let message = format!("invalid literal for int() with base 10: {shown}");
                Crash::new("ValueError", message)
            }),
        _ => Err(Crash::new(
            "TypeError",
            "int() argument must be a string, a bytes-like object or a real number",
        )),
    }
}

/// `row["key"]`（無ければ Python の `KeyError`）。
fn column<'a>(row: &'a Record, key: &str) -> Result<&'a PyValue, Crash> {
    row.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
        .ok_or_else(|| Crash::new("KeyError", format!("'{key}'")))
}

/// `int(row["key"] or 0)`。
fn int_or_zero(row: &Record, key: &str) -> Result<i128, Crash> {
    let value = column(row, key)?;
    if truthy(value) { py_int(value) } else { Ok(0) }
}

/// 整数を JSON に。
fn int_value(number: i128) -> Value {
    cell::cell(&PyValue::Int(number))
}

/// つなぐ（`_connect` の HTTPException は 502、ほかの例外は 500）。
async fn connect(
    app: &AdminApp,
    server: &Server,
    database: Option<&str>,
    timeout_ms: Option<i64>,
) -> Result<Box<dyn Connection>, Failure> {
    match app
        .sql()
        .backend
        .connect(server, database, timeout_ms)
        .await
    {
        Ok(connection) => Ok(connection),
        Err(ConnectError::Unavailable(detail)) => Err(HttpError::with_detail(502, &detail).into()),
        Err(ConnectError::Crash(crash)) => Err(crash.into()),
    }
}

/// 問い合わせの必須の文字の欄（`Query(...)`。無ければ `missing`）。
fn required(errors: &mut Vec<Value>, query: &QueryParams, name: &'static str) -> Option<String> {
    if let Some(value) = query.get(name) {
        return Some(value.to_string());
    }
    let msg = "Field required".to_string();
    errors.push(params::error(
        "missing",
        Field::query(name),
        msg,
        Value::Null,
        None,
    ));
    None
}

/// `list_servers`（`GET /admin/api/sql/servers`）。
pub async fn list_servers(app: Arc<AdminApp>, req: Req) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_route_limit(&req, 30)?;
    let servers = app.sql().servers()?;
    let mut out = Vec::new();
    for server in &servers {
        let mut entry = Map::new();
        entry.insert("id".to_string(), Value::String(server.id.clone()));
        entry.insert("label".to_string(), Value::String(server.label.clone()));
        entry.insert("host".to_string(), Value::String(server.host.clone()));
        entry.insert("port".to_string(), Value::from(server.port));
        entry.insert("user".to_string(), Value::String(server.user.clone()));
        let used_by = server.used_by.iter().cloned().map(Value::String).collect();
        entry.insert("usedBy".to_string(), Value::Array(used_by));
        let default_database = Value::String(server.default_database.clone());
        entry.insert("defaultDatabase".to_string(), default_database);
        entry.insert("databases".to_string(), Value::Array(Vec::new()));
        entry.insert("version".to_string(), Value::Null);
        entry.insert("error".to_string(), Value::Null);
        let mut conn = match app.sql().backend.connect(server, None, None).await {
            Ok(conn) => conn,
            Err(ConnectError::Unavailable(detail)) => {
                entry.insert("error".to_string(), Value::String(detail));
                out.push(Value::Object(entry));
                continue;
            }
            Err(ConnectError::Crash(crash)) => return Err(crash.into()),
        };
        let filled = server_details(conn.as_mut(), &mut entry).await;
        conn.close().await;
        filled?;
        out.push(Value::Object(entry));
    }
    Ok(jsonsafe::reply(200, json!({"servers": out})))
}

/// 1 つの接続先のデータベースの一覧と版（Postgres のエラーは `error` に入れる）。
async fn server_details(
    conn: &mut dyn Connection,
    entry: &mut Map<String, Value>,
) -> Result<(), Failure> {
    let rows = match conn.fetch(queries::DATABASES_SQL, &[], 10.0).await {
        Ok(rows) => rows,
        Err(DbError::Postgres(error)) => {
            entry.insert("error".to_string(), Value::String(error.python_str()));
            return Ok(());
        }
        Err(other) => return Err(other.into_crash().into()),
    };
    let mut databases = Vec::new();
    for row in &rows {
        let mut database = Map::new();
        database.insert("name".to_string(), plain_json(column(row, "name")?)?);
        database.insert("bytes".to_string(), int_value(int_or_zero(row, "bytes")?));
        database.insert("owner".to_string(), plain_json(column(row, "owner")?)?);
        databases.push(Value::Object(database));
    }
    entry.insert("databases".to_string(), Value::Array(databases));
    match conn.fetchval(queries::VERSION_SQL, &[], 5.0).await {
        Ok(version) => {
            entry.insert("version".to_string(), plain_json(&version)?);
        }
        Err(DbError::Postgres(error)) => {
            entry.insert("error".to_string(), Value::String(error.python_str()));
        }
        Err(other) => return Err(other.into_crash().into()),
    }
    Ok(())
}

/// 木と定義文の問い合わせの引数（`list(SYSTEM_SCHEMAS)`）。
fn system_schemas() -> Arg {
    Arg::TextArray(
        SYSTEM_SCHEMAS
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
    )
}

/// 問い合わせを 1 つ流す（Postgres のエラーは 400 `str(exc)`、ほかは 500）。
async fn catalog(
    conn: &mut dyn Connection,
    query: &str,
    args: &[Arg],
    timeout: f64,
) -> Result<Vec<Record>, Failure> {
    match conn.fetch(query, args, timeout).await {
        Ok(rows) => Ok(rows),
        Err(DbError::Postgres(error)) => {
            Err(HttpError::with_detail(400, &error.python_str()).into())
        }
        Err(other) => Err(other.into_crash().into()),
    }
}

/// `list_objects`（`GET /admin/api/sql/objects`）。
pub async fn list_objects(app: Arc<AdminApp>, req: Req) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let server = required(&mut errors, &query, "server");
    let database = required(&mut errors, &query, "database");
    let (Some(server), Some(database)) = (server, database) else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, 60)?;
    let target = app.sql().server_or_404(&server)?;
    let mut conn = connect(&app, &target, Some(&database), None).await?;
    let fetched = object_rows(conn.as_mut()).await;
    conn.close().await;
    let (tables, columns) = fetched?;
    let tree = object_tree(&database, &tables, &columns)?;
    Ok(jsonsafe::reply(200, tree))
}

/// 木の 2 つの問い合わせ（表 → 列の順）。
async fn object_rows(conn: &mut dyn Connection) -> Result<(Vec<Record>, Vec<Record>), Failure> {
    let schemas = [system_schemas()];
    let tables = catalog(conn, queries::TABLES_SQL, &schemas, 20.0).await?;
    let columns = catalog(conn, queries::COLUMNS_SQL, &schemas, 20.0).await?;
    Ok((tables, columns))
}

/// 辞書の鍵（Python の値の等しさで引くための文字）。
fn key_of(values: &[&PyValue]) -> String {
    let items: Vec<Value> = values.iter().map(|value| cell::cell(value)).collect();
    python::dumps(&Value::Array(items), python::COMPACT)
}

/// スキーマ → 表 → 列の木（`list_objects` の後ろ半分）。
pub fn object_tree(database: &str, tables: &[Record], columns: &[Record]) -> Result<Value, Crash> {
    let mut by_table: Vec<(String, Vec<Value>)> = Vec::new();
    for row in columns {
        let key = key_of(&[column(row, "schema")?, column(row, "table")?]);
        let mut item = Map::new();
        item.insert("name".to_string(), plain_json(column(row, "name")?)?);
        item.insert("type".to_string(), plain_json(column(row, "type")?)?);
        item.insert("notNull".to_string(), plain_json(column(row, "not_null")?)?);
        item.insert("pk".to_string(), plain_json(column(row, "is_pk")?)?);
        item.insert(
            "default".to_string(),
            plain_json(column(row, "default_value")?)?,
        );
        match by_table.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, items)) => items.push(Value::Object(item)),
            None => by_table.push((key, vec![Value::Object(item)])),
        }
    }
    let mut schemas: Vec<(String, Value, Vec<Value>)> = Vec::new();
    for row in tables {
        let schema = column(row, "schema")?;
        let key = key_of(&[schema, column(row, "name")?]);
        let approx = int_or_zero(row, "approx_rows")?.max(0);
        let columns = by_table
            .iter()
            .find(|(existing, _)| *existing == key)
            .map(|(_, items)| items.clone())
            .unwrap_or_default();
        let mut item = Map::new();
        item.insert("name".to_string(), plain_json(column(row, "name")?)?);
        item.insert("kind".to_string(), plain_json(column(row, "kind")?)?);
        item.insert("approxRows".to_string(), int_value(approx));
        item.insert("bytes".to_string(), int_value(int_or_zero(row, "bytes")?));
        item.insert("comment".to_string(), plain_json(column(row, "comment")?)?);
        item.insert("columns".to_string(), Value::Array(columns));
        let schema_key = key_of(&[schema]);
        match schemas
            .iter_mut()
            .find(|(existing, _, _)| *existing == schema_key)
        {
            Some((_, _, items)) => items.push(Value::Object(item)),
            None => schemas.push((schema_key, plain_json(schema)?, vec![Value::Object(item)])),
        }
    }
    // `sorted(schemas)`（スキーマの名前の文字の順）。
    let mut named: Vec<(String, Value, Vec<Value>)> = schemas
        .into_iter()
        .map(|(_, name, items)| (python::str_of(&name), name, items))
        .collect();
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let schemas: Vec<Value> = named
        .into_iter()
        .map(|(_, name, items)| json!({"name": name, "tables": items}))
        .collect();
    Ok(json!({"database": database, "schemas": schemas}))
}

/// `_quote_ident`（`"` で囲み、中の `"` は `""`）。文字でなければ Python と同じく例外。
pub fn quote_ident(value: &PyValue) -> Result<String, Crash> {
    match value {
        PyValue::Str(text) | PyValue::Text(text) => {
            Ok(format!("\"{}\"", text.replace('"', "\"\"")))
        }
        _ => Err(Crash::new(
            "AttributeError",
            "object has no attribute 'replace'",
        )),
    }
}

/// `table_ddl`（`GET /admin/api/sql/ddl`）。
pub async fn table_ddl(app: Arc<AdminApp>, req: Req) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    let query = QueryParams::parse(req.query.as_deref());
    let mut errors = Vec::new();
    let server = required(&mut errors, &query, "server");
    let database = required(&mut errors, &query, "database");
    let schema = required(&mut errors, &query, "schema");
    let table = required(&mut errors, &query, "table");
    let (Some(server), Some(database), Some(schema), Some(table)) =
        (server, database, schema, table)
    else {
        return Err(Failure::Validation(errors));
    };
    app.check_route_limit(&req, 30)?;
    let target = app.sql().server_or_404(&server)?;
    let mut conn = connect(&app, &target, Some(&database), None).await?;
    let fetched = ddl_rows(conn.as_mut(), &schema, &table).await;
    conn.close().await;
    let (columns, constraints, indexes) = fetched?;
    let ddl = ddl_text(&schema, &table, &columns, &constraints, &indexes)?;
    Ok(jsonsafe::reply(200, json!({"ddl": ddl})))
}

/// 定義文の 3 つの問い合わせ（列が無ければ 404。問い合わせの途中なので、接続は呼ぶ側が閉じる）。
async fn ddl_rows(
    conn: &mut dyn Connection,
    schema: &str,
    table: &str,
) -> Result<(Vec<Record>, Vec<Record>, Vec<Record>), Failure> {
    let args = [Arg::Text(schema.to_string()), Arg::Text(table.to_string())];
    let columns = catalog(conn, queries::DDL_COLUMNS_SQL, &args, 10.0).await?;
    if columns.is_empty() {
        let detail = "そのテーブルは見つかりませんでした。";
        return Err(HttpError::with_detail(404, detail).into());
    }
    let constraints = catalog(conn, queries::CONSTRAINTS_SQL, &args, 10.0).await?;
    let indexes = catalog(conn, queries::INDEXES_SQL, &args, 10.0).await?;
    Ok((columns, constraints, indexes))
}

/// CREATE TABLE 相当の文（`table_ddl` の後ろ半分）。
pub fn ddl_text(
    schema: &str,
    table: &str,
    columns: &[Record],
    constraints: &[Record],
    indexes: &[Record],
) -> Result<String, Crash> {
    let schema = quote_ident(&PyValue::Str(schema.to_string()))?;
    let table = quote_ident(&PyValue::Str(table.to_string()))?;
    let mut lines = vec![format!("CREATE TABLE {schema}.{table} (")];
    let mut body = Vec::new();
    for row in columns {
        let name = quote_ident(column(row, "name")?)?;
        let mut piece = format!("    {name} {}", py_str(column(row, "type")?));
        let default = column(row, "default_value")?;
        if truthy(default) {
            piece.push_str(&format!(" DEFAULT {}", py_str(default)));
        }
        if truthy(column(row, "not_null")?) {
            piece.push_str(" NOT NULL");
        }
        body.push(piece);
    }
    for row in constraints {
        let name = quote_ident(column(row, "name")?)?;
        let definition = py_str(column(row, "definition")?);
        body.push(format!("    CONSTRAINT {name} {definition}"));
    }
    lines.push(body.join(",\n"));
    lines.push(");".to_string());
    let mut index_lines = Vec::new();
    for row in indexes {
        let name = column(row, "name")?;
        let mut duplicated = false;
        for constraint in constraints {
            if column(constraint, "name")? == name {
                duplicated = true;
                break;
            }
        }
        // 主キー・一意制約から自動で作られる索引は、制約の側で出ているので重ねない。
        if !duplicated {
            index_lines.push(format!("{};", py_str(column(row, "definition")?)));
        }
    }
    let mut ddl = lines.join("\n");
    if !index_lines.is_empty() {
        ddl.push_str("\n\n");
        ddl.push_str(&index_lines.join("\n"));
    }
    Ok(ddl)
}

/// 実行の設定（`_parse_query_request` の 2 つ目）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuerySettings {
    /// 原文。
    pub script: String,
    /// 接続先の ID。
    pub server_id: String,
    /// データベース（空なら DSN のもの）。
    pub database: String,
    /// 書き込みか。
    pub write: bool,
    /// 行の上限。
    pub limit: i64,
    /// 打ち切りの秒。
    pub timeout: i64,
    /// 止めるための印（64 文字まで）。
    pub token: String,
}

/// `_json_body`（JSON でなければ 400、辞書でなければ 400）。
///
/// Python の `json.loads` が読めて serde_json が読めないもの（`NaN`・`Infinity`・UTF-16 の本文など）は 400
/// （A6 と同じ）。UTF-8 の BOM は Python と同じく読み飛ばす。
pub fn json_body(body: &[u8]) -> Result<Map<String, Value>, Failure> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Err(HttpError::with_detail(400, "JSON を解釈できませんでした。").into());
    };
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(HttpError::with_detail(400, "JSON オブジェクトを送ってください。").into()),
    }
}

/// `str(body.get(key) or "")`。
fn text_field(body: &Map<String, Value>, key: &str) -> String {
    match body.get(key) {
        Some(value) if python::truthy(value) => python::str_of(value),
        _ => String::new(),
    }
}

/// `_clamp(value, low, high, fallback)`（`int(value)` が読めなければ既定。範囲に収める）。
pub fn clamp(value: Option<&Value>, low: i64, high: i64, fallback: i64) -> i64 {
    let Some(value) = value else {
        return fallback;
    };
    let fit = |number: i128| number.clamp(i128::from(low), i128::from(high));
    let clamped = match value {
        Value::Bool(flag) => fit(i128::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                fit(i128::from(int))
            } else if let Some(int) = number.as_u64() {
                fit(i128::from(int))
            } else {
                // 小数は 0 の方へ切り捨てる（serde_json は NaN・無限を読まないので、ここには来ない）。
                fit(number.as_f64().map_or(0, |x| x.trunc() as i128))
            }
        }
        Value::String(text) => {
            // Python の int() は 4300 桁を超える文字を読まない（ValueError → 既定）。
            let digits = text
                .chars()
                .filter(|c| python::decimal_value(*c).is_some())
                .count();
            match python::int_text(value) {
                Some(_) if digits > 4300 => return fallback,
                Some(int) => match int.parse::<i128>() {
                    Ok(number) => fit(number),
                    Err(_) if int.starts_with('-') => i128::from(low),
                    Err(_) => i128::from(high),
                },
                None => return fallback,
            }
        }
        _ => return fallback,
    };
    i64::try_from(clamped).unwrap_or(fallback)
}

/// `_parse_query_request`（文の並びと実行の設定。上限を超えたものは 400 で断り、つながない）。
pub fn parse_query_request(
    body: &Map<String, Value>,
) -> Result<(Vec<String>, QuerySettings), Failure> {
    let bad = |detail: String| -> Failure { HttpError::with_detail(400, &detail).into() };
    let script = match body.get("sql") {
        Some(Value::String(text)) if !python::strip(text).is_empty() => text.clone(),
        _ => return Err(bad("SQL が空です。".to_string())),
    };
    if script.chars().count() > MAX_SQL_CHARS {
        return Err(bad(format!(
            "SQL が長すぎます（{MAX_SQL_CHARS} 文字まで）。"
        )));
    }
    let statements = split::split_statements(&script);
    if statements.is_empty() {
        return Err(bad("実行できる文がありません。".to_string()));
    }
    if statements.len() > MAX_STATEMENTS {
        return Err(bad(format!("文が多すぎます（{MAX_STATEMENTS} 文まで）。")));
    }
    let token: String = text_field(body, "token").chars().take(64).collect();
    let settings = QuerySettings {
        script,
        server_id: text_field(body, "server"),
        database: text_field(body, "database"),
        write: body.get("write").is_some_and(python::truthy),
        limit: clamp(body.get("limit"), 1, MAX_ROWS, DEFAULT_ROWS),
        timeout: clamp(
            body.get("timeout"),
            1,
            MAX_TIMEOUT_SECONDS,
            DEFAULT_TIMEOUT_SECONDS,
        ),
        token,
    };
    Ok((statements, settings))
}

/// 監査の記録の文（`SQL実行 user=%s db=%s/%s mode=%s statements=%d sql=%.500s`）。
pub fn audit_message(user: &Value, settings: &QuerySettings, statements: usize) -> String {
    let id = match user {
        Value::Object(map) => map
            .get("id")
            .map_or_else(|| "None".to_string(), python::str_of),
        _ => "None".to_string(),
    };
    let mode = if settings.write { "write" } else { "read" };
    let sql: String = settings.script.chars().take(AUDIT_SQL_CHARS).collect();
    format!(
        "SQL実行 user={id} db={}/{} mode={mode} statements={statements} sql={sql}",
        settings.server_id, settings.database
    )
}

/// `_affected`（`UPDATE 3` の最後の数。数でなければ 0）。
pub fn affected(status: Option<&str>) -> i64 {
    let Some(status) = status.filter(|s| !s.is_empty()) else {
        return 0;
    };
    let tail = status.rsplit(' ').next().unwrap_or_default();
    if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
        return tail.parse().unwrap_or(0);
    }
    0
}

/// `_error_payload`（文・SQLSTATE・詳細・ヒント・位置）。
pub fn error_payload(error: &PgError) -> Map<String, Value> {
    let text = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);
    let message = error
        .message
        .clone()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| error.python_str());
    let position = error
        .position
        .as_deref()
        .filter(|p| !p.is_empty())
        .and_then(|p| python::strip(p).parse::<i64>().ok())
        .map_or(Value::Null, Value::from);
    let mut map = Map::new();
    map.insert("message".to_string(), Value::String(message));
    map.insert("sqlstate".to_string(), text(&error.sqlstate));
    map.insert("detail".to_string(), text(&error.detail));
    map.insert("hint".to_string(), text(&error.hint));
    map.insert("position".to_string(), position);
    map
}

/// `_timeout_error`（sqlstate の 57014 は画面の分岐のための借り物）。
pub fn timeout_error(timeout: i64, index: usize) -> Map<String, Value> {
    let mut map = Map::new();
    let message = format!("{timeout} 秒で打ち切りました。");
    map.insert("message".to_string(), Value::String(message));
    map.insert("sqlstate".to_string(), Value::from("57014"));
    map.insert("detail".to_string(), Value::Null);
    let hint = "上限を延ばすか、条件を絞ってください。";
    map.insert("hint".to_string(), Value::from(hint));
    map.insert("position".to_string(), Value::Null);
    map.insert("statementIndex".to_string(), Value::from(index));
    map
}

/// 1 文の結果（`_run_one` の答えの辞書）。
fn result_entry(
    columns: Vec<Value>,
    rows: Vec<Value>,
    row_count: i64,
    truncated: bool,
    status: String,
    started: Instant,
    sql: &str,
) -> Value {
    let mut map = Map::new();
    map.insert("columns".to_string(), Value::Array(columns));
    map.insert("rows".to_string(), Value::Array(rows));
    map.insert("rowCount".to_string(), Value::from(row_count));
    map.insert("truncated".to_string(), Value::Bool(truncated));
    map.insert("status".to_string(), Value::String(status));
    map.insert("elapsedMs".to_string(), elapsed_ms(started));
    map.insert("sql".to_string(), Value::String(sql.to_string()));
    Value::Object(map)
}

/// `_run_one`（1 文を流し、列と行か、状態の文を返す）。
pub async fn run_one(
    conn: &mut dyn Connection,
    sql: &str,
    limit: i64,
    timeout: f64,
) -> Result<Value, DbError> {
    let started = Instant::now();
    let statement = conn.prepare(sql, timeout).await?;
    if !statement.columns.is_empty() {
        conn.cursor(&statement, timeout).await?;
        let mut records = conn.fetch_rows(&statement, limit + 1, timeout).await?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let truncated = records.len() > limit;
        records.truncate(limit);
        let columns = statement
            .columns
            .iter()
            .map(|column| json!({"name": column.name, "type": column.type_name}))
            .collect();
        let rows: Vec<Value> = records
            .iter()
            .map(|record| Value::Array(record.iter().map(cell::cell).collect()))
            .collect();
        let count = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let status = statement
            .status
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "SELECT".to_string());
        return Ok(result_entry(
            columns, rows, count, truncated, status, started, sql,
        ));
    }
    let status = conn.statement_fetch(&statement, timeout).await?;
    let count = affected(status.as_deref());
    let status = status
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "OK".to_string());
    Ok(result_entry(
        Vec::new(),
        Vec::new(),
        count,
        false,
        status,
        started,
        sql,
    ))
}

/// 実行の答えの辞書。
fn run_reply(
    results: Vec<Value>,
    error: Value,
    committed: bool,
    outside: bool,
    started: Instant,
) -> Reply {
    let mut map = Map::new();
    map.insert("results".to_string(), Value::Array(results));
    map.insert("error".to_string(), error);
    map.insert("committed".to_string(), Value::Bool(committed));
    if outside {
        map.insert("outsideTransaction".to_string(), Value::Bool(true));
    }
    map.insert("elapsedMs".to_string(), elapsed_ms(started));
    jsonsafe::reply(200, Value::Object(map))
}

/// `_run_outside_transaction`（トランザクションを張らずに 1 文だけ。後始末は必ずする）。
async fn run_outside_transaction(
    app: &AdminApp,
    mut conn: Box<dyn Connection>,
    statement: &str,
    timeout: i64,
    token: &str,
    started: Instant,
) -> Result<Reply, Failure> {
    let mut results = Vec::new();
    let begun = Instant::now();
    let outcome = conn.execute(statement, timeout as f64).await;
    let error = match outcome {
        Ok(status) => {
            let count = affected(Some(&status));
            let shown = if status.is_empty() {
                "OK".to_string()
            } else {
                status
            };
            results.push(result_entry(
                Vec::new(),
                Vec::new(),
                count,
                false,
                shown,
                begun,
                statement,
            ));
            Value::Null
        }
        Err(DbError::Postgres(error)) => {
            let mut payload = error_payload(&error);
            payload.insert("statementIndex".to_string(), Value::from(0));
            Value::Object(payload)
        }
        Err(DbError::Timeout) => Value::Object(timeout_error(timeout, 0)),
        Err(DbError::Crash(crash)) => {
            app.sql().forget(token);
            conn.close().await;
            return Err(crash.into());
        }
    };
    app.sql().forget(token);
    conn.close().await;
    let committed = error.is_null();
    Ok(run_reply(results, error, committed, true, started))
}

/// トランザクションの中身（`_run_in_transaction` の try の中）。後始末は呼ぶ側。
async fn transaction_body(
    conn: &mut dyn Connection,
    statements: &[String],
    settings: &QuerySettings,
    started: Instant,
) -> Result<Reply, Failure> {
    let timeout = settings.timeout;
    let mut results = Vec::new();
    conn.start().await.map_err(DbError::into_crash)?;
    for statement in statements {
        match run_one(conn, statement, settings.limit, timeout as f64).await {
            Ok(result) => results.push(result),
            Err(DbError::Postgres(error)) => {
                conn.rollback().await.map_err(DbError::into_crash)?;
                let mut payload = error_payload(&error);
                payload.insert("statementIndex".to_string(), Value::from(results.len()));
                return Ok(run_reply(
                    results,
                    Value::Object(payload),
                    false,
                    false,
                    started,
                ));
            }
            Err(DbError::Timeout) => {
                conn.rollback().await.map_err(DbError::into_crash)?;
                let error = Value::Object(timeout_error(timeout, results.len()));
                return Ok(run_reply(results, error, false, false, started));
            }
            Err(DbError::Crash(crash)) => return Err(crash.into()),
        }
    }
    if settings.write {
        conn.commit().await.map_err(DbError::into_crash)?;
    } else {
        conn.rollback().await.map_err(DbError::into_crash)?;
    }
    Ok(run_reply(
        results,
        Value::Null,
        settings.write,
        false,
        started,
    ))
}

/// `_run_in_transaction`（読み取り専用なら Postgres で READ ONLY を宣言し、成功しても必ず巻き戻す）。
async fn run_in_transaction(
    app: &AdminApp,
    mut conn: Box<dyn Connection>,
    statements: &[String],
    settings: &QuerySettings,
    started: Instant,
) -> Result<Reply, Failure> {
    conn.transaction(!settings.write);
    let outcome = transaction_body(conn.as_mut(), statements, settings, started).await;
    app.sql().forget(&settings.token);
    conn.close().await;
    outcome
}

/// `run_query`（`POST /admin/api/sql/query`）。誰が何を投げたかを必ず記録し、止めるための印は文を流す前に覚える。
pub async fn run_query(app: Arc<AdminApp>, req: Req) -> Result<Reply, Failure> {
    let user = app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, 60)?;
    let body = json_body(&req.body)?;
    let (statements, settings) = parse_query_request(&body)?;
    let target = app.sql().server_or_404(&settings.server_id)?;
    app.sql()
        .audit(&audit_message(&user, &settings, statements.len()));
    let timeout_ms = settings.timeout * 1000;
    let conn = connect(&app, &target, Some(&settings.database), Some(timeout_ms)).await?;
    let pid = conn.server_pid();
    app.sql().remember(
        &settings.token,
        &settings.server_id,
        &settings.database,
        pid,
    );
    let started = Instant::now();
    if split::is_non_transactional(&statements, settings.write) {
        let first = &statements[0];
        let token = &settings.token;
        return run_outside_transaction(&app, conn, first, settings.timeout, token, started).await;
    }
    run_in_transaction(&app, conn, &statements, &settings, started).await
}

/// `cancel_query`（`POST /admin/api/sql/cancel`。別の接続から `pg_cancel_backend`）。
pub async fn cancel_query(app: Arc<AdminApp>, req: Req) -> Result<Reply, Failure> {
    app.check_dev(&req)?;
    app.check_csrf(&req)?;
    app.check_route_limit(&req, 30)?;
    let body = json_body(&req.body)?;
    let token: String = text_field(&body, "token").chars().take(64).collect();
    let Some((server_id, database, pid)) = app.sql().running(&token) else {
        let message = "実行中のクエリはありません。";
        return Ok(jsonsafe::reply(
            200,
            json!({"cancelled": false, "message": message}),
        ));
    };
    let target = app.sql().server_or_404(&server_id)?;
    let mut conn = connect(&app, &target, Some(&database), None).await?;
    let args = [Arg::Int(pid)];
    let outcome = conn.fetchval(queries::CANCEL_SQL, &args, 5.0).await;
    conn.close().await;
    let cancelled = match outcome {
        Ok(value) => truthy(&value),
        Err(DbError::Postgres(error)) => {
            return Err(HttpError::with_detail(400, &error.python_str()).into());
        }
        Err(other) => return Err(other.into_crash().into()),
    };
    let message = if cancelled {
        "クエリを止めました。"
    } else {
        "すでに終わっていました。"
    };
    Ok(jsonsafe::reply(
        200,
        json!({"cancelled": cancelled, "message": message}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 定数と決まった問い合わせが Python の `sql.py` と同じであること（文字の空白と改行まで）。
    #[test]
    fn constants_and_queries_match_python() {
        let python = include_str!("../../../../../webapp_admin/api/sql.py");
        for line in [
            "MAX_SQL_CHARS = 100_000",
            "MAX_STATEMENTS = 50",
            "MAX_ROWS = 5_000",
            "DEFAULT_ROWS = 500",
            "MAX_TIMEOUT_SECONDS = 120",
            "DEFAULT_TIMEOUT_SECONDS = 15",
            "CONNECT_TIMEOUT_SECONDS = 8",
            "MAX_CELL_CHARS = 4_000",
            "SYSTEM_SCHEMAS = (\"pg_catalog\", \"information_schema\", \"pg_toast\")",
            "MAX_RUNNING = 32",
            "settings = {\"application_name\": \"sycs-admin-sql\"}",
            "\"SHOW server_version\"",
            "\"SELECT pg_cancel_backend($1)\"",
        ] {
            assert!(python.contains(line), "{line}");
        }
        for query in [
            queries::DATABASES_SQL,
            queries::TABLES_SQL,
            queries::COLUMNS_SQL,
            queries::DDL_COLUMNS_SQL,
            queries::CONSTRAINTS_SQL,
            queries::INDEXES_SQL,
        ] {
            assert!(python.contains(&format!("\"\"\"{query}\"\"\"")), "{query}");
        }
    }

    /// `_affected` と `_clamp` が Python のテスト（AffectedRowsTests・ClampTests）と同じ答え。
    #[test]
    fn affected_and_clamp_follow_python() {
        assert_eq!(affected(Some("UPDATE 3")), 3);
        assert_eq!(affected(Some("INSERT 0 5")), 5);
        assert_eq!(affected(Some("SELECT")), 0);
        assert_eq!(affected(None), 0);
        assert_eq!(clamp(Some(&json!(5)), 1, 10, 3), 5);
        assert_eq!(clamp(Some(&json!(999)), 1, 10, 3), 10);
        assert_eq!(clamp(Some(&json!(-5)), 1, 10, 3), 1);
        assert_eq!(clamp(Some(&json!("abc")), 1, 10, 3), 3);
        assert_eq!(clamp(None, 1, 10, 3), 3);
        assert_eq!(clamp(Some(&Value::Null), 1, 10, 3), 3);
        assert_eq!(clamp(Some(&json!(" 7 ")), 1, 10, 3), 7);
        assert_eq!(clamp(Some(&json!(2.9)), 1, 10, 3), 2);
        assert_eq!(clamp(Some(&json!(true)), 1, 10, 3), 1);
        assert_eq!(clamp(Some(&json!("9".repeat(50))), 1, 10, 3), 10);
    }

    /// 実行中の印の覚え方（空は覚えない・上限で最も古いものを追い出す・同じ token は置き換える）。
    #[test]
    fn running_tokens_follow_python() {
        let editor = SqlEditor::unconfigured();
        editor.remember("", "s", "d", 1);
        assert!(editor.running_tokens().is_empty());
        for i in 0..MAX_RUNNING {
            editor.remember(&format!("tok{i}"), "s", "d", i64::try_from(i).unwrap());
        }
        editor.remember("tok-new", "s", "d", 999);
        let tokens = editor.running_tokens();
        assert_eq!(tokens.len(), MAX_RUNNING);
        assert!(editor.running("tok0").is_none());
        assert_eq!(
            editor.running("tok-new"),
            Some(("s".to_string(), "d".to_string(), 999))
        );
        editor.forget("tok-new");
        assert!(editor.running("tok-new").is_none());
    }

    /// 識別子の囲み方（Python のテストの QuoteIdentTests）。
    #[test]
    fn identifiers_are_quoted_like_python() {
        assert_eq!(
            quote_ident(&PyValue::Str("users".to_string())).unwrap(),
            "\"users\""
        );
        assert_eq!(
            quote_ident(&PyValue::Str("a\"b".to_string())).unwrap(),
            "\"a\"\"b\""
        );
        assert!(quote_ident(&PyValue::None).is_err());
    }
}
