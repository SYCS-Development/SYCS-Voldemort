"""W3-5（貴金属の公開サイトの取り込み・修復・背景の処理。rust/apps/web と sycs-core の metal）の Rust の変異。

定期の仕事の時刻が本物の APScheduler と同じこと（基準 rust/apps/web/tests/fixtures/scheduler/）、取り込みと修復が
本物の Python と同じ表を残すこと（基準 store_pg/ の W3-5 の step。CI の Postgres に当てる）、値段のまとめ取りが
本物の metal_service と同じ要求を送ること（基準 rust/crates/sycs-core/tests/fixtures/metalprice/）、ロックの
見張りと引き継ぎ・仕事の中身・起動の順（tests/background_pg.rs とユニットテスト）を確かめている。そのどれかが、
下の壊れをそれぞれ捕まえること。sycs-core の変異は sycs-core と Bot のテストで回る（tools/mutate/run.py）。
"""

KIND = "rust"
S = "rust/apps/web/src/scheduler.rs"
J = "rust/apps/web/src/jobs.rs"
G = "rust/apps/web/src/ingest.rs"
R = "rust/apps/web/src/repair.rs"
B = "rust/apps/web/src/background.rs"
M = "rust/crates/sycs-core/src/metal.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        S,
        "    started - run_time > TimeDelta::seconds(grace_seconds)",
        "    started - run_time > TimeDelta::seconds(grace_seconds)",
    ),
    (
        "猶予ちょうど遅れた回も取りこぼしにする（Python は「猶予より大きい」だけ）",
        S,
        "    started - run_time > TimeDelta::seconds(grace_seconds)",
        "    started - run_time >= TimeDelta::seconds(grace_seconds)",
    ),
    (
        "cron の始まりを秒に切り上げない",
        S,
        "        let local = ceil_second(start).with_timezone(&jst()).naive_local();",
        "        let local = start.with_timezone(&jst()).naive_local();",
    ),
    (
        "時の式に 24 時を許す",
        S,
        '        let hours = parse_field("hour", hour, 0, 23)?;',
        '        let hours = parse_field("hour", hour, 0, 24)?;',
    ),
    (
        "範囲の終わりが 0 のときに、最大として数えない（Python の `last or MAX`）",
        S,
        "    let range = last.filter(|last| *last != 0).unwrap_or(max) - first;",
        "    let range = last.unwrap_or(max) - first;",
    ),
    (
        "始まりの時・分で、秒が 0 でなくても合うことにする",
        S,
        "                if hour == hour0 && minute == minute0 && second0 > 0 {",
        "                if hour == hour0 && minute == minute0 && second0 > 60 {",
    ),
    (
        "間隔の仕事の追いつきを、切り上げずに切り捨てる",
        S,
        "                let count = (elapsed / self.length).ceil();",
        "                let count = (elapsed / self.length).floor();",
    ),
    (
        "まとめる仕事をまとめず、まとめない仕事をまとめる",
        S,
        "    if coalesce && times.len() > 1 {",
        "    if !coalesce && times.len() > 1 {",
    ),
    (
        "前の回が走っていても、同じ仕事をもう 1 つ走らせる",
        S,
        "        if slot.running.load(Ordering::SeqCst) >= slot.spec.max_instances {",
        "        if slot.running.load(Ordering::SeqCst) > slot.spec.max_instances {",
    ),
    (
        "日次の取り込みで、揃っている日も取り直す（強制の向きを逆にする）",
        J,
        "        ingest::store_snapshot(&self.pool, self.prices.as_ref(), today, !force_refresh).await?;",
        "        ingest::store_snapshot(&self.pool, self.prices.as_ref(), today, force_refresh).await?;",
    ),
    (
        "取り込みのあとに応答のキャッシュを捨てない",
        J,
        "today, !force_refresh).await?;\n        self.app.caches().clear_all().await;",
        "today, !force_refresh).await?;",
    ),
    (
        "今日のぶんの予測があるときに作り直し、無いときに作り直さない",
        J,
        "            if current {",
        "            if !current {",
    ),
    (
        "DB の誤りでの再試行を 2 回にする",
        J,
        "                if round == 0 && heal(e.clone()).await {",
        "                if round < 2 && heal(e.clone()).await {",
    ),
    (
        "自己修復の対象を SQLSTATE 23（一意の制約など）にする",
        J,
        '            .is_some_and(|code| code.starts_with("42"));',
        '            .is_some_and(|code| code.starts_with("23"));',
    ),
    (
        "日中の予測の作り直しを、強制にしない",
        J,
        "        Task::IntradayForecast => duties.collect_weekly_forecast_cache(true).await,",
        "        Task::IntradayForecast => duties.collect_weekly_forecast_cache(false).await,",
    ),
    (
        "修復の猶予を、間隔の秒の半分にする",
        J,
        "            300.max(minutes.saturating_mul(60)),",
        "            300.max(minutes.saturating_mul(30)),",
    ),
    (
        "起動時の Web Push の配信で、時刻を守らない",
        J,
        "    if let Err(e) = duties.dispatch_top_delta_notification(true).await {",
        "    if let Err(e) = duties.dispatch_top_delta_notification(false).await {",
    ),
    (
        "値段の丸めで、半分ちょうどを切り捨てる（Python は ROUND_HALF_UP）",
        G,
        "                    if remainder * 2 >= divisor {",
        "                    if remainder * 2 > divisor {",
    ),
    (
        "その日の行が 3 つあっても取り直す（4 つ以上のときだけ飛ばす）",
        G,
        "    if skip_if_exists && existing.len() >= TRACKED.len() {",
        "    if skip_if_exists && existing.len() > TRACKED.len() {",
    ),
    (
        "クールダウンが明けたちょうどの時刻にも取り直さない",
        R,
        "                if until.is_none_or(|until| now < until) {",
        "                if until.is_none_or(|until| now <= until) {",
    ),
    (
        "保存済みの予測の forecast を読み違えて、いつもずれていることにする",
        R,
        '    let Some(forecast) = payload.get("forecast").and_then(Value::as_object) else {',
        '    let Some(forecast) = payload.get("forecasts").and_then(Value::as_object) else {',
    ),
    (
        "ロックの接続が切れていたときに、スケジューラを止めずに取り直しへ進む",
        B,
        "            self.stop_scheduler();\n            self.discard_lock().await;",
        "            self.discard_lock().await;",
    ),
    (
        "ロックを取れなかったのに、取れたことにする",
        B,
        "    Ok(acquired.then_some(conn))",
        "    Ok(Some(conn))",
    ),
    (
        "金属 1 つのまとめ取りが断られても、1 つずつ取り直す（Python はそのまま返す）",
        M,
        "            Err(MetalError::Price(message)) if still_missing.len() > 1 => {",
        "            Err(MetalError::Price(message)) if still_missing.len() > 0 => {",
    ),
    (
        "まとめて頼む金属の区切りの , を %2C にして送る（Python の aiohttp はそのまま送る）",
        M,
        '        .join(",")',
        '        .join("%2C")',
    ),
    (
        "見張りを止めても、走りかけの確かめを止めない（止めるのが DB の待ちを待つ）",
        B,
        "        self.0.abort();",
        "        let _ = &self.0;",
    ),
]
