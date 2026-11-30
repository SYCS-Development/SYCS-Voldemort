//! 相場の DB（`metal_prices`）の表の形と、空の DB に表を作る口。Python の `webapp/db.py` の `init_db`（advisory lock で
//! 直列にして `alembic upgrade head`）と、`migrations/versions/0001〜0005`。
//!
//! Python を破棄する（本人の決め。2026-11-30）ので、相場の DB の表の持ち主は Rust の Web になった。Alembic は使わない。
//! 表の形は、**Alembic の 0001〜0005 を順に流したあとと、列の並びまで同じ**（0004・0005 が足した列は後ろ。型・NULL・
//! 既定値・主キー・一意の制約の名前・索引の名前・`SERIAL` のシーケンスの持ち方まで）。同じことは、基準
//! `tests/fixtures/schema/`（空の Postgres に本物の Alembic で作った表の形）と `tests/schema_golden.rs` が比べている。
//! テストの表も、この [`DDL`] で作る（同じ表の文を 2 か所に置くと食い違う）。
//!
//! 起動のとき（[`ensure`]。背景の処理の最初と、DB の誤りでの自己修復）:
//!
//! | DB | すること |
//! |---|---|
//! | `alembic_version` が [`EXPECTED_REVISION`] | 何もしない（版を読むだけ。ロックも取らない。いまの本番） |
//! | `alembic_version` がほかの版 | 何もしない。定期の仕事を動かさない |
//! | `alembic_version` が無く、Alembic の表が 1 つも無い（空の DB） | 表を全部作り、版に `0005` を入れる（1 つのトランザクション） |
//! | `alembic_version` が無いのに、Alembic の表が一部ある | 何もしない。定期の仕事を動かさない |
//!
//! **本番の DB（Alembic が作った `0005`）には、1 行も 1 列も書かない。** 読むのは `alembic_version` だけで、DDL は
//! 流さない。版の印（`alembic_version` の表と値 `0005`）は Alembic と同じ名前・同じ形にする（Python の版に戻したときに、
//! Alembic が「もう最新」と読める）。
//!
//! 作るときは、Python と同じ advisory lock（[`MIGRATION_ADVISORY_LOCK_KEY`]。Rust はトランザクションの中で取る）で
//! 直列にする。Web を 2 つ同時に起動しても（Python の Web と Rust の Web でも）、片方が待ってから「もうある」と読む。
//!
//! Python と変えたところ:
//!
//! - 0002 が相場の DB にも作る `user_state_current`・`user_state_event`（[`NOT_CREATED`]）は作らない。どのアプリも、
//!   この DB の 2 つを使っていない（利用者の状態は `user_state_audit` の DB に書く）。「表が一部ある」の見分けには数える
//! - `alembic_version` が無いのに `metal_price_daily` がある古い DB（`create_all` の時代）に、Python は `0001` を stamp
//!   してから上げていた。本番はもう `0005` なので移さない（触らずに、定期の仕事を止めてログに残す）
//! - 版を進める口（列を足すなど）は無い。`0005` より新しい形が要るときは、ここに足す
//! - ロックは、空くまで待つ（Python と同じく上限なし）。止まったまま鍵を持つ相手がいると、定期の仕事は始まらない
//!   （API は答える）

use sqlx::{PgConnection, PgPool};

use crate::db::{self, EXPECTED_REVISION, SchemaCheck};

/// 表を作る役を直列にする advisory lock の鍵。Python の `webapp/db.py` の `DB_MIGRATION_ADVISORY_LOCK_KEY`。
///
/// **Python と同じ値であること**（違うと、Python の Web の移行と Rust の Web が同時に表を作りに行く）。定期の仕事の
/// 鍵（[`crate::background::SCHEDULER_ADVISORY_LOCK_KEY`]）とは別。
pub const MIGRATION_ADVISORY_LOCK_KEY: i64 = 721_045_777;

/// 版の印の表（Alembic の既定の名前）。
pub const VERSION_TABLE: &str = "alembic_version";

/// 版の印の表を作る文。Alembic 1.20.1 の `DefaultImpl.version_table_impl` と同じ形（`version_num VARCHAR(32) NOT NULL`
/// と、主キー `alembic_version_pkc`）。
pub const VERSION_TABLE_DDL: &str = "CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL, \
    CONSTRAINT alembic_version_pkc PRIMARY KEY (version_num))";

