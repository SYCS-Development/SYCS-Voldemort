//! SQL エディタの基準のテストが共通に使う道具: 基準の値の印を [`PyValue`] にする。
//!
//! 基準（`sql_split`・`sql_api`）は、asyncpg が返す Python の値を、JSON の印で書いてある。下は印の読み方
//! （基準を作った道具 `fixtures/sql_values.py` の先頭にあった説明。道具は Python と一緒に消したので、ここへ移した。
//! 読むのは `py_value`）:
//!
//! ```text
//! null・真偽・整数・小数・文字・並び   そのまま（並びは list）
//! {"$int": "123…"}                    64 ビットに収まらない整数
//! {"$float": "nan"}                   float("nan")・"inf"・"-inf" など
//! {"$decimal": "1.50"}                Decimal("1.50")
//! {"$dt": [年, 月, 日, 時, 分, 秒, μ秒, 時差の分か null]}   datetime（時差が null なら時差なし）
//! {"$date": [年, 月, 日]}             date
//! {"$time": [時, 分, 秒, μ秒, 時差の分か null]}             time
//! {"$td": [日, 秒, μ秒]}              timedelta
//! {"$uuid": "…"}                      UUID
//! {"$bytes": "00ff"}                  bytes（16 進）
//! {"$bytes_repeat": ["00", 2001]}     bytes（16 進をくり返したもの）
//! {"$repeat": ["x", 5000]}            文字をくり返したもの
//! {"$tuple": [...]}                   tuple
//! {"$dict": [[鍵, 値], ...]}          dict（鍵も印で書ける）
//! {"$object": "文字"}                 str() がその文字になる、ほかの型の値
//! {"$ip": "192.168.0.1/24"}           ipaddress.ip_interface など（"/" が無ければ ip_address）
//! ```
//!
//! ここでは、Python が作る値と同じ `str()`・`isoformat()` の文字にして
//! [`PyValue::Text`] に入れる（`_cell` は、これらを切らずにそのまま出す）。
//!
//! 使わない道具があるテストもあるので、未使用の警告は止めてある。
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use sycs_admin::app::{AdminApp, Config, Deps, OsRandom};
use sycs_admin::auth::{Discord, DiscordConfig};
use sycs_admin::errors::PlainPages;
use sycs_admin::routes;
use sycs_admin::sql::{PyValue, SqlEditor, cell};
use sycs_admin::templates::{Pages, PagesConfig};
use sycs_admin::views::Site;
use sycs_core::metrics::Reporter;
use sycs_web::proxy::{DEFAULT_TRUSTED_PROXIES, TrustedHosts};

/// 16 進の文字をバイトにする（読めなければ止める）。
pub fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "16 進の長さが奇数: {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

/// 配列の中の整数（印の引数）。
fn int_at(args: &[Value], at: usize) -> i64 {
    args[at]
        .as_i64()
        .unwrap_or_else(|| panic!("整数でない: {args:?}"))
}

/// 時差の分（無ければ `None`）を秒に。
fn offset_seconds(args: &[Value], at: usize) -> Option<i64> {
    args.get(at)
        .and_then(Value::as_i64)
        .map(|minutes| minutes * 60)
}

/// 辞書の鍵の `str()`（`_cell` は鍵を `str(k)` にする）。
fn key_text(key: &PyValue) -> String {
    match key {
        PyValue::Str(text) | PyValue::Text(text) | PyValue::Object(text) => text.clone(),
        PyValue::Int(number) => number.to_string(),
        PyValue::Bool(true) => "True".to_string(),
        PyValue::Bool(false) => "False".to_string(),
        PyValue::None => "None".to_string(),
        other => panic!("鍵にできない値: {other:?}"),
    }
}

/// UUID の文字（`str(UUID(text))`。ハイフン・波括弧・大文字を許す）。
fn uuid_text(text: &str) -> String {
    let digits: String = text
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    assert_eq!(digits.len(), 32, "UUID の長さ: {text}");
    let bytes = hex_to_bytes(&digits);
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&bytes);
    cell::uuid_text(&raw)
}

/// 印つきの JSON を [`PyValue`] にする。
pub fn py_value(value: &Value) -> PyValue {
    match value {
        Value::Null => PyValue::None,
        Value::Bool(flag) => PyValue::Bool(*flag),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                PyValue::Int(i128::from(int))
            } else if let Some(int) = number.as_u64() {
                PyValue::Int(i128::from(int))
            } else {
                PyValue::Float(number.as_f64().unwrap())
            }
        }
        Value::String(text) => PyValue::Str(text.clone()),
        Value::Array(items) => PyValue::List(items.iter().map(py_value).collect()),
        Value::Object(map) => {
            assert_eq!(map.len(), 1, "印は 1 つだけ書く: {value}");
            let (key, arg) = map.iter().next().unwrap();
            mark(key, arg)
        }
    }
}

