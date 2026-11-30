"""R2-schema（表を作る役を Rust へ。rust/apps/web の schema と sycs-core の settings）の Rust の変異。

確かめているのは次のとおり。そのどれかが、下の壊れをそれぞれ捕まえること。

- 相場の DB の表を作る口（sycs_webapp::schema::ensure）が、本物の Alembic と同じ表を作ること
  （基準 rust/apps/web/tests/fixtures/schema/。CI の Postgres に当てる tests/schema_golden.rs）
- 版が 0005 の DB と、表が一部ある DB に何も書かないこと・鍵を取らないこと・2 つ同時でも 1 回だけ作ること
- 設定の表を作る口（sycs_core::settings::ensure_tables）が、本物の settings_pg と同じ表と、空から始めた行を
  作ること（基準 rust/crates/sycs-core/tests/fixtures/settings_schema/。tests/settings_schema_golden.rs）
- 設定の表のある DB に何も書かないこと・止まった相手を待ち続けないこと
- 定期の仕事を持たない Web（WEB_SCHEDULER_ENABLED=false）も、空の DB に表を作ること（Python の lifespan は、
  設定に関係なく init_db() を呼ぶ。rust/apps/web/tests/background_pg.rs）

sycs-core の変異は sycs-core と Bot のテストで回る（tools/mutate/run.py）。
"""

KIND = "rust"
W = "rust/apps/web/src/schema.rs"
C = "rust/crates/sycs-core/src/settings.rs"
B = "rust/apps/web/src/background.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        W,
        "        matches!(self, Self::Current | Self::Created)",
        "        matches!(self, Self::Current | Self::Created)",
    ),
    (
        "空の DB に表を作っても、定期の仕事を動かさない",
        W,
        "        matches!(self, Self::Current | Self::Created)",
        "        matches!(self, Self::Current)",
    ),
    (
        "購読の送り先の一意の制約に、Alembic と同じ名前を付けない",
        W,
        "CONSTRAINT uq_push_subscription_endpoint UNIQUE (endpoint)",
        "UNIQUE (endpoint)",
    ),
    (
        "答え合わせの表で、0005 が足した 2 つの列の並びを入れ替える",
        W,
        "tilt_pct_per_day NUMERIC(12, 6), baseline_error_pct NUMERIC(12, 6)",
        "baseline_error_pct NUMERIC(12, 6), tilt_pct_per_day NUMERIC(12, 6)",
    ),
    (
        "版の印の表の主キーに、Alembic と同じ名前（alembic_version_pkc）を付けない",
        W,
        "CONSTRAINT alembic_version_pkc PRIMARY KEY (version_num)",
        "PRIMARY KEY (version_num)",
    ),
    (
        "版の印に 0005 でなく 0004 を入れる",
        W,
        "        .bind(EXPECTED_REVISION)",
        '        .bind("0004")',
    ),
    (
        "表を作る役の鍵を、Python の webapp/db.py と違う値にする",
        W,
        "pub const MIGRATION_ADVISORY_LOCK_KEY: i64 = 721_045_777;",
        "pub const MIGRATION_ADVISORY_LOCK_KEY: i64 = 721_045_778;",
    ),
    (
        "版が 0005 でも、鍵を取ってから確かめる（本番で、ほかの接続の鍵を待つ）",
        W,
        "        SchemaCheck::Current => return Ok(Setup::Current),",
        "        SchemaCheck::Current => {}",
    ),
    (
        "鍵を待っている間にほかの Web が作り終えていても、版を読み直さない",
        W,
        "    let setup = if present.iter().any(|name| name == VERSION_TABLE) {",
        "    let setup = if false {",
    ),
    (
        "Alembic の表が一部ある DB にも、表を作りに行く",
        W,
        "    } else if present.is_empty() {",
        "    } else if true {",
    ),
    (
        "0002 の user_state_* を「表が一部ある」に数えない",
        W,
        "        .chain(NOT_CREATED.iter().copied())\n",
        "",
    ),
    (
        "設定の表も版の行もあっても、排他を取ってから作りに行く（本番で、止まった書き手を待つ）",
        C,
        "    if tables == 2 {",
        "    if tables == 3 {",
    ),
    (
        "設定の表に版の行が無くても、空から始めない",
        C,
        "        if started {",
        "        if true {",
    ),
    (
        "空から始めた版を 0 にする（Python は 1）",
        C,
        "VALUES (1, 1, '{}'::jsonb, $1, now())",
        "VALUES (1, 0, '{}'::jsonb, $1, now())",
    ),
    (
        "2 つが同時に空から始めると、版の行がぶつかって誤りになる",
        C,
        '    ON CONFLICT (id) DO NOTHING";',
        '    ";',
    ),
    (
        "設定の表を作るときに、書き込み（と Python の取り込み）と違う鍵を取る",
        C,
        '    sqlx::query("SELECT pg_advisory_xact_lock($1)")\n        .bind(LOCK_KEY)',
        '    sqlx::query("SELECT pg_advisory_xact_lock($1)")\n        .bind(LOCK_KEY + 1)',
    ),
    (
        "設定の表を作るときの排他の待ちを 1000 倍にする（止まった相手を待ち続ける）",
        C,
        "lock_timeout.as_millis().max(1)",
        "lock_timeout.as_millis().max(1) * 1000",
    ),
    (
        "設定を読み込む前に、表を作らない",
        C,
        "        if ensure_tables(&pool, options.write_timeout).await? {",
        "        if false {",
    ),
    (
        "版の行の表の id を、SQLAlchemy と違って自動の番号（SMALLSERIAL）にしない",
        C,
        "        id SMALLSERIAL NOT NULL, \\",
        "        id SMALLINT NOT NULL, \\",
    ),
    (
        "定期の仕事を持たないプロセス（WEB_SCHEDULER_ENABLED=false）では、表を揃えない",
        B,
        "            Some(tokio::spawn(wait_for_schema(pool, interval)))",
        "            None",
    ),
]
