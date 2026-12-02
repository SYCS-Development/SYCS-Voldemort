//! セッションの秘密鍵の決め方。Python の `webapp_admin/core/config.py` の `resolve_session_secret` と同じ順・同じファイル。
//!
//! 1. `ADMIN_FLASK_SECRET_KEY`（前後の空白を落とし、空でなければ）
//! 2. `SETTINGS_DIR/.admin_session_secret`（前後の空白を落として 32 文字以上なら）
//! 3. 無ければ `token_hex(32)` を作り、そのファイルを O_EXCL（0600）で作って書く。先に誰かが作っていたら読み直す。
//!    書けなければ、その場限りの鍵（再起動でログインが切れる）
//!
//! **同じ秘密鍵なら、Python と Rust が同じ Cookie を読み書きできる**（切り替えても戻しても、ログインが切れない）。
//!
//! Python と同じところで気をつけること:
//!
//! - ファイルは UTF-8 で、改行は読むときに `\n` へそろう（`read_text` の universal newlines。`\r\n` と `\r`）。
//!   UTF-8 でないファイルは Python では起動が落ちる（`UnicodeDecodeError` は `OSError` ではないので拾われない）。
//!   Rust も起動しない（[`resolve`] が `Err`）
//! - 32 文字は Unicode の文字の数（バイトの数ではない）
//! - `SETTINGS_DIR` がファイルのときは、作る前の `mkdir` が「もうある」で失敗し、読み直しにも失敗して、その場限り
//!
//! # 表に置く（[`resolve_shared`]。本番の管理画面はこちら）
//!
//! 管理画面を何台並べても同じ鍵で Cookie を読めるよう、鍵は `user_state_audit` の表 `admin_session_secret`（1 行だけ。
//! [`CREATE_TABLE_SQL`]。`dev_signal` と同じく、最初に使うときに作る）に置く。決める順:
//!
//! 1. `ADMIN_FLASK_SECRET_KEY`（いまと同じ。表には触らない）
//! 2. 表の鍵
//! 3. 表が空で、ファイル（`SETTINGS_DIR/.admin_session_secret`）に鍵があれば、それを表へ置いて（`INSERT … ON CONFLICT DO
//!    NOTHING`）読み直す。**本番の既存の鍵を引き継ぐ**（変わると全員のログインが切れる）
//! 4. どちらも無ければ作って表へ置き、読み直す（何台が同時に起きても、表の 1 行に決まる）
//!
//! 表の鍵に決まったとき、ファイルが無ければ同じ鍵でファイルも作る（古い版へ戻したとき、古い版はファイルを読むので、
//! 同じ鍵のまま戻せる）。ある・書けないときは触らない（**ファイルを書き換えない**）。
//!
//! **表に届かないとき**（[`Retry::STARTUP`] の回数やり直しても）は、新しい鍵を作って使い始めない（あとで表の鍵と
//! 食い違い、台ごとにログインが切れる）: ファイルに鍵があればそれで動き、無ければその場限りの鍵（再起動でログインが
//! 切れる。ファイルにも書かない）で動いて警告を出す。どちらも、表に届くようになってから起こし直せば表の鍵になる。
//! ファイルが UTF-8 でなければ、表に鍵があっても起動しない（前と同じ。表に触る前に読む）。

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::PgPool;
use tracing::{error, info, warn};

use crate::python;

/// 秘密鍵の環境変数。
pub const SECRET_ENV: &str = "ADMIN_FLASK_SECRET_KEY";
/// 秘密鍵のファイルの名前（`SETTINGS_DIR` の下）。
pub const SECRET_FILENAME: &str = ".admin_session_secret";
/// ファイルの鍵として使える最短の長さ（文字の数）。
pub const MIN_SECRET_LEN: usize = 32;

/// 鍵をどこから得たか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// 環境変数。
    Env,
    /// 前からあったファイル（作ろうとして、先に作られていたものを読み直したときも）。
    File,
    /// いま作って、ファイルに書いた。
    Generated,
    /// ファイルに書けなかったので、その場限り。
    Temporary,
}

/// 決めた鍵。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// 鍵。
    pub secret: String,
    /// どこから得たか。
    pub source: Source,
}

/// UTF-8 として読めないファイル（Python では起動が落ちる）。
#[derive(Debug)]
pub struct Unreadable {
    /// ファイル。
    pub path: PathBuf,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} が UTF-8 として読めません（Python の管理画面も起動しません）",
            self.path.display()
        )
    }
}

/// ファイルの鍵。Python の `_read_secret_file`（読めなければ・短ければ `None`）。
fn read_secret_file(path: &Path) -> Result<Option<String>, Unreadable> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(None);
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(Unreadable {
            path: path.to_path_buf(),
        });
    };
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let content = python::strip(&text);
    Ok((content.chars().count() >= MIN_SECRET_LEN).then(|| content.to_string()))
}

