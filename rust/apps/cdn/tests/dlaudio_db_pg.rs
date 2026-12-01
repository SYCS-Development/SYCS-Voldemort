//! 配信の DB の道（受け渡しの DB `sycs_runtime` の表。`sycs_core::db::djaudio`）を、本物の Postgres で確かめる。
//!
//! - 書く・読む: 札と塊を 1 つの取引で入れ、塊の境目をまたいで読める（塊を 4 バイトにして確かめる）。上限を超えたら
//!   何も入れない。札を消すと塊も消える（CASCADE）
//! - 配信: 200 の見出し（Content-Length・Accept-Ranges・ETag・Last-Modified・X-Accel-Buffering）と本文、Range（1 区間・
//!   境目をまたぐ・末尾から）、範囲外の 416、複数の区間は 200、If-None-Match・If-Modified-Since の 304、HEAD は 405
//! - 期限切れは 410 で、札は消さない。別のサーバーは 403。表に無ければ古い置き場（X-Accel-Redirect）
//! - 合計の上限: 期限の近いものから、上限に収まるまで選ぶ
//! - DB に届かないとき（これは Postgres が要らないので、手元でも回る）: 古い置き場に無いリンクは 503、あれば古い置き場
//!
//! `SYCS_TEST_DATABASE_URL` が要るものは `#[ignore]`。CI は Postgres 16 を立てて `--include-ignored` で必ず回す。
//! テスト同士がぶつからないよう、テストごとに別のスキーマを使う（表の名前は、本番と同じでスキーマだけ違う）。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use sycs_cdn::app::{ACCEL_PREFIX, Answer, App, Config, Incoming, Reply, etag_of, http_date};
use sycs_core::db::djaudio::{InsertError, NewEntry, Store};
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";
const GUILD: &str = "999";
/// 配信の時計（止めておく）。
const NOW: f64 = 1_800_000_000.25;
/// 本体（塊を 4 バイトにすると 0123・4567・89 の 3 つ）。
const DATA: &[u8] = b"0123456789";

fn url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI では必須。手元では Postgres を立てて渡す）")
}

/// テスト 1 本ぶんの空のスキーマを作り、そこを見る束（塊は 4 バイト）を返す。
async fn store(name: &str) -> Store {
    let url = url();
    let schema = format!(
        "t_djaudio_{}_{}_{}",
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
    let options = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();
    Store::new(pool).with_chunk_size(4)
}

fn new_entry<'a>(token: &'a str, expires_at: f64) -> NewEntry<'a> {
    NewEntry {
        token,
        guild_id: GUILD,
        title: "曲 A",
        source_url: "https://youtu.be/x",
        filename: "曲 A.mp3",
        extension: ".mp3",
        expires_at,
    }
}

