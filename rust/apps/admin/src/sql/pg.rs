//! 接続先の組み立て（Python の `_sources`・`_servers`・`_asyncpg_dsn`・`_connect`）と、本番の接続
//! （[`super::wire`] で Postgres とつなぎ、asyncpg と同じ操作をする [`PgConnection`]）。
//!
//! - 接続先の DSN は Python と同じ環境変数・同じ順・同じ書き方で組む（`services/user_state_db.py` の
//!   `_build_user_state_database_url` と `webapp/db.py` の `_build_database_url`。`os.getenv` は空の文字も値として
//!   返すので、ここも空を「無い」とはみなさない。パスワードの `or` だけは空を飛ばす）。利用者とパスワードは
//!   `quote_plus` で逃がす
//! - `_servers()` は `urllib.parse.urlsplit` の読み方（`hostname` は小文字、`username` と DSN のデータベースは
//!   戻さない、ポートが読めなければ `ValueError`）
//! - つなぐときの DSN の読み方は asyncpg と同じ（`@` の最後で割り、利用者とパスワードは戻す）。ホストを `,` で
//!   並べた形と、DSN に利用者の無い形は使わない（本番の DSN はどれも書いてある。利用者が無ければ `postgres`）
//! - つなげなかったときの文は `接続できませんでした（…）`。Postgres のエラーは asyncpg の `str(exc)`、時間切れは
//!   空（Python の `exc or type(exc).__name__` は、例外がいつも真なので型の名前にならない）、TCP の失敗は asyncio の
//!   `[Errno 111] Connect call failed ('127.0.0.1', 5432)` の形。名前を引けないときの文だけは Rust の言い回し

use std::time::Duration;

use percent_encoding::percent_decode_str;

use super::types::{self, Kind};
use super::wire::{self, BoundParam};
use super::{
    APPLICATION_NAME, Arg, BoxFuture, CONNECT_TIMEOUT_SECONDS, Column, ConnectError, Connection,
    DbError, PgError, Prepared, PyValue, Record, Server,
};
use crate::errors::Crash;
use crate::python;

/// `os.getenv(key, default)`（空の文字もそのまま返す）。
fn getenv(lookup: &impl Fn(&str) -> Option<String>, key: &str, default: &str) -> String {
    lookup(key).unwrap_or_else(|| default.to_string())
}

/// `os.getenv(key) or …` の左（空なら `None`）。
fn non_empty(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    lookup(key).filter(|value| !value.is_empty())
}

/// `_read_secret_file(path)`（パスが空なら `None`。読めない・空なら `None`）。
fn read_secret_file(path: Option<String>) -> Option<String> {
    let path = path.filter(|path| !path.is_empty())?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(python::strip(&text).to_string()).filter(|value| !value.is_empty()),
        Err(e) => {
            tracing::warn!(
                "シークレットファイルを読めませんでした（無い扱いにします） {path}: {e}"
            );
            None
        }
    }
}

/// `f"postgresql+asyncpg://{user}:{password}@{host}:{port}/{db_name}"`（利用者とパスワードは `quote_plus`）。
/// パスワードが空なら `:{password}` ごと書かない（つなぐときはパスワードなしになる。[`connect_options`]）。
fn build_url(user: &str, password: &str, host: &str, port: &str, db_name: &str) -> String {
    let user = crate::auth::quote_plus(user);
    if password.is_empty() {
        return format!("postgresql+asyncpg://{user}@{host}:{port}/{db_name}");
    }
    let password = crate::auth::quote_plus(password);
    format!("postgresql+asyncpg://{user}:{password}@{host}:{port}/{db_name}")
}

