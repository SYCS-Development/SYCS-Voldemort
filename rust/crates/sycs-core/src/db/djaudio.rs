//! DJAudio の配信するファイルを、受け渡しの DB（`sycs_runtime`。[`super::runtime_pool`]）の表に置く。
//!
//! もとは Bot と配信が同じボリュームの置き場（`/app/data/djaudio_cache`）を読み書きしていた（`<token>.mp3` と札の
//! `<token>.json`）。同じアプリを何台も動かす（k3s で複数のノード）と、置き場を分け合えないので、表へ移す。
//!
//! | 表 | 中身 | 書く | 読む・消す |
//! |---|---|---|---|
//! | `djaudio_entry` | 札（いままでの `<token>.json` の項目と、大きさ・塊の大きさ・作った時刻） | Bot（登録・メッセージの書き足し） | 配信（確かめて流す）・開発者パネル（一覧・1 件削除）・Bot（期限切れと上限の掃除） |
//! | `djaudio_chunk` | 本体を [`CHUNK_SIZE`]（1MiB）ずつに切ったもの（`seq` は 0 から） | Bot（札と同じ取引） | 配信（1 つずつ短い問い合わせで読む）。札を消すと一緒に消える（`ON DELETE CASCADE`） |
//!
//! - 札と塊は **1 つの取引で入れる**（途中で落ちたら、どちらも入らない。配信が書きかけを見ることはない）
//! - 期限（`expires_at`）はいままでと同じ UNIX 時間の秒（小数）。比べ方も同じ（今が期限より後なら切れている）
//! - **消すのは Bot だけ**（期限切れ〔[`Store::expired`]〕と合計の上限〔[`Store::over_limit`]〕。リンクを載せた
//!   Discord のメッセージも Bot が消す）。配信は期限切れでも消さない（410 を返すだけ）
//! - 塊の列は `STORAGE EXTERNAL`（MP3 は縮まないので圧縮を試さない。一部だけ読むとき〔Range〕に、要るところだけ
//!   読める）
//! - 表を作るのは、最初に使うとき（`CREATE TABLE IF NOT EXISTS`。何台が同時に作りに行っても型〔`pg_type`〕の一意違反で
//!   落ちないよう、[`SCHEMA_LOCK_KEY`] の取引の advisory lock の中で作る）
//! - バックアップ（`docker/postgres-backup.sh`）は、この 2 つの表の中身を外す（形だけ入る）

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::PgPool;
use tokio::io::{AsyncRead, AsyncReadExt};

/// 表を作るときの取引の advisory lock の鍵（`sycs_runtime` の中。ほかの担当・表の鍵〔721045501・721045601・
/// 721045602・721045701・ログの 721045801・721045802〕とは別の値）。
pub const SCHEMA_LOCK_KEY: i64 = 721_045_901;
/// 1 つの塊の大きさ（1MiB）。
pub const CHUNK_SIZE: usize = 1024 * 1024;
/// 配信できる拡張子（Bot と配信の `EXTENSIONS` と同じ。表の CHECK も同じ）。
pub const EXTENSIONS: [&str; 4] = [".mp3", ".zip", ".ogg", ".wav"];
/// 1 ファイルの上限の既定（`DJAUDIO_MAX_FILE_BYTES`。200MiB）。
pub const DEFAULT_MAX_FILE_BYTES: u64 = 209_715_200;
/// 置き場の合計の上限の既定（`DJAUDIO_CACHE_MAX_TOTAL_BYTES`。5GiB）。
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 5_368_709_120;

/// 札の表。
pub const ENTRY_DDL: &str = "CREATE TABLE IF NOT EXISTS djaudio_entry (\
     token TEXT PRIMARY KEY, \
     guild_id TEXT NOT NULL, \
     title TEXT NOT NULL, \
     source_url TEXT NOT NULL, \
     filename TEXT NOT NULL, \
     extension TEXT NOT NULL CHECK (extension IN ('.mp3', '.zip', '.ogg', '.wav')), \
     kind TEXT NOT NULL DEFAULT 'djaudio', \
     size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0), \
     chunk_size INTEGER NOT NULL CHECK (chunk_size > 0), \
     created_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
     expires_at DOUBLE PRECISION NOT NULL, \
     discord_channel_id TEXT, \
     discord_message_id TEXT)";
