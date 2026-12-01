//! ログを受け渡しの DB（`sycs_runtime`。[`crate::db::runtime_url`]）の表 `app_log` へも送る。ファイル（[`crate::log`] の
//! `<名前>.log`・`<名前>.jsonl`）には、いままでどおり書き続ける。同じアプリを何台も動かす（k3s で複数のノード）と、
//! 管理画面の開発者パネルは、ほかのノードのアプリのファイルを読めない。表に置けば、どの台からも同じものが読める。
//!
//! | 列 | 中身 |
//! |---|---|
//! | `time` | 出した時刻（マイクロ秒まで。並べる順） |
//! | `id` | 足した順（同じ時刻の行の順） |
//! | `source` | `bot`・`admin`・`web`・`cdn`（ファイルの名前と同じ。[`crate::log::init`] に渡した名前） |
//! | `instance` | どの台か（`HOSTNAME`。compose はコンテナの ID、k8s は Pod 名） |
//! | `level`・`level_no` | レベルの名前（`WARNING` など）と重さ（10〜50。管理画面の `LEVEL_ORDER` と同じ） |
//! | `category`・`logger` | カテゴリ（[`crate::log::CATEGORY_RULES`]）とロガー名（target） |
//! | `row` | **JSONL の 1 行そのまま**（管理画面は、ファイルの行と同じ読み方・絞り方に通す） |
//!
//! - 表は日ごと（UTC）に区分けする（`app_log_pYYYYMMDD`。境目に当たらない行は `app_log_default`）。索引は
//!   `(source, time DESC, id DESC)`（開発者パネルの読み方）。期限を過ぎた日は、区分けごと落とす（行を 1 つずつ消すより
//!   軽く、表が膨らんだまま残らない）
//! - **アプリを止めない。** ログを出す側は、上限つきの列（[`QUEUE_CAPACITY`]）へ入れるだけで待たない。あふれたら捨てて
//!   数える。背景の書き手（[`spawn_writer`]）が [`FLUSH_INTERVAL`] ごと・[`BATCH_MAX`] 件ごとにまとめて足す
//!   （`UNNEST`）。届かなければ [`WRITE_ATTEMPTS`] 回まで試して捨てる。捨てたことの知らせは [`NOTICE_INTERVAL`] に
//!   1 回まで（ファイルにだけ出る）
//! - **書き手自身と sqlx のログは表へ送らない**（[`is_sent`]）。DB が落ちたときに、書けないという知らせが列を埋め、
//!   その知らせを書こうとしてまた失敗する、という形で自分を詰まらせないため
//! - 束ができる前（[`crate::log::init`] から各アプリの main が [`attach_from_env`] を呼ぶまで）のログは列に溜める
//! - 表を作るのは書き手（最初に書くとき。`CREATE TABLE IF NOT EXISTS`。何台が同時に作りに行っても落ちないよう、
//!   [`SCHEMA_LOCK_KEY`] の取引の advisory lock の中で作る）
//! - 日ごとの区分けを作る（今日と明日）のと、期限（`LOG_DB_RETENTION_DAYS`。既定 30 日）を過ぎた日を落とすのは、
//!   管理画面の担当 1 台（[`MAINTENANCE_LEADER_KEY`] の advisory lock。[`crate::leader`]）が 1 日 1 回
//!   （[`spawn_maintenance`]）。管理画面が止まっていても、行は `app_log_default` に入るので失われない。区分けを作るときに、
//!   その日の行を `app_log_default` から移す
//!
//! バックアップは `app_log*` の中身を外して取る（`docker/postgres-backup.sh`。表の形だけ残る）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{Days, NaiveDate, Utc};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::env::Env;
use crate::leader::{Gained, Leader, Role};
use crate::log::{Record, category_for};

/// 表の名前（区分けの親）。
pub const TABLE: &str = "app_log";
/// 日の境目に当たらない行の区分け。
pub const DEFAULT_PARTITION: &str = "app_log_default";
/// 日ごとの区分けの名前の頭（あとに `YYYYMMDD`）。
pub const PARTITION_PREFIX: &str = "app_log_p";

