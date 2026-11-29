//! Postgres と話す小さな口（フロントエンド・バックエンドの手順 3.0）。SQL エディタの 1 回の要求のためだけに開いて閉じる
//! （Python の `asyncpg.connect`。束〔プール〕は使わない）。
//!
//! sqlx を使わずに書いた理由（どれも、Python と同じ答えを出すのに要る）:
//!
//! - asyncpg は行を返す文を「名前つきの入口（portal）に Bind ＋ Sync → Execute(上限＋1 行) ＋ Sync」で流し、上限で
//!   止める。sqlx は行数の上限を Postgres に伝えられない（全部の行を送らせて読み捨てる）。大きな表で Python は一瞬で
//!   返すのに、Rust は打ち切り（statement_timeout）まで待つことになる
//! - asyncpg は型ごとにバイナリかテキストで受け取る（`aclitem` はバイナリで送れない。`SELECT * FROM pg_class` が
//!   sqlx では失敗する）。列ごとに形を選べるのは、Bind を自分で書くときだけ（[`super::types`]）
//! - 手元の時間切れで、asyncpg は Postgres に CancelRequest を送って文を止め、止まり終わるのを待ってから巻き戻す。
//!   sqlx は future を捨てるだけで、Postgres の側では文が走り続ける
//! - 送る順（Parse・Describe のあとは Sync ではなく Flush、など）が違うと、利用者が `COMMIT` を書いたあとの文の
//!   扱いや statement_timeout の測り方が変わる（asyncpg 0.32 の `coreproto.pyx` と同じ順にした）
//!
//! TLS は使わない（本番の Postgres は同じ docker のネットワークの中で、TLS を有効にしていない。asyncpg の既定の
//! `sslmode=prefer` も、Postgres が断れば平文になる）。認証は SCRAM-SHA-256・MD5・平文（asyncpg と同じ 3 つ）。

use std::net::SocketAddr;
use std::time::Duration;

use hmac::{Hmac, Mac};
use md5::{Digest as Md5Digest, Md5};
use sha2::{Digest as Sha2Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::python;

/// 手順の版（3.0）。
const PROTOCOL_VERSION: i32 = 196_608;
/// CancelRequest の印。
const CANCEL_REQUEST_CODE: i32 = 80_877_102;
/// 止める依頼のつなぎ方の上限（Postgres が受け取って閉じるまで）。
const CANCEL_TIMEOUT: Duration = Duration::from_secs(8);

/// つなぐ先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// ホスト（名前か IP）。
    pub host: String,
    /// ポート。
    pub port: u16,
    /// 利用者。
    pub user: String,
    /// パスワード。
    pub password: Option<String>,
    /// データベース。
    pub database: String,
    /// 起動のときに送る設定（`application_name`・`statement_timeout`。asyncpg の `server_settings`）。
    pub settings: Vec<(String, String)>,
}

/// Postgres が返したエラー（ErrorResponse の項目）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerError {
    /// 項目（種類の 1 文字と値）。
    pub fields: Vec<(u8, String)>,
}

impl ServerError {
    /// その種類の項目。
    pub fn field(&self, code: u8) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| *key == code)
            .map(|(_, value)| value.as_str())
    }

    /// asyncpg の `PostgresError.__str__`（文 ＋ `\nDETAIL:  …` ＋ `\nHINT:  …`）。
    pub fn python_str(&self) -> String {
        let mut text = self.field(b'M').unwrap_or_default().to_string();
        if let Some(detail) = self.field(b'D').filter(|d| !d.is_empty()) {
            text.push_str(&format!("\nDETAIL:  {detail}"));
        }
        if let Some(hint) = self.field(b'H').filter(|h| !h.is_empty()) {
            text.push_str(&format!("\nHINT:  {hint}"));
        }
        text
    }
}

/// つないだあとの失敗。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    /// Postgres がエラーを返した。
    Server(ServerError),
    /// 手元の時間切れ（Postgres には止める依頼を送ってある）。
    Timeout,
    /// 読み書きの失敗（接続が切れたなど）。
    Io(String),
    /// 思っていない返事。
    Protocol(String),
}