/// 期限の索引（掃除が期限で引く。上限の掃除も期限の近い順に並べる）。
pub const ENTRY_EXPIRES_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS djaudio_entry_expires_at_idx ON djaudio_entry (expires_at)";
/// 塊の表。
pub const CHUNK_DDL: &str = "CREATE TABLE IF NOT EXISTS djaudio_chunk (\
     token TEXT NOT NULL REFERENCES djaudio_entry (token) ON DELETE CASCADE, \
     seq INTEGER NOT NULL CHECK (seq >= 0), \
     data BYTEA NOT NULL, \
     PRIMARY KEY (token, seq))";
/// 作る表（この順）。
const SCHEMA: [&str; 3] = [ENTRY_DDL, ENTRY_EXPIRES_INDEX_DDL, CHUNK_DDL];
/// 表を作る間、ほかの台を待たせる（取引が終われば外れる）。
const SCHEMA_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock($1)";
/// 塊の列の置き方（`e` なら EXTERNAL）。
const CHUNK_STORAGE_SQL: &str = "SELECT attstorage::text FROM pg_attribute \
     WHERE attrelid = 'djaudio_chunk'::regclass AND attname = 'data'";
/// 塊の列を EXTERNAL にする（まだのときだけ流す。表を一瞬止めるので、毎回は流さない）。
const CHUNK_SET_EXTERNAL_SQL: &str =
    "ALTER TABLE djaudio_chunk ALTER COLUMN data SET STORAGE EXTERNAL";

/// 札を入れる（大きさは塊を入れ終えてから書く）。
const INSERT_ENTRY_SQL: &str = "INSERT INTO djaudio_entry \
     (token, guild_id, title, source_url, filename, extension, kind, size_bytes, chunk_size, expires_at) \
     VALUES ($1, $2, $3, $4, $5, $6, 'djaudio', 0, $7, $8)";
/// 塊を 1 つ入れる。
const INSERT_CHUNK_SQL: &str = "INSERT INTO djaudio_chunk (token, seq, data) VALUES ($1, $2, $3)";
/// 入れ終えた大きさを書く。
const SET_SIZE_SQL: &str = "UPDATE djaudio_entry SET size_bytes = $2 WHERE token = $1";
/// リンクを載せたメッセージを書き足す。
const SET_MESSAGE_SQL: &str = "UPDATE djaudio_entry \
     SET discord_channel_id = $2, discord_message_id = $3 WHERE token = $1";
/// 札を 1 つ（作った時刻は UNIX 時間の秒）。
const SELECT_ENTRY_SQL: &str = "SELECT token, guild_id, title, source_url, filename, extension, kind, \
     size_bytes, chunk_size, EXTRACT(EPOCH FROM created_at)::float8, expires_at, \
     discord_channel_id, discord_message_id FROM djaudio_entry WHERE token = $1";
/// 札の全部（作った時刻の新しい順。開発者パネルの一覧）。
const SELECT_ALL_SQL: &str = "SELECT token, guild_id, title, source_url, filename, extension, kind, \
     size_bytes, chunk_size, EXTRACT(EPOCH FROM created_at)::float8, expires_at, \
     discord_channel_id, discord_message_id FROM djaudio_entry ORDER BY created_at DESC, token";
/// 期限を過ぎた札（今が期限より後。印の順）。
const SELECT_EXPIRED_SQL: &str = "SELECT token, guild_id, title, source_url, filename, extension, kind, \
     size_bytes, chunk_size, EXTRACT(EPOCH FROM created_at)::float8, expires_at, \
     discord_channel_id, discord_message_id FROM djaudio_entry WHERE expires_at < $1 ORDER BY token";
/// 合計が上限を超えた分の札（期限の遠いものから足していき、上限を超えたところから先。期限の近い順に返す）。
const SELECT_OVER_LIMIT_SQL: &str = "SELECT token, guild_id, title, source_url, filename, extension, kind, \
     size_bytes, chunk_size, EXTRACT(EPOCH FROM created_at)::float8, expires_at, \
     discord_channel_id, discord_message_id FROM (\
     SELECT e.*, SUM(e.size_bytes) OVER (ORDER BY e.expires_at DESC, e.created_at DESC, e.token DESC) AS kept \
     FROM djaudio_entry e) ranked \
     WHERE kept > $1 ORDER BY expires_at, created_at, token";
/// 合計の大きさ。
const TOTAL_SQL: &str = "SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM djaudio_entry";
/// 塊の一部（`offset` は 0 から。substring は 1 から数える）。
const SELECT_CHUNK_PART_SQL: &str = "SELECT substring(data FROM $3 + 1 FOR $4) FROM djaudio_chunk \
     WHERE token = $1 AND seq = $2";
/// 札を消す（塊も一緒に消える）。
const DELETE_SQL: &str = "DELETE FROM djaudio_entry WHERE token = ANY($1)";