/// 塊の数（CASCADE を確かめる）。
async fn chunk_count(store: &Store, token: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM djaudio_chunk WHERE token = $1")
        .bind(token)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

fn app(dir: &Path, store: Store) -> Arc<App> {
    let config = Config {
        cache_dir: dir.to_path_buf(),
        secure_cookies: false,
        trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
    };
    Arc::new(
        App::new(
            config,
            Arc::new(|| NOW),
            Arc::new(Reporter::new("test", None)),
        )
        .with_store(store),
    )
}

fn request(method: Method, target: &str, headers: &[(&str, &str)]) -> Incoming {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    Incoming {
        method,
        path: target.to_string(),
        query: None,
        headers: map,
        peer: None,
    }
}

/// 尋ねて、見出しと本文（流すものは全部読んだもの）を返す。
async fn ask(app: &Arc<App>, method: Method, target: &str, headers: &[(&str, &str)]) -> Reply {
    match Arc::clone(app)
        .answer(request(method, target, headers))
        .await
    {
        Answer::Whole(reply) => reply,
        Answer::Stream { mut head, body } => {
            head.body = body.read_all().await.expect("本文を読めない");
            head
        }
    }
}

fn files_url(token: &str) -> String {
    format!("/dlaudio/files/{GUILD}/{token}")
}

/// 札と塊を 1 つの取引で入れ、塊の境目をまたいで読め、札を消すと塊も消えること。上限を超えたら何も入れないこと。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn entries_and_chunks_are_written_read_and_cascaded() {
    let store = store("write").await;
    let size = store
        .insert(&new_entry(TOKEN, NOW + 600.0), DATA, 1_000)
        .await
        .unwrap();
    assert_eq!(size, 10);
    let entry = store.get(TOKEN).await.unwrap().expect("札が無い");
    assert_eq!(entry.size_bytes, 10);
    assert_eq!(entry.chunk_size, 4);
    assert_eq!(entry.kind, "djaudio");
    assert_eq!(entry.filename, "曲 A.mp3");
    assert_eq!(entry.expires_at, NOW + 600.0);
    assert!(entry.created_at > 1_700_000_000.0, "{}", entry.created_at);
    assert_eq!(chunk_count(&store, TOKEN).await, 3);
    assert_eq!(
        store.chunk_part(TOKEN, 1, 2, 4).await.unwrap(),
        Some(b"67".to_vec()),
        "塊の終わりで短くなる"
    );
    assert_eq!(store.chunk_part(TOKEN, 3, 0, 4).await.unwrap(), None);
    // メッセージを書き足す（無い印は偽）。
    assert!(store.set_discord_message(TOKEN, "7", "8").await.unwrap());
    assert!(!store.set_discord_message(OTHER, "7", "8").await.unwrap());
    let entry = store.get(TOKEN).await.unwrap().unwrap();
    assert_eq!(entry.message(), Some(("7", "8")));
    // 上限を超えたら、札も塊も入れない。ちょうどは入れる。
    let refused = store.insert(&new_entry(OTHER, NOW + 600.0), DATA, 9).await;
    assert!(
        matches!(refused, Err(InsertError::TooLarge { limit: 9 })),
        "{refused:?}"
    );
    assert_eq!(store.get(OTHER).await.unwrap(), None);
    assert_eq!(chunk_count(&store, OTHER).await, 0);
    store
        .insert(&new_entry(OTHER, NOW + 600.0), DATA, 10)
        .await
        .unwrap();
    assert_eq!(store.total_bytes().await.unwrap(), 20);
    assert_eq!(store.list().await.unwrap().len(), 2);
    // 札を消すと、塊も消える。
    assert_eq!(store.delete(&[TOKEN.to_string()]).await.unwrap(), 1);
    assert_eq!(store.get(TOKEN).await.unwrap(), None);
    assert_eq!(chunk_count(&store, TOKEN).await, 0);
    assert_eq!(chunk_count(&store, OTHER).await, 3);
    // 塊の列は EXTERNAL（圧縮を試さない）。
    let storage: String = sqlx::query_scalar(
        "SELECT attstorage::text FROM pg_attribute \
         WHERE attrelid = 'djaudio_chunk'::regclass AND attname = 'data'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(storage, "e");
}

/// 200 の見出しと本文、Range（境目をまたぐ・末尾から・範囲外の 416・複数の区間は 200）、304、HEAD の 405。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn files_are_streamed_with_ranges_and_validators() {
    let store = store("serve").await;
    store
        .insert(&new_entry(TOKEN, NOW + 600.0), DATA, 1_000)
        .await
        .unwrap();
    let entry = store.get(TOKEN).await.unwrap().unwrap();
    let modified = entry.created_at.floor() as i64;
    let etag = etag_of(modified, 10);
    let last_modified = http_date(modified);
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), store);
    let target = files_url(TOKEN);

    let full = ask(&app, Method::GET, &target, &[]).await;
    assert_eq!(full.status, 200);
    assert_eq!(full.body, DATA);
    assert_eq!(full.header("content-type"), Some("audio/mpeg"));
    assert_eq!(
        full.header("content-disposition"),
        Some("attachment; filename*=utf-8''%E6%9B%B2%20A.mp3")
    );
    assert_eq!(full.header("content-length"), Some("10"));
    assert_eq!(full.header("accept-ranges"), Some("bytes"));
    assert_eq!(full.header("etag"), Some(etag.as_str()));
    assert_eq!(full.header("last-modified"), Some(last_modified.as_str()));
    assert_eq!(full.header("x-accel-buffering"), Some("no"));
    assert_eq!(full.header("x-accel-redirect"), None);
    assert_eq!(full.header("content-range"), None);
    assert_eq!(full.header("vary"), Some("Cookie"));
    assert_eq!(full.header("x-frame-options"), Some("DENY"));

    for (range, start, end) in [
        ("bytes=3-9", 3, 9),
        ("bytes=3-", 3, 9),
        ("bytes=-2", 8, 9),
        ("bytes=4-7", 4, 7),
        ("bytes=0-0", 0, 0),
        ("bytes=7-100", 7, 9),
    ] {
        let part = ask(&app, Method::GET, &target, &[("range", range)]).await;
        assert_eq!(part.status, 206, "{range}");
        assert_eq!(part.body, &DATA[start..=end], "{range}");
        let length = (end - start + 1).to_string();
        assert_eq!(
            part.header("content-length"),
            Some(length.as_str()),
            "{range}"
        );
        let content_range = format!("bytes {start}-{end}/10");
        assert_eq!(
            part.header("content-range"),
            Some(content_range.as_str()),
            "{range}"
        );
    }
    let outside = ask(&app, Method::GET, &target, &[("range", "bytes=10-")]).await;
    assert_eq!(outside.status, 416);
    assert_eq!(outside.header("content-range"), Some("bytes */10"));
    let many = ask(&app, Method::GET, &target, &[("range", "bytes=0-1,5-6")]).await;
    assert_eq!(many.status, 200);
    assert_eq!(many.body, DATA);
    // If-Range が合わなければ、Range に従わず全部。
    let stale = ask(
        &app,
        Method::GET,
        &target,
        &[("range", "bytes=0-1"), ("if-range", "\"old\"")],
    )
    .await;
    assert_eq!(stale.status, 200);
    assert_eq!(stale.body, DATA);

    let cached = ask(
        &app,
        Method::GET,
        &target,
        &[("if-none-match", etag.as_str())],
    )
    .await;
    assert_eq!(cached.status, 304);
    assert!(cached.body.is_empty());
    assert_eq!(cached.header("etag"), Some(etag.as_str()));
    let dated = ask(
        &app,
        Method::GET,
        &target,
        &[("if-modified-since", last_modified.as_str())],
    )
    .await;
    assert_eq!(dated.status, 304);
    let changed = ask(&app, Method::GET, &target, &[("if-none-match", "\"x\"")]).await;
    assert_eq!(changed.status, 200);

    let head = ask(&app, Method::HEAD, &target, &[]).await;
    assert_eq!(head.status, 405);
    assert_eq!(head.header("allow"), Some("GET"));

    let info = ask(
        &app,
        Method::GET,
        &format!("/dlaudio/info/{GUILD}/{TOKEN}"),
        &[],
    )
    .await;
    assert_eq!(info.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&info.body).unwrap();
    assert_eq!(body["token"], TOKEN);
    assert_eq!(body["filename"], "曲 A.mp3");
    assert_eq!(body["remaining_seconds"], 600);
    assert_eq!(body["remaining_minutes"], 10);
}