/// 新しいファイルを O_EXCL で作って書く（0600）。
fn create_exclusive(path: &Path, secret: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(secret.as_bytes())
}

/// 先に作られていたファイルを読み直す。読めなければその場限り。
fn reread_or_temporary(path: &Path, generated: String) -> Result<Resolved, Unreadable> {
    if let Some(existing) = read_secret_file(path)? {
        return Ok(Resolved {
            secret: existing,
            source: Source::File,
        });
    }
    error!(
        "セッションシークレットファイルを読み込めませんでした。一時キーで動きます（再起動でセッションが失効します）"
    );
    Ok(Resolved {
        secret: generated,
        source: Source::Temporary,
    })
}

/// 鍵を決める。`env_value` は `ADMIN_FLASK_SECRET_KEY` の生の値、`settings_dir` は `SETTINGS_DIR`、`generate` は
/// 新しい鍵を作るもの（本番は `token_hex(32)`。Python と同じく、使うかどうかに関わらず先に 1 回だけ作る）。
pub fn resolve(
    env_value: Option<&str>,
    settings_dir: &Path,
    generate: impl FnOnce() -> String,
) -> Result<Resolved, Unreadable> {
    let from_env = python::strip(env_value.unwrap_or(""));
    if !from_env.is_empty() {
        return Ok(Resolved {
            secret: from_env.to_string(),
            source: Source::Env,
        });
    }
    let secret_file = settings_dir.join(SECRET_FILENAME);
    if let Some(existing) = read_secret_file(&secret_file)? {
        return Ok(Resolved {
            secret: existing,
            source: Source::File,
        });
    }
    let generated = generate();
    let created =
        fs::create_dir_all(settings_dir).and_then(|()| create_exclusive(&secret_file, &generated));
    match created {
        Ok(()) => {
            info!(
                "セッションシークレットを生成して保存しました: {}",
                secret_file.display()
            );
            Ok(Resolved {
                secret: generated,
                source: Source::Generated,
            })
        }
        // Python の `except FileExistsError`（mkdir が「もうある」で落ちたときも同じ枝に入る）。
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            reread_or_temporary(&secret_file, generated)
        }
        Err(e) => {
            error!(
                "セッションシークレットを保存できませんでした（一時キーで動きます）: {e}。{SECRET_ENV} を設定してください。\
                 設定しない場合、再起動やワーカー切り替えでセッションが失効します。"
            );
            Ok(Resolved {
                secret: generated,
                source: Source::Temporary,
            })
        }
    }
}

/// 鍵の表を作る文（`user_state_audit` の DB。1 行だけ〔`id` は 1 に決まっている〕。`origin` は最初に置いた鍵の出どころ
/// 〔[`ORIGIN_FILE`] か [`ORIGIN_GENERATED`]〕）。
pub const CREATE_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS admin_session_secret (\
    id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1), secret text NOT NULL, \
    origin text NOT NULL, created_at timestamptz NOT NULL DEFAULT now())";

/// 表の鍵を読む文。
pub const SELECT_SQL: &str = "SELECT secret FROM admin_session_secret WHERE id = 1";

/// 表が空のときだけ鍵を置く文（`secret`・`origin` の順。先に誰かが置いていれば何もしない）。
pub const INSERT_SQL: &str = "INSERT INTO admin_session_secret (id, secret, origin) VALUES (1, $1, $2) \
    ON CONFLICT (id) DO NOTHING";

/// 表の `origin`: ファイルの鍵を取り込んだ。
pub const ORIGIN_FILE: &str = "file";
/// 表の `origin`: 作って置いた。
pub const ORIGIN_GENERATED: &str = "generated";

/// 表に届かないときのやり直し方（起動を長く止めない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    /// 試す回数（0 は 1 とみなす）。
    pub attempts: u32,
    /// 1 回の上限（届かない口では、接続の束が `acquire_timeout` まで待ち続けるので、ここで切る）。
    pub timeout: Duration,
    /// 次に試すまでの間。
    pub interval: Duration,
}

impl Retry {
    /// 起動のとき: 3 回・1 回 3 秒まで・2 秒おき（届かなければ 13 秒ほどで諦めて、ファイルかその場限りで動く）。
    pub const STARTUP: Self = Self {
        attempts: 3,
        timeout: Duration::from_secs(3),
        interval: Duration::from_secs(2),
    };
}

/// 表を使って決めた鍵の出どころ（[`resolve_shared`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// 環境変数（表には触っていない）。
    Env,
    /// 表にあった。
    Table,
    /// 表が空だったので、ファイルの鍵を表へ置いた。
    ImportedFile,
    /// 表もファイルも空だったので、作って表へ置いた。
    Generated,
    /// 表に届かず、ファイルの鍵で動く。
    FileOnly,
    /// 表に届かず、ファイルも無い。その場限り（再起動でログインが切れる）。
    Temporary,
}