/// Rust の Web が作る表（作る順。0001 の 5 つに、0003 の `forecast_accuracy_log` が続く）。
pub const TABLES: &[&str] = &[
    "metal_price_daily",
    "push_subscription",
    "notification_dispatch",
    "weekly_forecast_meta",
    "weekly_forecast_daily",
    "forecast_accuracy_log",
];

/// Alembic の 0002 が相場の DB にも作るが、Rust の Web は作らない表（モジュールの説明の「変えたところ」）。
pub const NOT_CREATED: &[&str] = &["user_state_current", "user_state_event"];

/// 表と索引を作る文（[`TABLES`] の順。Alembic の 0001〜0005 を流したあとと同じ形で、0004・0005 が足した列は後ろ）。
///
/// `IF NOT EXISTS` は付けない。空の DB にだけ流す（[`ensure`]）ので、1 つでもあれば失敗してトランザクションごと
/// 取り消される（付けると、形の違う古い表を黙って残したまま版だけを入れる）。
pub const DDL: &[&str] = &[
    // 0001
    "CREATE TABLE metal_price_daily (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     metal_code VARCHAR(16) NOT NULL, snapshot_date DATE NOT NULL, price_per_gram NUMERIC(18, 4) NOT NULL, \
     delta_from_previous NUMERIC(18, 4), created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     PRIMARY KEY (id), CONSTRAINT uq_metal_price_daily_key_date UNIQUE (metal_key, snapshot_date))",
    "CREATE INDEX ix_metal_price_daily_snapshot_date ON metal_price_daily (snapshot_date)",
    "CREATE INDEX ix_metal_price_daily_metal_key_date ON metal_price_daily (metal_key, snapshot_date)",
    "CREATE TABLE push_subscription (id SERIAL NOT NULL, endpoint VARCHAR(1024) NOT NULL, \
     p256dh_key VARCHAR(512) NOT NULL, auth_key VARCHAR(512) NOT NULL, user_agent VARCHAR(512), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_push_subscription_endpoint UNIQUE (endpoint))",
    "CREATE INDEX ix_push_subscription_created_at ON push_subscription (created_at)",
    "CREATE TABLE notification_dispatch (id SERIAL NOT NULL, notification_type VARCHAR(64) NOT NULL, \
     snapshot_date DATE NOT NULL, detail VARCHAR(255), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id), \
     CONSTRAINT uq_notification_dispatch_type_date UNIQUE (notification_type, snapshot_date))",
    "CREATE INDEX ix_notification_dispatch_created_at ON notification_dispatch (created_at)",
    "CREATE TABLE weekly_forecast_meta (id SERIAL NOT NULL, as_of_date DATE NOT NULL, \
     generated_at TIMESTAMP WITH TIME ZONE NOT NULL, horizon_days INTEGER NOT NULL, \
     model_name VARCHAR(64) NOT NULL, model_description VARCHAR(255) NOT NULL, \
     usd_jpy_available BOOLEAN NOT NULL, usd_jpy_source VARCHAR(64) NOT NULL, usd_jpy_latest NUMERIC(18, 6), \
     usd_jpy_weekly_change_pct NUMERIC(18, 6), news_available BOOLEAN NOT NULL, news_source VARCHAR(64) NOT NULL, \
     news_sentiment_json TEXT NOT NULL, news_article_counts_json TEXT NOT NULL, news_headlines_json TEXT NOT NULL, \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, PRIMARY KEY (id))",
    "CREATE INDEX ix_weekly_forecast_meta_as_of_date ON weekly_forecast_meta (as_of_date)",
    // 0001（lower・upper の 2 つは 0004 が後ろに足した列）
    "CREATE TABLE weekly_forecast_daily (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     as_of_date DATE NOT NULL, forecast_date DATE NOT NULL, start_price_per_gram NUMERIC(18, 4) NOT NULL, \
     projected_price_per_gram NUMERIC(18, 4) NOT NULL, price_per_gram NUMERIC(18, 4) NOT NULL, \
     delta_from_previous NUMERIC(18, 4), projected_change_pct_7d NUMERIC(12, 6) NOT NULL, \
     confidence NUMERIC(12, 6) NOT NULL, implied_daily_return_pct NUMERIC(12, 6) NOT NULL, \
     drivers_json TEXT NOT NULL, created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, lower_price_per_gram NUMERIC(18, 4), \
     upper_price_per_gram NUMERIC(18, 4), PRIMARY KEY (id), \
     CONSTRAINT uq_weekly_forecast_daily_key_date UNIQUE (metal_key, forecast_date))",
    "CREATE INDEX ix_weekly_forecast_daily_as_of_date ON weekly_forecast_daily (as_of_date)",
    "CREATE INDEX ix_weekly_forecast_daily_forecast_date ON weekly_forecast_daily (forecast_date)",
    // 0003（lower・upper・within_interval は 0004、baseline・tilt・baseline_error は 0005 が後ろに足した列）
    "CREATE TABLE forecast_accuracy_log (id SERIAL NOT NULL, metal_key VARCHAR(32) NOT NULL, \
     as_of_date DATE NOT NULL, forecast_date DATE NOT NULL, horizon_offset_days INTEGER NOT NULL, \
     predicted_price_per_gram NUMERIC(18, 4) NOT NULL, model_variant VARCHAR(32) NOT NULL, \
     actual_price_per_gram NUMERIC(18, 4), error_pct NUMERIC(12, 6), \
     created_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, \
     updated_at TIMESTAMP WITH TIME ZONE DEFAULT now() NOT NULL, lower_price_per_gram NUMERIC(18, 4), \
     upper_price_per_gram NUMERIC(18, 4), within_interval BOOLEAN, baseline_price_per_gram NUMERIC(18, 4), \
     tilt_pct_per_day NUMERIC(12, 6), baseline_error_pct NUMERIC(12, 6), PRIMARY KEY (id), \
     CONSTRAINT uq_forecast_accuracy_key_asof_date UNIQUE (metal_key, as_of_date, forecast_date))",
    "CREATE INDEX ix_forecast_accuracy_forecast_date ON forecast_accuracy_log (forecast_date)",
    "CREATE INDEX ix_forecast_accuracy_metal_forecast_date ON forecast_accuracy_log (metal_key, forecast_date)",
];

