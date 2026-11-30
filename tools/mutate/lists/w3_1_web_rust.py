"""W3-1（貴金属の公開サイトの API の骨組み・ミドルウェア・純度の一覧・値段の計算。rust/apps/web）の Rust の変異。

Web は Python の Web と同じ答えを返すこと（基準 rust/apps/web/tests/fixtures/prices_calculate/・purity_options/）、
共有キャッシュとレート制限は Python と同じ鍵と手順で Valkey を使うこと（tests/shared_cache.rs の偽物の Valkey）を
確かめている。そのどれか（とユニットテスト）が、下の壊れをそれぞれ捕まえること。
"""

KIND = "rust"
A = "rust/apps/web/src/app.rs"
E = "rust/apps/web/src/errors.rs"
H = "rust/apps/web/src/hosts.rs"
R = "rust/apps/web/src/ratelimit.rs"
P = "rust/apps/web/src/prices.rs"
D = "rust/apps/web/src/decimal.rs"
Q = "rust/apps/web/src/params.rs"
C = "rust/apps/web/src/cache.rs"
S = "rust/crates/sycs-web/src/routing.rs"
W = "rust/crates/sycs-web/src/reply.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        A,
        '        if url_path.starts_with("/api/") {',
        '        if url_path.starts_with("/api/") {',
    ),
    (
        "/api/ の外（/health）もレート制限で数える",
        A,
        '        if url_path.starts_with("/api/") {',
        "        if url_path.starts_with('/') {",
    ),
    (
        "Vary: Accept-Encoding を付けない（Python の GZipMiddleware はいつも付ける）",
        A,
        '                reply.add_vary("Accept-Encoding");',
        '                reply.add_vary("Accept");',
    ),
    (
        "素の 500 にもセキュリティの見出しを付ける（Python は ServerErrorMiddleware が一番外）",
        A,
        "                Reply::plain_server_error()",
        "                { let mut r = Reply::plain_server_error(); security::add_headers(&mut r); r }",
    ),
    (
        "calculate の枠を使わない（全部を default の枠で数える）",
        A,
        "            let is_calculate = url_path == CALCULATE_PATH;",
        "            let is_calculate = false;",
    ),
    (
        "答えに渡した見出しの名前を小文字にしない（Cache-Control・Retry-After のまま）",
        W,
        "            .map(|(name, value)| (name.to_ascii_lowercase(), (*value).to_string()))",
        "            .map(|(name, value)| (name.to_string(), (*value).to_string()))",
    ),
    (
        "422 の文の loc に query を残す",
        E,
        'Some("query" | "body" | "path")',
        'Some("body" | "path")',
    ),
    (
        "*.wild.example を、点の無い後ろの一致（xwild.example も通す）にする",
        H,
        "            let wildcard = pattern.strip_prefix('*');",
        '            let wildcard = pattern.strip_prefix("*.");',
    ),
    ("www. への付け替えをしない（400 にする）", H, "                www = true;", "                www = false;"),
    (
        "Host のポートを落とさずに比べる",
        H,
        "        let lowered = parsed.host.to_lowercase();",
        "        let lowered = parsed.authority().to_lowercase();",
    ),
    (
        "Host を小文字にせずに比べる（starlette 1.6 までの比べ方）",
        H,
        "        let lowered = parsed.host.to_lowercase();",
        "        let lowered = parsed.host.clone();",
    ),
    (
        "一覧を小文字にせずに持つ",
        H,
        "            .map(|pattern| pattern.to_lowercase())",
        "            .map(|pattern| pattern.to_string())",
    ),
    (
        "本文が空の答えにも Vary を付ける",
        A,
        "                if !reply.body.is_empty() {",
        "                if true {",
    ),
    (
        "付け替え先の Host からポートを落とす",
        A,
        "        .map(|parsed| parsed.authority())",
        "        .map(|parsed| parsed.host)",
    ),
    (
        "断った回の印を Valkey の窓から消さない",
        R,
        "                    shared.sliding_window_undo(NAMESPACE, bucket, &member).await;",
        "                    let _ = &member;",
    ),
    (
        "プロセス内の窓で、上限ちょうどの回も通す",
        R,
        "        if i64::try_from(queue.len()).unwrap_or(i64::MAX) >= limit {",
        "        if i64::try_from(queue.len()).unwrap_or(i64::MAX) > limit {",
    ),
    (
        "X-Real-IP を見ない",
        R,
        'first_header(headers, "x-real-ip")',
        'first_header(headers, "x-real-ip-x")',
    ),
    (
        "TRUST_CF_HEADERS が偽でも CF-Connecting-IP を信じる",
        R,
        "        if self.config.trust_cf_headers",
        "        if true",
    ),
    (
        "IPv4 のポートが数字でなくても外す（Python は isdigit のときだけ）",
        R,
        "        && is_python_digits(port)",
        "        && !port.is_empty()",
    ),
    (
        "IP として読めない接続元を、unknown にまとめずに名前ごとに数える",
        R,
        "        let remote = parsed.unwrap_or_else(|| UNKNOWN_CLIENT.to_string());",
        "        let remote = parsed.unwrap_or_else(|| client.unwrap_or(UNKNOWN_CLIENT).to_string());",
    ),
    (
        "信頼するプロキシの帯域の外からの X-Forwarded-For も読む",
        R,
        "        if !trusted {",
        "        if false {",
    ),
    (
        "金属の名前の前後の空白を落とさない",
        P,
        "    let metal_key = python_chars::lower(python_strip(&metal));",
        "    let metal_key = python_chars::lower(&metal);",
    ),
    (
        "計算のキャッシュの鍵を、グラムの小数 4 桁ではなく Decimal の文字そのものにする",
        P,
        "    let grams_key = grams_decimal.format_fixed(4)?;",
        "    let grams_key = grams_decimal.to_string();",
    ),
    (
        "最新の値段をキャッシュから読まない",
        P,
        "    if let Some(cached) = app.caches().latest.get(&cache_key).await {",
        "    if let Some(cached) = None::<Value> {",
    ),
    (
        "掛け算のあとに 28 桁へ丸めない（正確に掛けたまま）",
        D,
        "        Ok(exact.round_to_context())",
        "        Ok(exact)",
    ),
    (
        "ちょうど半分を偶数へではなく切り上げる",
        D,
        "    if remainder > half || (remainder == half && !quotient.is_multiple_of(2)) {",
        "    if remainder >= half {",
    ),
    (
        "NaN を le の制約で落とさない（pydantic は「満たさない」で比べる）",
        Q,
        '            "le",\n            |x, b| x <= b,',
        '            "le",\n            |x, b| !(x > b),',
    ),
    (
        "一次キャッシュの期限ちょうどの時刻には、まだ切れていないとみなす",
        C,
        "        if data[index].1 <= now {",
        "        if data[index].1 < now {",
    ),
    (
        "経路の形の末尾で、改行 1 つの前に当てない（Python の $ は当てる）",
        S,
        '    pattern.push_str("\\n?\\\\z");',
        '    pattern.push_str("\\\\z");',
    ),
]
