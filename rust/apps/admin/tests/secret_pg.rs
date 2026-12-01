//! セッションの秘密鍵を表（`user_state_audit` の `admin_session_secret`）に置く決め方（`sycs_admin::secret::resolve_shared`）を、
//! 本物の Postgres で確かめる。
//!
//! - 表が空でファイルに鍵があれば、ファイルの鍵を表へ取り込む（本番の既存の鍵を引き継ぐ）。ファイルは書き換えない。
//!   別の台（ファイルの無い置き場）は、表の同じ鍵を使い、ファイルにも同じ鍵を置く（古い版へ戻すときのため）
//! - 2 台が同時に起きても、同じ鍵に決まる
//! - 表に鍵があれば、違う鍵のファイルがあっても表の鍵（ファイルはそのまま）
//! - 環境変数があれば、表には触らない
//! - 表に届かなければ、新しい鍵を表の外で使い始めない: ファイルがあればファイル、無ければその場限りでファイルも作らない
//!   （これは Postgres が要らないので、手元でも回る）
//!
//! `SYCS_TEST_DATABASE_URL` が要るものは `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_admin::secret::{self, Origin, Retry, Shared};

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
        "t_admsecret_{}_{}_{}",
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

/// 表の鍵（無ければ None。表が無ければ None）。
async fn stored(pool: &PgPool) -> Option<String> {
    if !has_table(pool).await {
        return None;
    }
    sqlx::query_scalar(secret::SELECT_SQL)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// 表の有無（このテストのスキーマの中だけ）。
async fn has_table(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables \
         WHERE tablename = 'admin_session_secret' AND schemaname = current_schema())",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

fn key(c: char) -> String {
    c.to_string().repeat(64)
}

fn file_of(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(secret::SECRET_FILENAME)
}

async fn resolve(
    env: Option<&str>,
    dir: &std::path::Path,
    pool: &PgPool,
    generated: char,
) -> Shared {
    secret::resolve_shared(env, dir, pool, RETRY, || key(generated))
        .await
        .unwrap()
}

/// 表が空でファイルがあれば、ファイルの鍵を表へ取り込み（ファイルはそのまま）、次の台は表の鍵を使って、ファイルの
/// 無い置き場には同じ鍵のファイルを作ること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn a_file_secret_is_imported_and_shared() {
    let pool = isolated_pool("import").await;
    let first = tempfile::tempdir().unwrap();
    // 改行の付いた本番のファイル（前後の空白は落として使う）。
    std::fs::write(file_of(first.path()), format!("{}\n", key('a'))).unwrap();
    let got = resolve(None, first.path(), &pool, 'x').await;
    assert_eq!(
        got,
        Shared {
            secret: key('a'),
            origin: Origin::ImportedFile
        }
    );
    assert_eq!(stored(&pool).await, Some(key('a')));
    assert_eq!(
        std::fs::read_to_string(file_of(first.path())).unwrap(),
        format!("{}\n", key('a')),
        "ファイルは書き換えない"
    );
    // 2 回目（再起動）は表から読む。
    let again = resolve(None, first.path(), &pool, 'y').await;
    assert_eq!(again.origin, Origin::Table);
    assert_eq!(again.secret, key('a'));
    // ファイルの無い別の台。
    let second = tempfile::tempdir().unwrap();
    let other = resolve(None, &second.path().join("data"), &pool, 'z').await;
    assert_eq!(
        other,
        Shared {
            secret: key('a'),
            origin: Origin::Table
        }
    );
    assert_eq!(
        std::fs::read_to_string(file_of(&second.path().join("data"))).unwrap(),
        key('a'),
        "古い版へ戻すときのため、表の鍵をファイルにも置く"
    );
}

/// 表もファイルも空の 2 台が同時に起きても、同じ鍵に決まること（片方が作って置き、もう片方はそれを読む）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn two_admins_starting_together_agree() {
    let pool = isolated_pool("race").await;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (left, right) = tokio::join!(
        resolve(None, a.path(), &pool, 'a'),
        resolve(None, b.path(), &pool, 'b')
    );
    assert_eq!(left.secret, right.secret);
    let mut origins = [left.origin, right.origin];
    origins.sort_by_key(|origin| format!("{origin:?}"));
    assert_eq!(origins, [Origin::Generated, Origin::Table]);
    assert_eq!(stored(&pool).await.as_deref(), Some(left.secret.as_str()));
    for dir in [a.path(), b.path()] {
        assert_eq!(std::fs::read_to_string(file_of(dir)).unwrap(), left.secret);
    }
}

/// 表に鍵があれば、違う鍵のファイルがあっても表の鍵を使い、ファイルは書き換えないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_table_wins_over_a_different_file() {
    let pool = isolated_pool("table_wins").await;
    let made = resolve(None, tempfile::tempdir().unwrap().path(), &pool, 'm').await;
    assert_eq!(made.origin, Origin::Generated);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(file_of(dir.path()), key('f')).unwrap();
    let got = resolve(None, dir.path(), &pool, 'x').await;
    assert_eq!(
        got,
        Shared {
            secret: key('m'),
            origin: Origin::Table
        }
    );
    assert_eq!(
        std::fs::read_to_string(file_of(dir.path())).unwrap(),
        key('f')
    );
}

/// 環境変数があれば、表にもファイルにも触らないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_environment_wins_and_leaves_the_table_alone() {
    let pool = isolated_pool("env").await;
    let dir = tempfile::tempdir().unwrap();
    let got = resolve(Some("  env-secret  "), dir.path(), &pool, 'x').await;
    assert_eq!(
        got,
        Shared {
            secret: "env-secret".to_string(),
            origin: Origin::Env
        }
    );
    assert!(!has_table(&pool).await, "表を作らない");
    assert!(!file_of(dir.path()).exists(), "ファイルも作らない");
}

/// 表に届かなければ: ファイルがあればファイルの鍵で動き、無ければその場限りの鍵で動いて、ファイルも作らないこと
/// （あとで表の鍵と食い違う鍵を残さない）。UTF-8 でないファイルは、表に届かなくても起動を止めること。
#[tokio::test]
async fn without_the_database_nothing_new_is_kept() {
    let pool = unreachable_pool();
    let quick = Retry {
        attempts: 2,
        timeout: Duration::from_millis(500),
        interval: Duration::from_millis(10),
    };
    let with_file = tempfile::tempdir().unwrap();
    std::fs::write(file_of(with_file.path()), key('a')).unwrap();
    let got = secret::resolve_shared(None, with_file.path(), &pool, quick, || key('x'))
        .await
        .unwrap();
    assert_eq!(
        got,
        Shared {
            secret: key('a'),
            origin: Origin::FileOnly
        }
    );
    let empty = tempfile::tempdir().unwrap();
    let got = secret::resolve_shared(None, empty.path(), &pool, quick, || key('x'))
        .await
        .unwrap();
    assert_eq!(
        got,
        Shared {
            secret: key('x'),
            origin: Origin::Temporary
        }
    );
    assert!(
        !file_of(empty.path()).exists(),
        "その場限りの鍵はファイルに書かない"
    );
    let broken = tempfile::tempdir().unwrap();
    std::fs::write(file_of(broken.path()), b"\xff\xfe abc").unwrap();
    assert!(
        secret::resolve_shared(None, broken.path(), &pool, quick, || key('x'))
            .await
            .is_err()
    );
}
