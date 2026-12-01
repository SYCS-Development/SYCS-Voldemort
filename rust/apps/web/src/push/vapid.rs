//! VAPID の鍵（Web Push の送り手の鍵。RFC 8292）。Python の `webapp/vapid_service.py` の `load_vapid_config`（読み方・
//! 作り方・subject）と、送るときに pywebpush 2.5.0・py_vapid 1.9.6 が秘密鍵の文字を読む読み方の写し。計画の 6.1。
//!
//! # 決める順（[`load_vapid_config`]。Python の `load_vapid_config`）
//!
//! 1. subject: `VAPID_SUBJECT` を Python の strip。空なら `mailto:admin@example.com`。`:` が無く `@` があれば `mailto:` を
//!    付ける。決まった形（[`is_valid_vapid_subject`]。py_vapid の `_check_sub` と同じ正規表現）でなければ警告して既定へ
//! 2. 環境変数 `VAPID_PUBLIC_KEY` と `VAPID_PRIVATE_KEY`（どちらも Python の strip）が**両方**あれば、それをそのまま使う
//!    （中身は確かめない。秘密鍵が読めるかは、送るときに分かる）
//! 3. `VAPID_AUTO_GENERATE`（既定 true。`envutil.env_bool` の読み方）が偽なら無効（公開鍵も秘密鍵も無い）
//! 4. `VAPID_KEYS_DIR`（既定 `/shared/vapid`）のファイル（[`ensure_generated_keys`]）:
//!    - ディレクトリを作る（親も。あればそのまま）
//!    - `private_key.pem` があれば読む（P-256 の PKCS#8 か SEC1 の PEM。読めなければ起動を止める。Python も lifespan の
//!      `refresh_vapid_config()` が例外を投げて起動しない）。無ければ作る（PKCS#8 の PEM・暗号化なし・0600）
//!    - `public_key.txt` が空白だけでなければ、その中身（strip したもの。**秘密鍵と合っているかは確かめない**）。
//!      無い・空なら、秘密鍵から作って書く（非圧縮の点 0x04‖X‖Y の base64url・`=` 無し・改行 1 つ・0644）
//!
//! **一度作った鍵は作り直さない。** 購読（ブラウザの PushSubscription）は購読したときの公開鍵に結びついているので、作り
//! 直すと全員に届かなくなる。Python が作ったファイルを Rust がそのまま読み、Rust が作ったファイルを Python が読める
//! （同じ PKCS#8 の形。基準 `vapid_keys` が、Python の書いた PEM を Rust が読めること・Rust が書く PEM を Python が読める
//! ことを確かめる）ので、切り替えても戻しても購読は切れない。
//!
//! **本番の Web は、鍵を `metal_prices` の表に置く**（[`super::vapid_table`]。表が空なら、ここのファイルを取り込む）。
//! [`load_vapid_config`] は、ファイルだけで決める元の決め方（基準のテストが Python と突き合わせる）。
//!
//! # 署名に使う鍵（[`VapidConfig::signing_keys`]。W3-8 が使う）
//!
//! Python は秘密鍵を「文字」のまま持ち、送るたびに pywebpush が読む: その文字がファイルの名前なら py_vapid の
//! `Vapid.from_file`（PEM なら 1 行目と最後の行を落とした中身、そうでなければ全体を、base64url の DER として読む）、
//! そうでなければ `Vapid.from_string`（base64url を読み、32 バイトなら生の秘密鍵、ほかは DER）。署名の `k=` に入る公開鍵は
//! **秘密鍵から作ったもの**（配る公開鍵 [`VapidConfig::public_key`] とは別。ファイルや環境変数の公開鍵が秘密鍵と
//! 合っていなくても、Python は秘密鍵の側を使う）。
//!
//! # 秘密鍵をどこにも出さない
//!
//! [`VapidConfig`]・[`VapidKeys`] の `Debug` は秘密鍵を伏せる。誤りの文にも鍵の中身は入れない。
//!
//! # Python と変えたところ
//!
//! - 秘密鍵のファイルを新しく作るときは、作る瞬間から 0600 にし、ほかのプロセスが先に作っていたら、そちらを読む
//!   （Python は 0644 などで書いてから 0600 にし、同時に作ると後から書いた方が勝つ。結果のファイルの形と権限は同じ）
//! - P-256 でない EC の鍵（P-384 など）の PEM は、Python は読めて「有効」にする（公開鍵も配る）が、Rust は読めずに起動を
//!   止める（Web Push の鍵は P-256 だけ。Python のままでも、その鍵では購読も送信もできない）

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use sycs_core::python_chars::{self, Class};
use sycs_web::proxy::python_strip;
use tracing::warn;

