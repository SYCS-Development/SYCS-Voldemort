//! データベースの接続先。Python の `services/user_state_db.py` と同じ順で組み立てる。
//!
//! Bot と管理画面が共有する `user_state_audit`（設定・Bot への依頼・利用者状態）へ
//! つなぐ。移行中は Python と Rust が同じデータベースを使うので、同じ環境変数から
//! 同じ接続先を組み立てないと、片方だけ別のデータベースを見て食い違う。
//!
//! 優先順:
//!   1. `USER_STATE_POSTGRES_DSN` があれば、そのまま使う（ドライバ名だけ落とす）
//!   2. 各要素を `USER_STATE_POSTGRES_*` → `POSTGRES_*` → 既定値の順に拾う
//!      パスワードは `*_PASSWORD` → `*_PASSWORD_FILE`（Docker secret）の順
//!
//! Python と違うところ: 空文字は「未設定」として扱う（envutil の規則）。Python の
//! user_state_db はユーザー名・ホスト・ポートを素の `os.getenv` で読むので、空文字の
//! ときに既定値へ倒れない。本番の compose はどれも値を入れているので、食い違わない。
//!
//! もう 1 つ、プロセスをまたいで受け渡す状態の DB（`sycs_runtime`）への接続先と束も、ここで組み立てる
//! （[`runtime_url`]・[`runtime_pool`]。Python には無い）。

use std::fs;
use std::time::Duration;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::warn;

use crate::env::Env;

pub mod djaudio;

/// URL の userinfo に入れるときに逃がす文字（RFC 3986 の userinfo で使えないもの）。
const USERINFO: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b':')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// `*_FILE` の環境変数が指すファイルからパスワードを読む。
///
/// パスが指定されているのに読めないのは設定の誤りなので、理由を警告に残す。
/// 黙って次の候補（最後は既定の "postgres"）へ倒れると、なぜつながらないのかが
/// 分からなくなる。
///
/// 公開サイトの接続先（`apps/web` の `db::database_url`。`POSTGRES_PASSWORD_FILE`）も同じ読み方をする。
pub fn read_secret_file(path: Option<String>) -> Option<String> {
    let path = path?;
    match fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Err(e) => {
            warn!("シークレットファイルを読めませんでした（無い扱いにします） {path}: {e}");
            None
        }
    }
}

/// `user_state_audit` への接続先（`postgresql://…`）。
pub fn user_state_url(env: &Env) -> String {
    if let Some(dsn) = env.raw("USER_STATE_POSTGRES_DSN") {
        return without_driver(&dsn);
    }
    let db = env.string("USER_STATE_POSTGRES_DB", "user_state_audit");
    url_from_parts(env, Some("USER_STATE_POSTGRES"), &db)
}

/// プロセスをまたいで受け渡す状態の DB（`sycs_runtime`）の名前の既定。`RUNTIME_POSTGRES_DB` で変えられる。
pub const RUNTIME_DB_DEFAULT: &str = "sycs_runtime";

/// [`runtime_pool`] の束の大きさ。小さくしておく（担当の advisory lock〔[`crate::leader`]〕を取ったプロセスは、1 本を
/// 持ち続ける。残りで受け渡しの読み書きをする）。
pub const RUNTIME_POOL_MAX_CONNECTIONS: u32 = 3;

/// [`runtime_pool`] で、空きの接続を待つ上限。
const RUNTIME_POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// プロセスをまたいで受け渡す状態の DB（`sycs_runtime`。コンテナ同士がファイルで受け渡していたものの置き場。
/// docs/DESIGN.ja.md）への接続先（`postgresql://…`）。
///
/// 置くのは、compose の `postgres`（`metal_prices` と `user_state_audit` と同じクラスタ）。init のコンテナ
/// （`postgres-user-state-init`）が `POSTGRES_USER` で作り、バックアップも同じ接続で取るので、ユーザー名・パスワード・
/// ホスト・ポートは共通の `POSTGRES_*`（パスワードは `POSTGRES_PASSWORD` → `POSTGRES_PASSWORD_FILE`）から拾う。
/// 変えられるのは DB の名前（`RUNTIME_POSTGRES_DB`。既定 [`RUNTIME_DB_DEFAULT`]）だけ。`USER_STATE_POSTGRES_*` は
/// 見ない（`user_state_audit` だけを別の置き場へ向けるための設定なので）。
pub fn runtime_url(env: &Env) -> String {
    let db = env.string("RUNTIME_POSTGRES_DB", RUNTIME_DB_DEFAULT);
    url_from_parts(env, None, &db)
}