/// `webapp.db.DATABASE_URL`（`_build_database_url`）。
pub fn metal_url(lookup: &impl Fn(&str) -> Option<String>) -> String {
    if let Some(dsn) = non_empty(lookup, "POSTGRES_DSN") {
        return dsn;
    }
    let user = getenv(lookup, "POSTGRES_USER", "postgres");
    let password = non_empty(lookup, "POSTGRES_PASSWORD")
        .or_else(|| read_secret_file(lookup("POSTGRES_PASSWORD_FILE")))
        // 無ければパスワードを書かない（Python は決め打ちの `postgres` を入れていた。2026-12-21 に外した）。
        .unwrap_or_default();
    let host = getenv(lookup, "POSTGRES_HOST", "localhost");
    let port = getenv(lookup, "POSTGRES_PORT", "5432");
    let db_name = getenv(lookup, "POSTGRES_DB", "metal_prices");
    build_url(&user, &password, &host, &port, &db_name)
}

/// `services.user_state_db.DATABASE_URL`（`_build_user_state_database_url`）。
pub fn user_state_url(lookup: &impl Fn(&str) -> Option<String>) -> String {
    if let Some(dsn) = non_empty(lookup, "USER_STATE_POSTGRES_DSN") {
        return dsn;
    }
    let shared_user = getenv(lookup, "POSTGRES_USER", "postgres");
    let user = getenv(lookup, "USER_STATE_POSTGRES_USER", &shared_user);
    let password = non_empty(lookup, "USER_STATE_POSTGRES_PASSWORD")
        .or_else(|| read_secret_file(lookup("USER_STATE_POSTGRES_PASSWORD_FILE")))
        .or_else(|| non_empty(lookup, "POSTGRES_PASSWORD"))
        .or_else(|| read_secret_file(lookup("POSTGRES_PASSWORD_FILE")))
        // 無ければパスワードを書かない（上と同じ）。
        .unwrap_or_default();
    let shared_host = getenv(lookup, "POSTGRES_HOST", "localhost");
    let host = getenv(lookup, "USER_STATE_POSTGRES_HOST", &shared_host);
    let shared_port = getenv(lookup, "POSTGRES_PORT", "5432");
    let port = getenv(lookup, "USER_STATE_POSTGRES_PORT", &shared_port);
    let db_name = getenv(lookup, "USER_STATE_POSTGRES_DB", "user_state_audit");
    build_url(&user, &password, &host, &port, &db_name)
}

/// `_sources()`（用途のラベルと DSN。この順）。
pub fn sources(lookup: &impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    vec![
        ("貴金属価格".to_string(), metal_url(lookup)),
        ("ユーザー状態監査".to_string(), user_state_url(lookup)),
    ]
}

/// `urllib.parse.urlsplit` の読んだもの（使う 3 つ）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitUrl {
    /// scheme（小文字）。
    pub scheme: String,
    /// netloc。
    pub netloc: String,
    /// path。
    pub path: String,
}

fn invalid_url(message: &str) -> Crash {
    Crash::new("ValueError", message)
}

/// `urlsplit(url)`（Python 3.13。前の制御文字と空白を落とし、タブと改行を消してから読む）。
pub fn urlsplit(url: &str) -> Result<SplitUrl, Crash> {
    let trimmed = url.trim_start_matches(|c: char| u32::from(c) <= 0x20);
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut rest = cleaned.as_str();
    let mut scheme = String::new();
    if let Some(colon) = rest.find(':') {
        let head = &rest[..colon];
        let first_ok = head.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        let scheme_chars = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
        if colon > 0 && first_ok && head.chars().all(scheme_chars) {
            scheme = head.to_ascii_lowercase();
            rest = &rest[colon + 1..];
        }
    }
    let mut netloc = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = after[..end].to_string();
        rest = &after[end..];
        if netloc.contains('[') != netloc.contains(']') {
            return Err(invalid_url("Invalid IPv6 URL"));
        }
    }
    let path = rest
        .split(['#', '?'])
        .next()
        .unwrap_or_default()
        .to_string();
    Ok(SplitUrl {
        scheme,
        netloc,
        path,
    })
}