/// 列の長さ。あふれた分は捨てて数える（ファイルには書いてある）。
pub const QUEUE_CAPACITY: usize = 10_000;
/// 1 回にまとめて足す行の数の上限。
pub const BATCH_MAX: usize = 500;
/// 最初の 1 行が来てから、まとめて足すまでに待つ長さ。
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
/// 1 つの束を足しに行く回数（届かなければ捨てる）。
pub const WRITE_ATTEMPTS: u32 = 3;
/// やり直すまでに待つ長さ（n 回目の失敗のあとは n 倍）。
pub const RETRY_DELAY: Duration = Duration::from_secs(1);
/// 1 回足すのを待つ上限。
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// 捨てたことの知らせの間隔（これより短い間には 1 回まで）。
pub const NOTICE_INTERVAL: Duration = Duration::from_secs(60);
/// 束の大きさ（書き手 1 本・手入れの担当のロック 1 本・手入れと開発者パネルの読み出し）。
pub const POOL_MAX_CONNECTIONS: u32 = 4;
/// 束で、空きの接続を待つ上限。
const POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// 期限（日数）の環境変数。
pub const RETENTION_ENV: &str = "LOG_DB_RETENTION_DAYS";
/// 期限の既定（日数）。
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
/// 手入れ（区分けの作成と古い日の削除）の担当を決める advisory lock の鍵（`sycs_runtime` の中。公開サイトの 721045501・
/// 管理画面の監視の 721045601・721045602・Bot の 721045701 とは別の値）。
pub const MAINTENANCE_LEADER_KEY: i64 = 721_045_801;
/// 表を作るときの取引の advisory lock の鍵。
pub const SCHEMA_LOCK_KEY: i64 = 721_045_802;
/// 手入れの担当を確かめる間隔（担当は、日付が変わってから最初の確かめで手入れをする）。
pub const MAINTENANCE_CHECK_INTERVAL: Duration = Duration::from_secs(600);
/// 1 回の手入れを待つ上限（過ぎたら、次の確かめでまた試す）。
pub const MAINTENANCE_TIMEOUT: Duration = Duration::from_secs(120);

/// 表（区分けの親）。
pub const APP_LOG_DDL: &str = "CREATE TABLE IF NOT EXISTS app_log (\
     time TIMESTAMPTZ NOT NULL, \
     id BIGSERIAL NOT NULL, \
     source TEXT NOT NULL, \
     instance TEXT NOT NULL, \
     level TEXT NOT NULL, \
     level_no SMALLINT NOT NULL, \
     category TEXT NOT NULL, \
     logger TEXT NOT NULL, \
     \"row\" TEXT NOT NULL, \
     PRIMARY KEY (time, id)) PARTITION BY RANGE (time)";
/// 日の境目に当たらない行の区分け。
pub const APP_LOG_DEFAULT_DDL: &str =
    "CREATE TABLE IF NOT EXISTS app_log_default PARTITION OF app_log DEFAULT";
/// 開発者パネルの読み方（`source` ごとに新しい順）の索引（区分けにも同じものができる）。
pub const APP_LOG_INDEX_DDL: &str = "CREATE INDEX IF NOT EXISTS app_log_source_time \
     ON app_log (source, time DESC, id DESC)";
/// 作るもの（この順）。
const SCHEMA: [&str; 3] = [APP_LOG_DDL, APP_LOG_DEFAULT_DDL, APP_LOG_INDEX_DDL];

/// 表を作る間、ほかの台を待たせる（取引が終われば外れる）。
const SCHEMA_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock($1)";
/// 区分けを作る・落とす取引で、ロックを待つ上限（ログの読み書きを長く止めない）。
const LOCK_TIMEOUT_SQL: &str = "SELECT set_config('lock_timeout', '10s', true)";
/// まとめて足す（時刻は文字で渡して、DB で読む。並びは渡した順）。
pub const INSERT_SQL: &str = "INSERT INTO app_log \
     (time, source, instance, level, level_no, category, logger, \"row\") \
     SELECT t::timestamptz, $2::text, $3::text, l, n, c, g, r \
     FROM UNNEST($1::text[], $4::text[], $5::int2[], $6::text[], $7::text[], $8::text[]) \
     WITH ORDINALITY AS u(t, l, n, c, g, r, k) ORDER BY k";
/// 1 つの `source` の新しいほうから `$2` 行（新しい順）。
pub const RECENT_SQL: &str = "SELECT \"row\" FROM app_log WHERE source = $1 \
     ORDER BY time DESC, id DESC LIMIT $2";