/// [`runtime_url`] への接続の束（まだつながない。つなぐのは最初に使うとき）。接続先の文字が読めなければ失敗。
pub fn runtime_pool(env: &Env) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(RUNTIME_POOL_MAX_CONNECTIONS)
        .acquire_timeout(RUNTIME_POOL_ACQUIRE_TIMEOUT)
        .connect_lazy(&runtime_url(env))
}

/// 要素（ユーザー名・パスワード・ホスト・ポート）を、`own`（例 `USER_STATE_POSTGRES`）の `<own>_USER` などが
/// あればそれ、無ければ共通の `POSTGRES_*`、どちらも無ければ既定値の順に拾い、`db` へつなぐ URL にする。
/// パスワードは `<own>_PASSWORD` → `<own>_PASSWORD_FILE` → `POSTGRES_PASSWORD` → `POSTGRES_PASSWORD_FILE` の順。
/// どれも無ければパスワードを書かない（決め打ちのパスワードでは試さない。2026-12-21 に既定の `postgres` を外した。
/// 本番はどれもパスワードのファイルを渡すので、読めなければ Postgres が断り、その誤りがログに出る）。
fn url_from_parts(env: &Env, own: Option<&str>, db: &str) -> String {
    let own_raw = |suffix: &str| own.and_then(|prefix| env.raw(&format!("{prefix}_{suffix}")));
    let pick = |suffix: &str, default: &str| {
        own_raw(suffix)
            .or_else(|| env.raw(&format!("POSTGRES_{suffix}")))
            .unwrap_or_else(|| default.to_string())
    };
    let user = pick("USER", "postgres");
    let password = own_raw("PASSWORD")
        .or_else(|| read_secret_file(own_raw("PASSWORD_FILE")))
        .or_else(|| env.raw("POSTGRES_PASSWORD"))
        .or_else(|| read_secret_file(env.raw("POSTGRES_PASSWORD_FILE")))
        .unwrap_or_default();
    let host = pick("HOST", "localhost");
    let port = pick("PORT", "5432");
    format!(
        "postgresql://{}@{host}:{port}/{db}",
        credentials(&user, &password)
    )
}

/// URL の userinfo（`ユーザー名:パスワード`。逃がしたもの）。パスワードが空なら `:` ごと書かない。
pub fn credentials(user: &str, password: &str) -> String {
    if password.is_empty() {
        userinfo(user)
    } else {
        format!("{}:{}", userinfo(user), userinfo(password))
    }
}

/// URL の userinfo（ユーザー名・パスワード）に入れる文字を逃がす（`@`・`:`・`/`・空白などを `%XX` に）。
pub fn userinfo(text: &str) -> String {
    utf8_percent_encode(text, USERINFO).to_string()
}