/// netloc の `_hostinfo`（ホストとポートの文字）。
fn hostinfo(netloc: &str) -> (String, Option<String>) {
    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, host)| host);
    let (hostname, port) = match hostinfo.split_once('[') {
        Some((_, bracketed)) => {
            let (hostname, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            let port = after.split_once(':').map_or("", |(_, port)| port);
            (hostname, port)
        }
        None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
    };
    let port = (!port.is_empty()).then(|| port.to_string());
    (hostname.to_string(), port)
}

/// `parts.hostname`（小文字。`%` のあとの zone はそのまま。空なら `None`）。
fn hostname(netloc: &str) -> Option<String> {
    let (hostname, _) = hostinfo(netloc);
    if hostname.is_empty() {
        return None;
    }
    Some(match hostname.split_once('%') {
        Some((host, zone)) => format!("{}%{zone}", host.to_lowercase()),
        None => hostname.to_lowercase(),
    })
}

/// `parts.port`（ASCII の数字だけ。0〜65535。読めなければ `ValueError`）。
fn port(netloc: &str) -> Result<Option<i64>, Crash> {
    let (_, port) = hostinfo(netloc);
    let Some(port) = port else {
        return Ok(None);
    };
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        let message = format!("Port could not be cast to integer value as '{port}'");
        return Err(invalid_url(&message));
    }
    match port.parse::<i64>() {
        Ok(number) if (0..=65535).contains(&number) => Ok(Some(number)),
        _ => Err(invalid_url("Port out of range 0-65535")),
    }
}

/// `parts.username`（`@` が無ければ `None`）。
fn username(netloc: &str) -> Option<String> {
    let (userinfo, _) = netloc.rsplit_once('@')?;
    Some(
        userinfo
            .split_once(':')
            .map_or(userinfo, |(user, _)| user)
            .to_string(),
    )
}

/// `_servers()`（ホスト・ポート・利用者が同じものは 1 つにまとめる。最初に見つけた順）。
pub fn servers(sources: &[(String, String)]) -> Result<Vec<Server>, Crash> {
    let mut servers: Vec<Server> = Vec::new();
    for (label, url) in sources {
        let parts = urlsplit(url)?;
        let host = hostname(&parts.netloc).unwrap_or_else(|| "localhost".to_string());
        let port = port(&parts.netloc)?
            .filter(|port| *port != 0)
            .unwrap_or(5432);
        let user = username(&parts.netloc).unwrap_or_default();
        let id = format!("{host}:{port}/{user}");
        if let Some(existing) = servers.iter_mut().find(|server| server.id == id) {
            existing.used_by.push(label.clone());
            continue;
        }
        let path = if parts.path.is_empty() {
            "/"
        } else {
            parts.path.as_str()
        };
        let default_database = path.trim_start_matches('/');
        let default_database = if default_database.is_empty() {
            "postgres"
        } else {
            default_database
        };
        servers.push(Server {
            id,
            label: format!("{user}@{host}:{port}"),
            host,
            port,
            user,
            url: url.clone(),
            default_database: default_database.to_string(),
            used_by: vec![label.clone()],
        });
    }
    Ok(servers)
}

