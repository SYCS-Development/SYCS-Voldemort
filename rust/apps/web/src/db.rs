//! 公開サイトの Postgres（`metal_prices`）への接続の束と、表の版（Alembic の印）の確かめ。Python の `webapp/db.py`
//! （`_build_database_url`・`create_async_engine(…)`・`init_db`）。計画の 1.7。
//!
//! 接続先（[`database_url`]）は Python の `_build_database_url` と同じ順:
//!
//! 1. `POSTGRES_DSN` があれば、そのまま（SQLAlchemy のドライバ指定 `+asyncpg` だけ落とす）
//! 2. 無ければ `POSTGRES_USER`（既定 postgres）・`POSTGRES_PASSWORD` → `POSTGRES_PASSWORD_FILE` の中身（既定
//!    postgres）・`POSTGRES_HOST`（localhost）・`POSTGRES_PORT`（5432）・`POSTGRES_DB`（metal_prices）
//!
//! **sycs-core の `user_state_url`（`USER_STATE_POSTGRES_*` が先、既定の DB は user_state_audit）とは順も既定も
//! 違う**ので、別に組み立てる（パスワードのファイルの読み方と、URL の逃がし方は sycs-core のものを使う）。
//!
//! 束の大きさは Python と同じ環境変数・既定・下限（[`PoolConfig`]）。`pool_pre_ping` は sqlx の既定
//! （`test_before_acquire`）と同じ。つなぐのは最初に使うとき（起動のときに Postgres が落ちていても、Web は立ち上がって
//! `/health` に答える）。
//!
//! 起動のときに表を揃える（[`startup_schema_check`]。Python の `init_db`）。表を作るのは [`crate::schema::ensure`]
//! （空の DB にだけ、Alembic の `0005` と同じ形の表を作る。Python を破棄するので、Alembic は使わない）。ここは
//! `alembic_version` を読む（[`check_schema`]）。[`EXPECTED_REVISION`] でなければ（作れない DB も）、定期の仕事を
//! 動かさずにログに残す（定期の仕事は、これが真のときだけ始める）。API は版にかかわらず答える。
//!
//! Python と違うところ:
//!
//! - 空の環境変数は「未設定」として扱う（sycs-core の `Env` の規則。Python は `POSTGRES_DSN` と `POSTGRES_PASSWORD`
//!   だけ空を未設定にし、ほかは空の文字のまま使う）。本番の compose はどれも値を入れている
//! - ユーザー名とパスワードは URL の userinfo の決まりで逃がす（Python は `quote_plus` で空白を `+` にし、SQLAlchemy は
//!   `+` を戻さないので、空白を含むパスワードではつながらない。Rust はつながる）
//! - Python は起動のときに移行が流せなければ Web ごと起動しない。Rust は起動して、定期の仕事だけを止める

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::{PgConnection, PgPool};
use sycs_core::db::{read_secret_file, userinfo, without_driver};
use sycs_core::env::Env;
use tracing::{error, info};

use crate::schema::{self, Setup};

/// Rust の Web が知っている表の版（Alembic の head。`migrations/versions/0005_forecast_baseline.py`）。
pub const EXPECTED_REVISION: &str = "0005";

/// `alembic_version` があるか（search_path の中で。無い表を読んで誤りにしないため、先に確かめる）。
const ALEMBIC_TABLE_SQL: &str = "SELECT to_regclass('alembic_version') IS NOT NULL";
/// 表の版（ふつうは 1 行。枝分かれした移行なら 2 行以上）。
const ALEMBIC_VERSION_SQL: &str =
    "SELECT version_num::text FROM alembic_version ORDER BY version_num";

