//! SQL エディタが、本物の Postgres に対して、本物の Python と同じ答えを返すこと。
//!
//! 基準は `fixtures/sql_cells/expected.json`（generate.py が、空の Postgres に、本物の `webapp_admin/api/sql.py` と
//! asyncpg で当てた答え）。Rust が自前で書いた Postgres の手順（`sql::wire`）と、型ごとの読み方（`sql::types`）を、
//! 本物の Postgres と本物の asyncpg の答えに照らす。
//!
//! - `pg_types`（Postgres の型の一覧）: Rust の型の表の OID と名前が、Postgres の `pg_type` と同じこと。DB は要らない
//! - `cells`: 型ごとのセルの JSON（数・日時・配列・`NaN` など）。読み取り専用のトランザクションの中で、`sql::run_one`
//!   に同じ文を流す
//! - `live`: 本物の管理画面の経路に要求を送る。読み取り専用で書き込みが通らないこと・書き込みで確定し、失敗したら
//!   巻き戻ること・打ち切り（`statement_timeout` と手元の時間切れ）・止める（別の接続から `pg_cancel_backend`）・
//!   トランザクションの外の `VACUUM`・木と定義文
//!
//! - 本物の Postgres が要るものは `SYCS_TEST_DATABASE_URL` を使う。手元では飛ばし（`#[ignore]`）、CI は Postgres 16 を
//!   立てて `--include-ignored` で必ず回す
//! - `live` は 1 つのテストの中で順に回す（同じ表を作り直すため、並べて回さない）

mod sql_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sql_support::admin_app;
use support::incoming;
use sycs_admin::app::{AdminApp, Incoming, Reply};
use sycs_admin::jsonsafe;
use sycs_admin::python;
use sycs_admin::sql::pg::PgBackend;
use sycs_admin::sql::{
    Arg, Backend, Connection, PyValue, Server, SqlEditor, cell, pg, run_one, types,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sql_cells");
/// 走り出した文を見つける問い合わせ（generate.py の `ACTIVE_SQL` と同じ）。
const ACTIVE_SQL: &str = "SELECT count(*) FROM pg_stat_activity \
    WHERE state = 'active' AND pid <> pg_backend_pid() AND query LIKE '%' || $1 || '%'";

fn read(name: &str) -> Value {
    let path = format!("{DIR}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path} が読めません: {e}。基準はリポジトリに固定してある（作り直す道具は無い。docs/CI.ja.md の 3.）"
        )
    });
    serde_json::from_str(&text).unwrap()
}

fn names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect()
}

fn database_url() -> String {
    std::env::var("SYCS_TEST_DATABASE_URL")
        .expect("SYCS_TEST_DATABASE_URL が無い（CI は Postgres を立てる）")
}

fn live_server() -> Server {
    let sources = vec![("live".to_string(), database_url())];
    pg::servers(&sources).unwrap().remove(0)
}