/// `urllib.parse.unquote`（UTF-8。読めない並びは U+FFFD）。
fn unquote(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

/// asyncpg が DSN から読むつなぎ先（`_parse_connect_dsn_and_args`）。データベースは `_connect` が決めたもの。
pub fn connect_options(
    url: &str,
    database: &str,
    timeout_ms: Option<i64>,
) -> Result<wire::Options, Crash> {
    let parts = urlsplit(url)?;
    let scheme = parts.scheme.split('+').next().unwrap_or_default();
    let scheme = if scheme.is_empty() {
        "postgresql"
    } else {
        scheme
    };
    if scheme != "postgresql" && scheme != "postgres" {
        let message = format!(
            "invalid DSN: scheme is expected to be either \"postgresql\" or \"postgres\", got '{scheme}'"
        );
        return Err(Crash::new("ClientConfigurationError", message));
    }
    let netloc = parts.netloc.as_str();
    let (auth, hostspec) = netloc.rsplit_once('@').unwrap_or(("", netloc));
    let (user, password) = auth.split_once(':').unwrap_or((auth, ""));
    let hostspec = hostspec.split(',').next().unwrap_or_default();
    let (host, port) = match hostspec.strip_prefix('[') {
        Some(bracketed) => {
            let (host, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            (host, after.strip_prefix(':').unwrap_or_default())
        }
        None => hostspec.split_once(':').unwrap_or((hostspec, "")),
    };
    let port = if port.is_empty() {
        5432
    } else {
        unquote(port).parse::<u16>().map_err(|_| {
            Crash::new(
                "ValueError",
                format!("invalid literal for int() with base 10: '{port}'"),
            )
        })?
    };
    let user = unquote(user);
    let mut settings = vec![("application_name".to_string(), APPLICATION_NAME.to_string())];
    if let Some(ms) = timeout_ms.filter(|ms| *ms != 0) {
        settings.push(("statement_timeout".to_string(), ms.to_string()));
    }
    Ok(wire::Options {
        host: unquote(host),
        port,
        user: if user.is_empty() {
            "postgres".to_string()
        } else {
            user
        },
        password: Some(unquote(password)).filter(|p| !p.is_empty()),
        database: database.to_string(),
        settings,
    })
}

/// 本番のつなぐもの（1 回の要求ごとに開いて閉じる）。
#[derive(Clone, Copy, Debug, Default)]
pub struct PgBackend;

impl super::Backend for PgBackend {
    fn connect<'a>(
        &'a self,
        server: &'a Server,
        database: Option<&'a str>,
        timeout_ms: Option<i64>,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, ConnectError>> {
        Box::pin(async move {
            let database = database
                .filter(|name| !name.is_empty())
                .unwrap_or(&server.default_database);
            let options =
                connect_options(&server.url, database, timeout_ms).map_err(ConnectError::Crash)?;
            let limit = Duration::from_secs(CONNECT_TIMEOUT_SECONDS);
            let unavailable =
                |text: String| ConnectError::Unavailable(format!("接続できませんでした（{text}）"));
            match tokio::time::timeout(limit, wire::connect(&options)).await {
                Err(_) | Ok(Err(wire::ConnectError::Timeout)) => Err(unavailable(String::new())),
                Ok(Err(wire::ConnectError::Server(error))) => Err(unavailable(error.python_str())),
                Ok(Err(wire::ConnectError::Os(text))) => Err(unavailable(text)),
                Ok(Err(wire::ConnectError::Other(kind, message))) => {
                    Err(ConnectError::Crash(Crash::new(kind, message)))
                }
                Ok(Ok(connection)) => {
                    let connection: Box<dyn Connection> = Box::new(PgConnection::new(connection));
                    Ok(connection)
                }
            }
        })
    }
}

/// 準備した文の中身（名前・列の読み方・受け取る形・引数の型・入口）。
#[derive(Clone, Debug)]
struct Statement {
    name: String,
    kinds: Vec<Kind>,
    formats: Vec<i16>,
    params: Vec<u32>,
    portal: Option<String>,
}

/// 本番の接続（asyncpg の `Connection` と同じ操作を、同じメッセージの順で）。
pub struct PgConnection {
    wire: wire::Connection,
    statements: Vec<Statement>,
    counter: u64,
    readonly: bool,
}

impl std::fmt::Debug for PgConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgConnection")
            .field("wire", &self.wire)
            .finish_non_exhaustive()
    }
}

/// 秒（小数）を時間に。
fn seconds(timeout: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(timeout.max(0.0)).ok()
}