/// 名前の表があるか。
const EXISTS_SQL: &str = "SELECT to_regclass($1::text) IS NOT NULL";
/// 区分けを作る間、日の境目に当たらない行の区分けへ書かせない（その日の行を移してから区分けをつなぐ）。
const LOCK_DEFAULT_SQL: &str = "LOCK TABLE app_log_default IN ACCESS EXCLUSIVE MODE";
/// 区分けの名前の一覧。
const PARTITIONS_SQL: &str = "SELECT c.relname::text FROM pg_inherits i \
     JOIN pg_class c ON c.oid = i.inhrelid WHERE i.inhparent = to_regclass('app_log')";
/// 日の境目に当たらない行の区分けから、期限を過ぎた行を消す。
const PURGE_DEFAULT_SQL: &str = "DELETE FROM app_log_default WHERE time < $1::timestamptz";

/// 表へ送るか（**書き手自身と sqlx のログは送らない**。モジュールの説明）。
pub fn is_sent(target: &str) -> bool {
    !(target.starts_with("sqlx") || target.starts_with("sycs_core::log_db"))
}

/// レベルの重さ（管理画面の `LEVEL_ORDER` と同じ。知らない名前は 0）。
pub fn level_no(level: &str) -> i16 {
    match level {
        "DEBUG" => 10,
        "INFO" => 20,
        "WARNING" => 30,
        "ERROR" => 40,
        "CRITICAL" => 50,
        _ => 0,
    }
}

/// 表の 1 行（`source` と `instance` はプロセスごとに 1 つなので、書き手が持つ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRow {
    /// 出した時刻（`2026-12-01T12:34:56.789012+09:00`。DB が `timestamptz` として読む）。
    pub time: String,
    /// レベルの名前。
    pub level: &'static str,
    /// レベルの重さ（[`level_no`]）。
    pub level_no: i16,
    /// カテゴリ。
    pub category: &'static str,
    /// ロガー名（target）。
    pub logger: String,
    /// JSONL の 1 行そのまま。
    pub row: String,
}

impl LogRow {
    /// 1 件のログと、そのログの JSONL の 1 行（[`Record::json_line`]）から作る。
    pub fn new(record: &Record, row: String) -> Self {
        Self {
            time: record.time.format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string(),
            level: record.level,
            level_no: level_no(record.level),
            category: category_for(&record.target),
            logger: record.target.clone(),
            row,
        }
    }
}

/// ログを出す側が入れる列（待たない。あふれたら捨てて数える）。
#[derive(Debug, Clone)]
pub struct Queue {
    sender: mpsc::Sender<LogRow>,
    dropped: Arc<AtomicU64>,
}

/// 書き手が取り出す側（[`Queue::bounded`] の片割れ）。
#[derive(Debug)]
pub struct Inbox {
    receiver: mpsc::Receiver<LogRow>,
    dropped: Arc<AtomicU64>,
}