use super::pybase64::{pyvapid_b64urldecode, urlsafe_b64encode_unpadded};

/// subject の既定（Python の `DEFAULT_VAPID_SUBJECT`）。
pub const DEFAULT_VAPID_SUBJECT: &str = "mailto:admin@example.com";
/// 鍵のファイルの置き場の既定（`VAPID_KEYS_DIR`。compose の `shared_secrets:/shared` の中）。
pub const DEFAULT_KEYS_DIR: &str = "/shared/vapid";
/// 秘密鍵のファイルの名前。
pub const PRIVATE_KEY_FILE: &str = "private_key.pem";
/// 公開鍵のファイルの名前。
pub const PUBLIC_KEY_FILE: &str = "public_key.txt";
/// 作った秘密鍵のファイルの権限。
pub const PRIVATE_KEY_MODE: u32 = 0o600;
/// 作った公開鍵のファイルの権限。
pub const PUBLIC_KEY_MODE: u32 = 0o644;

/// VAPID の設定（Python の `VapidConfig`）。
#[derive(Clone, PartialEq, Eq)]
pub struct VapidConfig {
    /// 配る公開鍵（環境変数か `public_key.txt` の中身。無効なら `None`）。
    pub public_key: Option<String>,
    /// 秘密鍵（環境変数の文字か、`private_key.pem` のパスの文字。無効なら `None`）。
    pub private_key: Option<String>,
    /// JWT の `sub`（[`normalize_vapid_subject`] のあと）。
    pub subject: String,
}

impl std::fmt::Debug for VapidConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidConfig")
            .field("public_key", &self.public_key)
            .field(
                "private_key",
                &self.private_key.as_ref().map(|_| "<伏せた>"),
            )
            .field("subject", &self.subject)
            .finish()
    }
}

impl VapidConfig {
    /// 鍵の無い設定（`VAPID_AUTO_GENERATE` が偽で、環境変数の鍵も揃っていない）。
    pub fn disabled(subject: impl Into<String>) -> Self {
        Self {
            public_key: None,
            private_key: None,
            subject: subject.into(),
        }
    }

    /// 送れるか（Python の `is_push_enabled`: 公開鍵・秘密鍵・subject が全部ある）。
    pub fn is_enabled(&self) -> bool {
        let present = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.is_empty());
        present(&self.public_key) && present(&self.private_key) && !self.subject.is_empty()
    }

    /// 署名に使う鍵（送るときに pywebpush が `vapid_private_key` を読む読み方。モジュールの説明）。ファイルの秘密鍵は、
    /// 呼ぶたびに読み直す（Python も送るたびに読む）。
    pub fn signing_keys(&self) -> Result<VapidKeys, VapidKeyError> {
        let Some(private) = self.private_key.as_deref().filter(|p| !p.is_empty()) else {
            return Err(VapidKeyError("VAPID の秘密鍵がありません".to_string()));
        };
        let secret = pywebpush_private_key(private)?;
        Ok(VapidKeys {
            public_b64url: public_key_b64url(&secret),
            signing: SigningKey::from(&secret),
            subject: self.subject.clone(),
        })
    }
}

/// 署名に使う鍵の組（W3-8 の Web Push の送り方が使う。RFC 8292 の ES256）。
#[derive(Clone)]
pub struct VapidKeys {
    /// 秘密鍵から作った公開鍵（非圧縮の点を base64url・`=` 無し）。`Authorization: vapid t=…,k=<これ>` の `k`。
    pub public_b64url: String,
    /// 署名の鍵（P-256）。
    pub signing: SigningKey,
    /// JWT の `sub`。
    pub subject: String,
}

impl std::fmt::Debug for VapidKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidKeys")
            .field("public_b64url", &self.public_b64url)
            .field("signing", &"<伏せた>")
            .field("subject", &self.subject)
            .finish()
    }
}

/// 鍵を用意できなかった（起動を止める。Python も lifespan で例外になって起動しない）。
#[derive(Debug)]
pub enum VapidError {
    /// ファイルやディレクトリを読み書きできない。
    Io {
        /// していたこと。
        action: &'static str,
        /// 相手のパス。
        path: PathBuf,
        /// 理由。
        source: std::io::Error,
    },
    /// 公開鍵のファイルが UTF-8 でない（Python の `UnicodeDecodeError`）。
    NotUtf8 {
        /// 相手のパス。
        path: PathBuf,
    },
    /// 秘密鍵のファイルが P-256 の秘密鍵の PEM として読めない（中身は書かない）。
    Key {
        /// 相手のパス。
        path: PathBuf,
        /// 理由（読み手の誤りの文。鍵の中身は入らない）。
        reason: String,
    },
    /// 鍵に使う乱数を取れない。
    Random(String),
    /// 表（`web_vapid_key`）の秘密鍵が P-256 の秘密鍵の PEM として読めない（中身は書かない。`super::vapid_table`）。
    Stored {
        /// 理由（読み手の誤りの文。鍵の中身は入らない）。
        reason: String,
    },
}