fn finish(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "Python と違う（{} 件）:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 基準が例の文書と同じ例を同じ並びで持つこと。
#[test]
fn the_golden_covers_every_case() {
    let data = read("expected.json");
    let document = read("cases.json");
    assert_eq!(names(&data["cells"]), names(&document["cells"]));
    assert_eq!(names(&data["live"]), names(&document["live"]));
}

/// Rust の型の表（OID・名前）が、Postgres の `pg_type` と同じこと（DB は要らない）。
#[test]
fn the_type_table_matches_pg_type() {
    let data = read("expected.json");
    let mut pg_types = std::collections::HashMap::new();
    for pair in data["pg_types"].as_array().unwrap() {
        pg_types.insert(
            pair[0].as_u64().unwrap(),
            pair[1].as_str().unwrap().to_string(),
        );
    }
    // 基準の pg_type が短く作られていないこと（表の型は全部、Postgres の pg_type に行がある。Postgres 16 では、
    // OID が pg_type_oid_below〔6000〕より小さい型は 191 行）。
    assert!(
        pg_types.len() >= types::builtin_types().len(),
        "pg_type の行が少ない（{}）",
        pg_types.len()
    );
    let mut wrong = Vec::new();
    for (oid, name, _) in types::builtin_types() {
        match pg_types.get(&u64::from(*oid)) {
            Some(found) if found == name => {}
            other => wrong.push(format!("OID {oid}: 表は {name} / Postgres は {other:?}")),
        }
    }
    finish(&wrong);
}

/// 読み取り専用のトランザクションの中で 1 文を流す（Python の基準の作り方と同じ）。
async fn read_cell(conn: &mut dyn Connection, sql: &str, limit: i64) -> Result<Value, String> {
    conn.transaction(true);
    conn.start().await.map_err(|e| format!("BEGIN: {e:?}"))?;
    let outcome = run_one(conn, sql, limit, 15.0).await;
    let rolled = conn.rollback().await;
    let mut value = outcome.map_err(|e| format!("{e:?}"))?;
    rolled.map_err(|e| format!("ROLLBACK: {e:?}"))?;
    if let Some(map) = value.as_object_mut() {
        map.remove("elapsedMs");
    }
    Ok(jsonsafe::stringify_big_ints(value))
}

#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn cells_are_read_like_python() {
    let data = read("expected.json");
    let document = read("cases.json");
    let server = live_server();
    let mut conn = PgBackend
        .connect(&server, None, None)
        .await
        .expect("つなげない");
    let mut wrong = Vec::new();
    for (case, source) in data["cells"]
        .as_array()
        .unwrap()
        .iter()
        .zip(document["cells"].as_array().unwrap())
    {
        let name = case["name"].as_str().unwrap();
        let limit = source.get("limit").and_then(Value::as_i64).unwrap_or(500);
        let sql = source["sql"].as_str().unwrap();
        let got = match read_cell(conn.as_mut(), sql, limit).await {
            Ok(got) => got,
            Err(why) => {
                wrong.push(format!("「{name}」が失敗した: {why}"));
                continue;
            }
        };
        let want = &case["result"];
        if want.get("$raise").is_some() {
            wrong.push(format!("「{name}」: Python は失敗した {want}"));
            continue;
        }
        if source.get("python_only").is_some() {
            // asyncpg 独自の値を作る型。Rust は同じ形にならない（列の名前と型の名前だけ比べる）。
            if got["columns"] != want["columns"] {
                wrong.push(format!(
                    "「{name}」の列:\n    Python {}\n    Rust   {}",
                    want["columns"], got["columns"]
                ));
            }
            continue;
        }
        if got != *want {
            wrong.push(format!("「{name}」:\n    Python {want}\n    Rust   {got}"));
        }
    }
    conn.close().await;
    finish(&wrong);
}