impl Queue {
    /// 長さ `capacity` の列を作る。
    pub fn bounded(capacity: usize) -> (Self, Inbox) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let queue = Self {
            sender,
            dropped: Arc::clone(&dropped),
        };
        (queue, Inbox { receiver, dropped })
    }

    /// 1 行入れる（待たない）。入らなければ（あふれた・書き手がいない）捨てて数え、偽を返す。
    pub fn push(&self, row: LogRow) -> bool {
        match self.sender.try_send(row) {
            Ok(()) => true,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// これまでに捨てた行の数。
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Inbox {
    /// いま列にある行を全部取り出す（待たない。書き手を使わずに中身を確かめるとき）。
    pub fn take_all(&mut self) -> Vec<LogRow> {
        let mut rows = Vec::new();
        while let Ok(row) = self.receiver.try_recv() {
            rows.push(row);
        }
        rows
    }
}

/// プロセスに 1 つの列（[`install`] が作り、[`attach`] が書き手につなぐ）。
struct Process {
    source: String,
    queue: Queue,
    inbox: Mutex<Option<Inbox>>,
}

static PROCESS: OnceLock<Process> = OnceLock::new();

/// プロセスの列を作る（2 回目からは最初のものを返す）。`source` は表の `source`（ファイルの名前と同じ）。
/// [`crate::log::init`] が呼ぶ。
pub fn install(source: &str) -> Queue {
    let process = PROCESS.get_or_init(|| {
        let (queue, inbox) = Queue::bounded(QUEUE_CAPACITY);
        Process {
            source: source.to_string(),
            queue,
            inbox: Mutex::new(Some(inbox)),
        }
    });
    process.queue.clone()
}

/// プロセスの列を、`pool` へ書く書き手につなぐ（つないだか。列がまだ無い・もうつないだなら偽）。
pub fn attach(pool: PgPool, instance: String) -> bool {
    let Some(process) = PROCESS.get() else {
        return false;
    };
    let inbox = process
        .inbox
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let Some(inbox) = inbox else {
        return false;
    };
    let _writer = spawn_writer(pool, process.source.clone(), instance, inbox);
    true
}

/// どの台か（`HOSTNAME`。compose はコンテナの ID、k8s は Pod 名）。無ければ `/etc/hostname`、それも無ければ
/// プロセス番号。
pub fn instance_name(env: &Env) -> String {
    env.raw("HOSTNAME")
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| format!("pid-{}", std::process::id()))
}

/// 受け渡しの DB（`RUNTIME_POSTGRES_DB`。つなぎ方は共通の `POSTGRES_*`）への束を作り（まだつながない）、プロセスの列を
/// その束へ書く書き手につなぐ。各アプリの main が、ログを設置したあとに呼ぶ。束を返す（管理画面は、手入れと
/// 開発者パネルの読み出しにも使う）。接続先の文字が読めなければ、警告を出して `None`（ログはファイルにだけ書く）。
pub fn attach_from_env(env: &Env) -> Option<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(POOL_MAX_CONNECTIONS)
        .acquire_timeout(POOL_ACQUIRE_TIMEOUT)
        .connect_lazy(&crate::db::runtime_url(env));
    let pool = match pool {
        Ok(pool) => pool,
        Err(e) => {
            warn!(
                "ログを送る DB（RUNTIME_POSTGRES_DB）の接続先が読めません。ログはファイルにだけ書きます: {e}"
            );
            return None;
        }
    };
    let instance = instance_name(env);
    if attach(pool.clone(), instance.clone()) {
        info!("ログを受け渡しの DB の表 {TABLE} へも送ります（instance={instance}）");
    }
    Some(pool)
}

/// 表と、日の境目に当たらない行の区分けと、索引を作る（もうあれば何もしない）。
pub async fn ensure_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(SCHEMA_LOCK_SQL)
        .bind(SCHEMA_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    for ddl in SCHEMA {
        sqlx::query(ddl).execute(&mut *tx).await?;
    }
    tx.commit().await
}

/// まとめて足す（足した行の数）。表が無ければ失敗する（[`ensure_schema`] を先に）。
pub async fn insert_batch(
    pool: &PgPool,
    source: &str,
    instance: &str,
    rows: &[LogRow],
) -> Result<u64, sqlx::Error> {
    let times: Vec<String> = rows.iter().map(|r| r.time.clone()).collect();
    let levels: Vec<String> = rows.iter().map(|r| r.level.to_string()).collect();
    let numbers: Vec<i16> = rows.iter().map(|r| r.level_no).collect();
    let categories: Vec<String> = rows.iter().map(|r| r.category.to_string()).collect();
    let loggers: Vec<String> = rows.iter().map(|r| r.logger.clone()).collect();
    let lines: Vec<String> = rows.iter().map(|r| r.row.clone()).collect();
    let done = sqlx::query(INSERT_SQL)
        .bind(times)
        .bind(source)
        .bind(instance)
        .bind(levels)
        .bind(numbers)
        .bind(categories)
        .bind(loggers)
        .bind(lines)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

/// 1 つの `source` の新しいほうから `limit` 行の JSONL の行を、**古い順に**並べて返す（ファイルの末尾を読んだのと
/// 同じ並び）。
pub async fn recent_rows(
    pool: &PgPool,
    source: &str,
    limit: usize,
) -> Result<Vec<String>, sqlx::Error> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows: Vec<String> = sqlx::query_scalar(RECENT_SQL)
        .bind(source)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    rows.reverse();
    Ok(rows)
}

/// 捨てたことの知らせ（[`NOTICE_INTERVAL`] に 1 回まで）。
#[derive(Debug, Default)]
pub struct Notices {
    last: Option<std::time::Instant>,
    reported_dropped: u64,
    failed_rows: u64,
    last_error: Option<String>,
}

impl Notices {
    /// 書けずに `rows` 行を捨てた。
    pub fn failed(&mut self, rows: usize, error: String) {
        self.failed_rows = self
            .failed_rows
            .saturating_add(u64::try_from(rows).unwrap_or(u64::MAX));
        self.last_error = Some(error);
    }