/// `metal_prices` への接続先（`postgresql://…`）。
pub fn database_url(env: &Env) -> String {
    if let Some(dsn) = env.raw("POSTGRES_DSN") {
        return without_driver(&dsn);
    }
    let user = env.string("POSTGRES_USER", "postgres");
    let password = env
        .raw("POSTGRES_PASSWORD")
        .or_else(|| read_secret_file(env.raw("POSTGRES_PASSWORD_FILE")))
        .unwrap_or_else(|| "postgres".to_string());
    let host = env.string("POSTGRES_HOST", "localhost");
    let port = env.string("POSTGRES_PORT", "5432");
    let db = env.string("POSTGRES_DB", "metal_prices");
    format!(
        "postgresql://{}:{}@{host}:{port}/{db}",
        userinfo(&user),
        userinfo(&password)
    )
}

/// 接続の束の大きさ（Python の `create_async_engine` の引数）。
///
/// | Python | 環境変数 | 既定 | 下限 | sqlx |
/// |---|---|---|---|---|
/// | `pool_size` ＋ `max_overflow` | `DB_POOL_SIZE` ＋ `DB_MAX_OVERFLOW` | 5 ＋ 10 | 1・0 | `max_connections` |
/// | `pool_timeout` | `DB_POOL_TIMEOUT` | 30 秒 | 5 | `acquire_timeout` |
/// | `pool_recycle` | `DB_POOL_RECYCLE` | 1800 秒 | 60 | `max_lifetime` |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolConfig {
    /// 束の数（`pool_size + max_overflow`）。
    pub max_connections: u32,
    /// 束が空くのを待つ時間（`pool_timeout`）。
    pub acquire_timeout: Duration,
    /// 1 本を使い回す時間（`pool_recycle`）。
    pub max_lifetime: Duration,
}

/// 秒を時間に（負は来ない。下限が 5 と 60）。
fn seconds(value: i64) -> Duration {
    Duration::from_secs(u64::try_from(value).unwrap_or_default())
}

impl PoolConfig {
    /// 環境変数から（Python の `env_int("DB_POOL_SIZE", 5, minimum=1)` などと同じ読み方）。
    pub fn from_env(env: &Env) -> Self {
        let size = env.int("DB_POOL_SIZE", 5, Some(1), None);
        let overflow = env.int("DB_MAX_OVERFLOW", 10, Some(0), None);
        let timeout = env.int("DB_POOL_TIMEOUT", 30, Some(5), None);
        let recycle = env.int("DB_POOL_RECYCLE", 1800, Some(60), None);
        let connections = size.saturating_add(overflow);
        Self {
            max_connections: u32::try_from(connections).unwrap_or(u32::MAX),
            acquire_timeout: seconds(timeout),
            max_lifetime: seconds(recycle),
        }
    }
}

/// 接続の束を作る（まだつながない）。接続先の文字が読めなければ失敗。
pub fn connect_lazy(env: &Env) -> Result<PgPool, sqlx::Error> {
    let config = PoolConfig::from_env(env);
    PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(config.acquire_timeout)
        .max_lifetime(config.max_lifetime)
        .connect_lazy(&database_url(env))
}

/// 表の版を確かめた答え。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaCheck {
    /// `alembic_version` が [`EXPECTED_REVISION`] の 1 行だけ。
    Current,
    /// `alembic_version` が無い（移行が 1 回も流れていない）。
    Missing,
    /// ほかの版（古い・新しい・空・2 行以上。読んだ版を並べたもの）。
    Other(Vec<String>),
}

impl SchemaCheck {
    /// 定期の仕事（取り込み・修復・予測・配信）を動かしてよいか。
    pub fn allows_jobs(&self) -> bool {
        matches!(self, Self::Current)
    }
}

/// `alembic_version` を読む（読むだけ。表は作らない）。
pub async fn check_schema(pool: &PgPool) -> Result<SchemaCheck, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    check_schema_on(&mut conn).await
}