/// 版を入れる文（`$1` に [`EXPECTED_REVISION`]）。Alembic は空の版の表に最初の版を入れ、1 つ流すごとに書き換える
/// （`0001` → … → `0005`）。残るのは同じ 1 行。
const STAMP_SQL: &str = "INSERT INTO alembic_version (version_num) VALUES ($1)";

/// 表を作る役の鍵を、トランザクションが終わるまで持つ（Python はセッションの鍵で持つ。同じ鍵の空間なので、互いに待つ）。
const LOCK_SQL: &str = "SELECT pg_advisory_xact_lock($1)";

/// Alembic の表のうち、search_path から見えるもの（名前の順）。
///
/// ロックを待ったあとの最初の文を、カタログの表（`pg_class`）を開く文にしてある。待っている間に、ほかの接続が表を
/// 作り終えていることがあり、この接続が覚えているカタログの控えは、カタログの表を開くときに新しくなる
/// （`to_regclass` のような表を開かない文だけでは、古い控えのまま「無い」と読みうる。見立て）。
const PRESENT_SQL: &str = "SELECT c.relname::text FROM pg_catalog.pg_class c \
    WHERE c.relname::text = ANY($1) AND pg_catalog.pg_table_is_visible(c.oid) \
    ORDER BY c.relname::text";

/// 起動のときに表を揃えた答え（[`ensure`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setup {
    /// もう知っている版（[`EXPECTED_REVISION`]）だった。何もしていない。
    Current,
    /// 空の DB だったので、表を全部作って版を入れた。
    Created,
    /// `alembic_version` がほかの版（古い・新しい・空・2 行以上。読んだ版を並べたもの）。何もしていない。
    Other(Vec<String>),
    /// `alembic_version` が無いのに、Alembic の表の一部がある（形が分からないので触らない。見つけた表の名前）。
    Partial(Vec<String>),
}

impl Setup {
    /// 定期の仕事（取り込み・修復・予測・配信）を動かしてよいか。
    pub fn allows_jobs(&self) -> bool {
        matches!(self, Self::Current | Self::Created)
    }
}

/// Alembic の 0001〜0005 が作る表の名前の全部（版の印・[`TABLES`]・[`NOT_CREATED`]）。
pub fn alembic_tables() -> Vec<String> {
    std::iter::once(VERSION_TABLE)
        .chain(TABLES.iter().copied())
        .chain(NOT_CREATED.iter().copied())
        .map(String::from)
        .collect()
}

