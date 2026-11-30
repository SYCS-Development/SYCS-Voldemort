"""A9（管理画面の開発者パネルのうち外へ出るもの。rust-06）の Rust の変異。

P2P地震情報・Discord への送信と転記・ニュースの即時送信・チャンネルと利用者の参照が Python と同じ答えを返し、外へ同じ
要求を出すこと（基準 rust/apps/admin/tests/fixtures/dev_remote/。本物の Python を 1 つの偽物〔Discord・P2P地震情報・
ニュースの RSS・Groq〕に当てて作った）を、rust/apps/admin/tests/dev_remote_golden.rs とユニットテストが確かめている。
ニュースの部品の写しは rust/apps/admin/tests/dev_news_golden.rs（Bot の基準）が確かめている。下の壊れを、そのどれかが
それぞれ捕まえること。

震度の名前だけは Python と違う（Python の一覧は 1 段ずつずれていて、震度5弱を「震度4強」と出していた。Python を
消したあと〔2026-11-30〕に P2P地震情報の決まりに合わせ、基準の該当の 2 か所も手で直した）。
"""

KIND = "rust"
R = "rust/apps/admin/src/dev/remote.rs"
N = "rust/apps/admin/src/dev/news.rs"
D = "rust/apps/admin/src/dev/mod.rs"
A = "rust/apps/admin/src/auth.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        R,
        "pub const NEWS_PER_MINUTE: u32 = 5;",
        "pub const NEWS_PER_MINUTE: u32 = 5;",
    ),
    (
        "地震の一覧の回数の制限を 1 つ増やす",
        R,
        "pub const QUAKES_PER_MINUTE: u32 = 10;",
        "pub const QUAKES_PER_MINUTE: u32 = 11;",
    ),
    (
        "ニュースの即時送信の回数の制限を 1 つ増やす",
        R,
        "pub const NEWS_PER_MINUTE: u32 = 5;",
        "pub const NEWS_PER_MINUTE: u32 = 6;",
    ),
    (
        "取る地震の数の既定を 6 にする",
        R,
        "pub const DEFAULT_QUAKE_LIMIT: i128 = 5;",
        "pub const DEFAULT_QUAKE_LIMIT: i128 = 6;",
    ),
    (
        "200 でない 2xx の答えも読む",
        R,
        "        if status != 200 {",
        "        if status >= 300 {",
    ),
    (
        "震度 45 を、気象庁に無い「震度4強」と出す（以前の 1 段ずれ）",
        R,
        '    (45, "震度5弱"),',
        '    (45, "震度4強"),',
    ),
    (
        "震度 60 を、1 段低い「震度6弱」と出す",
        R,
        '    (60, "震度6強"),',
        '    (60, "震度6弱"),',
    ),
    (
        "決まりに無い震度 65 に名前を付ける",
        R,
        '    (70, "震度7"),\n];',
        '    (65, "震度6強"),\n    (70, "震度7"),\n];',
    ),
    (
        "小数の震度（30.0）を整数の鍵として引かない",
        R,
        "        Some(PyJson::Float(x)) => (x.fract() == 0.0 && x.abs() < 1e15).then_some(*x as i64),",
        "        Some(PyJson::Float(_)) => None,",
    ),
    (
        "地震の時刻が空のとき、電文の時刻を使わない",
        R,
        '        _ => py_get(item, "time")?,',
        "        _ => None,",
    ),
    (
        "場所が分からないとき「不明」でなく null にする",
        R,
        "                None => Value::String(UNKNOWN.to_string()),",
        "                None => Value::Null,",
    ),
    (
        "charset を最後のもので決める",
        R,
        '        if found.is_none() && python::strip(key) == "charset" {',
        '        if python::strip(key) == "charset" {',
    ),
    (
        "UTF-8 の先頭になれないバイトを、続きのバイトの誤りと言う",
        R,
        '                        (start + 1, "invalid start byte")',
        '                        (start + 1, "invalid continuation byte")',
    ),
    (
        "空の文も Discord に送る",
        R,
        "    if content.is_empty() {",
        "    if content.is_empty() && false {",
    ),
    (
        "転記の名前を、表示名より利用者名を先にする",
        R,
        '    let username = [author.get("global_name"), author.get("username")]',
        '    let username = [author.get("username"), author.get("global_name")]',
    ),
    (
        "discordapp.com のメッセージの URL を読まない",
        R,
        '    let rest = rest.strip_prefix("app").unwrap_or(rest);',
        '    let rest = rest.strip_prefix("").unwrap_or(rest);',
    ),
    (
        "要約があっても Embed に載せない",
        R,
        "    if !summary.is_empty() {",
        "    if summary.is_empty() {",
    ),
    (
        "Discord へ送る本文を詰めた書き方にする（aiohttp の json= と違うバイト）",
        R,
        "    let body = python::dumps(payload, python::DEFAULT);",
        "    let body = python::dumps(payload, python::COMPACT);",
    ),
    (
        "チャンネルを名前の逆の順に並べる",
        R,
        "    keyed.sort_by(|a, b| a.0.cmp(&b.0));",
        "    keyed.sort_by(|a, b| b.0.cmp(&a.0));",
    ),
    (
        "種類が false のチャンネルをテキストに入れない",
        R,
        "        Some(Value::Bool(b)) => Ok(types.contains(&i64::from(*b))),",
        "        Some(Value::Bool(_)) => Ok(false),",
    ),
    (
        "チャンネルの一覧を、全角のままのサーバーの ID で引く",
        R,
        "        .fetch(site.discord(), &to_int(&gid), &now)",
        "        .fetch(site.discord(), &gid, &now)",
    ),
    (
        "ID から作られた時刻の起点を 1 秒ずらす",
        R,
        "pub const DISCORD_EPOCH_MS: u128 = 1_420_070_400_000;",
        "pub const DISCORD_EPOCH_MS: u128 = 1_420_070_401_000;",
    ),
    (
        "bot の欄を真偽にせず、そのまま返す",
        R,
        '        ("bot", Value::Bool(python::truthy(&field("bot")))),',
        '        ("bot", field("bot")),',
    ),
    (
        "日本時間の時差を 8 時間にする",
        N,
        "const JST_SECONDS: i32 = 9 * 3600;",
        "const JST_SECONDS: i32 = 8 * 3600;",
    ),
    (
        "要約を使い回さない（同じ記事でも Groq を叩き直す）",
        N,
        "        if let Some(cached) = self.cache().get(&key, monotonic()) {",
        "        if let Some(cached) = None::<String> {",
    ),
    (
        "地震の一覧を GET でなく POST で受ける",
        D,
        '            "/admin/api/dev/earthquakes",\n            &get,',
        '            "/admin/api/dev/earthquakes",\n            &post,',
    ),
    (
        "Discord へ JSON の種類を名乗らずに送る",
        A,
        '            .header(reqwest::header::CONTENT_TYPE, "application/json")',
        '            .header(reqwest::header::CONTENT_TYPE, "text/plain")',
    ),
]
