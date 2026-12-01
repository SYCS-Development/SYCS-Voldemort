//! VAPID の鍵を表（`metal_prices` の `web_vapid_key`）に置く決め方（`sycs_webapp::push::vapid_table`）を、本物の Postgres
//! で確かめる。
//!
//! - 表が空で鍵のファイルがあれば、ファイルの鍵（配る公開鍵は `public_key.txt` の中身のまま）を表へ取り込む（本番の
//!   既存の鍵を引き継ぐ。変わると登録済みの全端末に届かなくなる）。ファイルは書き換えない。別の台（ファイルの無い
//!   置き場）は表の同じ鍵を使い、ファイルにも同じ鍵を置く（古い版へ戻すときのため）
//! - 2 台が同時に起きても、同じ鍵に決まる
//! - 表に鍵があれば、違う鍵のファイルがあっても表の鍵（ファイルはそのまま）
//! - 環境変数の鍵があれば・自動で作らないなら、表には触らない
//! - 表に届かなければ、新しい鍵を作って使い始めない: ファイルがあればファイル（前と同じ）、無ければ通知を無効にして
//!   ファイルも作らない（これは Postgres が要らないので、手元でも回る）
//! - 表の鍵で、API が公開鍵を配り、署名の鍵が同じ秘密鍵になる
//!
//! `SYCS_TEST_DATABASE_URL` が要るものは `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う。表は版の確かめ（`schema`）とは別に作られる。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use p256::SecretKey;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_webapp::push::vapid::{
    self, PRIVATE_KEY_FILE, PUBLIC_KEY_FILE, VapidConfig, VapidError, public_key_b64url,
};
use sycs_webapp::push::vapid_table::{self, KeyOrigin, Retry, SharedVapid};
use sycs_webapp::schema::{self, Setup};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// テストのやり直し（表を同時に作ると片方が落ちうるので、すぐやり直す）。
const RETRY: Retry = Retry {
    attempts: 5,
    timeout: Duration::from_secs(10),
    interval: Duration::from_millis(50),
};

/// テスト 1 本ぶんの、空のスキーマにつないだ接続の束。
async fn isolated_pool(name: &str) -> PgPool {
    let url = std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）");
    let schema = format!(
        "t_webvapid_{}_{}_{}",
        name,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let admin = PgPool::connect(&url)
        .await
        .expect("Postgres につながらない");
    // スキーマ名はこのテストが英数字だけで作ったもの（外から来た文字列は入らない）。
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let options: PgConnectOptions = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())]);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

/// 誰も待ち受けていない口を指す束（届かない Postgres）。
fn unreachable_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(300))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .unwrap()
}

/// テスト用の決め打ちの鍵（本番では使わない）。
fn secret(byte: u8) -> SecretKey {
    SecretKey::from_slice(&[byte; 32]).unwrap()
}

/// 環境変数の引き方（`VAPID_KEYS_DIR` は `dir`）。
fn lookup(dir: &Path, extra: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let mut map: HashMap<String, String> = extra
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    map.insert(
        "VAPID_KEYS_DIR".to_string(),
        dir.to_string_lossy().into_owned(),
    );
    move |key: &str| map.get(key).cloned()
}

fn no_generation() -> Result<SecretKey, VapidError> {
    panic!("鍵を作るはずのない例で作ろうとした")
}

/// 鍵のファイルを置く（元の決め方で作る。本番の Web が作ったファイルと同じ形）。
fn place_files(dir: &Path, byte: u8) {
    vapid::ensure_generated_keys(dir, || Ok(secret(byte))).unwrap();
}

/// 置き場のファイルの中身（名前 → 中身）。
fn files(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, String)> = entries
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(entry.path()).unwrap(),
            )
        })
        .collect();
    found.sort();
    found
}

/// 表の有無（このテストのスキーマの中だけ）。
async fn has_table(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables \
         WHERE tablename = 'web_vapid_key' AND schemaname = current_schema())",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 表の公開鍵（無ければ None）。
async fn stored_public(pool: &PgPool) -> Option<String> {
    let row: Option<(String, String)> = sqlx::query_as(vapid_table::SELECT_SQL)
        .fetch_optional(pool)
        .await
        .unwrap();
    row.map(|(_, public)| public)
}

