"""W3-7（貴金属の公開サイトの VAPID の鍵と /api/push/*。rust/apps/web の src/push/）の Rust の変異。

/api/push/* が Python の Web と同じ答えを返すこと（基準 rust/apps/web/tests/fixtures/push_api/）、VAPID の鍵の読み方・
作り方・subject が Python と同じこと（基準 vapid_keys/）、購読の表の Postgres の読み書きが Python と同じこと（基準
push_store_pg/。CI の Postgres に当てる）、本文の JSON の読み方・base64・設定（ユニットテスト）を確かめている。
そのどれかが、下の壊れをそれぞれ捕まえること。
"""

KIND = "rust"
A = "rust/apps/web/src/push/api.rs"
B = "rust/apps/web/src/push/body.rs"
J = "rust/apps/web/src/push/pyjson.rs"
V = "rust/apps/web/src/push/vapid.rs"
E = "rust/apps/web/src/push/endpoint.rs"
P = "rust/apps/web/src/push/store_pg.rs"
X = "rust/apps/web/src/push/pybase64.rs"
MUTS = [
    (
        "変異なし（通るはず）",
        A,
        "    if !push.vapid().is_enabled() {",
        "    if !push.vapid().is_enabled() {",
    ),
    (
        "鍵が無くても購読を受ける（Python は 503）",
        A,
        "    if !push.vapid().is_enabled() {",
        "    if false {",
    ),
    (
        "変わっていない購読も書き換える（Python の SQLAlchemy は UPDATE を出さない）",
        A,
        "            if fields.differs_from(&existing) {",
        "            if true {",
    ),
    (
        "購読の数がちょうど上限のときも足す",
        A,
        "            if count >= push.settings().max_subscriptions {",
        "            if count > push.settings().max_subscriptions {",
    ),
    (
        "解除の endpoint を strip しない",
        A,
        "delete_subscription(python_strip(endpoint))",
        "delete_subscription(endpoint)",
    ),
    (
        "有効のときに reason を書き、無効のときに書かない",
        A,
        "    let reason = if enabled { None } else { Some(DISABLED_REASON) };",
        "    let reason = if enabled { Some(DISABLED_REASON) } else { None };",
    ),
    (
        "+json で終わる Content-Type を JSON として読まない",
        B,
        '    main == "application" && (sub == "json" || sub.ends_with("+json"))',
        '    main == "application" && sub == "json"',
    ),
    (
        "Content-Type が無い・空の本文も JSON として読む（FastAPI 0.165 は読まない）",
        B,
        "    if content_type.is_empty() || !is_json_content_type(&content_type) {",
        "    if !content_type.is_empty() && !is_json_content_type(&content_type) {",
    ),
    (
        "長さの上限ちょうどの文字も断る",
        B,
        "    if length > max {",
        "    if length >= max {",
    ),
    (
        "小数部が 0.5 ちょうどの expirationTime を int として受ける",
        B,
        "    if number % 1.0 != 0.0 {",
        "    if number % 1.0 > 0.5 {",
    ),
    (
        "末尾の , の誤りを、, の位置ではなく閉じ括弧の位置で出す",
        J,
        "            return Err(decode_error(at, trailing));",
        "            return Err(decode_error(next, trailing));",
    ),
    (
        "逃がしの誤りを、\\ の位置ではなくその次の字の位置で出す",
        J,
        "decode_error(end - 2,",
        "decode_error(end - 1,",
    ),
    (
        "4301 桁の整数も読む（Python は ValueError で 400）",
        J,
        "        if digits > MAX_INT_DIGITS {",
        "        if digits > MAX_INT_DIGITS + 1 {",
    ),
    (
        "UTF-8 に書いたサロゲートを読まない（Python は surrogatepass で読む）",
        J,
        "[0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, ..] => {",
        "[0xee, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, ..] => {",
    ),
    (
        "BOM の無い UTF-16 を UTF-32 と読む",
        J,
        "if b[2] != 0 || b[3] != 0 {",
        "if b[2] != 0 && b[3] != 0 {",
    ),
    (
        ": のある subject にも mailto: を付ける",
        V,
        "    let subject = if !subject.contains(':') && subject.contains('@') {",
        "    let subject = if subject.contains('@') {",
    ),
    (
        "subject の 16 進の連なりを 5 字まで受ける",
        V,
        "            if run > 4 {",
        "            if run > 5 {",
    ),
    (
        "公開鍵のファイルを strip しない",
        V,
        "        let public = python_strip(&text);",
        "        let public = text.as_str();",
    ),
    (
        "秘密鍵の文字がファイルの名前でも、ファイルを読まない",
        V,
        "    if path.is_file() {",
        "    if false {",
    ),
    (
        "作った秘密鍵のファイルを 0644 にする",
        V,
        "pub const PRIVATE_KEY_MODE: u32 = 0o600;",
        "pub const PRIVATE_KEY_MODE: u32 = 0o644;",
    ),
    (
        "許すホストの末尾を、. の区切りを見ずに比べる（evilgoogleapis.com を通す）",
        E,
        'host == *suffix || host.ends_with(&format!(".{suffix}"))',
        "host.ends_with(suffix.as_str())",
    ),
    (
        "名前を引いてアドレスが 1 つも返らなくても通す",
        E,
        "    if addresses.is_empty() {",
        "    if false {",
    ),
    (
        "足すときの整合性の誤りの判定を、データの誤り（22。列より長い値）にする",
        P,
        'code.starts_with("23")',
        'code.starts_with("22")',
    ),
    (
        "書き換えで updated_at を今にしない",
        P,
        "updated_at = now() WHERE id = $1",
        "updated_at = updated_at WHERE id = $1",
    ),
    (
        "base64 の = が 4 つ組を閉じる数を 1 つ多く数える",
        X,
        "                if quad_pos + pads >= 4 {",
        "                if quad_pos + pads > 4 {",
    ),
]