/// 表を使って決めた鍵。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// 鍵。
    pub secret: String,
    /// どこから得たか。
    pub origin: Origin,
}

/// やり直しつきで 1 回ぶんを回す（どれも届かなければ、最後の理由の文）。
async fn with_retry<T, F, Fut>(retry: Retry, mut attempt: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, sqlx::Error>>,
{
    let attempts = retry.attempts.max(1);
    let mut last = String::new();
    for round in 1..=attempts {
        last = match tokio::time::timeout(retry.timeout, attempt()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("{:?} のうちに答えがありません", retry.timeout),
        };
        if round < attempts {
            warn!(
                "セッションの秘密鍵の表に届きません（{round}/{attempts} 回目。{:?} 後にやり直します）: {last}",
                retry.interval
            );
            tokio::time::sleep(retry.interval).await;
        }
    }
    Err(last)
}

/// 表での決め方の 1 回ぶん（表を作り、あれば読む。無ければ `candidate` を置いて読み直す）。答えは（表の鍵, この回に
/// 置いたか）。
async fn settle(
    pool: &PgPool,
    candidate: &str,
    origin: &str,
) -> Result<(String, bool), sqlx::Error> {
    sqlx::query(CREATE_TABLE_SQL).execute(pool).await?;
    let stored: Option<String> = sqlx::query_scalar(SELECT_SQL).fetch_optional(pool).await?;
    if let Some(stored) = stored {
        return Ok((stored, false));
    }
    let inserted = sqlx::query(INSERT_SQL)
        .bind(candidate)
        .bind(origin)
        .execute(pool)
        .await?;
    let stored: Option<String> = sqlx::query_scalar(SELECT_SQL).fetch_optional(pool).await?;
    let stored = stored.ok_or(sqlx::Error::RowNotFound)?;
    Ok((stored, inserted.rows_affected() > 0))
}

/// 表の鍵をファイルにも置く（ファイルが無いときだけ。古い版へ戻したときに同じ鍵を読めるように）。書けなくても続ける。
fn mirror_to_file(settings_dir: &Path, secret_file: &Path, secret: &str) {
    let written =
        fs::create_dir_all(settings_dir).and_then(|()| create_exclusive(secret_file, secret));
    match written {
        Ok(()) => info!(
            "表のセッションシークレットをファイルにも書きました（古い版へ戻すときのため）: {}",
            secret_file.display()
        ),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            warn!("表のセッションシークレットをファイルに書けませんでした（表の鍵で動きます）: {e}")
        }
    }
}

/// 鍵を決める（表を使う。モジュールの説明の「表に置く」）。`env_value`・`settings_dir`・`generate` は [`resolve`] と
/// 同じ（`generate` は使うかどうかに関わらず先に 1 回だけ作る）。`pool` は `user_state_audit` の接続の束。
pub async fn resolve_shared(
    env_value: Option<&str>,
    settings_dir: &Path,
    pool: &PgPool,
    retry: Retry,
    generate: impl FnOnce() -> String,
) -> Result<Shared, Unreadable> {
    let from_env = python::strip(env_value.unwrap_or(""));
    if !from_env.is_empty() {
        return Ok(Shared {
            secret: from_env.to_string(),
            origin: Origin::Env,
        });
    }
    let secret_file = settings_dir.join(SECRET_FILENAME);
    let from_file = read_secret_file(&secret_file)?;
    let generated = generate();
    let (candidate, origin) = match from_file.as_deref() {
        Some(existing) => (existing, ORIGIN_FILE),
        None => (generated.as_str(), ORIGIN_GENERATED),
    };
    let settled = with_retry(retry, move || settle(pool, candidate, origin)).await;
    match settled {
        Ok((stored, placed)) => {
            let origin = match (placed, from_file.is_some()) {
                (false, _) => Origin::Table,
                (true, true) => Origin::ImportedFile,
                (true, false) => Origin::Generated,
            };
            match origin {
                Origin::ImportedFile => info!(
                    "セッションシークレットをファイルから表（admin_session_secret）へ取り込みました: {}",
                    secret_file.display()
                ),
                Origin::Generated => {
                    info!(
                        "セッションシークレットを生成して表（admin_session_secret）に保存しました"
                    );
                }
                _ => {}
            }
            if from_file.is_none() {
                mirror_to_file(settings_dir, &secret_file, &stored);
            }
            Ok(Shared {
                secret: stored,
                origin,
            })
        }
        Err(reason) => match from_file {
            Some(existing) => {
                warn!(
                    "セッションシークレットの表に届きません（{reason}）。ファイルの鍵で動きます: {}",
                    secret_file.display()
                );
                Ok(Shared {
                    secret: existing,
                    origin: Origin::FileOnly,
                })
            }
            None => {
                error!(
                    "セッションシークレットの表に届かず（{reason}）、ファイルもありません。一時キーで動きます\
                     （再起動でセッションが失効します。Postgres に届くようになったら管理画面を起こし直してください）。"
                );
                Ok(Shared {
                    secret: generated,
                    origin: Origin::Temporary,
                })
            }
        },
    }
}