async fn load(
    dir: &Path,
    pool: &PgPool,
    generate: impl FnOnce() -> Result<SecretKey, VapidError>,
) -> SharedVapid {
    vapid_table::load_shared_vapid_config(&lookup(dir, &[]), pool, RETRY, generate)
        .await
        .unwrap()
}

/// 署名に使う公開鍵（秘密鍵から作ったもの）。
fn signing_public(config: &VapidConfig) -> String {
    config.signing_keys().unwrap().public_b64url
}

/// 表が空でファイルがあれば、ファイルの鍵を表へ取り込み（配る公開鍵はファイルの中身のまま。ファイルは書き換えない）、
/// 次の台は表の鍵を使って、ファイルの無い置き場には同じ鍵のファイルを作ること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn existing_key_files_are_imported_and_shared() {
    let pool = isolated_pool("import").await;
    let first = tempfile::tempdir().unwrap();
    let keys = first.path().join("vapid");
    place_files(&keys, 7);
    // 本番の公開鍵のファイルは、末尾に改行がある。
    let before = files(&keys);
    let got = load(&keys, &pool, no_generation).await;
    assert_eq!(got.origin, KeyOrigin::ImportedFiles);
    assert!(got.config.is_enabled());
    assert_eq!(
        got.config.public_key.as_deref(),
        Some(public_key_b64url(&secret(7)).as_str())
    );
    assert_eq!(signing_public(&got.config), public_key_b64url(&secret(7)));
    assert_eq!(
        stored_public(&pool).await,
        Some(public_key_b64url(&secret(7)))
    );
    assert_eq!(files(&keys), before, "ファイルは書き換えない");
    // 2 回目（再起動）は表から読む。
    let again = load(&keys, &pool, no_generation).await;
    assert_eq!(again.origin, KeyOrigin::Table);
    assert_eq!(again.config, got.config);
    // ファイルの無い別の台。
    let second = tempfile::tempdir().unwrap();
    let other_keys = second.path().join("vapid");
    let other = load(&other_keys, &pool, no_generation).await;
    assert_eq!(other.origin, KeyOrigin::Table);
    assert_eq!(other.config.public_key, got.config.public_key);
    assert_eq!(signing_public(&other.config), public_key_b64url(&secret(7)));
    // 古い版へ戻すときのため、表の鍵をファイルにも置く（元の決め方で読むと同じ鍵）。
    let old = vapid::load_vapid_config(&lookup(&other_keys, &[]), no_generation).unwrap();
    assert_eq!(old.public_key, got.config.public_key);
    assert_eq!(signing_public(&old), public_key_b64url(&secret(7)));
}

/// 配る公開鍵は、ファイルの中身を確かめずにそのまま引き継ぐこと（前の Web と同じ公開鍵を配り続ける）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_public_key_file_is_kept_as_it_is() {
    let pool = isolated_pool("public_text").await;
    let dir = tempfile::tempdir().unwrap();
    place_files(dir.path(), 7);
    std::fs::write(dir.path().join(PUBLIC_KEY_FILE), "  handed-out-before\r\n").unwrap();
    let got = load(dir.path(), &pool, no_generation).await;
    assert_eq!(got.origin, KeyOrigin::ImportedFiles);
    assert_eq!(got.config.public_key.as_deref(), Some("handed-out-before"));
    assert_eq!(
        stored_public(&pool).await.as_deref(),
        Some("handed-out-before")
    );
}

/// 表もファイルも空の 2 台が同時に起きても、同じ鍵に決まること（片方が作って置き、もう片方はそれを読む）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn two_webs_starting_together_agree() {
    let pool = isolated_pool("race").await;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (left, right) = tokio::join!(
        load(a.path(), &pool, || Ok(secret(1))),
        load(b.path(), &pool, || Ok(secret(2)))
    );
    assert_eq!(left.config.public_key, right.config.public_key);
    assert_eq!(signing_public(&left.config), signing_public(&right.config));
    let mut origins = [format!("{:?}", left.origin), format!("{:?}", right.origin)];
    origins.sort();
    assert_eq!(origins, ["Generated", "Table"]);
    assert_eq!(stored_public(&pool).await, left.config.public_key);
    for dir in [a.path(), b.path()] {
        let old = vapid::load_vapid_config(&lookup(dir, &[]), no_generation).unwrap();
        assert_eq!(old.public_key, left.config.public_key);
    }
}