/// つなぐときの失敗。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// Postgres がエラーを返した（認証の失敗・無いデータベースなど）。
    Server(ServerError),
    /// つなげなかった（Python の `OSError` の文の形）。
    Os(String),
    /// 時間切れ。
    Timeout,
    /// ほかの失敗（Python では拾われない例外の型の名前と文）。
    Other(&'static str, String),
}

/// 列の説明（RowDescription の 1 つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// 列の名前。
    pub name: String,
    /// 型の OID。
    pub type_oid: u32,
}

/// Describe の答え。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Described {
    /// 引数の型の OID。
    pub params: Vec<u32>,
    /// 列（行を返さない文なら空）。
    pub fields: Vec<Field>,
}

/// 1 行（列ごとのバイト。NULL は `None`）。
pub type RawRow = Vec<Option<Vec<u8>>>;

/// Execute の答え。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// 行。
    pub rows: Vec<RawRow>,
    /// CommandComplete の文（無ければ `None`）。
    pub status: Option<String>,
}

/// Bind に渡す引数（形の番号と値）。
pub type BoundParam = (i16, Option<Vec<u8>>);

/// 待つ返事の種類。
#[derive(Clone, Copy, Debug)]
enum Expect {
    /// Query の返事。
    Simple,
    /// Parse ＋ Describe ＋ Flush の返事。
    Prepare,
    /// Bind・Execute ＋ Sync の返事。
    Outcome,
}

/// 読んだ返事。
#[derive(Debug)]
enum Reply {
    Status(String),
    Described(Described),
    Outcome(Outcome),
}

fn unexpected_reply() -> WireError {
    WireError::Protocol("思っていない返事".to_string())
}

/// 1 本の接続。
pub struct Connection {
    stream: TcpStream,
    buffer: Vec<u8>,
    addr: SocketAddr,
    pid: i32,
    secret: i32,
    /// 拡張の手順で、まだ Sync を送っていない（Parse・Describe・Flush のあと）。
    sync_pending: bool,
    /// 時間切れのあと、ReadyForQuery まで読み捨てる。
    drain: bool,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("addr", &self.addr)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// 送るメッセージ（種類の 1 文字・長さ・中身）。
fn message(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(tag);
    let length = i32::try_from(body.len() + 4).unwrap_or(i32::MAX);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// C の文字列（後ろに 0）。
fn cstring(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
    out.push(0);
}

/// 受け取ったメッセージを前から読む。
struct Body<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Body<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.at.checked_add(n).filter(|end| *end <= self.data.len());
        let Some(end) = end else {
            return Err(WireError::Protocol("短いメッセージ".to_string()));
        };
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn i16(&mut self) -> Result<i16, WireError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, WireError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn cstring(&mut self) -> Result<String, WireError> {
        let rest = &self.data[self.at..];
        let Some(end) = rest.iter().position(|b| *b == 0) else {
            return Err(WireError::Protocol("終わりの無い文字".to_string()));
        };
        let text = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.at += end + 1;
        Ok(text)
    }

    fn rest(&self) -> &'a [u8] {
        &self.data[self.at..]
    }
}

/// ErrorResponse の中身。
fn server_error(body: &[u8]) -> ServerError {
    let mut fields = Vec::new();
    let mut reader = Body::new(body);
    while let Ok(code) = reader.take(1) {
        if code[0] == 0 {
            break;
        }
        match reader.cstring() {
            Ok(value) => fields.push((code[0], value)),
            Err(_) => break,
        }
    }
    ServerError { fields }
}

/// RowDescription の中身。
fn row_description(body: &[u8]) -> Result<Vec<Field>, WireError> {
    let mut reader = Body::new(body);
    let count = reader.i16()?;
    let mut fields = Vec::new();
    for _ in 0..count.max(0) {
        let name = reader.cstring()?;
        let _table = reader.i32()?;
        let _column = reader.i16()?;
        let type_oid = u32::from_be_bytes(reader.i32()?.to_be_bytes());
        let _size = reader.i16()?;
        let _modifier = reader.i32()?;
        let _format = reader.i16()?;
        fields.push(Field { name, type_oid });
    }
    Ok(fields)
}

/// ParameterDescription の中身。
fn parameter_description(body: &[u8]) -> Result<Vec<u32>, WireError> {
    let mut reader = Body::new(body);
    let count = reader.i16()?;
    let mut oids = Vec::new();
    for _ in 0..count.max(0) {
        oids.push(u32::from_be_bytes(reader.i32()?.to_be_bytes()));
    }
    Ok(oids)
}