/// OS の乱数で `secrets.token_hex(nbytes)`（小文字の 16 進）。乱数が取れなければ止まる（Python も例外で落ちる）。
pub fn token_hex(nbytes: usize) -> String {
    let mut bytes = vec![0u8; nbytes];
    if let Err(e) = getrandom::fill(&mut bytes) {
        panic!("OS の乱数を取れません: {e}");
    }
    hex_lower(&bytes)
}

/// バイトを小文字の 16 進に。
pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed() -> String {
        "f".repeat(64)
    }

    /// 環境変数は前後の空白を落として使い、空白だけなら無いものとしてファイルへ進むこと。
    #[test]
    fn the_environment_wins_unless_blank() {
        let dir = tempfile::tempdir().unwrap();
        let got = resolve(Some("  env-secret  "), dir.path(), fixed).unwrap();
        assert_eq!(got.secret, "env-secret");
        assert_eq!(got.source, Source::Env);
        let got = resolve(Some("   "), dir.path(), fixed).unwrap();
        assert_eq!(got.source, Source::Generated);
    }

    /// 作った鍵をファイルに書き、次は同じものを読むこと（再起動してもログインが切れない）。
    #[test]
    fn a_generated_secret_is_kept_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = resolve(None, &dir.path().join("a/b"), fixed).unwrap();
        assert_eq!(first.source, Source::Generated);
        let second = resolve(None, &dir.path().join("a/b"), || "x".repeat(64)).unwrap();
        assert_eq!(
            second,
            Resolved {
                secret: fixed(),
                source: Source::File
            }
        );
    }

    /// 短すぎるファイルは使わず、上書きもせず、その場限りの鍵になること。改行は \n にそろえてから数えること。
    #[test]
    fn a_short_file_gives_a_temporary_secret() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SECRET_FILENAME), "short").unwrap();
        let got = resolve(None, dir.path(), fixed).unwrap();
        assert_eq!(got.source, Source::Temporary);
        assert_eq!(
            std::fs::read(dir.path().join(SECRET_FILENAME)).unwrap(),
            b"short"
        );
        std::fs::write(
            dir.path().join(SECRET_FILENAME),
            format!("{}\r\n{}", "a".repeat(20), "b".repeat(20)),
        )
        .unwrap();
        let got = resolve(None, dir.path(), fixed).unwrap();
        assert_eq!(
            got.secret,
            format!("{}\n{}", "a".repeat(20), "b".repeat(20))
        );
    }

    /// UTF-8 でないファイルでは起動しないこと（Python と同じ）。
    #[test]
    fn a_file_that_is_not_utf8_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SECRET_FILENAME), b"\xff\xfe abc").unwrap();
        assert!(resolve(None, dir.path(), fixed).is_err());
    }

    /// 表の文の形: 1 行だけの表で、置く文は先に置かれていたら何もしない（2 台が同時に起きても 1 つに決まる）。表は
    /// 無ければ作る（Bot と管理画面のほかの表と同じく、最初に使うときに作る）。
    #[test]
    fn the_table_keeps_a_single_row_and_never_overwrites() {
        assert!(CREATE_TABLE_SQL.starts_with("CREATE TABLE IF NOT EXISTS admin_session_secret ("));
        assert!(CREATE_TABLE_SQL.contains("id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1)"));
        assert!(CREATE_TABLE_SQL.contains("secret text NOT NULL"));
        assert!(INSERT_SQL.ends_with("ON CONFLICT (id) DO NOTHING"));
        assert!(!INSERT_SQL.contains("DO UPDATE"));
        assert_eq!(
            SELECT_SQL,
            "SELECT secret FROM admin_session_secret WHERE id = 1"
        );
    }

    /// 起動のときのやり直しは、全部届かなくても 20 秒より前に諦める（起動を長く止めない）。
    #[test]
    fn the_startup_retry_gives_up_quickly() {
        let retry = Retry::STARTUP;
        let worst = retry.timeout * retry.attempts + retry.interval * (retry.attempts - 1);
        assert!(retry.attempts >= 2, "{retry:?}");
        assert!(worst < Duration::from_secs(20), "{worst:?}");
    }

    /// 16 進は小文字で、バイトの 2 倍の長さであること。
    #[test]
    fn tokens_are_lower_hex() {
        assert_eq!(hex_lower(&[0x00, 0xab, 0x0f]), "00ab0f");
        let token = token_hex(32);
        assert_eq!(token.len(), 64);
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }
}
