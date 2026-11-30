//! 管理画面と Bot のあいだの依頼（`dev_signal` 表）。Python の `services/dev_signals.py` と同じ表・同じ置き方・同じ取り出し方。
//!
//! 管理画面が `dev_signal` 表に 1 行置き（[`write`]。待っている用途は [`pending`]、表は [`ensure_table`]）、Bot が巡回の
//! たびに取り出して実行する（[`claim`]）。移行中は Python の管理画面が置いて Rust の Bot が取り出す形も、Rust の管理画面が
//! 置いて Python の Bot が取り出す形もありうるので、置く SQL も取り出す SQL も揃える。
//!
//! 置き方は 2 種類。何度実行しても結果が同じ依頼（`per_guild` が偽）は、同じ用途を 1 行に畳む（`dedupe_key` に用途名を
//! 入れ、一意制約で畳む）。対象が中身にしかない依頼（`per_guild` が真）は `dedupe_key` を NULL にして、1 回ごとに別の行にする。
//!
//! **取り出すと同時に消す**（1 文の `DELETE … RETURNING`）。処理の途中で Bot が落ちれば
//! その依頼は失われるが、二重に実行されるよりよい（テスト通知や地震リプレイが 2 回飛ぶ）。
//! 行ロックを取って、ロックされている行は飛ばす（`FOR UPDATE SKIP LOCKED`）ので、Bot を
//! 複数動かしても、Python と Rust の Bot が並んでいても、同じ依頼を 2 つが拾わない。
//! 処理は置かれた順（`id` の昇順）。`RETURNING` の返す順は保証されないので並べ直す。

use sqlx::PgPool;

/// 1 回の巡回で取り出す上限。Python の `dev_signals.CLAIM_BATCH`。
pub const CLAIM_BATCH: i64 = 50;

/// 取り出しの SQL。Python が組み立てる文と同じ形（古い順に上限つきで選び、ロック中の行は飛ばし、
/// 選んだ行を消して返す）。
pub const CLAIM_SQL: &str = "DELETE FROM dev_signal WHERE id IN (\
    SELECT id FROM dev_signal ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED\
) RETURNING id, task, payload";

/// 表を作る文。Python の `dev_signal` の `Table`（`metadata.create_all(checkfirst=True)`）と同じ列・同じ制約。
/// `dedupe_key` の一意制約は、用途ごとに畳む依頼を 1 行にするためのもの（NULL 同士は別物なので、サーバーごとの
/// 依頼は何行でも並べられる）。
pub const CREATE_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS dev_signal (\
    id bigserial PRIMARY KEY, task text NOT NULL, dedupe_key text UNIQUE, \
    payload text NOT NULL, created_at timestamptz NOT NULL DEFAULT now())";

/// 同じ用途がもう待っていれば、中身だけ差し替える文（並び〔`id`〕は最初に置いた位置のまま）。
pub const REPLACE_SQL: &str = "UPDATE dev_signal SET payload = $2 WHERE dedupe_key = $1";

/// 1 行置く文（`task`・`dedupe_key`・`payload` の順）。
pub const INSERT_SQL: &str =
    "INSERT INTO dev_signal (task, dedupe_key, payload) VALUES ($1, $2, $3)";

/// 待っている依頼の用途名を、置かれた順に読む文。
pub const PENDING_SQL: &str = "SELECT task FROM dev_signal ORDER BY id";

/// 表が無ければ作る（あっても何もしない）。Python の `_ensure_table`。Bot と管理画面は Alembic を待たずに立ち上がる
/// ので、最初に使うときに作る（`user_state_audit` の他の表と同じ理由）。
pub async fn ensure_table(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(CREATE_TABLE_SQL).execute(pool).await?;
    Ok(())
}

/// 依頼を 1 つ置く。Python の `dev_signals.write`。
///
/// - `per_guild` が偽（何度実行しても結果が同じ依頼。ニュースの取得など）: 同じ用途がもう待っていれば中身だけ差し替え、
///   無ければ `dedupe_key` に用途名を入れて 1 行置く。確かめてから置くまでの間に別の要求が同じ用途を置いた
///   （一意制約に当たった）ときは、相手の 1 行が残っていれば目的は果たせているので、黙って終わる
/// - `per_guild` が真（対象が中身にしかない依頼。地震のリプレイ・通知のテスト）: `dedupe_key` を NULL にして、1 回ごとに
///   別の行にする。畳むと別のサーバー宛の依頼が消える
///
/// 置けなかった失敗は、そのまま返す（呼ぶ側が押した人へ伝える。握りつぶすと「キューに追加しました」と出たまま何も
/// 起きない）。
pub async fn write(
    pool: &PgPool,
    name: &str,
    payload: &str,
    per_guild: bool,
) -> Result<(), sqlx::Error> {
    if per_guild {
        sqlx::query(INSERT_SQL)
            .bind(name)
            .bind(None::<&str>)
            .bind(payload)
            .execute(pool)
            .await?;
        return Ok(());
    }
    let replaced = sqlx::query(REPLACE_SQL)
        .bind(name)
        .bind(payload)
        .execute(pool)
        .await?;
    if replaced.rows_affected() > 0 {
        return Ok(());
    }
    let inserted = sqlx::query(INSERT_SQL)
        .bind(name)
        .bind(Some(name))
        .bind(payload)
        .execute(pool)
        .await;
    match inserted {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(()),
        Err(e) => Err(e),
    }
}