/// 期限切れは 410 で札を消さず、別のサーバーは 403、印の形が違えば 404、表に無ければ古い置き場から答えること。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn expired_links_are_gone_but_kept_for_the_bot() {
    let store = store("expired").await;
    store
        .insert(&new_entry(TOKEN, NOW - 1.0), DATA, 1_000)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), store.clone());
    let gone = ask(&app, Method::GET, &files_url(TOKEN), &[]).await;
    assert_eq!(gone.status, 410);
    let info = ask(
        &app,
        Method::GET,
        &format!("/dlaudio/info/{GUILD}/{TOKEN}"),
        &[],
    )
    .await;
    assert_eq!(info.status, 410);
    assert!(
        store.get(TOKEN).await.unwrap().is_some(),
        "配信が札を消した"
    );
    assert_eq!(chunk_count(&store, TOKEN).await, 3);

    store
        .insert(&new_entry(OTHER, NOW + 600.0), DATA, 1_000)
        .await
        .unwrap();
    let wrong = ask(&app, Method::GET, &format!("/dlaudio/files/1/{OTHER}"), &[]).await;
    assert_eq!(wrong.status, 403);
    let invalid = ask(&app, Method::GET, "/dlaudio/files/999/short", &[]).await;
    assert_eq!(invalid.status, 404);

    // 表に無いリンクは、古い置き場のファイル（X-Accel-Redirect）。
    let old = "00000000000000000000000000000000";
    std::fs::write(
        dir.path().join(format!("{old}.json")),
        r#"{"guild_id": "999", "filename": "old.mp3", "extension": ".mp3", "expires_at": 1800000600}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join(format!("{old}.mp3")), b"ID3").unwrap();
    let legacy = ask(&app, Method::GET, &files_url(old), &[]).await;
    assert_eq!(legacy.status, 200);
    let accel = format!("{ACCEL_PREFIX}{old}.mp3");
    assert_eq!(legacy.header("x-accel-redirect"), Some(accel.as_str()));
    assert!(legacy.body.is_empty());
    let missing = ask(&app, Method::GET, &files_url("1".repeat(32).as_str()), &[]).await;
    assert_eq!(missing.status, 410);
}