    /// 知らせることがあり（前の知らせのあとに捨てた行がある）、前の知らせから [`NOTICE_INTERVAL`] 経っていれば、知らせる
    /// 文を返して数え直す。`dropped_total` は、列があふれて捨てた行の累計（[`Queue::dropped`]）。
    pub fn due(&mut self, dropped_total: u64, now: std::time::Instant) -> Option<String> {
        let overflowed = dropped_total.saturating_sub(self.reported_dropped);
        if overflowed == 0 && self.failed_rows == 0 {
            return None;
        }
        if let Some(last) = self.last
            && now.saturating_duration_since(last) < NOTICE_INTERVAL
        {
            return None;
        }
        let error = self
            .last_error
            .take()
            .map(|e| format!("（最後の誤り: {e}）"))
            .unwrap_or_default();
        let text = format!(
            "ログを DB の表 {TABLE} へ送れずに捨てました: 列があふれた {overflowed} 件・書けなかった {} 件{error}。ファイルには書いてあります（この知らせは 1 分に 1 回まで）",
            self.failed_rows
        );
        self.reported_dropped = dropped_total;
        self.failed_rows = 0;
        self.last = Some(now);
        Some(text)
    }
}

/// 背景の書き手。
struct Writer {
    pool: PgPool,
    source: String,
    instance: String,
    schema_ready: bool,
    dropped: Arc<AtomicU64>,
    notices: Notices,
}

impl Writer {
    /// 1 回足しに行く（表をまだ確かめていなければ、先に作る）。
    async fn write(&mut self, rows: &[LogRow]) -> Result<(), sqlx::Error> {
        if !self.schema_ready {
            ensure_schema(&self.pool).await?;
            self.schema_ready = true;
        }
        insert_batch(&self.pool, &self.source, &self.instance, rows).await?;
        Ok(())
    }