/// 前準備を、自動コミットで 1 文ずつ流す。
async fn setup(server: &Server, statements: &Value) {
    let mut conn = PgBackend
        .connect(server, None, None)
        .await
        .expect("つなげない");
    for statement in statements.as_array().unwrap() {
        let sql = statement.as_str().unwrap();
        conn.execute(sql, 15.0)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    conn.close().await;
}

/// `fill`（generate.py と同じ。target では % で逃がす）。
fn fill(value: &Value, server: &str, database: &str, escape: bool) -> Value {
    match value {
        Value::String(text) => {
            let (server, database) = if escape {
                (python::quote(server, ""), python::quote(database, ""))
            } else {
                (server.to_string(), database.to_string())
            };
            Value::String(
                text.replace("$server", &server)
                    .replace("$database", &database),
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| fill(item, server, database, escape))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), fill(item, server, database, escape)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `view`（generate.py と同じ。elapsedMs を除く・pick_table・loose）。
fn view(mut body: Value, step: &Value) -> Value {
    if let Some(map) = body.as_object_mut() {
        map.remove("elapsedMs");
        if let Some(Value::Array(results)) = map.get_mut("results") {
            for result in results {
                if let Some(entry) = result.as_object_mut() {
                    entry.remove("elapsedMs");
                }
            }
        }
    }
    if let Some(pick) = step.get("pick_table") {
        let (schema, table) = (pick[0].as_str().unwrap(), pick[1].as_str().unwrap());
        let mut found = Value::Null;
        for entry in body["schemas"].as_array().into_iter().flatten() {
            if entry["name"] != schema {
                continue;
            }
            for candidate in entry["tables"].as_array().into_iter().flatten() {
                if candidate["name"] == table {
                    let mut item = candidate.clone();
                    if let Some(map) = item.as_object_mut() {
                        map.remove("approxRows");
                        map.remove("bytes");
                    }
                    found = item;
                }
            }
        }
        return found;
    }
    if step.get("loose").and_then(Value::as_bool) == Some(true) {
        let error = body
            .get("error")
            .filter(|error| error.is_object())
            .cloned()
            .unwrap_or(json!({}));
        let pick = |key: &str| error.get(key).cloned().unwrap_or(Value::Null);
        return json!({
            "sqlstate": pick("sqlstate"),
            "statementIndex": pick("statementIndex"),
            "committed": body.get("committed").cloned().unwrap_or(Value::Null),
            "results": body["results"].as_array().map_or(0, Vec::len),
        });
    }
    body
}

/// 基準の見出しと、例の要求から、送る要求を作る。
fn request_of(headers: &Value, step: &Value, server: &str, database: &str) -> Incoming {
    let target = fill(&step["target"], server, database, true);
    let body = step
        .get("json")
        .map(|body| serde_json::to_vec(&fill(body, server, database, false)).unwrap())
        .unwrap_or_default();
    let recorded = json!({
        "method": step["method"],
        "target": target,
        "headers": headers,
        "body_hex": cell::hex(&body),
    });
    incoming(&recorded)
}

/// 答えを比べる形（状態・見出し・読んだ本文）にする。
fn answer(reply: &Reply, step: &Value) -> Value {
    let text = String::from_utf8_lossy(&reply.body).into_owned();
    let is_json = reply
        .headers
        .iter()
        .any(|(name, value)| name == "content-type" && value.starts_with("application/json"));
    let body = if is_json && !text.is_empty() {
        serde_json::from_str(&text).unwrap()
    } else {
        Value::String(text)
    };
    json!({"status": reply.status, "view": view(body, step)})
}

/// 期待の答え（基準）の状態と本文だけ。
fn expected_answer(entry: &Value) -> Value {
    json!({"status": entry["status"], "view": entry["view"]})
}

async fn send(
    app: &Arc<AdminApp>,
    entry: &Value,
    step: &Value,
    server: &str,
    database: &str,
) -> Value {
    let reply = app
        .respond(request_of(&entry["headers"], step, server, database))
        .await;
    answer(&reply, step)
}

/// `marker` を含む文が走り出す（state が active になる）のを待つ。
async fn wait_active(server: &Server, marker: &str) {
    let mut conn = PgBackend
        .connect(server, None, None)
        .await
        .expect("つなげない");
    let args = [Arg::Text(marker.to_string())];
    for _ in 0..300 {
        if let Ok(PyValue::Int(count)) = conn.fetchval(ACTIVE_SQL, &args, 5.0).await
            && count > 0
        {
            conn.close().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    conn.close().await;
    panic!("{marker} を含む文が走り出さなかった");
}

/// 止めるの確かめ（query を別のタスクで送り、走り出したのを見てから cancel を送る）。
async fn run_cancel(
    app: &Arc<AdminApp>,
    expected: &Value,
    scenario: &Value,
    server: &Server,
    database: &str,
) -> Vec<String> {
    let marker = scenario["marker"].as_str().unwrap();
    let query = request_of(
        &expected["query"]["headers"],
        &scenario["query"],
        &server.id,
        database,
    );
    let running = {
        let app = Arc::clone(app);
        tokio::spawn(async move { app.respond(query).await })
    };
    wait_active(server, marker).await;
    let mut got = serde_json::Map::new();
    got.insert(
        "cancel".to_string(),
        send(
            app,
            &expected["cancel"],
            &scenario["cancel"],
            &server.id,
            database,
        )
        .await,
    );
    let reply = tokio::time::timeout(Duration::from_secs(60), running)
        .await
        .expect("止めたのに query が終わらない")
        .unwrap();
    got.insert("query".to_string(), answer(&reply, &scenario["query"]));
    got.insert(
        "again".to_string(),
        send(
            app,
            &expected["again"],
            &scenario["again"],
            &server.id,
            database,
        )
        .await,
    );
    let mut wrong = Vec::new();
    for key in ["query", "cancel", "again"] {
        let want = expected_answer(&expected[key]);
        if got[key] != want {
            wrong.push(format!(
                "  {key}:\n    Python {want}\n    Rust   {}",
                got[key]
            ));
        }
    }
    wrong
}

#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn live_requests_answer_like_python() {
    let data = read("expected.json");
    let document = read("cases.json");
    let server = live_server();
    let database = server.default_database.clone();
    let secret = data["secret"].as_str().unwrap();
    let now = data["now"].as_f64().unwrap();
    let dev_user_id = document["dev_user_id"].as_str().unwrap();
    let mut wrong = Vec::new();
    let mut compared = 0;
    for (case, source) in data["live"]
        .as_array()
        .unwrap()
        .iter()
        .zip(document["live"].as_array().unwrap())
    {
        let name = case["name"].as_str().unwrap();
        setup(&server, &source["setup"]).await;
        let dir = tempfile::tempdir().unwrap();
        let editor = SqlEditor::new(
            vec![("live".to_string(), database_url())],
            Arc::new(PgBackend),
        );
        let app = admin_app(secret, now, dev_user_id, dir.path(), editor);
        if let Some(scenario) = source.get("cancel_scenario") {
            for problem in run_cancel(&app, &case["cancel"], scenario, &server, &database).await {
                wrong.push(format!("「{name}」{problem}"));
            }
            compared += 3;
            continue;
        }
        let steps = case["steps"].as_array().unwrap();
        for (index, (entry, step)) in steps
            .iter()
            .zip(source["steps"].as_array().unwrap())
            .enumerate()
        {
            let started = std::time::Instant::now();
            let got = send(&app, entry, step, &server.id, &database).await;
            let took = started.elapsed().as_secs_f64();
            let want = expected_answer(entry);
            compared += 1;
            if got != want {
                wrong.push(format!(
                    "「{name}」{index}（{}）:\n    Python {want}\n    Rust   {got}",
                    step["json"]["sql"]
                ));
            }
            // 手元の時間切れのあと、Postgres の側の文が本当に止まったこと。止める依頼（CancelRequest）が届いて
            // いなければ、巻き戻しは文が終わるまで待たされ、答えは同じでも、返るのが文の長さだけ遅れる。
            if let Some(limit) = step.get("within_seconds").and_then(Value::as_f64)
                && took > limit
            {
                wrong.push(format!(
                    "「{name}」{index}: 答えが返るまで {took:.1} 秒かかった（{limit} 秒以内のはず）"
                ));
            }
        }
        // 前の例の「実行中の印」が残らないこと（文を流し終えたら必ず消す）。
        let leftover = app.sql().running_tokens();
        if !leftover.is_empty() {
            wrong.push(format!("「{name}」: 実行中の印が残った {leftover:?}"));
        }
    }
    assert!(compared >= 30, "比べた要求が足りない（{compared}）");
    finish(&wrong);
}

/// `GET /admin/api/sql/servers` が、この Postgres のデータベースの一覧と版を返すこと（一覧の中身は場所で違うので、
/// 基準には書かず、ここで直に確かめる）。
#[tokio::test]
#[ignore = "本物の Postgres が要る（SYCS_TEST_DATABASE_URL）"]
async fn servers_lists_the_live_postgres() {
    let data = read("expected.json");
    let document = read("cases.json");
    let server = live_server();
    let dir = tempfile::tempdir().unwrap();
    let editor = SqlEditor::new(
        vec![("live".to_string(), database_url())],
        Arc::new(PgBackend),
    );
    let dev_user_id = document["dev_user_id"].as_str().unwrap();
    let app = admin_app(
        data["secret"].as_str().unwrap(),
        data["now"].as_f64().unwrap(),
        dev_user_id,
        dir.path(),
        editor,
    );
    // 基準の見出し（Cookie つき）を借りる: live の最初の要求のもの。
    let headers = &data["live"][0]["steps"][0]["headers"];
    let step = json!({"method": "GET", "target": "/admin/api/sql/servers"});
    let reply = app
        .respond(request_of(
            headers,
            &step,
            &server.id,
            &server.default_database,
        ))
        .await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    let entry = &body["servers"][0];
    assert_eq!(entry["id"], json!(server.id));
    assert_eq!(entry["error"], Value::Null, "{entry}");
    assert!(
        entry["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "{entry}"
    );
    let found = entry["databases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|database| {
            database["name"] == json!(server.default_database)
                && database["bytes"].as_i64() > Some(0)
        });
    assert!(
        found,
        "データベースの一覧に {} が無い: {entry}",
        server.default_database
    );
}
