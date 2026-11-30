//! 値段の API。Python の `webapp/app.py` の `purity_options`・`calculate_by_purity` と、最新の値段
//! （`_get_latest_prices`・`_latest_prices_public`）。計画の 2. と 4.4。
//!
//! - 最新の値段は、金属ごとに `{"date", "price_per_gram", "delta_from_previous"}`（**値段は文字のまま**。Decimal に戻して
//!   計算するので float にしない）。鍵 `latest:<JST の今日>` で 20 秒覚える（二次は `sycs:web:latest:…`。Python と同じ形
//!   なので、切り替えの間は互いが書いたものを読む）。履歴の API（[`crate::history`]）は、これを float にして答えに入れる
//!   （[`public_latest`]）
//! - 計算は `int(値段 × グラム)`・`int(値段 × グラム × 純度)`（Decimal。[`crate::decimal`]）。鍵
//!   `calculate:<行の日付>:<金属>:<Decimal(str(grams)) の .4f>` で 20 秒覚える。鍵はグラムを 4 桁に丸めるので、
//!   `grams=10` のあとの `grams=10.00004` は 1 回目の答え（grams は 10.0）をそのまま返す（Python のまま。計画の 12.）

use std::sync::{Arc, LazyLock};

use serde_json::{Map, Value, json};
use sycs_core::python_chars;
use sycs_core::python_json::finite_float;
use sycs_core::python_repr::{python_str, repr_float};
use sycs_web::proxy::python_strip;
use sycs_web::reply::Reply;

use crate::app::{Req, WebApp};
use crate::decimal::Decimal;
use crate::errors::{Crash, Failure, HttpError};
use crate::metals::{self, METALS};
use crate::params::{self, Field, FloatBounds, Num};
use crate::security::cache_control;

/// 知らない金属のときの文（400）。
pub const UNKNOWN_METAL: &str = "metal は gold/silver/platinum のいずれかを指定してください。";
/// 値段がまだ無いときの文（503）。
pub const NO_PRICE_DATA: &str = "価格データがまだありません。日次取得完了後に再実行してください。";

/// 純度の一覧（Python の `PURITY_OPTIONS_PAYLOAD`。import のときに 1 回だけ作る）。
static PURITY_OPTIONS: LazyLock<Value> = LazyLock::new(|| {
    let mut metals = Map::new();
    for metal in METALS {
        let purity: Vec<Value> = metal
            .purity
            .iter()
            .map(|(grade, ratio)| json!({"grade": grade, "ratio": ratio}))
            .collect();
        metals.insert(
            metal.key.to_string(),
            json!({"display_name": metal.display_name, "purity": purity}),
        );
    }
    json!({"metals": metals})
});

/// `GET /api/purity/options`（Python の `purity_options`）。
pub async fn purity_options(app: Arc<WebApp>, _req: Req) -> Result<Reply, Failure> {
    let cache = cache_control(app.config().purity_options_cache_seconds);
    Ok(Reply::json_with_headers(
        200,
        &PURITY_OPTIONS,
        &[("Cache-Control", cache.as_str())],
    ))
}

/// 最新の値段（Python の `_get_latest_prices`）。金属ごとに日付・値段・前日差（どれも文字か null）。
pub async fn latest_prices(app: &WebApp) -> Result<Value, Crash> {
    let cache_key = format!("latest:{}", app.clock().today_jst().format("%Y-%m-%d"));
    if let Some(cached) = app.caches().latest.get(&cache_key).await {
        return Ok(cached);
    }
    let rows = app.prices().load_latest_rows().await?;
    let mut snapshot = Map::new();
    for metal in METALS {
        let entry = match rows.get(metal.key) {
            None => json!({"date": null, "price_per_gram": null, "delta_from_previous": null}),
            Some(row) => {
                // Python の `str(row.price_per_gram)`（Decimal の書き方。numeric の文字ならそのまま）。
                let price = Decimal::parse(&row.price_per_gram)?.to_string();
                let delta = match row.delta_from_previous.as_deref() {
                    Some(text) => Some(Decimal::parse(text)?.to_string()),
                    None => None,
                };
                json!({
                    "date": row.snapshot_date.format("%Y-%m-%d").to_string(),
                    "price_per_gram": price,
                    "delta_from_previous": delta,
                })
            }
        };
        snapshot.insert(metal.key.to_string(), entry);
    }
    let snapshot = Value::Object(snapshot);
    app.caches()
        .latest
        .set(&cache_key, snapshot.clone(), None)
        .await;
    Ok(snapshot)
}

/// 答え用の最新の値段（Python の `_latest_prices_public`）。金属の並びは [`METALS`]、値段と前日差は float か null、
/// 日付はそのまま。中身はキャッシュから戻ったものでもよい（Python と同じく、辞書でなければ `AttributeError`）。
pub fn public_latest(snapshot: &Value) -> Result<Value, Crash> {
    let Value::Object(snapshot) = snapshot else {
        return Err(no_get("latest_snapshot"));
    };
    let mut latest = Map::new();
    for metal in METALS {
        // Python の `snapshot.get(metal_key, {})`。
        let item = snapshot
            .get(metal.key)
            .cloned()
            .unwrap_or_else(|| json!({}));
        let Value::Object(item) = item else {
            return Err(no_get("item"));
        };
        let date = item.get("date").cloned().unwrap_or(Value::Null);
        let price = python_float(item.get("price_per_gram"))?;
        let delta = python_float(item.get("delta_from_previous"))?;
        let entry = json!({"date": date, "price_per_gram": price, "delta_from_previous": delta});
        latest.insert(metal.key.to_string(), entry);
    }
    Ok(Value::Object(latest))
}