/// DataRow の中身。
fn data_row(body: &[u8]) -> Result<RawRow, WireError> {
    let mut reader = Body::new(body);
    let count = reader.i16()?;
    let mut row = Vec::new();
    for _ in 0..count.max(0) {
        let length = reader.i32()?;
        if length < 0 {
            row.push(None);
        } else {
            let size = usize::try_from(length).unwrap_or(0);
            row.push(Some(reader.take(size)?.to_vec()));
        }
    }
    Ok(row)
}

/// Python の asyncio が書くつなげなかったときの文（`[Errno 111] Connect call failed ('127.0.0.1', 5432)`）。
fn connect_call_failed(error: &std::io::Error, addr: SocketAddr) -> String {
    let Some(code) = error.raw_os_error() else {
        return error.to_string();
    };
    let address = match addr {
        SocketAddr::V4(v4) => format!("('{}', {})", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!(
            "('{}', {}, {}, {})",
            v6.ip(),
            v6.port(),
            v6.flowinfo(),
            v6.scope_id()
        ),
    };
    format!("[Errno {code}] Connect call failed {address}")
}

/// asyncio の `create_connection` の失敗のまとめ方（1 つならそれ、全部同じ文ならそれ、違えば並べる）。
fn combined(errors: &[String]) -> String {
    match errors {
        [] => "getaddrinfo() returned empty list".to_string(),
        [only] => only.clone(),
        [first, rest @ ..] if rest.iter().all(|other| other == first) => first.clone(),
        many => format!("Multiple exceptions: {}", many.join(", ")),
    }
}

type HmacSha256 = Hmac<Sha256>;

/// HMAC-SHA-256。
fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
        // HMAC はどの長さの鍵でも作れる。
        return Vec::new();
    };
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// SCRAM の `Hi`（PBKDF2-HMAC-SHA-256 の 1 ブロック）。
fn salted_password(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut first = salt.to_vec();
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first);
    let mut result = u.clone();
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (out, byte) in result.iter_mut().zip(&u) {
            *out ^= byte;
        }
    }
    result
}

/// SCRAM-SHA-256 の途中の状態。
struct Scram {
    client_first_bare: String,
    nonce: String,
    password: Vec<u8>,
    server_signature: Vec<u8>,
}

impl Scram {
    fn new(password: &str) -> Result<Self, ConnectError> {
        let mut raw = [0u8; 18];
        if let Err(e) = getrandom::fill(&mut raw) {
            return Err(ConnectError::Other(
                "OSError",
                format!("乱数を取れません: {e}"),
            ));
        }
        let nonce = python::b64encode(&raw, false, true);
        Ok(Self {
            client_first_bare: format!("n=,r={nonce}"),
            nonce,
            password: password.as_bytes().to_vec(),
            server_signature: Vec::new(),
        })
    }

    /// SASLInitialResponse の中身。
    fn initial(&self) -> Vec<u8> {
        let first = format!("n,,{}", self.client_first_bare);
        let mut body = Vec::new();
        cstring(&mut body, "SCRAM-SHA-256");
        let length = i32::try_from(first.len()).unwrap_or(i32::MAX);
        body.extend_from_slice(&length.to_be_bytes());
        body.extend_from_slice(first.as_bytes());
        body
    }

    /// server-first-message から client-final-message を作る。
    fn respond(&mut self, server_first: &str) -> Result<Vec<u8>, ConnectError> {
        let bad = || ConnectError::Other("InterfaceError", "SCRAM の返事が読めません".to_string());
        let mut server_nonce = None;
        let mut salt = None;
        let mut iterations = None;
        for part in server_first.split(',') {
            if let Some(value) = part.strip_prefix("r=") {
                server_nonce = Some(value.to_string());
            } else if let Some(value) = part.strip_prefix("s=") {
                salt = python::b64decode(value.as_bytes(), false);
            } else if let Some(value) = part.strip_prefix("i=") {
                iterations = value.parse::<u32>().ok();
            }
        }
        let (Some(server_nonce), Some(salt), Some(iterations)) = (server_nonce, salt, iterations)
        else {
            return Err(bad());
        };
        if !server_nonce.starts_with(&self.nonce) || iterations == 0 {
            return Err(bad());
        }
        let salted = salted_password(&self.password, &salt, iterations);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = Sha256::digest(&client_key).to_vec();
        let without_proof = format!("c=biws,r={server_nonce}");
        let auth_message = format!("{},{server_first},{without_proof}", self.client_first_bare);
        let signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let proof: Vec<u8> = client_key
            .iter()
            .zip(&signature)
            .map(|(key, sign)| key ^ sign)
            .collect();
        let server_key = hmac_sha256(&salted, b"Server Key");
        self.server_signature = hmac_sha256(&server_key, auth_message.as_bytes());
        let proof = python::b64encode(&proof, false, true);
        Ok(format!("{without_proof},p={proof}").into_bytes())
    }