/// `postgresql+asyncpg://…` のような SQLAlchemy のドライバ指定を落とす。
///
/// Python 側の DSN は SQLAlchemy の形で書かれていることがある。同じ値を Rust でも
/// 使えるように、スキームの `+ドライバ` だけを外す。
pub fn without_driver(dsn: &str) -> String {
    match dsn.split_once("://") {
        Some((scheme, rest)) => {
            let base = scheme.split('+').next().unwrap_or(scheme);
            format!("{base}://{rest}")
        }
        None => dsn.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Write;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Env::from_fn(move |key| map.get(key).cloned())
    }

    /// 本番の compose と同じ渡し方（共通の POSTGRES_* とパスワードファイル）で組み立てられること。
    #[test]
    fn the_production_compose_settings_build_the_shared_database_url() {
        let mut secret = tempfile::NamedTempFile::new().unwrap();
        writeln!(secret, "s3cretPassw0rd").unwrap();
        let e = env(&[
            ("POSTGRES_HOST", "postgres"),
            ("POSTGRES_PORT", "5432"),
            ("POSTGRES_USER", "metal_user"),
            ("POSTGRES_PASSWORD_FILE", secret.path().to_str().unwrap()),
            ("USER_STATE_POSTGRES_DB", "user_state_audit"),
        ]);
        assert_eq!(
            user_state_url(&e),
            "postgresql://metal_user:s3cretPassw0rd@postgres:5432/user_state_audit"
        );
    }

    /// 専用の USER_STATE_POSTGRES_* が共通の POSTGRES_* より優先されること。
    #[test]
    fn the_dedicated_settings_win_over_the_shared_ones() {
        let e = env(&[
            ("POSTGRES_HOST", "shared"),
            ("USER_STATE_POSTGRES_HOST", "dedicated"),
            ("POSTGRES_PASSWORD", "shared-pw"),
            ("USER_STATE_POSTGRES_PASSWORD", "dedicated-pw"),
        ]);
        assert_eq!(
            user_state_url(&e),
            "postgresql://postgres:dedicated-pw@dedicated:5432/user_state_audit"
        );
    }

    /// DSN が渡されたら、そのまま使い、SQLAlchemy のドライバ指定だけ落とすこと。
    #[test]
    fn a_dsn_is_used_as_is_without_the_sqlalchemy_driver() {
        let e = env(&[("USER_STATE_POSTGRES_DSN", "postgresql+asyncpg://u:p@h:1/d")]);
        assert_eq!(user_state_url(&e), "postgresql://u:p@h:1/d");
    }

    /// 記号を含むパスワードが URL を壊さないこと（@ や : がそのまま入ると別の意味になる）。
    #[test]
    fn symbols_in_the_password_are_escaped() {
        let e = env(&[("POSTGRES_PASSWORD", "a@b:c/d")]);
        assert_eq!(
            user_state_url(&e),
            "postgresql://postgres:a%40b%3Ac%2Fd@localhost:5432/user_state_audit"
        );
    }

    /// パスワードファイルが読めなければ次の候補へ進むこと（理由は警告に残す）。
    #[test]
    fn an_unreadable_password_file_falls_through_to_the_next_source() {
        // USER_STATE_POSTGRES_PASSWORD_FILE は POSTGRES_PASSWORD より先に見る候補。
        // それが読めないときに、黙って止まらず次の候補へ進むこと。
        let e = env(&[
            ("USER_STATE_POSTGRES_PASSWORD_FILE", "/does/not/exist"),
            ("POSTGRES_PASSWORD", "from-env"),
        ]);
        assert!(user_state_url(&e).contains(":from-env@"));
    }

    /// 受け渡しの DB は、本番の compose と同じ渡し方（共通の POSTGRES_* とパスワードファイル）で、同じクラスタの
    /// sycs_runtime へつなぐこと。
    #[test]
    fn the_runtime_database_is_on_the_shared_cluster() {
        let mut secret = tempfile::NamedTempFile::new().unwrap();
        writeln!(secret, "s3cretPassw0rd").unwrap();
        let e = env(&[
            ("POSTGRES_HOST", "postgres"),
            ("POSTGRES_PORT", "5432"),
            ("POSTGRES_USER", "metal_user"),
            ("POSTGRES_PASSWORD_FILE", secret.path().to_str().unwrap()),
            ("USER_STATE_POSTGRES_DB", "user_state_audit"),
        ]);
        assert_eq!(
            runtime_url(&e),
            "postgresql://metal_user:s3cretPassw0rd@postgres:5432/sycs_runtime"
        );
    }

    /// 受け渡しの DB は、名前だけ RUNTIME_POSTGRES_DB で変えられ、user_state_audit 専用の設定（DSN・ホスト・
    /// パスワード）は見ないこと。
    #[test]
    fn the_runtime_database_ignores_the_user_state_settings() {
        let e = env(&[
            ("RUNTIME_POSTGRES_DB", "runtime_b"),
            ("POSTGRES_HOST", "shared"),
            ("POSTGRES_PASSWORD", "a@b"),
            ("USER_STATE_POSTGRES_DSN", "postgresql://u:p@elsewhere:1/d"),
            ("USER_STATE_POSTGRES_HOST", "dedicated"),
            ("USER_STATE_POSTGRES_PASSWORD", "dedicated-pw"),
        ]);
        assert_eq!(
            runtime_url(&e),
            "postgresql://postgres:a%40b@shared:5432/runtime_b"
        );
        // 何も無ければ既定（user_state_url と同じ既定の要素）。
        assert_eq!(
            runtime_url(&env(&[])),
            "postgresql://postgres@localhost:5432/sycs_runtime"
        );
    }

    /// 受け渡しの DB の束は、つながずに作れて、大きさが小さいこと。
    #[tokio::test]
    async fn the_runtime_pool_is_small_and_lazy() {
        let e = env(&[("POSTGRES_HOST", "127.0.0.1"), ("POSTGRES_PORT", "9")]);
        let pool = runtime_pool(&e).unwrap();
        assert_eq!(pool.options().get_max_connections(), 3);
        assert_eq!(pool.size(), 0);
        pool.close().await;
    }
}