/// 表に鍵があれば、違う鍵のファイルがあっても表の鍵を使い、ファイルは書き換えないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_table_wins_over_different_files() {
    let pool = isolated_pool("table_wins").await;
    let empty = tempfile::tempdir().unwrap();
    let made = load(empty.path(), &pool, || Ok(secret(3))).await;
    assert_eq!(made.origin, KeyOrigin::Generated);
    let dir = tempfile::tempdir().unwrap();
    place_files(dir.path(), 7);
    let before = files(dir.path());
    let got = load(dir.path(), &pool, no_generation).await;
    assert_eq!(got.origin, KeyOrigin::Table);
    assert_eq!(
        got.config.public_key.as_deref(),
        Some(public_key_b64url(&secret(3)).as_str())
    );
    assert_eq!(signing_public(&got.config), public_key_b64url(&secret(3)));
    assert_eq!(files(dir.path()), before);
}

/// 環境変数の鍵があれば・自動で作らないなら、表を作らず、ファイルも作らないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_environment_and_off_leave_the_table_alone() {
    let pool = isolated_pool("env").await;
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("vapid");
    let env = lookup(
        &keys,
        &[("VAPID_PUBLIC_KEY", " pub "), ("VAPID_PRIVATE_KEY", "priv")],
    );
    let got = vapid_table::load_shared_vapid_config(&env, &pool, RETRY, no_generation)
        .await
        .unwrap();
    assert_eq!(got.origin, KeyOrigin::Env);
    assert_eq!(got.config.public_key.as_deref(), Some("pub"));
    assert_eq!(got.config.private_key.as_deref(), Some("priv"));
    let off = lookup(&keys, &[("VAPID_AUTO_GENERATE", "off")]);
    let got = vapid_table::load_shared_vapid_config(&off, &pool, RETRY, no_generation)
        .await
        .unwrap();
    assert_eq!(got.origin, KeyOrigin::Off);
    assert!(!got.config.is_enabled());
    assert!(!has_table(&pool).await, "表を作らない");
    assert!(!keys.exists(), "ファイルも作らない");
}

/// 表は版の確かめ（Alembic の表の名前）に入らないこと: 表のある空の DB にも、Web は表を全部作れる。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_table_does_not_disturb_the_schema_check() {
    let pool = isolated_pool("schema").await;
    let dir = tempfile::tempdir().unwrap();
    load(dir.path(), &pool, || Ok(secret(4))).await;
    assert!(has_table(&pool).await);
    assert_eq!(schema::ensure(&pool).await.unwrap(), Setup::Created);
    assert_eq!(schema::ensure(&pool).await.unwrap(), Setup::Current);
}

/// 表に届かなければ: ファイルがあれば前と同じくファイルの鍵で動き、無ければ通知を無効にして、新しい鍵を作らず、
/// ファイルも作らないこと（あとで表の鍵と食い違う鍵を残さない）。読めない秘密鍵のファイルは起動を止めること。
#[tokio::test]
async fn without_the_database_no_new_key_is_made() {
    let pool = unreachable_pool();
    let quick = Retry {
        attempts: 2,
        timeout: Duration::from_millis(500),
        interval: Duration::from_millis(10),
    };
    let with_files = tempfile::tempdir().unwrap();
    place_files(with_files.path(), 7);
    let env = lookup(with_files.path(), &[]);
    let got = vapid_table::load_shared_vapid_config(&env, &pool, quick, no_generation)
        .await
        .unwrap();
    assert_eq!(got.origin, KeyOrigin::FilesOnly);
    assert_eq!(
        got.config,
        vapid::load_vapid_config(&env, no_generation).unwrap(),
        "前の決め方と同じ設定"
    );
    let empty = tempfile::tempdir().unwrap();
    let keys = empty.path().join("vapid");
    let env = lookup(&keys, &[]);
    let got = vapid_table::load_shared_vapid_config(&env, &pool, quick, || Ok(secret(5)))
        .await
        .unwrap();
    assert_eq!(got.origin, KeyOrigin::Unavailable);
    assert!(!got.config.is_enabled());
    assert!(!keys.exists(), "鍵のファイルを作らない");
    let broken = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(broken.path()).unwrap();
    std::fs::write(broken.path().join(PRIVATE_KEY_FILE), "not a key").unwrap();
    let env = lookup(broken.path(), &[]);
    let error = vapid_table::load_shared_vapid_config(&env, &pool, quick, no_generation)
        .await
        .unwrap_err();
    assert!(matches!(error, VapidError::Key { .. }), "{error}");
}