impl std::fmt::Display for VapidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io {
                action,
                path,
                source,
            } => write!(
                f,
                "{action}ことができません（{}）: {source}",
                path.display()
            ),
            Self::NotUtf8 { path } => {
                write!(f, "{} を UTF-8 として読めません", path.display())
            }
            Self::Key { path, reason } => {
                write!(f, "{} の秘密鍵を読めません: {reason}", path.display())
            }
            Self::Random(reason) => write!(f, "鍵に使う乱数を取れません: {reason}"),
            Self::Stored { reason } => {
                write!(f, "表（web_vapid_key）の秘密鍵を読めません: {reason}")
            }
        }
    }
}

impl std::error::Error for VapidError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// 署名に使う鍵を読めなかった（Python では送るときの `VapidException` などで、その回の送信が失敗する）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VapidKeyError(pub String);

impl std::fmt::Display for VapidKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VapidKeyError {}

pub(super) fn io_error(action: &'static str, path: &Path, source: std::io::Error) -> VapidError {
    VapidError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

fn key_error(reason: impl Into<String>) -> VapidKeyError {
    VapidKeyError(reason.into())
}

/// VAPID の設定を決める（モジュールの説明の順。Python の `load_vapid_config`）。`generate` は秘密鍵を新しく作る関数
/// （本番は [`random_secret_key`]。基準のテストは決め打ちのテスト用の鍵を返す）。
pub fn load_vapid_config<F, G>(lookup: &F, generate: G) -> Result<VapidConfig, VapidError>
where
    F: Fn(&str) -> Option<String> + ?Sized,
    G: FnOnce() -> Result<SecretKey, VapidError>,
{
    let (subject, rejected) = normalize_vapid_subject(lookup("VAPID_SUBJECT").as_deref());
    if let Some(rejected) = rejected {
        warn!(
            "VAPID_SUBJECT の形が正しくありません（{rejected}）。既定の subject（{DEFAULT_VAPID_SUBJECT}）を使います。"
        );
    }
    let stripped = |key: &str| {
        lookup(key)
            .map(|value| python_strip(&value).to_string())
            .unwrap_or_default()
    };
    let env_public = stripped("VAPID_PUBLIC_KEY");
    let env_private = stripped("VAPID_PRIVATE_KEY");
    if !env_public.is_empty() && !env_private.is_empty() {
        return Ok(VapidConfig {
            public_key: Some(env_public),
            private_key: Some(env_private),
            subject,
        });
    }
    if !python_env_bool(lookup("VAPID_AUTO_GENERATE"), "VAPID_AUTO_GENERATE", true) {
        return Ok(VapidConfig::disabled(subject));
    }
    let dir = keys_dir(lookup("VAPID_KEYS_DIR"));
    let (public_key, private_key) = ensure_generated_keys(&dir, generate)?;
    Ok(VapidConfig {
        public_key: Some(public_key),
        private_key: Some(private_key),
        subject,
    })
}

/// Python の `envutil.env_bool`（strip して小文字にし、`1/true/yes/on`・`0/false/no/off`。空は既定、ほかは警告して既定）。
pub(super) fn python_env_bool(raw: Option<String>, key: &str, default: bool) -> bool {
    let Some(raw) = raw else {
        return default;
    };
    let value = python_strip(&raw);
    if value.is_empty() {
        return default;
    }
    match python_chars::lower(value).as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            warn!(
                "環境変数 {key} の値 {value:?} を真偽値として解釈できません。既定値 {default} を使います。"
            );
            default
        }
    }
}