/// 合計の上限: 期限の遠いものから足していき、上限を超えた分（期限の近いもの）を返すこと。期限切れは今より前のもの。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn the_total_limit_picks_the_nearest_expiry_first() {
    let store = store("limit").await;
    let tokens: Vec<String> = ["a", "b", "c"].iter().map(|c| c.repeat(32)).collect();
    for (token, expires_at) in tokens.iter().zip([300.0, 100.0, 200.0]) {
        store
            .insert(&new_entry(token, expires_at), DATA, 1_000)
            .await
            .unwrap();
    }
    let picked = |entries: Vec<sycs_core::db::djaudio::Entry>| {
        entries.into_iter().map(|e| e.token).collect::<Vec<_>>()
    };
    assert!(store.over_limit(30).await.unwrap().is_empty());
    assert_eq!(
        picked(store.over_limit(29).await.unwrap()),
        [tokens[1].clone()]
    );
    assert_eq!(
        picked(store.over_limit(10).await.unwrap()),
        [tokens[1].clone(), tokens[2].clone()]
    );
    assert_eq!(
        picked(store.expired(150.0).await.unwrap()),
        [tokens[1].clone()]
    );
    assert!(
        store.expired(100.0).await.unwrap().is_empty(),
        "ちょうどは切れていない"
    );
    let over = picked(store.over_limit(10).await.unwrap());
    assert_eq!(store.delete(&over).await.unwrap(), 2);
    assert_eq!(store.total_bytes().await.unwrap(), 10);
    assert_eq!(picked(store.list().await.unwrap()), [tokens[0].clone()]);
}

/// DB に届かないとき、古い置き場に無いリンクは 503（410 とは言わない）、あれば古い置き場から答えること。
#[tokio::test]
async fn an_unreachable_store_answers_503_or_the_old_cache() {
    // つながらない口（つなぐのは最初に使うとき）。
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), Store::new(pool));
    let down = ask(&app, Method::GET, &files_url(TOKEN), &[]).await;
    assert_eq!(down.status, 503);
    let page = String::from_utf8_lossy(&down.body);
    assert!(page.contains("ファイルの置き場に届きません"), "{page}");
    let json = ask(
        &app,
        Method::GET,
        &files_url(TOKEN),
        &[("accept", "application/json")],
    )
    .await;
    assert_eq!(json.status, 503);
    std::fs::write(
        dir.path().join(format!("{TOKEN}.json")),
        r#"{"guild_id": "999", "filename": "a.mp3", "expires_at": 1800000600}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join(format!("{TOKEN}.mp3")), b"ID3").unwrap();
    let legacy = ask(&app, Method::GET, &files_url(TOKEN), &[]).await;
    assert_eq!(legacy.status, 200);
    assert!(legacy.header("x-accel-redirect").is_some());
    // 経路の外・HEAD は DB を見ない。
    assert_eq!(
        ask(&app, Method::GET, "/dlaudio/health", &[]).await.status,
        200
    );
    assert_eq!(
        ask(&app, Method::HEAD, &files_url(TOKEN), &[]).await.status,
        405
    );
}