/// 札（[`ENTRY_DDL`] の 1 行）。
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// 印（uuid4 の 16 進 32 桁）。
    pub token: String,
    /// どのサーバーのものか（配信のときに URL と突き合わせる。文字のまま比べる）。
    pub guild_id: String,
    /// 表示する題。
    pub title: String,
    /// 元の URL。
    pub source_url: String,
    /// ダウンロードのときのファイル名（拡張子つき）。
    pub filename: String,
    /// 拡張子（[`EXTENSIONS`] のどれか）。
    pub extension: String,
    /// 種類（いまは `djaudio` だけ）。
    pub kind: String,
    /// 本体の大きさ（バイト）。
    pub size_bytes: i64,
    /// 塊の大きさ（バイト。最後の塊だけ短い）。
    pub chunk_size: i32,
    /// 作った時刻（UNIX 時間の秒）。ETag と Last-Modified に使う。
    pub created_at: f64,
    /// 期限（UNIX 時間の秒）。
    pub expires_at: f64,
    /// リンクを載せたメッセージのチャンネル（まだ送っていなければ無い）。
    pub discord_channel_id: Option<String>,
    /// リンクを載せたメッセージ。
    pub discord_message_id: Option<String>,
}

/// 表から読んだ 1 行（[`Entry`] の並び）。
type EntryRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i32,
    f64,
    f64,
    Option<String>,
    Option<String>,
);

impl From<EntryRow> for Entry {
    fn from(row: EntryRow) -> Self {
        Self {
            token: row.0,
            guild_id: row.1,
            title: row.2,
            source_url: row.3,
            filename: row.4,
            extension: row.5,
            kind: row.6,
            size_bytes: row.7,
            chunk_size: row.8,
            created_at: row.9,
            expires_at: row.10,
            discord_channel_id: row.11,
            discord_message_id: row.12,
        }
    }
}

impl Entry {
    /// 期限を過ぎているか（今が期限より後。ちょうどのときは、まだ切れていない）。
    pub fn is_expired(&self, now: f64) -> bool {
        now > self.expires_at
    }

    /// リンクを載せたメッセージ（チャンネルとメッセージの両方が空でないときだけ）。
    pub fn message(&self) -> Option<(&str, &str)> {
        match (
            self.discord_channel_id.as_deref(),
            self.discord_message_id.as_deref(),
        ) {
            (Some(channel), Some(message)) if !channel.is_empty() && !message.is_empty() => {
                Some((channel, message))
            }
            _ => None,
        }
    }
}

/// 入れる札（大きさ・塊の大きさ・作った時刻は入れるときに決まる）。
#[derive(Clone, Copy, Debug)]
pub struct NewEntry<'a> {
    /// 印。
    pub token: &'a str,
    /// どのサーバーのものか（数を文字にしたもの）。
    pub guild_id: &'a str,
    /// 表示する題。
    pub title: &'a str,
    /// 元の URL。
    pub source_url: &'a str,
    /// ダウンロードのときのファイル名（拡張子つき）。
    pub filename: &'a str,
    /// 拡張子（[`EXTENSIONS`] のどれか）。
    pub extension: &'a str,
    /// 期限（UNIX 時間の秒）。
    pub expires_at: f64,
}

/// 入れられなかったわけ。
#[derive(Debug)]
pub enum InsertError {
    /// 上限（バイト）より大きい。何も入れていない。
    TooLarge {
        /// 上限。
        limit: u64,
    },
    /// 本体を読めなかった。何も入れていない。
    Read(std::io::Error),
    /// 表に入れられなかった（届かない など）。何も入れていない。
    Db(sqlx::Error),
}

impl std::fmt::Display for InsertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { limit } => write!(f, "上限（{limit} バイト）より大きい"),
            Self::Read(e) => write!(f, "本体を読めませんでした: {e}"),
            Self::Db(e) => write!(f, "表に入れられませんでした: {e}"),
        }
    }
}

impl std::error::Error for InsertError {}

impl From<sqlx::Error> for InsertError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// DJAudio の表（接続の束と、表を作ったか）。写しても同じ束・同じ「作ったか」を見る。
#[derive(Clone, Debug)]
pub struct Store {
    pool: PgPool,
    chunk_size: usize,
    schema_ready: Arc<AtomicBool>,
}