/// `Path(os.getenv("VAPID_KEYS_DIR", "/shared/vapid"))`。Python の `Path` と同じく、続く `/` と `.` はまとめる
/// （空と `.` は今いるところ。つなぐと `private_key.pem` だけになる）。
pub(super) fn keys_dir(raw: Option<String>) -> PathBuf {
    let Some(raw) = raw else {
        return PathBuf::from(DEFAULT_KEYS_DIR);
    };
    Path::new(&raw)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

/// 鍵のファイルを読む（無ければ作る）。Python の `_ensure_generated_keys`。答えは（配る公開鍵, 秘密鍵のファイルのパス）。
pub fn ensure_generated_keys<G>(dir: &Path, generate: G) -> Result<(String, String), VapidError>
where
    G: FnOnce() -> Result<SecretKey, VapidError>,
{
    fs::create_dir_all(dir).map_err(|source| io_error("鍵の置き場を作る", dir, source))?;
    let private_file = dir.join(PRIVATE_KEY_FILE);
    let public_file = dir.join(PUBLIC_KEY_FILE);
    let private_path = private_file.to_string_lossy().into_owned();
    let secret = if private_file.exists() {
        load_private_key_file(&private_file)?
    } else {
        let secret = generate()?;
        write_new_private_key(&private_file, &secret)?
    };
    if public_file.exists() {
        let text = read_text(&public_file)?;
        let public = python_strip(&text);
        if !public.is_empty() {
            return Ok((public.to_string(), private_path));
        }
    }
    let public = public_key_b64url(&secret);
    fs::write(&public_file, format!("{public}\n"))
        .map_err(|source| io_error("公開鍵を書く", &public_file, source))?;
    set_mode(&public_file, PUBLIC_KEY_MODE)?;
    Ok((public, private_path))
}

/// 秘密鍵のファイル（PEM）を読む（Python の `_load_private_key_from_pem`）。
pub(super) fn load_private_key_file(path: &Path) -> Result<SecretKey, VapidError> {
    let bytes = fs::read(path).map_err(|source| io_error("秘密鍵を読む", path, source))?;
    let key = |reason: String| VapidError::Key {
        path: path.to_path_buf(),
        reason,
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| key("PEM が UTF-8 でない".to_string()))?;
    parse_private_key_pem(text).map_err(key)
}

/// P-256 の秘密鍵の PEM（`PRIVATE KEY`〔PKCS#8〕か `EC PRIVATE KEY`〔SEC1〕。暗号化したものは読まない）。Python の
/// `serialization.load_pem_private_key(data, password=None)` のうち、EC（P-256）の鍵のところ。
pub fn parse_private_key_pem(text: &str) -> Result<SecretKey, String> {
    match SecretKey::from_pkcs8_pem(text) {
        Ok(secret) => Ok(secret),
        Err(pkcs8) => SecretKey::from_sec1_pem(text)
            .map_err(|sec1| format!("PKCS#8 として: {pkcs8}／SEC1 として: {sec1}")),
    }
}

/// 秘密鍵を PKCS#8 の PEM（暗号化なし・改行は LF・64 字で折る）に（Python の `private_bytes(PEM, PKCS8, NoEncryption)`
/// と同じ形のつもり。Python が読めることは基準 `vapid_keys` が確かめる）。
pub fn private_key_pem(secret: &SecretKey) -> Result<String, String> {
    secret
        .to_pkcs8_pem(LineEnding::LF)
        .map(|pem| pem.as_str().to_string())
        .map_err(|e| e.to_string())
}

/// 秘密鍵のファイルを新しく作る（0600。ほかのプロセスが先に作っていたら、そちらを読む）。答えは置いた鍵。
pub(super) fn write_new_private_key(
    path: &Path,
    secret: &SecretKey,
) -> Result<SecretKey, VapidError> {
    let pem = private_key_pem(secret).map_err(|reason| VapidError::Key {
        path: path.to_path_buf(),
        reason: format!("PKCS#8 の PEM にできません: {reason}"),
    })?;
    match private_file_options().open(path) {
        Ok(mut file) => {
            file.write_all(pem.as_bytes())
                .map_err(|source| io_error("秘密鍵を書く", path, source))?;
            set_mode(path, PRIVATE_KEY_MODE)?;
            Ok(secret.clone())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            load_private_key_file(path)
        }
        Err(source) => Err(io_error("秘密鍵を書く", path, source)),
    }
}

#[cfg(unix)]
fn private_file_options() -> OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(PRIVATE_KEY_MODE);
    options
}

#[cfg(not(unix))]
fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    options
}

/// 権限を決めた値にする（Python の `os.chmod`。umask に左右されない）。
#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) -> Result<(), VapidError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|source| io_error("権限を変える", path, source))
}

#[cfg(not(unix))]
pub(super) fn set_mode(_path: &Path, _mode: u32) -> Result<(), VapidError> {
    Ok(())
}