/// 手順の失敗を、Python の例外の分け方に。
fn db_error(error: wire::WireError) -> DbError {
    match error {
        wire::WireError::Server(error) => DbError::Postgres(Box::new(PgError::from_server(&error))),
        wire::WireError::Timeout => DbError::Timeout,
        wire::WireError::Io(text) => {
            DbError::Crash(Crash::new("ConnectionDoesNotExistError", text))
        }
        wire::WireError::Protocol(text) => DbError::Crash(Crash::new("InternalClientError", text)),
    }
}

/// 引数の数が合わないときの asyncpg の例外（`the server expects 1 argument for this query, 0 were passed`）。
fn argument_mismatch(expected: usize, passed: usize) -> DbError {
    let plural = if expected == 1 { "" } else { "s" };
    let verb = if passed == 1 { "was" } else { "were" };
    let message = format!(
        "the server expects {expected} argument{plural} for this query, {passed} {verb} passed"
    );
    DbError::Crash(Crash::new("InterfaceError", message))
}

/// 引数を、Postgres が決めた型で書く（asyncpg と同じく、文字・整数・文字の配列はバイナリ）。
fn encode(arg: &Arg, oid: u32) -> Result<BoundParam, DbError> {
    let overflow = |kind: &str| {
        let message = format!("value out of {kind} range");
        DbError::Crash(Crash::new("OverflowError", message))
    };
    Ok(match (arg, oid) {
        (Arg::Text(text), 19 | 25 | 705 | 1042 | 1043) => (1, Some(text.as_bytes().to_vec())),
        (Arg::Int(number), 21) => {
            let value = i16::try_from(*number).map_err(|_| overflow("int16"))?;
            (1, Some(value.to_be_bytes().to_vec()))
        }
        (Arg::Int(number), 23) => {
            let value = i32::try_from(*number).map_err(|_| overflow("int32"))?;
            (1, Some(value.to_be_bytes().to_vec()))
        }
        (Arg::Int(number), 20) => (1, Some(number.to_be_bytes().to_vec())),
        (Arg::TextArray(items), 1009) => {
            let mut bytes = Vec::new();
            if items.is_empty() {
                bytes.extend_from_slice(&0i32.to_be_bytes());
                bytes.extend_from_slice(&0i32.to_be_bytes());
                bytes.extend_from_slice(&25u32.to_be_bytes());
            } else {
                bytes.extend_from_slice(&1i32.to_be_bytes());
                bytes.extend_from_slice(&0i32.to_be_bytes());
                bytes.extend_from_slice(&25u32.to_be_bytes());
                let count = i32::try_from(items.len()).unwrap_or(i32::MAX);
                bytes.extend_from_slice(&count.to_be_bytes());
                bytes.extend_from_slice(&1i32.to_be_bytes());
                for item in items {
                    let length = i32::try_from(item.len()).unwrap_or(i32::MAX);
                    bytes.extend_from_slice(&length.to_be_bytes());
                    bytes.extend_from_slice(item.as_bytes());
                }
            }
            (1, Some(bytes))
        }
        (Arg::Text(text), _) => (0, Some(text.as_bytes().to_vec())),
        (Arg::Int(number), _) => (0, Some(number.to_string().into_bytes())),
        (Arg::TextArray(items), _) => {
            let quoted: Vec<String> = items
                .iter()
                .map(|item| format!("\"{}\"", item.replace('\\', "\\\\").replace('"', "\\\"")))
                .collect();
            (0, Some(format!("{{{}}}", quoted.join(",")).into_bytes()))
        }
    })
}

/// 受け取った行を、列の読み方で Python の値にする（読めなければ asyncpg と同じ例外）。
fn decode_rows(rows: Vec<wire::RawRow>, kinds: &[Kind]) -> Result<Vec<Vec<PyValue>>, DbError> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut values = Vec::with_capacity(row.len());
        for (index, data) in row.iter().enumerate() {
            let kind = kinds.get(index).copied().unwrap_or(Kind::Fallback);
            let value = types::decode(kind, data.as_deref())
                .map_err(|e| DbError::Crash(Crash::new(e.kind, e.message)))?;
            values.push(value);
        }
        out.push(values);
    }
    Ok(out)
}