/// 表を全部作り、版の印に [`EXPECTED_REVISION`] を入れる（空の DB に `alembic upgrade head` を流したのと同じ形）。
/// 渡された接続で流す（[`ensure`] ではトランザクションの中。テストは空のスキーマに直に流すこともある）。
pub async fn create_on(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(VERSION_TABLE_DDL).execute(&mut *conn).await?;
    for ddl in DDL {
        sqlx::query(*ddl).execute(&mut *conn).await?;
    }
    sqlx::query(STAMP_SQL)
        .bind(EXPECTED_REVISION)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// 起動のときに表を揃える（Python の `init_db`）。モジュールの説明の表のとおり。
///
/// まず版を読む（[`db::check_schema`]。ロックは取らない）。`alembic_version` が無いときだけ、ロック
/// （[`MIGRATION_ADVISORY_LOCK_KEY`]）を取ってから Alembic の表を数え直す（待っている間に、ほかの Web が作り終えて
/// いることがある）。1 つも無ければ、同じトランザクションで作る（途中で失敗すれば、何も残らない）。
pub async fn ensure(pool: &PgPool) -> Result<Setup, sqlx::Error> {
    match db::check_schema(pool).await? {
        SchemaCheck::Current => return Ok(Setup::Current),
        SchemaCheck::Other(found) => return Ok(Setup::Other(found)),
        SchemaCheck::Missing => {}
    }
    let mut tx = pool.begin().await?;
    sqlx::query(LOCK_SQL)
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let present: Vec<String> = sqlx::query_scalar(PRESENT_SQL)
        .bind(alembic_tables())
        .fetch_all(&mut *tx)
        .await?;
    let setup = if present.iter().any(|name| name == VERSION_TABLE) {
        // 待っている間に、ほかの Web（か Python の Alembic）が作り終えた。版を読み直す。
        match db::check_schema_on(&mut tx).await? {
            SchemaCheck::Current => Setup::Current,
            SchemaCheck::Other(found) => Setup::Other(found),
            SchemaCheck::Missing => Setup::Partial(present),
        }
    } else if present.is_empty() {
        create_on(&mut tx).await?;
        tx.commit().await?;
        return Ok(Setup::Created);
    } else {
        Setup::Partial(present)
    };
    tx.rollback().await?;
    Ok(setup)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表を作る文から、`CREATE TABLE <名前> (` の名前を取り出す（表を作る文でなければ `None`）。
    fn created_table(ddl: &str) -> Option<&str> {
        let rest = ddl.strip_prefix("CREATE TABLE ")?;
        rest.split(' ').next()
    }

    /// 作る表の並びと文が噛み合っていること（どの表も 1 回ずつ、並びの順に作り、索引は作る表にだけ張る）。`IF NOT
    /// EXISTS` を付けないこと（付けると、空でない DB に版だけを入れうる）。
    #[test]
    fn the_tables_and_the_statements_agree() {
        let created: Vec<&str> = DDL.iter().copied().filter_map(created_table).collect();
        assert_eq!(created, TABLES);
        for ddl in DDL {
            assert!(!ddl.contains("IF NOT EXISTS"), "{ddl}");
            if let Some(rest) = ddl.strip_prefix("CREATE INDEX ") {
                let table = rest
                    .split(" ON ")
                    .nth(1)
                    .and_then(|on| on.split(' ').next());
                assert!(
                    table.is_some_and(|table| TABLES.contains(&table)),
                    "作らない表に索引を張る: {ddl}"
                );
            } else {
                assert!(created_table(ddl).is_some(), "表でも索引でもない文: {ddl}");
            }
        }
        assert_eq!(created_table(VERSION_TABLE_DDL), Some(VERSION_TABLE));
    }

    /// Alembic の表の名前は、版の印・作る表・作らない表を 1 回ずつ並べたもの（作らない表は作る表と重ならない）。
    #[test]
    fn the_alembic_tables_are_listed_once() {
        let names = alembic_tables();
        assert_eq!(names.len(), 1 + TABLES.len() + NOT_CREATED.len());
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert_eq!(names[0], VERSION_TABLE);
        assert!(NOT_CREATED.iter().all(|name| !TABLES.contains(name)));
    }

    /// 定期の仕事を動かせるのは、知っている版のときと、作ったときだけ。
    #[test]
    fn jobs_run_only_on_a_known_schema() {
        assert!(Setup::Current.allows_jobs());
        assert!(Setup::Created.allows_jobs());
        assert!(!Setup::Other(vec!["0004".to_string()]).allows_jobs());
        assert!(!Setup::Partial(vec!["metal_price_daily".to_string()]).allows_jobs());
    }
}