/// `Path.read_text(encoding="utf-8")`（UTF-8 でなければ誤り。改行は `\n` にそろえる）。
pub(super) fn read_text(path: &Path) -> Result<String, VapidError> {
    let bytes = fs::read(path).map_err(|source| io_error("公開鍵を読む", path, source))?;
    let text = String::from_utf8(bytes).map_err(|_| VapidError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    Ok(universal_newlines(&text))
}

/// Python の文字のファイルの読み方（`\r\n` と `\r` を `\n` に）。
pub fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// 公開鍵の配り方（非圧縮の点 0x04‖X‖Y を base64url・`=` 無し。Python の `_public_key_to_vapid`）。
pub fn public_key_b64url(secret: &SecretKey) -> String {
    let point = secret.public_key().to_encoded_point(false);
    urlsafe_b64encode_unpadded(point.as_bytes())
}

/// 新しい秘密鍵（OS の乱数。Python の `ec.generate_private_key(ec.SECP256R1())`）。
pub fn random_secret_key() -> Result<SecretKey, VapidError> {
    let mut bytes = [0u8; 32];
    // 曲線の位数以上・0 の値は鍵にならないので引き直す（起きる見込みは 2^-32 ほど）。
    for _ in 0..64 {
        getrandom::fill(&mut bytes).map_err(|e| VapidError::Random(e.to_string()))?;
        let secret = SecretKey::from_slice(&bytes);
        bytes.fill(0);
        if let Ok(secret) = secret {
            return Ok(secret);
        }
    }
    Err(VapidError::Random(
        "鍵に使える値が出ませんでした".to_string(),
    ))
}

/// subject を決める（Python の `_normalize_vapid_subject`）。答えは（使う subject, 形が違って捨てた subject）。
pub fn normalize_vapid_subject(raw: Option<&str>) -> (String, Option<String>) {
    let subject = python_strip(raw.unwrap_or_default());
    if subject.is_empty() {
        return (DEFAULT_VAPID_SUBJECT.to_string(), None);
    }
    let subject = if !subject.contains(':') && subject.contains('@') {
        format!("mailto:{subject}")
    } else {
        subject.to_string()
    };
    if is_valid_vapid_subject(&subject) {
        (subject, None)
    } else {
        (DEFAULT_VAPID_SUBJECT.to_string(), Some(subject))
    }
}

/// subject の形の確かめ（Python の `_VAPID_SUBJECT_PATTERN.match`。py_vapid の `_check_sub` と同じ正規表現）:
///
/// ```text
/// ^(mailto:.+@((localhost|[%\w-]+(\.[%\w-]+)+|([0-9a-f]{1,4}):+([0-9a-f]{1,4})?)))
/// |https:\/\/(localhost|[\w-]+\.[\w\.-]+|([0-9a-f]{1,4}:+)+([0-9a-f]{1,4})?)$
/// ```
///
/// `re.IGNORECASE`・`match`（先頭から）。**`$` は後ろの `https:` の枝にだけ効く**ので、`mailto:` の枝はホストの頭が合えば
/// 後ろに何があってもよい。`\w` は Python の `re` の語の字（[`python_chars`]）、`.` は改行以外の 1 字。大文字小文字を
/// 問わない比べ方は sre と同じく、`i` は `İ`・`ı`、`s` は `ſ`、`k` は `K`（ケルビン記号）にも当たる。
pub fn is_valid_vapid_subject(subject: &str) -> bool {
    let chars: Vec<char> = subject.chars().collect();
    if let Some(rest) = strip_ci_prefix(&chars, "mailto:")
        && mailto_matches(rest)
    {
        return true;
    }
    strip_ci_prefix(&chars, "https://").is_some_and(https_host)
}

/// IGNORECASE の 1 字の比べ方（`lower` は ASCII の小文字か記号）。
fn ci_eq(c: char, lower: char) -> bool {
    if c.to_ascii_lowercase() == lower {
        return true;
    }
    match lower {
        'i' => matches!(c, '\u{130}' | '\u{131}'),
        's' => c == '\u{17f}',
        'k' => c == '\u{212a}',
        _ => false,
    }
}

/// 頭が `prefix`（大文字小文字を問わない）なら、その後ろ。
fn strip_ci_prefix<'a>(chars: &'a [char], prefix: &str) -> Option<&'a [char]> {
    let width = prefix.chars().count();
    if chars.len() < width {
        return None;
    }
    let same = chars
        .iter()
        .zip(prefix.chars())
        .all(|(c, lower)| ci_eq(*c, lower));
    if same { Some(&chars[width..]) } else { None }
}

fn is_word(c: char) -> bool {
    python_chars::is(Class::Word, c)
}

/// `[%\w-]`。
fn percent_word(c: char) -> bool {
    c == '%' || c == '-' || is_word(c)
}

/// `[\w-]`。
fn dash_word(c: char) -> bool {
    c == '-' || is_word(c)
}

/// `[\w\.-]`。
fn dot_dash_word(c: char) -> bool {
    c == '.' || c == '-' || is_word(c)
}