impl PgConnection {
    /// つないだものから作る。
    pub fn new(wire: wire::Connection) -> Self {
        Self {
            wire,
            statements: Vec::new(),
            counter: 0,
            readonly: false,
        }
    }

    /// asyncpg と同じ形の名前（`__asyncpg_stmt_1__`・`__asyncpg_portal_2__`。番号は接続ごと）。
    fn next_name(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("__asyncpg_{prefix}_{:x}__", self.counter)
    }

    /// 表に無い型の名前（asyncpg の型の調べ方と同じく、同じ接続で `pg_type` を引く。`typelem` が 0 でなければ
    /// 「中の型[]」の形にする。[`types::display_name`]）。
    async fn type_name(&mut self, oid: u32, timeout: f64) -> Result<String, DbError> {
        let query =
            "SELECT typname::text, typelem <> 0 FROM pg_catalog.pg_type WHERE oid = $1::text::oid";
        let args = [Arg::Text(oid.to_string())];
        let rows = self.query(query, &args, timeout).await?;
        let Some(row) = rows.first() else {
            return Ok(oid.to_string());
        };
        let has_element = matches!(row.get(1), Some((_, PyValue::Bool(true))));
        Ok(match row.first() {
            Some((_, PyValue::Str(name))) => types::display_name(oid, name, has_element),
            _ => oid.to_string(),
        })
    }