    /// server-final-message を確かめる。
    fn verify(&self, server_final: &str) -> Result<(), ConnectError> {
        let expected = python::b64encode(&self.server_signature, false, true);
        match server_final
            .split(',')
            .find_map(|part| part.strip_prefix("v="))
        {
            Some(value) if value == expected => Ok(()),
            _ => Err(ConnectError::Other(
                "InterfaceError",
                "SCRAM のサーバーの署名が合いません".to_string(),
            )),
        }
    }
}

/// MD5 の認証の答え（`md5` ＋ md5(md5(パスワード ＋ 利用者) の 16 進 ＋ 塩) の 16 進）。
fn md5_password(user: &str, password: &str, salt: &[u8]) -> String {
    let mut first = password.as_bytes().to_vec();
    first.extend_from_slice(user.as_bytes());
    let inner = crate::secret::hex_lower(Md5::digest(&first).as_ref());
    let mut second = inner.into_bytes();
    second.extend_from_slice(salt);
    format!(
        "md5{}",
        crate::secret::hex_lower(Md5::digest(&second).as_ref())
    )
}

/// 読み書きの失敗を文にする。
fn io_error(error: &std::io::Error) -> WireError {
    WireError::Io(error.to_string())
}

/// つなぐ（TCP・起動・認証。`ReadyForQuery` まで）。全体の時間の上限は呼ぶ側が決める。
pub async fn connect(options: &Options) -> Result<Connection, ConnectError> {
    let resolved = tokio::net::lookup_host((options.host.as_str(), options.port))
        .await
        .map_err(|e| ConnectError::Os(e.to_string()))?;
    let mut errors = Vec::new();
    let mut found = None;
    for addr in resolved {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                found = Some((stream, addr));
                break;
            }
            Err(e) => errors.push(connect_call_failed(&e, addr)),
        }
    }
    let Some((stream, addr)) = found else {
        return Err(ConnectError::Os(combined(&errors)));
    };
    let _ = stream.set_nodelay(true);
    let mut connection = Connection {
        stream,
        buffer: Vec::new(),
        addr,
        pid: 0,
        secret: 0,
        sync_pending: false,
        drain: false,
    };
    connection.startup(options).await?;
    Ok(connection)
}

impl Connection {
    /// 接続先の backend の pid（`get_server_pid()`）。
    pub fn pid(&self) -> i32 {
        self.pid
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), WireError> {
        self.stream.write_all(bytes).await.map_err(|e| io_error(&e))
    }