/// `mailto:` のあと（`.+@` とホストの頭）。`@` の前は改行でない字が 1 つ以上。
fn mailto_matches(rest: &[char]) -> bool {
    for at in 1..rest.len() {
        if rest[at - 1] == '\n' {
            return false;
        }
        if rest[at] == '@' && mailto_host(&rest[at + 1..]) {
            return true;
        }
    }
    false
}

/// `(localhost|[%\w-]+(\.[%\w-]+)+|([0-9a-f]{1,4}):+([0-9a-f]{1,4})?)` が頭に当たるか（後ろは見ない）。
fn mailto_host(t: &[char]) -> bool {
    if strip_ci_prefix(t, "localhost").is_some() {
        return true;
    }
    // `.` は語の字に入らないので、最初の連なりは最長のものだけが `.` の前に来られる。
    let run = t.iter().take_while(|c| percent_word(**c)).count();
    if run >= 1 && t.get(run) == Some(&'.') && t.get(run + 1).is_some_and(|c| percent_word(*c)) {
        return true;
    }
    let hex = t.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    (1..=4).contains(&hex) && t.get(hex) == Some(&':')
}

/// `https://` のあとが、ホストの形にちょうど当たるか（`$` は最後の改行 1 つの前でも当たる）。
fn https_host(u: &[char]) -> bool {
    host_full(u) || (u.last() == Some(&'\n') && host_full(&u[..u.len() - 1]))
}

/// `(localhost|[\w-]+\.[\w\.-]+|([0-9a-f]{1,4}:+)+([0-9a-f]{1,4})?)` が全体に当たるか。
fn host_full(u: &[char]) -> bool {
    if u.len() == "localhost".len() && strip_ci_prefix(u, "localhost").is_some() {
        return true;
    }
    let run = u.iter().take_while(|c| dash_word(**c)).count();
    if run >= 1
        && u.get(run) == Some(&'.')
        && u.len() > run + 1
        && u[run + 1..].iter().all(|c| dot_dash_word(*c))
    {
        return true;
    }
    hex_groups(u)
}

/// `([0-9a-f]{1,4}:+)+([0-9a-f]{1,4})?` が全体に当たるか: 16 進で始まり、`:` を含み、16 進と `:` だけで、16 進の連なりは
/// どれも 4 字まで。
fn hex_groups(u: &[char]) -> bool {
    if !u.first().is_some_and(char::is_ascii_hexdigit) || !u.contains(&':') {
        return false;
    }
    let mut run = 0;
    for c in u {
        if c.is_ascii_hexdigit() {
            run += 1;
            if run > 4 {
                return false;
            }
        } else if *c == ':' {
            run = 0;
        } else {
            return false;
        }
    }
    true
}

/// pywebpush 2.5.0 の `webpush` が `vapid_private_key`（文字）を読む読み方: ファイルの名前なら py_vapid の
/// `Vapid.from_file`、そうでなければ `Vapid.from_string`。
pub fn pywebpush_private_key(value: &str) -> Result<SecretKey, VapidKeyError> {
    let path = Path::new(value);
    if path.is_file() {
        pyvapid_from_file(path)
    } else {
        pyvapid_from_string(value)
    }
}

/// py_vapid 1.9.6 の `Vapid.from_file`（UTF-8 の文字として読む。`-----BEGIN` を含めば `from_pem`〔1 行目と最後の行を
/// 落とし、残りの行をつないだもの〕、含まなければ全体を `from_der`）。
pub fn pyvapid_from_file(path: &Path) -> Result<SecretKey, VapidKeyError> {
    let bytes = fs::read(path).map_err(|e| key_error(format!("鍵のファイルを読めません: {e}")))?;
    let text =
        String::from_utf8(bytes).map_err(|_| key_error("鍵のファイルを UTF-8 として読めません"))?;
    let text = universal_newlines(&text);
    if text.contains("-----BEGIN") {
        let lines = split_lines(&text);
        let body = if lines.len() > 2 {
            lines[1..lines.len() - 1].concat()
        } else {
            String::new()
        };
        return from_der_text(body.as_bytes());
    }
    from_der_text(text.as_bytes())
}

/// py_vapid 1.9.6 の `Vapid.from_string`（`\n` を落とし、base64url として読んで 32 バイトなら生の秘密鍵、ほかは DER）。
pub fn pyvapid_from_string(value: &str) -> Result<SecretKey, VapidKeyError> {
    let pkey: Vec<u8> = value.bytes().filter(|&byte| byte != b'\n').collect();
    let key = pyvapid_b64urldecode(&pkey).map_err(|e| key_error(e.to_string()))?;
    if key.len() == 32 {
        return SecretKey::from_slice(&key)
            .map_err(|_| key_error("秘密鍵の値が範囲の外です（0 か、曲線の位数以上）"));
    }
    secret_from_der(&key)
}