    /// `conn.fetch(query, *args)`（準備して、名前の無い入口で全部の行）。
    async fn query(
        &mut self,
        query: &str,
        args: &[Arg],
        timeout: f64,
    ) -> Result<Vec<Record>, DbError> {
        let name = self.next_name("stmt");
        let limit = seconds(timeout);
        let described = self
            .wire
            .prepare(&name, query, limit)
            .await
            .map_err(db_error)?;
        if described.params.len() != args.len() {
            return Err(argument_mismatch(described.params.len(), args.len()));
        }
        let mut params = Vec::with_capacity(args.len());
        for (arg, oid) in args.iter().zip(&described.params) {
            params.push(encode(arg, *oid)?);
        }
        let kinds: Vec<Kind> = described
            .fields
            .iter()
            .map(|field| types::kind_of(field.type_oid))
            .collect();
        let formats: Vec<i16> = kinds.iter().map(|kind| kind.format().code()).collect();
        let outcome = self
            .wire
            .bind_execute(&name, &params, &formats, limit)
            .await
            .map_err(db_error)?;
        let rows = decode_rows(outcome.rows, &kinds)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                described
                    .fields
                    .iter()
                    .map(|field| field.name.clone())
                    .zip(row)
                    .collect()
            })
            .collect())
    }

    async fn simple(&mut self, sql: &str, timeout: Option<Duration>) -> Result<String, DbError> {
        self.wire.simple_query(sql, timeout).await.map_err(db_error)
    }

    async fn prepare_statement(&mut self, sql: &str, timeout: f64) -> Result<Prepared, DbError> {
        let name = self.next_name("stmt");
        let described = self
            .wire
            .prepare(&name, sql, seconds(timeout))
            .await
            .map_err(db_error)?;
        let mut columns = Vec::with_capacity(described.fields.len());
        let mut kinds = Vec::with_capacity(described.fields.len());
        for field in &described.fields {
            let (type_name, kind) = match types::lookup(field.type_oid) {
                Some((name, kind)) => {
                    let has_element = matches!(kind, Kind::Array(_));
                    (types::display_name(field.type_oid, name, has_element), kind)
                }
                None => (
                    self.type_name(field.type_oid, timeout).await?,
                    Kind::Fallback,
                ),
            };
            columns.push(Column {
                name: field.name.clone(),
                type_name,
            });
            kinds.push(kind);
        }
        let formats = kinds.iter().map(|kind| kind.format().code()).collect();
        let id = self.statements.len();
        self.statements.push(Statement {
            name,
            kinds,
            formats,
            params: described.params,
            portal: None,
        });
        Ok(Prepared {
            id,
            columns,
            status: None,
        })
    }

    fn statement(&self, prepared: &Prepared) -> Result<Statement, DbError> {
        self.statements.get(prepared.id).cloned().ok_or_else(|| {
            DbError::Crash(Crash::new(
                "InterfaceError",
                "the prepared statement is closed",
            ))
        })
    }

    async fn open_cursor(&mut self, prepared: &Prepared, timeout: f64) -> Result<(), DbError> {
        let statement = self.statement(prepared)?;
        if !statement.params.is_empty() {
            return Err(argument_mismatch(statement.params.len(), 0));
        }
        let portal = self.next_name("portal");
        let limit = seconds(timeout);
        self.wire
            .bind(&portal, &statement.name, &[], &statement.formats, limit)
            .await
            .map_err(db_error)?;
        if let Some(entry) = self.statements.get_mut(prepared.id) {
            entry.portal = Some(portal);
        }
        Ok(())
    }

    async fn fetch_from_cursor(
        &mut self,
        prepared: &Prepared,
        n: i64,
        timeout: f64,
    ) -> Result<Vec<Vec<PyValue>>, DbError> {
        let statement = self.statement(prepared)?;
        let Some(portal) = statement.portal else {
            let message = "cursor does not have an open portal";
            return Err(DbError::Crash(Crash::new("InterfaceError", message)));
        };
        let rows = i32::try_from(n).unwrap_or(i32::MAX);
        let outcome = self
            .wire
            .execute(&portal, rows, seconds(timeout))
            .await
            .map_err(db_error)?;
        decode_rows(outcome.rows, &statement.kinds)
    }

    async fn fetch_statement(
        &mut self,
        prepared: &Prepared,
        timeout: f64,
    ) -> Result<Option<String>, DbError> {
        let statement = self.statement(prepared)?;
        if !statement.params.is_empty() {
            return Err(argument_mismatch(statement.params.len(), 0));
        }
        let outcome = self
            .wire
            .bind_execute(&statement.name, &[], &statement.formats, seconds(timeout))
            .await
            .map_err(db_error)?;
        decode_rows(outcome.rows, &statement.kinds)?;
        Ok(Some(outcome.status.unwrap_or_default()))
    }
}

impl Connection for PgConnection {
    fn server_pid(&self) -> i64 {
        i64::from(self.wire.pid())
    }