    /// 1 つの束を足す（[`WRITE_ATTEMPTS`] 回まで。届かなければ捨てる）。捨てたことは 1 分に 1 回まで知らせる。
    async fn flush(&mut self, rows: &[LogRow]) {
        let mut last_error = None;
        for attempt in 1..=WRITE_ATTEMPTS {
            match tokio::time::timeout(WRITE_TIMEOUT, self.write(rows)).await {
                Ok(Ok(())) => {
                    last_error = None;
                    break;
                }
                Ok(Err(e)) => last_error = Some(e.to_string()),
                Err(_) => last_error = Some("時間がかかりすぎた".to_string()),
            }
            // 表を消された・DB を作り直された、にも備えて、次は表を確かめ直す。
            self.schema_ready = false;
            if attempt < WRITE_ATTEMPTS {
                tokio::time::sleep(RETRY_DELAY * attempt).await;
            }
        }
        if let Some(e) = last_error {
            self.notices.failed(rows.len(), e);
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if let Some(text) = self.notices.due(dropped, std::time::Instant::now()) {
            warn!("{text}");
        }
    }
}

/// 背景の書き手を始める。列（`inbox`）から取り出し、最初の 1 行から [`FLUSH_INTERVAL`] 待つか [`BATCH_MAX`] 行に
/// なったら、まとめて足す。列の入れ口（[`Queue`]）がすべて落ちたら、残りを足して終わる。
pub fn spawn_writer(
    pool: PgPool,
    source: String,
    instance: String,
    inbox: Inbox,
) -> JoinHandle<()> {
    let Inbox {
        mut receiver,
        dropped,
    } = inbox;
    let mut writer = Writer {
        pool,
        source,
        instance,
        schema_ready: false,
        dropped,
        notices: Notices::default(),
    };
    tokio::spawn(async move {
        let mut batch: Vec<LogRow> = Vec::with_capacity(BATCH_MAX);
        loop {
            if receiver.recv_many(&mut batch, BATCH_MAX).await == 0 {
                return;
            }
            let deadline = tokio::time::Instant::now() + FLUSH_INTERVAL;
            let mut closed = false;
            while batch.len() < BATCH_MAX {
                let room = BATCH_MAX - batch.len();
                match tokio::time::timeout_at(deadline, receiver.recv_many(&mut batch, room)).await
                {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            writer.flush(&batch).await;
            batch.clear();
            if closed {
                return;
            }
        }
    })
}

/// 日ごとの区分けの名前（`app_log_p20261201`）。
pub fn partition_name(day: NaiveDate) -> String {
    format!("{PARTITION_PREFIX}{}", day.format("%Y%m%d"))
}

/// 日ごとの区分けの名前から日を読む（形が違えば `None`）。
pub fn partition_day(name: &str) -> Option<NaiveDate> {
    let digits = name.strip_prefix(PARTITION_PREFIX)?;
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::parse_from_str(digits, "%Y%m%d").ok()
}

/// 日の境目（UTC の 0 時。`2026-12-01 00:00:00+00`）。
fn day_start(day: NaiveDate) -> String {
    format!("{} 00:00:00+00", day.format("%Y-%m-%d"))
}

/// 区分けの範囲（その日の 0 時から、次の日の 0 時の手前まで）。
pub fn partition_bounds(day: NaiveDate) -> (String, String) {
    let end = day
        .succ_opt()
        .map_or_else(|| "infinity".to_string(), day_start);
    (day_start(day), end)
}

/// その日の区分けが無ければ作る（作ったか）。その日の行が日の境目に当たらない行の区分けにあれば、移してからつなぐ。
pub async fn ensure_partition(pool: &PgPool, day: NaiveDate) -> Result<bool, sqlx::Error> {
    let name = partition_name(day);
    let (from, to) = partition_bounds(day);
    let mut tx = pool.begin().await?;
    sqlx::query(LOCK_TIMEOUT_SQL).execute(&mut *tx).await?;
    sqlx::query(SCHEMA_LOCK_SQL)
        .bind(SCHEMA_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let exists: bool = sqlx::query_scalar(EXISTS_SQL)
        .bind(name.as_str())
        .fetch_one(&mut *tx)
        .await?;
    if exists {
        tx.commit().await?;
        return Ok(false);
    }
    sqlx::query(LOCK_DEFAULT_SQL).execute(&mut *tx).await?;
    // 名前と境目は、日付から作った文字（外から来た文字は入らない）。
    let create = format!("CREATE TABLE {name} (LIKE app_log INCLUDING DEFAULTS)");
    sqlx::query(AssertSqlSafe(create)).execute(&mut *tx).await?;
    let moved = format!(
        "WITH moved AS (DELETE FROM app_log_default \
         WHERE time >= $1::timestamptz AND time < $2::timestamptz RETURNING *) \
         INSERT INTO {name} SELECT * FROM moved"
    );
    sqlx::query(AssertSqlSafe(moved))
        .bind(from.as_str())
        .bind(to.as_str())
        .execute(&mut *tx)
        .await?;
    let attach_sql = format!(
        "ALTER TABLE app_log ATTACH PARTITION {name} FOR VALUES FROM ('{from}') TO ('{to}')"
    );
    sqlx::query(AssertSqlSafe(attach_sql))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// `cutoff` より前の日の区分けを落とす（落とした名前。古い順）。
pub async fn drop_partitions_before(
    pool: &PgPool,
    cutoff: NaiveDate,
) -> Result<Vec<String>, sqlx::Error> {
    let names: Vec<String> = sqlx::query_scalar(PARTITIONS_SQL).fetch_all(pool).await?;
    let mut old: Vec<NaiveDate> = names
        .iter()
        .map(String::as_str)
        .filter_map(partition_day)
        .filter(|day| *day < cutoff)
        .collect();
    old.sort();
    let mut dropped = Vec::new();
    for day in old {
        // 名前は日付から作り直したもの（外から来た文字は入らない）。
        let name = partition_name(day);
        let mut tx = pool.begin().await?;
        sqlx::query(LOCK_TIMEOUT_SQL).execute(&mut *tx).await?;
        let statement = format!("DROP TABLE IF EXISTS {name}");
        sqlx::query(AssertSqlSafe(statement))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        dropped.push(name);
    }
    Ok(dropped)
}

/// 1 回の手入れでしたこと。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Maintained {
    /// 作った区分け。
    pub created: Vec<String>,
    /// 落とした区分け（期限を過ぎた日）。
    pub dropped: Vec<String>,
    /// 日の境目に当たらない行の区分けから消した、期限を過ぎた行の数。
    pub purged: u64,
}

/// 手入れ（表が無ければ作り、今日と明日〔UTC〕の区分けを作り、`retention_days` 日より前の日を落とす）。今日の区分けは
/// 残すので、残るのは今日と、その前の `retention_days` 日。
pub async fn maintain(
    pool: &PgPool,
    today: NaiveDate,
    retention_days: u64,
) -> Result<Maintained, sqlx::Error> {
    ensure_schema(pool).await?;
    let mut done = Maintained::default();
    let days = std::iter::once(today).chain(today.succ_opt());
    for day in days {
        if ensure_partition(pool, day).await? {
            done.created.push(partition_name(day));
        }
    }
    let Some(cutoff) = today.checked_sub_days(Days::new(retention_days)) else {
        return Ok(done);
    };
    done.dropped = drop_partitions_before(pool, cutoff).await?;
    done.purged = sqlx::query(PURGE_DEFAULT_SQL)
        .bind(day_start(cutoff))
        .execute(pool)
        .await?
        .rows_affected();
    Ok(done)
}

/// 期限（日数。`LOG_DB_RETENTION_DAYS`。既定 30。1 より小さければ 1）。
pub fn retention_days(env: &Env) -> u64 {
    let days = env.int(RETENTION_ENV, DEFAULT_RETENTION_DAYS, Some(1), None);
    u64::try_from(days).unwrap_or(1)
}

/// 手入れの担当になった・降りたときの知らせ。
struct Duty;

impl Role for Duty {
    fn on_acquired(&mut self, gained: Gained) {
        info!(
            "ログの表の手入れ（日ごとの区分けの作成と期限を過ぎた日の削除）の担当になりました（{gained:?}）"
        );
    }

    fn on_lost(&mut self) {
        warn!("ログの表の手入れの担当のロックを持つ接続が切れていました（取り直しに行きます）");
    }
}

/// 手入れを始める（管理画面が呼ぶ）。[`MAINTENANCE_CHECK_INTERVAL`] ごとに担当を確かめ、担当なら、日付（UTC）が
/// 変わってから最初の 1 回だけ [`maintain`] する（担当になったときも 1 回）。失敗したら、次の確かめでまた試す。
pub fn spawn_maintenance(pool: PgPool, env: &Env) -> JoinHandle<()> {
    let retention = retention_days(env);
    tokio::spawn(async move {
        let mut leader = Leader::new(pool.clone(), MAINTENANCE_LEADER_KEY);
        let mut duty = Duty;
        let mut done_for: Option<NaiveDate> = None;
        loop {
            leader.check(&mut duty).await;
            if leader.holds() {
                let today = Utc::now().date_naive();
                if done_for != Some(today) {
                    let run = maintain(&pool, today, retention);
                    match tokio::time::timeout(MAINTENANCE_TIMEOUT, run).await {
                        Ok(Ok(done)) => {
                            done_for = Some(today);
                            info!(
                                "ログの表の手入れをしました（作った区分け {:?}・落とした区分け {:?}・消した行 {}。期限 {retention} 日）",
                                done.created, done.dropped, done.purged
                            );
                        }
                        Ok(Err(e)) => {
                            warn!("ログの表の手入れに失敗しました（次の確かめでまた試します）: {e}")
                        }
                        Err(_) => warn!(
                            "ログの表の手入れに時間がかかりすぎました（次の確かめでまた試します）"
                        ),
                    }
                }
            } else {
                done_for = None;
            }
            tokio::time::sleep(MAINTENANCE_CHECK_INTERVAL).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{FixedOffset, TimeZone};

    use super::*;

    fn row(message: &str) -> LogRow {
        LogRow {
            time: "2026-12-01T00:00:00.000000+09:00".into(),
            level: "INFO",
            level_no: 20,
            category: "bot",
            logger: "sycs_bot".into(),
            row: message.into(),
        }
    }

    /// 列があふれたら、待たずに捨てて数えること（ログを出す側を止めない）。tokio の実行環境の外（同期の関数）から
    /// 呼んでも、その場で返ること。
    #[test]
    fn a_full_queue_drops_without_waiting() {
        let (queue, mut inbox) = Queue::bounded(2);
        assert!(queue.push(row("1")));
        assert!(queue.push(row("2")));
        assert!(!queue.push(row("3")));
        assert!(!queue.push(row("4")));
        assert_eq!(queue.dropped(), 2);
        // 捨てたのは後から来た分（先に入ったものは残る）。
        assert_eq!(inbox.receiver.try_recv().unwrap().row, "1");
        assert_eq!(inbox.receiver.try_recv().unwrap().row, "2");
        assert!(inbox.receiver.try_recv().is_err());
        // 取り出し口が無くなっても、待たずに捨てて数える。
        drop(inbox);
        assert!(!queue.push(row("5")));
        assert_eq!(queue.dropped(), 3);
    }

    /// 書き手自身と sqlx のログは表へ送らないこと（DB が落ちたときに自分を詰まらせない）。
    #[test]
    fn the_writer_and_sqlx_are_not_sent() {
        for target in [
            "sqlx",
            "sqlx::query",
            "sqlx_postgres::options",
            "sycs_core::log_db",
        ] {
            assert!(!is_sent(target), "{target}");
        }
        for target in [
            "sycs_bot::tts",
            "sycs_core::log",
            "sycs_core::leader",
            "serenity",
        ] {
            assert!(is_sent(target), "{target}");
        }
    }

    /// レベルの重さが管理画面の LEVEL_ORDER と同じこと。
    #[test]
    fn level_numbers_match_the_admin_panel() {
        assert_eq!(level_no("DEBUG"), 10);
        assert_eq!(level_no("INFO"), 20);
        assert_eq!(level_no("WARNING"), 30);
        assert_eq!(level_no("ERROR"), 40);
        assert_eq!(level_no("CRITICAL"), 50);
        assert_eq!(level_no("WARN"), 0);
    }

    /// 1 件のログから、時刻（マイクロ秒まで）・カテゴリ・ロガー・JSONL の行そのままの行ができること。
    #[test]
    fn a_row_keeps_the_json_line_as_is() {
        let time = FixedOffset::east_opt(9 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 1, 12, 34, 56)
            .unwrap();
        let record = Record {
            time,
            level: "WARNING",
            target: "sycs_bot::tts".into(),
            message: "x".into(),
            fields: vec![],
        };
        let line = record.json_line();
        let made = LogRow::new(&record, line.clone());
        assert_eq!(made.time, "2026-12-01T12:34:56.000000+09:00");
        assert_eq!(made.level, "WARNING");
        assert_eq!(made.level_no, 30);
        assert_eq!(made.category, "tts");
        assert_eq!(made.logger, "sycs_bot::tts");
        assert_eq!(made.row, line);
    }

    /// 区分けの名前と範囲（UTC の日）。名前から日を読めるのは、決まった形のものだけ。
    #[test]
    fn partition_names_and_bounds() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        assert_eq!(partition_name(day), "app_log_p20261231");
        assert_eq!(
            partition_bounds(day),
            (
                "2026-12-31 00:00:00+00".to_string(),
                "2027-01-01 00:00:00+00".to_string()
            )
        );
        assert_eq!(partition_day("app_log_p20261231"), Some(day));
        assert_eq!(partition_day("app_log_default"), None);
        assert_eq!(partition_day("app_log_p2026123"), None);
        assert_eq!(partition_day("app_log_p2026123x"), None);
        assert_eq!(partition_day("app_log_p20261332"), None);
        assert_eq!(partition_day("app_log_p+2026123"), None);
    }

    /// 知らせは、捨てたものがあるときだけ、1 分に 1 回まで（その間に捨てた分は次の知らせに足す）。
    #[test]
    fn notices_are_rate_limited_to_one_a_minute() {
        let start = std::time::Instant::now();
        let mut notices = Notices::default();
        assert_eq!(notices.due(0, start), None);
        let first = notices.due(3, start).unwrap();
        assert!(
            first.contains("列があふれた 3 件・書けなかった 0 件"),
            "{first}"
        );
        notices.failed(500, "届かない".into());
        assert_eq!(notices.due(5, start + Duration::from_secs(59)), None);
        let second = notices.due(5, start + Duration::from_secs(60)).unwrap();
        assert!(
            second.contains("列があふれた 2 件・書けなかった 500 件（最後の誤り: 届かない）"),
            "{second}"
        );
        assert_eq!(notices.due(5, start + Duration::from_secs(600)), None);
    }

    /// 期限は LOG_DB_RETENTION_DAYS（既定 30、1 より小さくしない）。
    #[test]
    fn the_retention_comes_from_the_environment() {
        let env = |value: Option<&str>| {
            let map: HashMap<String, String> = value
                .map(|v| (RETENTION_ENV.to_string(), v.to_string()))
                .into_iter()
                .collect();
            Env::from_fn(move |key| map.get(key).cloned())
        };
        assert_eq!(retention_days(&env(None)), 30);
        assert_eq!(retention_days(&env(Some("7"))), 7);
        assert_eq!(retention_days(&env(Some("0"))), 1);
    }

    /// 台の名前は HOSTNAME（前後の空白は落とす）。
    #[test]
    fn the_instance_is_the_hostname() {
        let env = Env::from_fn(|key| (key == "HOSTNAME").then(|| " admin-7d9f ".to_string()));
        assert_eq!(instance_name(&env), "admin-7d9f");
    }
}