/// py_vapid の `from_der`（base64url の文字 → DER → 秘密鍵）。
fn from_der_text(data: &[u8]) -> Result<SecretKey, VapidKeyError> {
    let der = pyvapid_b64urldecode(data).map_err(|e| key_error(e.to_string()))?;
    secret_from_der(&der)
}

/// DER の秘密鍵（PKCS#8 か SEC1。Python の `load_der_private_key` のうち、P-256 の鍵のところ）。
fn secret_from_der(der: &[u8]) -> Result<SecretKey, VapidKeyError> {
    SecretKey::from_pkcs8_der(der)
        .or_else(|_| SecretKey::from_sec1_der(der))
        .map_err(|_| key_error("DER の秘密鍵として読めません（P-256 の PKCS#8 か SEC1 でない）"))
}

/// `str.splitlines()`（改行は `\n` にそろえたあと。最後の改行のあとの空の行は数えない）。
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn test_secret() -> SecretKey {
        // テスト用の決め打ちの鍵（本番では使わない）。
        SecretKey::from_slice(&[7u8; 32]).unwrap()
    }

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    fn no_generation() -> Result<SecretKey, VapidError> {
        panic!("鍵を作るはずのない例で作ろうとした")
    }

    /// subject の決め方（空・mailto: を付ける・形の確かめ・既定へ倒す）。
    #[test]
    fn subjects_are_normalized_like_python() {
        let normalized = |raw: Option<&str>| normalize_vapid_subject(raw).0;
        assert_eq!(normalized(None), DEFAULT_VAPID_SUBJECT);
        assert_eq!(normalized(Some(" \u{3000} ")), DEFAULT_VAPID_SUBJECT);
        assert_eq!(
            normalized(Some(" ops@example.com ")),
            "mailto:ops@example.com"
        );
        assert_eq!(
            normalized(Some("https://example.com")),
            "https://example.com"
        );
        let (fallback, rejected) = normalize_vapid_subject(Some("http://example.com"));
        assert_eq!(fallback, DEFAULT_VAPID_SUBJECT);
        assert_eq!(rejected.as_deref(), Some("http://example.com"));
        for good in [
            "mailto:a@b.co",
            "MAILTO:a@LOCALHOST",
            "mailto:a@fe80::1",
            "mailto:a@bad:",
            "mailto:x@y.z trailing words",
            "mailto:a@b@example.com",
            "https://localhost",
            "https://1.2.3.4",
            "https://fe80::1",
            "https://-.-",
            "https://例え.jp",
            "httpſ://example.com",
        ] {
            assert!(is_valid_vapid_subject(good), "{good}");
        }
        for bad in [
            "mailto:a@b",
            "mailto:@example.com",
            "mailto:a\n@example.com",
            "mailto:a@b.",
            "https://example.com/",
            "https://example.com:443",
            "https://12345::1",
            "https://::1",
            "https://localhostx",
            "a:b@c.d",
            "",
        ] {
            assert!(!is_valid_vapid_subject(bad), "{bad}");
        }
    }

    /// 環境変数の鍵は両方そろったときだけ使い、自動で作らないなら無効（ファイルの置き場も作らない）。
    #[test]
    fn environment_keys_need_both_halves() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys");
        let keys_text = keys.to_string_lossy().into_owned();
        let both = lookup(&[
            ("VAPID_PUBLIC_KEY", " pub "),
            ("VAPID_PRIVATE_KEY", "\tpriv\n"),
            ("VAPID_KEYS_DIR", keys_text.as_str()),
        ]);
        let config = load_vapid_config(&both, no_generation).unwrap();
        assert_eq!(config.public_key.as_deref(), Some("pub"));
        assert_eq!(config.private_key.as_deref(), Some("priv"));
        assert!(config.is_enabled());
        assert!(
            !format!("{config:?}").contains("priv\""),
            "秘密鍵を Debug に出さない"
        );
        let half = lookup(&[
            ("VAPID_PUBLIC_KEY", "pub"),
            ("VAPID_AUTO_GENERATE", " Off "),
            ("VAPID_KEYS_DIR", keys_text.as_str()),
        ]);
        let config = load_vapid_config(&half, no_generation).unwrap();
        assert_eq!(config, VapidConfig::disabled(DEFAULT_VAPID_SUBJECT));
        assert!(!config.is_enabled());
        assert!(!keys.exists(), "無効なら置き場を作らない");
    }

    /// 無ければ作り（0600・0644・改行 1 つ）、あれば作り直さずに読む。公開鍵のファイルが空なら書き直す。
    #[test]
    fn keys_are_generated_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("a").join("b");
        let (public, private) = ensure_generated_keys(&keys, || Ok(test_secret())).unwrap();
        assert_eq!(public, public_key_b64url(&test_secret()));
        assert_eq!(private, keys.join(PRIVATE_KEY_FILE).to_string_lossy());
        let pem = fs::read_to_string(keys.join(PRIVATE_KEY_FILE)).unwrap();
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"));
        assert!(pem.ends_with("-----END PRIVATE KEY-----\n"));
        assert_eq!(parse_private_key_pem(&pem).unwrap(), test_secret());
        let written = fs::read_to_string(keys.join(PUBLIC_KEY_FILE)).unwrap();
        assert_eq!(written, format!("{public}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |name: &str| fs::metadata(keys.join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(PRIVATE_KEY_FILE), 0o600);
            assert_eq!(mode(PUBLIC_KEY_FILE), 0o644);
        }
        // 2 回目は作らない。公開鍵のファイルが空白だけなら、秘密鍵から作り直して書く。
        fs::write(keys.join(PUBLIC_KEY_FILE), " \r\n").unwrap();
        let again = ensure_generated_keys(&keys, no_generation).unwrap();
        assert_eq!(again.0, public);
        // 公開鍵のファイルの中身は確かめずに使う（strip だけ）。
        fs::write(keys.join(PUBLIC_KEY_FILE), "  someone-else\r\n").unwrap();
        let mismatched = ensure_generated_keys(&keys, no_generation).unwrap();
        assert_eq!(mismatched.0, "someone-else");
        // 読めない秘密鍵は起動を止める誤り。
        fs::write(keys.join(PRIVATE_KEY_FILE), "not a key").unwrap();
        let broken = ensure_generated_keys(&keys, no_generation).unwrap_err();
        assert!(matches!(broken, VapidError::Key { .. }), "{broken}");
    }

    /// 置き場の書き方: 空と `.` は今いるところ（つなぐと名前だけ）。続く `/` はまとめる。
    #[test]
    fn keys_dir_follows_python_path() {
        assert_eq!(keys_dir(None), PathBuf::from(DEFAULT_KEYS_DIR));
        assert_eq!(
            keys_dir(Some(String::new())).join(PRIVATE_KEY_FILE),
            PathBuf::from(PRIVATE_KEY_FILE)
        );
        assert_eq!(
            keys_dir(Some("./".to_string())).join("x"),
            PathBuf::from("x")
        );
        assert_eq!(
            keys_dir(Some("/a//b/./c/".to_string())),
            PathBuf::from("/a/b/c")
        );
    }

    /// 送るときの読み方: 生の 32 バイト（base64url）・PKCS#8 の DER・PEM のファイル・読めないもの。
    #[test]
    fn signing_keys_are_read_like_pywebpush() {
        let secret = test_secret();
        let raw = urlsafe_b64encode_unpadded(&secret.to_bytes());
        assert_eq!(pyvapid_from_string(&raw).unwrap(), secret);
        let wrapped: String = raw
            .chars()
            .enumerate()
            .flat_map(|(i, c)| if i % 10 == 9 { vec![c, '\n'] } else { vec![c] })
            .collect();
        assert_eq!(pyvapid_from_string(&wrapped).unwrap(), secret);
        let der = secret.to_pkcs8_der().unwrap();
        let der_text = urlsafe_b64encode_unpadded(der.as_bytes());
        assert_eq!(pyvapid_from_string(&der_text).unwrap(), secret);
        assert!(pyvapid_from_string("").is_err());
        assert!(pyvapid_from_string(&urlsafe_b64encode_unpadded(&[0u8; 32])).is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key.pem");
        fs::write(
            &file,
            private_key_pem(&secret).unwrap().replace('\n', "\r\n"),
        )
        .unwrap();
        let config = VapidConfig {
            public_key: Some("anything".to_string()),
            private_key: Some(file.to_string_lossy().into_owned()),
            subject: DEFAULT_VAPID_SUBJECT.to_string(),
        };
        let keys = config.signing_keys().unwrap();
        assert_eq!(keys.public_b64url, public_key_b64url(&secret));
        assert_eq!(keys.subject, DEFAULT_VAPID_SUBJECT);
        assert!(!format!("{keys:?}").contains(&raw));
        let missing = VapidConfig::disabled(DEFAULT_VAPID_SUBJECT);
        assert!(missing.signing_keys().is_err());
    }
}