    fn transaction(&mut self, readonly: bool) {
        self.readonly = readonly;
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move {
            let sql = if self.readonly {
                "BEGIN READ ONLY;"
            } else {
                "BEGIN;"
            };
            self.simple(sql, None).await.map(|_| ())
        })
    }

    fn commit(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move { self.simple("COMMIT;", None).await.map(|_| ()) })
    }

    fn rollback(&mut self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move { self.simple("ROLLBACK;", None).await.map(|_| ()) })
    }

    fn prepare<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Prepared, DbError>> {
        Box::pin(self.prepare_statement(sql, timeout))
    }

    fn cursor<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<(), DbError>> {
        Box::pin(self.open_cursor(statement, timeout))
    }

    fn fetch_rows<'a>(
        &'a mut self,
        statement: &'a Prepared,
        n: i64,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Vec<PyValue>>, DbError>> {
        Box::pin(self.fetch_from_cursor(statement, n, timeout))
    }

    fn statement_fetch<'a>(
        &'a mut self,
        statement: &'a Prepared,
        timeout: f64,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
        Box::pin(self.fetch_statement(statement, timeout))
    }

    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        timeout: f64,
    ) -> BoxFuture<'a, Result<String, DbError>> {
        Box::pin(self.simple(sql, seconds(timeout)))
    }

    fn fetch<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<Vec<Record>, DbError>> {
        Box::pin(self.query(query, args, timeout))
    }

    fn fetchval<'a>(
        &'a mut self,
        query: &'a str,
        args: &'a [Arg],
        timeout: f64,
    ) -> BoxFuture<'a, Result<PyValue, DbError>> {
        Box::pin(async move {
            let rows = self.query(query, args, timeout).await?;
            let first = rows
                .into_iter()
                .next()
                .and_then(|row| row.into_iter().next());
            Ok(first.map_or(PyValue::None, |(_, value)| value))
        })
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(self.wire.close())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    /// 同じ host:port/user は 1 つにまとめ、利用者が違えば分けること（Python のテストの ServersTests）。
    #[test]
    fn servers_are_grouped_like_python() {
        let sources = vec![
            (
                "貴金属価格".to_string(),
                "postgresql+asyncpg://u:p@host:5432/metal".to_string(),
            ),
            (
                "ユーザー状態監査".to_string(),
                "postgresql+asyncpg://u:p@host:5432/userstate".to_string(),
            ),
        ];
        let grouped = servers(&sources).unwrap();
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].used_by, ["貴金属価格", "ユーザー状態監査"]);
        assert_eq!(grouped[0].id, "host:5432/u");
        assert_eq!(grouped[0].default_database, "metal");
        let sources = vec![
            (
                "A".to_string(),
                "postgresql+asyncpg://alice:p@HOST:5432/a".to_string(),
            ),
            (
                "B".to_string(),
                "postgresql+asyncpg://bob:p@host/".to_string(),
            ),
        ];
        let split = servers(&sources).unwrap();
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].host, "host");
        assert_eq!(split[1].port, 5432);
        assert_eq!(split[1].default_database, "postgres");
        let bad = vec![("C".to_string(), "postgresql://u:p@h:abc/d".to_string())];
        assert_eq!(servers(&bad).unwrap_err().kind, "ValueError");
    }

    /// 本番の compose の渡し方で、Python と同じ DSN になること（パスワードファイル・quote_plus）。
    #[test]
    fn sources_are_built_like_python() {
        let env = lookup(&[
            ("POSTGRES_USER", "metal user"),
            ("POSTGRES_PASSWORD", "p@ss/word"),
            ("POSTGRES_HOST", "postgres"),
            ("USER_STATE_POSTGRES_DB", "user_state_audit"),
        ]);
        let built = sources(&env);
        assert_eq!(
            built[0].1,
            "postgresql+asyncpg://metal+user:p%40ss%2Fword@postgres:5432/metal_prices"
        );
        assert_eq!(
            built[1].1,
            "postgresql+asyncpg://metal+user:p%40ss%2Fword@postgres:5432/user_state_audit"
        );
        let empty_host = lookup(&[("POSTGRES_HOST", "")]);
        assert!(metal_url(&empty_host).contains("@:5432/"));
    }

    /// asyncpg の DSN の読み方（利用者とパスワードは戻す。データベースは `_connect` が決めたもの）。
    #[test]
    fn connect_options_follow_asyncpg() {
        let options = connect_options(
            "postgresql+asyncpg://metal+user:p%40ss@[::1]:6543/x",
            "my db",
            Some(15_000),
        )
        .unwrap();
        assert_eq!(options.host, "::1");
        assert_eq!(options.port, 6543);
        assert_eq!(options.user, "metal+user");
        assert_eq!(options.password.as_deref(), Some("p@ss"));
        assert_eq!(options.database, "my db");
        assert_eq!(
            options.settings,
            [
                ("application_name".to_string(), "sycs-admin-sql".to_string()),
                ("statement_timeout".to_string(), "15000".to_string()),
            ]
        );
        let none = connect_options("postgresql://u:p@h/x", "x", None).unwrap();
        assert_eq!(none.settings.len(), 1);
        assert!(connect_options("mysql://u:p@h/x", "x", None).is_err());
    }
}