/// 待っている依頼の用途名（開発者パネルの表示用。文字の順に並べる。同じ用途が複数あれば、その数だけ並ぶ）。
/// Python の `dev_signals.pending`。
pub async fn pending(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(PENDING_SQL).fetch_all(pool).await?;
    let mut tasks: Vec<String> = rows.into_iter().map(|(task,)| task).collect();
    tasks.sort();
    Ok(tasks)
}

/// 取り出した依頼 1 件。`payload` は置いたときの文字列（JSON）のまま。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Signal {
    /// 置かれた順の番号。
    pub id: i64,
    /// 用途名（`news_feeds`・`eq_replay` など）。
    pub task: String,
    /// 中身。
    pub payload: String,
}

/// 待っている依頼を置かれた順に `limit` 件まで取り出し、表から消す。
pub async fn claim(pool: &PgPool, limit: i64) -> Result<Vec<Signal>, sqlx::Error> {
    let mut signals: Vec<Signal> = sqlx::query_as(CLAIM_SQL)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    signals.sort_by_key(|s| s.id);
    Ok(signals)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取り出しの文が、行ロックを取ってロック中の行を飛ばし、古い順に選ぶこと。
    ///
    /// SKIP LOCKED が無いと、Bot が 2 つあるとき（移行中は Python と Rust の Bot が並び
    /// うる）同じ依頼を両方が拾い、地震リプレイやテスト通知が二重に飛ぶ。
    #[test]
    fn the_claim_skips_locked_rows_and_takes_the_oldest_first() {
        assert!(CLAIM_SQL.contains("FOR UPDATE SKIP LOCKED"));
        assert!(CLAIM_SQL.contains("ORDER BY id LIMIT"));
        assert!(!CLAIM_SQL.contains("DESC"));
        assert!(CLAIM_SQL.starts_with("DELETE FROM dev_signal"));
        assert!(CLAIM_SQL.ends_with("RETURNING id, task, payload"));
    }

    /// 置く文が Python の表の定義・置き方と同じ形であること（列・一意制約・畳む鍵・差し替えの条件）。
    ///
    /// 表の形がずれると、Python の Bot と Rust の管理画面（またはその逆）が並んだときに、片方が畳めない・落ちる。
    #[test]
    fn the_write_statements_follow_the_python_table() {
        let python = include_str!("../../../../services/dev_signals.py");
        assert!(python.contains("Column(\"task\", Text(), nullable=False)"));
        assert!(python.contains("Column(\"dedupe_key\", Text(), nullable=True, unique=True)"));
        assert!(python.contains("Column(\"payload\", Text(), nullable=False)"));
        assert!(python.contains(
            "update(dev_signal).where(dev_signal.c.dedupe_key == name).values(payload=text)"
        ));
        assert!(
            python.contains("insert(dev_signal).values(task=name, dedupe_key=None, payload=text)")
        );
        assert!(
            python.contains("insert(dev_signal).values(task=name, dedupe_key=name, payload=text)")
        );
        assert!(python.contains("sorted(str(row[0]) for row in rows)"));
        assert!(CREATE_TABLE_SQL.starts_with("CREATE TABLE IF NOT EXISTS dev_signal ("));
        assert!(CREATE_TABLE_SQL.contains("id bigserial PRIMARY KEY"));
        assert!(CREATE_TABLE_SQL.contains("task text NOT NULL"));
        assert!(CREATE_TABLE_SQL.contains("dedupe_key text UNIQUE"));
        assert!(CREATE_TABLE_SQL.contains("payload text NOT NULL"));
        assert!(CREATE_TABLE_SQL.contains("created_at timestamptz NOT NULL DEFAULT now()"));
        assert_eq!(
            REPLACE_SQL,
            "UPDATE dev_signal SET payload = $2 WHERE dedupe_key = $1"
        );
        assert_eq!(
            INSERT_SQL,
            "INSERT INTO dev_signal (task, dedupe_key, payload) VALUES ($1, $2, $3)"
        );
        assert_eq!(PENDING_SQL, "SELECT task FROM dev_signal ORDER BY id");
    }

    /// 上限が Python と同じであること。
    #[test]
    fn the_batch_size_matches_python() {
        let python = include_str!("../../../../services/dev_signals.py");
        assert!(python.contains(&format!("CLAIM_BATCH = {CLAIM_BATCH}")));
    }
}