/// `float(x) if x is not None else None`（文字は前後の空白を落として 10 進から最も近い float に。数はそのまま。
/// NaN・無限大は JSON にできないので 500）。
fn python_float(value: Option<&Value>) -> Result<Value, Crash> {
    let number = match value {
        None | Some(Value::Null) => return Ok(Value::Null),
        Some(Value::String(text)) => text.trim().parse::<f64>().map_err(|_| {
            Crash::new(
                "ValueError",
                format!("could not convert string to float: {text:?}"),
            )
        })?,
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(_) => {
            return Err(Crash::new(
                "TypeError",
                "float() argument must be a string or a real number",
            ));
        }
    };
    float_json(number)
}

/// `Decimal(value)`（キャッシュから戻した値段。文字か整数。Python は小数も読むが、Python と Rust が書くのはいつも文字）。
fn decimal_of(value: &Value) -> Result<Decimal, Crash> {
    let kind = match value {
        Value::String(text) => return Ok(Decimal::parse(text)?),
        Value::Number(number) if !number.is_f64() => {
            return Ok(Decimal::parse(&number.to_string())?);
        }
        Value::Number(_) => "float",
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    };
    Err(Crash::new(
        "TypeError",
        format!("conversion from {kind} to Decimal is not supported"),
    ))
}

/// `int` を JSON の数に（`i64`・`u64` に収まらなければ、この写しでは書けない。値段 numeric(18,4)×10 万グラムは収まる）。
fn int_json(value: i128) -> Result<Value, Crash> {
    if let Ok(small) = i64::try_from(value) {
        return Ok(Value::from(small));
    }
    if let Ok(big) = u64::try_from(value) {
        return Ok(Value::from(big));
    }
    Err(Crash::new(
        "OverflowError",
        format!("{value} は JSON の数に書けない大きさです"),
    ))
}

/// 辞書でない値に `.get` したときの例外（壊れたキャッシュの中身）。
fn no_get(what: &str) -> Crash {
    Crash::new(
        "AttributeError",
        format!("{what} は辞書ではありません（'get' がありません）"),
    )
}

/// 小数を JSON の数に（NaN・無限大は starlette の `JSONResponse` と同じく 500）。
fn float_json(value: f64) -> Result<Value, Crash> {
    finite_float(value).ok_or_else(|| {
        Crash::new(
            "ValueError",
            "Out of range float values are not JSON compliant",
        )
    })
}

/// `GET /api/prices/calculate`（Python の `calculate_by_purity`）。
pub async fn calculate(app: Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let query = req.query_params();
    let mut errors = Vec::new();
    let metal = params::str_value(
        &mut errors,
        Field::query("metal"),
        query.get("metal"),
        None,
        Some(1),
        None,
    );
    let bounds = FloatBounds {
        gt: Some(Num::Int(0)),
        le: Some(Num::Int(100_000)),
        ..FloatBounds::default()
    };
    let grams = params::float_value(
        &mut errors,
        Field::query("grams"),
        query.get("grams"),
        None,
        bounds,
    );
    let (Some(metal), Some(grams)) = (metal, grams) else {
        return Err(Failure::Validation(errors));
    };
    let metal_key = python_chars::lower(python_strip(&metal));
    let Some(spec) = metals::find(&metal_key) else {
        return Err(HttpError::new(400, UNKNOWN_METAL).into());
    };
    let latest = latest_prices(&app).await?;
    // Python の `latest_snapshot.get(metal_key, {})`（キャッシュの中身が辞書でなければ AttributeError で 500）。
    let row = match &latest {
        Value::Object(map) => map.get(&metal_key).cloned().unwrap_or_else(|| json!({})),
        _ => return Err(no_get("latest_snapshot").into()),
    };
    let Value::Object(row) = row else {
        return Err(no_get("latest_row").into());
    };
    let snapshot_date = row.get("date").filter(|value| !value.is_null());
    let price_raw = row.get("price_per_gram").filter(|value| !value.is_null());
    let (Some(snapshot_date), Some(price_raw)) = (snapshot_date, price_raw) else {
        return Err(HttpError::new(503, NO_PRICE_DATA).into());
    };
    let response_ttl = app.config().api_response_cache_seconds;
    let cache = cache_control(response_ttl);
    let headers = [("Cache-Control", cache.as_str())];
    let grams_decimal = Decimal::parse(&repr_float(grams))?;
    let grams_key = grams_decimal.format_fixed(4)?;
    let cache_key = format!(
        "calculate:{}:{metal_key}:{grams_key}",
        python_str(snapshot_date)
    );
    if let Some(cached) = app.caches().calculate.get(&cache_key).await {
        return Ok(Reply::json_with_headers(200, &cached, &headers));
    }
    let price = decimal_of(price_raw)?;
    let product = price.multiply(grams_decimal)?;
    let pure_value = product.trunc_int()?;
    let mut by_purity = Map::new();
    for (grade, ratio) in spec.purity {
        // Python は `price_per_gram * grams_decimal * Decimal(str(ratio))`（左から順に掛け、掛けるたびに丸める）。
        let value = product
            .multiply(Decimal::parse(&repr_float(*ratio))?)?
            .trunc_int()?;
        by_purity.insert((*grade).to_string(), int_json(value)?);
    }
    // Python の `float(price_per_gram)`・受けた float・`int(…)`。
    let price_per_gram = float_json(price.to_f64())?;
    let grams = float_json(grams)?;
    let pure_value = int_json(pure_value)?;
    let payload = json!({
        "metal": metal_key,
        "display_name": spec.display_name,
        "snapshot_date": snapshot_date,
        "price_per_gram": price_per_gram,
        "grams": grams,
        "pure_value": pure_value,
        "by_purity": by_purity,
    });
    app.caches()
        .calculate
        .set(&cache_key, payload.clone(), None)
        .await;
    Ok(Reply::json_with_headers(200, &payload, &headers))
}