/// 印 1 つ分。
fn mark(key: &str, arg: &Value) -> PyValue {
    let text = || {
        arg.as_str()
            .unwrap_or_else(|| panic!("文字でない: {key} {arg}"))
    };
    let list = || {
        arg.as_array()
            .unwrap_or_else(|| panic!("並びでない: {key} {arg}"))
    };
    match key {
        "$int" => PyValue::Int(text().parse::<i128>().unwrap()),
        "$float" => PyValue::Float(text().parse::<f64>().unwrap()),
        "$decimal" => PyValue::Text(
            cell::python_decimal_str(text()).unwrap_or_else(|| panic!("Decimal: {arg}")),
        ),
        "$dt" => {
            let args = list();
            let date = cell::date_text(
                i32::try_from(int_at(args, 0)).unwrap(),
                u32::try_from(int_at(args, 1)).unwrap(),
                u32::try_from(int_at(args, 2)).unwrap(),
            );
            let time = cell::time_text(
                u32::try_from(int_at(args, 3)).unwrap(),
                u32::try_from(int_at(args, 4)).unwrap(),
                u32::try_from(int_at(args, 5)).unwrap(),
                u32::try_from(int_at(args, 6)).unwrap(),
                offset_seconds(args, 7),
            );
            PyValue::Text(format!("{date}T{time}"))
        }
        "$date" => {
            let args = list();
            PyValue::Text(cell::date_text(
                i32::try_from(int_at(args, 0)).unwrap(),
                u32::try_from(int_at(args, 1)).unwrap(),
                u32::try_from(int_at(args, 2)).unwrap(),
            ))
        }
        "$time" => {
            let args = list();
            PyValue::Text(cell::time_text(
                u32::try_from(int_at(args, 0)).unwrap(),
                u32::try_from(int_at(args, 1)).unwrap(),
                u32::try_from(int_at(args, 2)).unwrap(),
                u32::try_from(int_at(args, 3)).unwrap(),
                offset_seconds(args, 4),
            ))
        }
        "$td" => {
            let args = list();
            let seconds = i128::from(int_at(args, 0)) * 86_400 + i128::from(int_at(args, 1));
            let total = seconds * 1_000_000 + i128::from(int_at(args, 2));
            PyValue::Text(cell::timedelta_text(total).unwrap_or_else(|| panic!("timedelta: {arg}")))
        }
        "$uuid" => PyValue::Text(uuid_text(text())),
        "$bytes" => PyValue::Bytes(hex_to_bytes(text())),
        "$bytes_repeat" => {
            let args = list();
            let unit = hex_to_bytes(args[0].as_str().unwrap());
            let count = usize::try_from(int_at(args, 1)).unwrap();
            PyValue::Bytes(unit.repeat(count))
        }
        "$repeat" => {
            let args = list();
            let count = usize::try_from(int_at(args, 1)).unwrap();
            PyValue::Str(args[0].as_str().unwrap().repeat(count))
        }
        "$tuple" => PyValue::List(list().iter().map(py_value).collect()),
        "$dict" => {
            let pairs = list()
                .iter()
                .map(|pair| {
                    let pair = pair.as_array().unwrap();
                    (key_text(&py_value(&pair[0])), py_value(&pair[1]))
                })
                .collect();
            PyValue::Dict(pairs)
        }
        "$object" => PyValue::Object(text().to_string()),
        "$ip" => PyValue::Object(text().to_string()),
        other => panic!("知らない印: {other}"),
    }
}

/// 経路の表を組むための、経路の係が使うもの（A3）。SQL エディタの基準は SQL エディタの経路だけを踏むので、本物の
/// テンプレート（static は無い場所）と、どこにもつながない Discord で足りる。
fn site() -> Arc<Site> {
    let config = PagesConfig {
        templates_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../webapp_admin/templates"),
        static_dir: PathBuf::from("/nonexistent-admin-fixture-static"),
        asset_version: "admin".to_string(),
    };
    let pages = Arc::new(Pages::load(&config).unwrap());
    let discord = Discord::new(
        DiscordConfig::from_lookup(|_| None),
        "http://127.0.0.1:9/api/v10",
    )
    .unwrap();
    Arc::new(Site::new(
        pages,
        Arc::new(discord),
        Arc::new(|| Ok(0)),
        Arc::new(|| "unused-state".to_string()),
    ))
}

/// SQL エディタ（`editor`）を差し込んだ管理画面。時計は `now` で止める。`dev_user_id` は `DEV_USER_ID`。
pub fn admin_app(
    secret: &str,
    now: f64,
    dev_user_id: &str,
    dir: &Path,
    editor: SqlEditor,
) -> Arc<AdminApp> {
    let config = Config {
        secure_cookies: false,
        trusted: TrustedHosts::parse(DEFAULT_TRUSTED_PROXIES),
        dev_user_id: dev_user_id.to_string(),
        monitor_dir: dir.to_path_buf(),
    };
    let deps = Deps {
        clock: Arc::new(move || now),
        random: Arc::new(OsRandom),
        pages: Arc::new(PlainPages),
        reporter: Arc::new(Reporter::new("test", None)),
    };
    let admin =
        AdminApp::new(config, secret, deps, routes::default_routes(&site())).with_sql(editor);
    Arc::new(admin)
}