    /// 1 つのメッセージを読む（途中で捨てられても、読んだバイトは手元に残る）。
    async fn read_message(&mut self) -> Result<(u8, Vec<u8>), WireError> {
        loop {
            if self.buffer.len() >= 5 {
                let length = [
                    self.buffer[1],
                    self.buffer[2],
                    self.buffer[3],
                    self.buffer[4],
                ];
                let length = usize::try_from(u32::from_be_bytes(length)).unwrap_or(usize::MAX);
                if length < 4 {
                    return Err(WireError::Protocol("長さの壊れたメッセージ".to_string()));
                }
                let total = length.saturating_add(1);
                if self.buffer.len() >= total {
                    let rest = self.buffer.split_off(total);
                    let mut head = std::mem::replace(&mut self.buffer, rest);
                    let body = head.split_off(5);
                    return Ok((head[0], body));
                }
            }
            let mut chunk = vec![0u8; 64 * 1024];
            let read = self
                .stream
                .read(&mut chunk)
                .await
                .map_err(|e| io_error(&e))?;
            if read == 0 {
                return Err(WireError::Io(
                    "server closed the connection unexpectedly".to_string(),
                ));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    async fn startup(&mut self, options: &Options) -> Result<(), ConnectError> {
        let mut body = Vec::new();
        body.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        let mut pairs = vec![
            ("user".to_string(), options.user.clone()),
            ("database".to_string(), options.database.clone()),
            ("client_encoding".to_string(), "UTF8".to_string()),
        ];
        pairs.extend(options.settings.iter().cloned());
        for (key, value) in &pairs {
            cstring(&mut body, key);
            cstring(&mut body, value);
        }
        body.push(0);
        let mut packet = Vec::new();
        let length = i32::try_from(body.len() + 4).unwrap_or(i32::MAX);
        packet.extend_from_slice(&length.to_be_bytes());
        packet.extend_from_slice(&body);
        let lost = |e: WireError| match e {
            WireError::Server(error) => ConnectError::Server(error),
            WireError::Io(text) | WireError::Protocol(text) => ConnectError::Os(text),
            WireError::Timeout => ConnectError::Timeout,
        };
        self.write(&packet).await.map_err(lost)?;
        let mut scram: Option<Scram> = None;
        loop {
            let (tag, body) = self.read_message().await.map_err(lost)?;
            match tag {
                b'R' => self.authenticate(options, &body, &mut scram).await?,
                b'K' => {
                    let mut reader = Body::new(&body);
                    self.pid = reader.i32().map_err(lost)?;
                    self.secret = reader.i32().map_err(lost)?;
                }
                b'E' => return Err(ConnectError::Server(server_error(&body))),
                b'Z' => return Ok(()),
                _ => {}
            }
        }
    }

    async fn authenticate(
        &mut self,
        options: &Options,
        body: &[u8],
        scram: &mut Option<Scram>,
    ) -> Result<(), ConnectError> {
        let lost = |e: WireError| ConnectError::Os(format!("{e:?}"));
        let mut reader = Body::new(body);
        let code = reader.i32().map_err(lost)?;
        let password = || {
            options.password.clone().ok_or_else(|| {
                ConnectError::Other("InterfaceError", "password is required".to_string())
            })
        };
        match code {
            0 => Ok(()),
            3 => {
                let mut out = Vec::new();
                cstring(&mut out, &password()?);
                self.write(&message(b'p', &out)).await.map_err(lost)
            }
            5 => {
                let salt = reader.take(4).map_err(lost)?.to_vec();
                let mut out = Vec::new();
                cstring(&mut out, &md5_password(&options.user, &password()?, &salt));
                self.write(&message(b'p', &out)).await.map_err(lost)
            }
            10 => {
                let mut mechanisms = Vec::new();
                while let Ok(name) = reader.cstring() {
                    if name.is_empty() {
                        break;
                    }
                    mechanisms.push(name);
                }
                if !mechanisms.iter().any(|name| name == "SCRAM-SHA-256") {
                    let message = format!("unsupported SASL mechanisms: {mechanisms:?}");
                    return Err(ConnectError::Other("InterfaceError", message));
                }
                let state = Scram::new(&password()?)?;
                let initial = state.initial();
                *scram = Some(state);
                self.write(&message(b'p', &initial)).await.map_err(lost)
            }
            11 => {
                let Some(state) = scram.as_mut() else {
                    return Err(ConnectError::Other(
                        "InterfaceError",
                        "SASL の順が違います".to_string(),
                    ));
                };
                let server_first = String::from_utf8_lossy(reader.rest()).into_owned();
                let reply = state.respond(&server_first)?;
                self.write(&message(b'p', &reply)).await.map_err(lost)
            }
            12 => {
                let Some(state) = scram.as_ref() else {
                    return Err(ConnectError::Other(
                        "InterfaceError",
                        "SASL の順が違います".to_string(),
                    ));
                };
                state.verify(&String::from_utf8_lossy(reader.rest()))
            }
            other => Err(ConnectError::Other(
                "InterfaceError",
                format!("unsupported authentication method requested by the server: {other}"),
            )),
        }
    }

    /// Postgres に、いま走っている文を止めてもらう（別の接続から CancelRequest。受け取って閉じるまで待つ）。
    pub async fn cancel(&self) {
        let request = async {
            let mut stream = TcpStream::connect(self.addr).await.ok()?;
            let mut packet = Vec::new();
            packet.extend_from_slice(&16i32.to_be_bytes());
            packet.extend_from_slice(&CANCEL_REQUEST_CODE.to_be_bytes());
            packet.extend_from_slice(&self.pid.to_be_bytes());
            packet.extend_from_slice(&self.secret.to_be_bytes());
            stream.write_all(&packet).await.ok()?;
            let mut sink = [0u8; 16];
            let _ = stream.read(&mut sink).await;
            Some(())
        };
        let _ = tokio::time::timeout(CANCEL_TIMEOUT, request).await;
    }

    /// 時間切れのあと（asyncpg の `_request_cancel`）: 止める依頼を送り、Sync がまだなら送って、次の操作の前に
    /// ReadyForQuery まで読み捨てる。
    async fn after_timeout(&mut self) {
        self.cancel().await;
        if self.sync_pending {
            self.sync_pending = false;
            let _ = self.write(&message(b'S', &[])).await;
        }
        self.drain = true;
    }

    /// 前の時間切れの残りを読み捨てる。`close_sequence` なら、Sync を送っていない拡張の手順も閉じる。
    async fn settle(&mut self, close_sequence: bool) -> Result<(), WireError> {
        if close_sequence && self.sync_pending {
            self.sync_pending = false;
            self.write(&message(b'S', &[])).await?;
            self.drain = true;
        }
        if self.drain {
            loop {
                let (tag, _) = self.read_message().await?;
                if tag == b'Z' {
                    break;
                }
            }
            self.drain = false;
        }
        Ok(())
    }

    /// 待つ返事を読む（[`Expect`] ごと）。
    async fn read_reply(&mut self, expect: Expect) -> Result<Reply, WireError> {
        match expect {
            Expect::Simple => self.read_simple().await.map(Reply::Status),
            Expect::Prepare => self.read_prepare().await.map(Reply::Described),
            Expect::Outcome => self.read_outcome().await.map(Reply::Outcome),
        }
    }

    /// 時間の上限つきで返事を読む（上限なしなら `None`）。時間切れなら止める依頼を送る。
    async fn bounded(
        &mut self,
        timeout: Option<Duration>,
        expect: Expect,
    ) -> Result<Reply, WireError> {
        let Some(limit) = timeout else {
            return self.read_reply(expect).await;
        };
        let outcome = tokio::time::timeout(limit, self.read_reply(expect)).await;
        match outcome {
            Ok(result) => result,
            Err(_) => {
                self.after_timeout().await;
                Err(WireError::Timeout)
            }
        }
    }

    /// Query の返事（最後の CommandComplete の文。無ければ空）。
    async fn read_simple(&mut self) -> Result<String, WireError> {
        let mut status = String::new();
        let mut error = None;
        loop {
            let (tag, body) = self.read_message().await?;
            match tag {
                b'C' => status = Body::new(&body).cstring()?,
                b'E' => {
                    error.get_or_insert(server_error(&body));
                }
                b'G' => self.refuse_copy_in().await?,
                b'Z' => break,
                _ => {}
            }
        }
        match error {
            Some(error) => Err(WireError::Server(error)),
            None => Ok(status),
        }
    }

    /// Parse ＋ Describe ＋ Flush の返事。エラーなら Sync を送り、ReadyForQuery まで読む。
    async fn read_prepare(&mut self) -> Result<Described, WireError> {
        let mut described = Described::default();
        loop {
            let (tag, body) = self.read_message().await?;
            match tag {
                b't' => described.params = parameter_description(&body)?,
                b'T' => {
                    described.fields = row_description(&body)?;
                    return Ok(described);
                }
                b'n' => return Ok(described),
                b'E' => {
                    let error = server_error(&body);
                    self.sync_pending = false;
                    self.write(&message(b'S', &[])).await?;
                    loop {
                        let (tag, _) = self.read_message().await?;
                        if tag == b'Z' {
                            break;
                        }
                    }
                    return Err(WireError::Server(error));
                }
                _ => {}
            }
        }
    }

    /// COPY FROM STDIN は送るものが無いので断る（Postgres がエラーを返す）。
    async fn refuse_copy_in(&mut self) -> Result<(), WireError> {
        let mut out = Vec::new();
        cstring(&mut out, "COPY FROM STDIN is not supported");
        self.write(&message(b'f', &out)).await
    }

    /// 簡単な問い合わせ（Query。asyncpg の `execute(query)` と、トランザクションの BEGIN・COMMIT・ROLLBACK）。
    /// 最後の CommandComplete の文を返す（無ければ空）。
    pub async fn simple_query(
        &mut self,
        sql: &str,
        timeout: Option<Duration>,
    ) -> Result<String, WireError> {
        self.settle(true).await?;
        let mut body = Vec::new();
        cstring(&mut body, sql);
        self.write(&message(b'Q', &body)).await?;
        match self.bounded(timeout, Expect::Simple).await? {
            Reply::Status(status) => Ok(status),
            _ => Err(unexpected_reply()),
        }
    }

    /// Parse ＋ Describe ＋ Flush（asyncpg の `_prepare_and_describe`）。失敗なら Sync を送って ReadyForQuery まで読む。
    pub async fn prepare(
        &mut self,
        name: &str,
        sql: &str,
        timeout: Option<Duration>,
    ) -> Result<Described, WireError> {
        self.settle(false).await?;
        let mut parse = Vec::new();
        cstring(&mut parse, name);
        cstring(&mut parse, sql);
        parse.extend_from_slice(&0i16.to_be_bytes());
        let mut describe = vec![b'S'];
        cstring(&mut describe, name);
        let mut packet = message(b'P', &parse);
        packet.extend(message(b'D', &describe));
        packet.extend(message(b'H', &[]));
        self.write(&packet).await?;
        self.sync_pending = true;
        match self.bounded(timeout, Expect::Prepare).await? {
            Reply::Described(described) => Ok(described),
            _ => Err(unexpected_reply()),
        }
    }

    /// Bind のメッセージ。
    fn bind_message(
        portal: &str,
        statement: &str,
        params: &[BoundParam],
        results: &[i16],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        cstring(&mut body, portal);
        cstring(&mut body, statement);
        let count = i16::try_from(params.len()).unwrap_or(i16::MAX);
        body.extend_from_slice(&count.to_be_bytes());
        for (format, _) in params {
            body.extend_from_slice(&format.to_be_bytes());
        }
        body.extend_from_slice(&count.to_be_bytes());
        for (_, value) in params {
            match value {
                Some(bytes) => {
                    let length = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
                    body.extend_from_slice(&length.to_be_bytes());
                    body.extend_from_slice(bytes);
                }
                None => body.extend_from_slice(&(-1i32).to_be_bytes()),
            }
        }
        let count = i16::try_from(results.len()).unwrap_or(i16::MAX);
        body.extend_from_slice(&count.to_be_bytes());
        for format in results {
            body.extend_from_slice(&format.to_be_bytes());
        }
        message(b'B', &body)
    }

    /// Execute のメッセージ。
    fn execute_message(portal: &str, max_rows: i32) -> Vec<u8> {
        let mut body = Vec::new();
        cstring(&mut body, portal);
        body.extend_from_slice(&max_rows.to_be_bytes());
        message(b'E', &body)
    }

    /// Execute の返事を ReadyForQuery まで読む（行・終わりの文・エラー）。
    async fn read_outcome(&mut self) -> Result<Outcome, WireError> {
        let mut outcome = Outcome::default();
        let mut error = None;
        loop {
            let (tag, body) = self.read_message().await?;
            match tag {
                b'D' => {
                    if error.is_none() {
                        outcome.rows.push(data_row(&body)?);
                    }
                }
                b'C' => outcome.status = Some(Body::new(&body).cstring()?),
                b'I' => outcome.status = Some(String::new()),
                b'E' => {
                    error.get_or_insert(server_error(&body));
                }
                b'G' => self.refuse_copy_in().await?,
                b'Z' => break,
                _ => {}
            }
        }
        match error {
            Some(error) => Err(WireError::Server(error)),
            None => Ok(outcome),
        }
    }

    /// Execute の返事（[`Self::bounded`] の答えから取り出す）。
    async fn bounded_outcome(&mut self, timeout: Option<Duration>) -> Result<Outcome, WireError> {
        match self.bounded(timeout, Expect::Outcome).await? {
            Reply::Outcome(outcome) => Ok(outcome),
            _ => Err(unexpected_reply()),
        }
    }

    /// 名前つきの入口へ Bind ＋ Sync（asyncpg の `Cursor._bind`）。
    pub async fn bind(
        &mut self,
        portal: &str,
        statement: &str,
        params: &[BoundParam],
        results: &[i16],
        timeout: Option<Duration>,
    ) -> Result<(), WireError> {
        self.settle(false).await?;
        let mut packet = Self::bind_message(portal, statement, params, results);
        packet.extend(message(b'S', &[]));
        self.write(&packet).await?;
        self.sync_pending = false;
        self.bounded_outcome(timeout).await.map(|_| ())
    }

    /// 入口から `max_rows` 行まで Execute ＋ Sync（asyncpg の `Cursor._exec`）。
    pub async fn execute(
        &mut self,
        portal: &str,
        max_rows: i32,
        timeout: Option<Duration>,
    ) -> Result<Outcome, WireError> {
        self.settle(true).await?;
        let mut packet = Self::execute_message(portal, max_rows);
        packet.extend(message(b'S', &[]));
        self.write(&packet).await?;
        self.bounded_outcome(timeout).await
    }

    /// 名前の無い入口へ Bind ＋ Execute(全部) ＋ Sync（asyncpg の `bind_execute`。`statement.fetch()`・
    /// `conn.fetch()`）。
    pub async fn bind_execute(
        &mut self,
        statement: &str,
        params: &[BoundParam],
        results: &[i16],
        timeout: Option<Duration>,
    ) -> Result<Outcome, WireError> {
        self.settle(false).await?;
        let mut packet = Self::bind_message("", statement, params, results);
        packet.extend(Self::execute_message("", 0));
        packet.extend(message(b'S', &[]));
        self.write(&packet).await?;
        self.sync_pending = false;
        self.bounded_outcome(timeout).await
    }

    /// 閉じる（Terminate を送って切る。失敗は気にしない）。
    pub async fn close(&mut self) {
        let _ = self.stream.write_all(&message(b'X', &[])).await;
        let _ = self.stream.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7677 の例（利用者 user・パスワード pencil）と同じ証明になること。
    #[test]
    fn scram_matches_the_rfc_example() {
        let mut scram = Scram {
            client_first_bare: "n=user,r=rOprNGfwEbeRWgbNEkqO".to_string(),
            nonce: "rOprNGfwEbeRWgbNEkqO".to_string(),
            password: b"pencil".to_vec(),
            server_signature: Vec::new(),
        };
        let server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let reply = String::from_utf8(scram.respond(server_first).unwrap()).unwrap();
        assert_eq!(
            reply,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
             p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        assert!(
            scram
                .verify("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
                .is_ok()
        );
        assert!(scram.verify("v=AAAA").is_err());
    }

    /// つなげなかったときの文が asyncio と同じ形になること。
    #[test]
    fn connect_failures_read_like_asyncio() {
        let refused = std::io::Error::from_raw_os_error(111);
        let v4: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let v6: SocketAddr = "[::1]:1".parse().unwrap();
        let first = connect_call_failed(&refused, v4);
        assert_eq!(first, "[Errno 111] Connect call failed ('127.0.0.1', 1)");
        let second = connect_call_failed(&refused, v6);
        assert_eq!(second, "[Errno 111] Connect call failed ('::1', 1, 0, 0)");
        assert_eq!(combined(std::slice::from_ref(&first)), first);
        assert_eq!(combined(&[first.clone(), first.clone()]), first);
        assert_eq!(
            combined(&[second.clone(), first.clone()]),
            format!("Multiple exceptions: {second}, {first}")
        );
    }

    /// asyncpg の `str(PostgresError)`（DETAIL と HINT を足す）。
    #[test]
    fn server_errors_read_like_asyncpg() {
        let error = ServerError {
            fields: vec![
                (
                    b'M',
                    "duplicate key value violates unique constraint \"t_pkey\"".to_string(),
                ),
                (b'D', "Key (id)=(1) already exists.".to_string()),
            ],
        };
        assert_eq!(
            error.python_str(),
            "duplicate key value violates unique constraint \"t_pkey\"\nDETAIL:  Key (id)=(1) already exists."
        );
        assert_eq!(md5_password("u", "p", b"\x01\x02\x03\x04").len(), 35);
    }
}