#[cfg(test)]
mod tests {
    use sycs_core::python_json::{COMPACT, dumps};

    use super::*;

    /// 純度の一覧の形と順（金属の順・純度の順・割合の小数の書き方）が Python の `PURITY_OPTIONS_PAYLOAD` と同じこと。
    #[test]
    fn purity_options_follow_metal_commands() {
        let text = dumps(&PURITY_OPTIONS, COMPACT);
        assert!(
            text.starts_with(
                r#"{"metals":{"gold":{"display_name":"金","purity":[{"grade":"24K","ratio":1.0},{"grade":"22K","ratio":0.9167}"#
            ),
            "{text}"
        );
        assert!(text.contains(
            r#""platinum":{"display_name":"プラチナ","purity":[{"grade":"Pt1000","ratio":1.0}"#
        ));
        assert!(
            text.ends_with(r#"{"grade":"Pt850","ratio":0.85}]}}}"#),
            "{text}"
        );
    }

    /// 数を JSON にするときの境目（i64 を超えても u64 なら書け、NaN は 500 にすること）。
    #[test]
    fn numbers_become_json_or_crash() {
        assert_eq!(int_json(213_456).unwrap(), json!(213_456));
        assert_eq!(int_json(i128::from(u64::MAX)).unwrap(), json!(u64::MAX));
        assert!(int_json(i128::from(u64::MAX) + 1).is_err());
        assert_eq!(float_json(10.0).unwrap(), json!(10.0));
        assert_eq!(float_json(f64::NAN).unwrap_err().kind, "ValueError");
        assert_eq!(
            decimal_of(&json!("21345.6789")).unwrap().to_string(),
            "21345.6789"
        );
        assert_eq!(decimal_of(&json!(7)).unwrap().to_string(), "7");
        assert_eq!(decimal_of(&json!(1.5)).unwrap_err().kind, "TypeError");
    }

    /// 答え用の最新の値段（文字は float に、無い金属は全部 null、辞書でなければ・NaN なら 500）。
    #[test]
    fn latest_prices_become_floats() {
        let snapshot = json!({
            "gold": {"date": "2026-11-27", "price_per_gram": "21345.6789", "delta_from_previous": "-123.4500"},
            "platinum": {"date": "2026-11-26", "price_per_gram": "7123.0000", "delta_from_previous": null},
        });
        let text = dumps(&public_latest(&snapshot).unwrap(), COMPACT);
        assert_eq!(
            text,
            concat!(
                r#"{"gold":{"date":"2026-11-27","price_per_gram":21345.6789,"delta_from_previous":-123.45},"#,
                r#""silver":{"date":null,"price_per_gram":null,"delta_from_previous":null},"#,
                r#""platinum":{"date":"2026-11-26","price_per_gram":7123.0,"delta_from_previous":null}}"#
            )
        );
        let numbers =
            json!({"silver": {"date": "x", "price_per_gram": 265, "delta_from_previous": true}});
        let silver = &public_latest(&numbers).unwrap()["silver"];
        assert_eq!(
            dumps(silver, COMPACT),
            r#"{"date":"x","price_per_gram":265.0,"delta_from_previous":1.0}"#
        );
        assert_eq!(
            public_latest(&json!([])).unwrap_err().kind,
            "AttributeError"
        );
        let not_a_row = json!({"gold": "21345.6789"});
        assert_eq!(
            public_latest(&not_a_row).unwrap_err().kind,
            "AttributeError"
        );
        let nan = json!({"gold": {"price_per_gram": "NaN"}});
        assert_eq!(public_latest(&nan).unwrap_err().kind, "ValueError");
        let list = json!({"gold": {"price_per_gram": []}});
        assert_eq!(public_latest(&list).unwrap_err().kind, "TypeError");
    }
}