/// 渡された接続で `alembic_version` を読む（表を作るときは、ロックを取ったトランザクションの中で読み直すため）。
pub(crate) async fn check_schema_on(conn: &mut PgConnection) -> Result<SchemaCheck, sqlx::Error> {
    let exists: bool = sqlx::query_scalar(ALEMBIC_TABLE_SQL)
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(SchemaCheck::Missing);
    }
    let versions: Vec<String> = sqlx::query_scalar(ALEMBIC_VERSION_SQL)
        .fetch_all(&mut *conn)
        .await?;
    if versions == [EXPECTED_REVISION] {
        Ok(SchemaCheck::Current)
    } else {
        Ok(SchemaCheck::Other(versions))
    }
}

/// 起動のときの確かめ（Python の `init_db`）。表を揃え（[`schema::ensure`]。空の DB なら作る）、版をログに残し、
/// 定期の仕事を動かしてよいかを返す（読めなければ動かさない）。
pub async fn startup_schema_check(pool: &PgPool) -> bool {
    let setup = match schema::ensure(pool).await {
        Ok(setup) => setup,
        Err(e) => {
            error!("DB の表の版を確かめられませんでした（{e}）。定期の仕事を動かしません。");
            return false;
        }
    };
    match &setup {
        Setup::Current => {
            info!("DB の表の版は {EXPECTED_REVISION} です（Alembic）。定期の仕事を動かせます。");
        }
        Setup::Created => {
            info!(
                "空の DB だったので、表を作って版を {EXPECTED_REVISION} にしました。定期の仕事を動かせます。"
            );
        }
        Setup::Other(found) => {
            error!(
                "DB の表の版が {found:?} です（Rust の Web が知っているのは {EXPECTED_REVISION}）。定期の仕事を動かしません。"
            );
        }
        Setup::Partial(found) => {
            error!(
                "DB に alembic_version がありません（移行が流れていない）が、相場の表の一部（{found:?}）があります。形の分からない表には触らないので、定期の仕事を動かしません。表を確かめてください（docs/UPGRADE.ja.md の 8.）。"
            );
        }
    }
    setup.allows_jobs()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Write;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Env::from_fn(move |key| map.get(key).cloned())
    }

    /// 既定と、本番の compose と同じ渡し方（共通の POSTGRES_* とパスワードのファイル）。
    #[test]
    fn the_url_is_built_like_webapp_db() {
        assert_eq!(
            database_url(&env(&[])),
            "postgresql://postgres:postgres@localhost:5432/metal_prices"
        );
        let mut secret = tempfile::NamedTempFile::new().unwrap();
        writeln!(secret, "s3cretPassw0rd").unwrap();
        let compose = env(&[
            ("POSTGRES_HOST", "postgres"),
            ("POSTGRES_PORT", "5432"),
            ("POSTGRES_DB", "metal_prices"),
            ("POSTGRES_USER", "metal_user"),
            ("POSTGRES_PASSWORD_FILE", secret.path().to_str().unwrap()),
            ("USER_STATE_POSTGRES_DB", "user_state_audit"),
            ("USER_STATE_POSTGRES_HOST", "elsewhere"),
        ]);
        assert_eq!(
            database_url(&compose),
            "postgresql://metal_user:s3cretPassw0rd@postgres:5432/metal_prices"
        );
        let python = include_str!("../../../../webapp/db.py");
        for line in [
            "dsn = os.getenv(\"POSTGRES_DSN\")",
            "quote_plus(os.getenv(\"POSTGRES_USER\", \"postgres\"))",
            "os.getenv(\"POSTGRES_PASSWORD\") or _read_secret_file(os.getenv(\"POSTGRES_PASSWORD_FILE\")) or \"postgres\"",
            "host = os.getenv(\"POSTGRES_HOST\", \"localhost\")",
            "port = os.getenv(\"POSTGRES_PORT\", \"5432\")",
            "db_name = os.getenv(\"POSTGRES_DB\", \"metal_prices\")",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }

    /// DSN はそのまま（SQLAlchemy のドライバ指定だけ落とす）。パスワードは環境変数がファイルより先。記号は逃がす。
    #[test]
    fn the_dsn_wins_and_symbols_are_escaped() {
        let dsn = env(&[
            ("POSTGRES_DSN", "postgresql+asyncpg://u:p@h:1/d"),
            ("POSTGRES_HOST", "ignored"),
        ]);
        assert_eq!(database_url(&dsn), "postgresql://u:p@h:1/d");
        let symbols = env(&[
            ("POSTGRES_PASSWORD", "a@b:c/d e"),
            ("POSTGRES_PASSWORD_FILE", "/does/not/exist"),
        ]);
        assert_eq!(
            database_url(&symbols),
            "postgresql://postgres:a%40b%3Ac%2Fd%20e@localhost:5432/metal_prices"
        );
        let unreadable = env(&[("POSTGRES_PASSWORD_FILE", "/does/not/exist")]);
        assert!(database_url(&unreadable).contains(":postgres@"));
    }

    /// 束の大きさの既定と下限が Python の webapp/db.py と同じこと。
    #[test]
    fn the_pool_follows_webapp_db() {
        let defaults = PoolConfig::from_env(&env(&[]));
        assert_eq!(defaults.max_connections, 15);
        assert_eq!(defaults.acquire_timeout, Duration::from_secs(30));
        assert_eq!(defaults.max_lifetime, Duration::from_secs(1800));
        let floored = PoolConfig::from_env(&env(&[
            ("DB_POOL_SIZE", "0"),
            ("DB_MAX_OVERFLOW", "-3"),
            ("DB_POOL_TIMEOUT", "1"),
            ("DB_POOL_RECYCLE", "10"),
        ]));
        assert_eq!(floored.max_connections, 1);
        assert_eq!(floored.acquire_timeout, Duration::from_secs(5));
        assert_eq!(floored.max_lifetime, Duration::from_secs(60));
        let python = include_str!("../../../../webapp/db.py");
        for line in [
            "env_int(\"DB_POOL_SIZE\", 5, minimum=1)",
            "env_int(\"DB_MAX_OVERFLOW\", 10, minimum=0)",
            "env_int(\"DB_POOL_TIMEOUT\", 30, minimum=5)",
            "env_int(\"DB_POOL_RECYCLE\", 1800, minimum=60)",
            "pool_pre_ping=True",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }

    /// Postgres に届かなければ、版を確かめられず、定期の仕事を動かさないこと（起動は止めない）。
    #[tokio::test]
    async fn an_unreachable_database_stops_the_jobs() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgresql://fixture:fixture@127.0.0.1:9/fixture")
            .unwrap();
        assert!(check_schema(&pool).await.is_err());
        assert!(!startup_schema_check(&pool).await);
    }

    /// `"…"` の中身（`marker` のすぐあと）。
    fn quoted_after(text: &str, marker: &str) -> Option<String> {
        let rest = &text[text.find(marker)? + marker.len()..];
        let rest = rest.strip_prefix('"')?;
        Some(rest[..rest.find('"')?].to_string())
    }

    /// [`EXPECTED_REVISION`] が、migrations/versions のどの移行からも「前の版」にされていない、ただ 1 つの版
    /// （Alembic の head）であること。移行を足したら、ここが落ちる（Rust の読み方を確かめてから版を上げる）。
    #[test]
    fn the_expected_revision_is_the_alembic_head() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../migrations/versions");
        let mut revisions = Vec::new();
        let mut parents = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("py") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let revision = quoted_after(&text, "\nrevision: str = ");
            revisions.push(revision.unwrap_or_else(|| panic!("{} に版が無い", path.display())));
            if let Some(parent) = quoted_after(&text, "\ndown_revision: Union[str, None] = ") {
                parents.push(parent);
            }
        }
        let heads: Vec<String> = revisions
            .into_iter()
            .filter(|revision| !parents.contains(revision))
            .collect();
        assert_eq!(heads, [EXPECTED_REVISION]);
        assert!(SchemaCheck::Current.allows_jobs());
        assert!(!SchemaCheck::Missing.allows_jobs());
        assert!(!SchemaCheck::Other(vec!["0004".to_string()]).allows_jobs());
    }
}