impl Store {
    /// 作る（まだつながない。表を作るのは最初に使うとき）。塊の大きさは [`CHUNK_SIZE`]。
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            chunk_size: CHUNK_SIZE,
            schema_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 入れるときの塊の大きさを変える（テストが、塊の境目をまたぐ読み方を小さいファイルで確かめるのに使う）。
    /// 読む側は札の `chunk_size` を使うので、入れたあとで変えても読める。
    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = chunk_size.clamp(1, i32::MAX as usize);
        self
    }

    /// 接続の束。
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// 表が無ければ作る（このプロセスで 1 回できたら、あとは何もしない）。
    pub async fn ensure_schema(&self) -> Result<(), sqlx::Error> {
        if self.schema_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(SCHEMA_LOCK_SQL)
            .bind(SCHEMA_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        for ddl in SCHEMA {
            sqlx::query(ddl).execute(&mut *tx).await?;
        }
        let storage: Option<String> = sqlx::query_scalar(CHUNK_STORAGE_SQL)
            .fetch_optional(&mut *tx)
            .await?;
        if storage.as_deref() != Some("e") {
            sqlx::query(CHUNK_SET_EXTERNAL_SQL)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.schema_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// 札と本体を 1 つの取引で入れ、本体の大きさを返す。本体は `data` から終わりまで読む（塊ずつ）。
    ///
    /// 読んだ量が `max_bytes` を超えたら、そこでやめて何も入れない（[`InsertError::TooLarge`]）。
    pub async fn insert<R>(
        &self,
        entry: &NewEntry<'_>,
        mut data: R,
        max_bytes: u64,
    ) -> Result<u64, InsertError>
    where
        R: AsyncRead + Unpin,
    {
        self.ensure_schema().await?;
        let chunk_size = i32::try_from(self.chunk_size).unwrap_or(i32::MAX);
        let mut tx = self.pool.begin().await?;
        sqlx::query(INSERT_ENTRY_SQL)
            .bind(entry.token)
            .bind(entry.guild_id)
            .bind(entry.title)
            .bind(entry.source_url)
            .bind(entry.filename)
            .bind(entry.extension)
            .bind(chunk_size)
            .bind(entry.expires_at)
            .execute(&mut *tx)
            .await?;
        let mut buffer = vec![0u8; self.chunk_size];
        let mut total: u64 = 0;
        let mut seq: i32 = 0;
        loop {
            let filled = read_full(&mut data, &mut buffer)
                .await
                .map_err(InsertError::Read)?;
            if filled == 0 {
                break;
            }
            total += filled as u64;
            if total > max_bytes {
                // 取引は落とせば戻る（札も、それまでの塊も入らない）。
                return Err(InsertError::TooLarge { limit: max_bytes });
            }
            sqlx::query(INSERT_CHUNK_SQL)
                .bind(entry.token)
                .bind(seq)
                .bind(&buffer[..filled])
                .execute(&mut *tx)
                .await?;
            seq += 1;
            if filled < buffer.len() {
                break;
            }
        }
        sqlx::query(SET_SIZE_SQL)
            .bind(entry.token)
            .bind(i64::try_from(total).unwrap_or(i64::MAX))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(total)
    }

    /// 札に、リンクを載せたメッセージを書き足す。札が無ければ偽。
    pub async fn set_discord_message(
        &self,
        token: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<bool, sqlx::Error> {
        self.ensure_schema().await?;
        let done = sqlx::query(SET_MESSAGE_SQL)
            .bind(token)
            .bind(channel_id)
            .bind(message_id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// 札を 1 つ（無ければ `None`。期限切れでも返す。切れているかは呼ぶ側が [`Entry::is_expired`] で見る）。
    pub async fn get(&self, token: &str) -> Result<Option<Entry>, sqlx::Error> {
        self.ensure_schema().await?;
        let row: Option<EntryRow> = sqlx::query_as(SELECT_ENTRY_SQL)
            .bind(token)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Entry::from))
    }

    /// 札の全部（作った時刻の新しい順）。
    pub async fn list(&self) -> Result<Vec<Entry>, sqlx::Error> {
        self.ensure_schema().await?;
        let rows: Vec<EntryRow> = sqlx::query_as(SELECT_ALL_SQL)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Entry::from).collect())
    }

    /// 期限を過ぎた札（今が期限より後。印の順）。
    pub async fn expired(&self, now: f64) -> Result<Vec<Entry>, sqlx::Error> {
        self.ensure_schema().await?;
        let rows: Vec<EntryRow> = sqlx::query_as(SELECT_EXPIRED_SQL)
            .bind(now)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Entry::from).collect())
    }

    /// 合計が `max_total` バイトに収まるよう消すべき札（期限の近い順。収まっていれば空）。
    ///
    /// 期限の遠いもの（同じなら作った時刻の新しいもの）から足していき、`max_total` を超えたところから先を返す。
    pub async fn over_limit(&self, max_total: u64) -> Result<Vec<Entry>, sqlx::Error> {
        self.ensure_schema().await?;
        let rows: Vec<EntryRow> = sqlx::query_as(SELECT_OVER_LIMIT_SQL)
            .bind(i64::try_from(max_total).unwrap_or(i64::MAX))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Entry::from).collect())
    }

    /// 合計の大きさ（バイト）。
    pub async fn total_bytes(&self) -> Result<i64, sqlx::Error> {
        self.ensure_schema().await?;
        sqlx::query_scalar(TOTAL_SQL).fetch_one(&self.pool).await
    }

    /// 塊 `seq` の `offset` バイト目から `len` バイト（塊が無ければ `None`。塊の終わりで短くなる）。
    pub async fn chunk_part(
        &self,
        token: &str,
        seq: i32,
        offset: i32,
        len: i32,
    ) -> Result<Option<Vec<u8>>, sqlx::Error> {
        self.ensure_schema().await?;
        sqlx::query_scalar(SELECT_CHUNK_PART_SQL)
            .bind(token)
            .bind(seq)
            .bind(offset)
            .bind(len)
            .fetch_optional(&self.pool)
            .await
    }

    /// 札を消す（塊も一緒に消える）。消した数を返す。
    pub async fn delete(&self, tokens: &[String]) -> Result<u64, sqlx::Error> {
        if tokens.is_empty() {
            return Ok(0);
        }
        self.ensure_schema().await?;
        let done = sqlx::query(DELETE_SQL)
            .bind(tokens.to_vec())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }
}

/// `buffer` が埋まるか、終わりまで読む（読んだ量を返す。0 なら終わり）。
async fn read_full<R>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize>
where
    R: AsyncRead + Unpin,
{
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..]).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表の拡張子の CHECK が、配信できる拡張子の並びと同じであること。
    #[test]
    fn the_extension_check_lists_every_extension() {
        let listed = EXTENSIONS
            .iter()
            .map(|e| format!("'{e}'"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(ENTRY_DDL.contains(&format!("CHECK (extension IN ({listed}))")));
        assert!(CHUNK_DDL.contains("REFERENCES djaudio_entry (token) ON DELETE CASCADE"));
    }

    /// 上限の既定が、本人が決めた値（1 ファイル 200MB・合計 5GB）であること。表の鍵が、ほかの担当・表の鍵と別であること。
    #[test]
    fn the_default_limits_are_the_agreed_ones() {
        for other in [
            721_045_501,
            721_045_601,
            721_045_602,
            721_045_701,
            721_045_801,
            721_045_802,
            721_045_777,
        ] {
            assert_ne!(SCHEMA_LOCK_KEY, other);
        }
        assert_eq!(DEFAULT_MAX_FILE_BYTES, 200 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_TOTAL_BYTES, 5 * 1024 * 1024 * 1024);
        assert_eq!(CHUNK_SIZE, 1_048_576);
    }

    /// 書かれたメッセージは、チャンネルとメッセージの両方が空でないときだけ返すこと。
    #[test]
    fn a_message_needs_both_ids() {
        let mut entry = Entry {
            token: "t".into(),
            guild_id: "1".into(),
            title: String::new(),
            source_url: String::new(),
            filename: "a.mp3".into(),
            extension: ".mp3".into(),
            kind: "djaudio".into(),
            size_bytes: 0,
            chunk_size: 4,
            created_at: 0.0,
            expires_at: 10.0,
            discord_channel_id: Some("7".into()),
            discord_message_id: None,
        };
        assert_eq!(entry.message(), None);
        entry.discord_message_id = Some(String::new());
        assert_eq!(entry.message(), None);
        entry.discord_message_id = Some("8".into());
        assert_eq!(entry.message(), Some(("7", "8")));
        assert!(!entry.is_expired(10.0));
        assert!(entry.is_expired(10.000_001));
    }

    /// 読み切るまで読み、埋まったら止まること（短い読み取りが続いても塊を埋める）。
    #[tokio::test]
    async fn read_full_fills_the_buffer() {
        let data: &[u8] = b"abcdefghij";
        let mut reader = data;
        let mut buffer = [0u8; 4];
        assert_eq!(read_full(&mut reader, &mut buffer).await.unwrap(), 4);
        assert_eq!(&buffer, b"abcd");
        assert_eq!(read_full(&mut reader, &mut buffer).await.unwrap(), 4);
        assert_eq!(read_full(&mut reader, &mut buffer).await.unwrap(), 2);
        assert_eq!(&buffer[..2], b"ij");
        assert_eq!(read_full(&mut reader, &mut buffer).await.unwrap(), 0);
    }
}
