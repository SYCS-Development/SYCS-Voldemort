//! 貴金属の値段を外の API（MetalpriceAPI）から取る。Python の `services/metal_service.py`。
//!
//! もとは Bot の中にあった（Bot のコマンド /metal は「1 つの金属の、1 グラムあたりの円」だけを使う。
//! `calculate_metal_value` → `fetch_metal_price_per_gram` → `_fetch_metal_prices_live`）。Web の日次の記録（W3-5）も
//! 使うので共有の土台へ移し、複数の金属を 1 回の要求でまとめて取る道（[`MetalPrices::prices_per_gram`]。Python の
//! `fetch_metal_prices_per_gram`）を足した。Bot からは、いままでと同じ `crate::metal` の名前で使う。**Bot の道
//! （[`MetalPrices::price_per_gram`]・[`MetalPrices::value`]）の振る舞いは、移す前と同じ**（送る問い合わせの文字も同じ）。
//!
//! - 取った値段は金属ごとに覚えておく（`METALPRICE_CACHE_TTL_SECONDS`、既定 30 分）。無料枠は月に 100 回しか
//!   呼べないので、コマンドの連打で使い切らないようにする
//! - API へは 1 つずつ行く（同時に来た要求は並んで待ち、待っている間に他が取っていればそれを使う）
//! - まとめて取る道は、API が断ったら（Python の `MetalPriceError`）1 つずつ取り直す。応答に入っていなかった金属も
//!   1 つずつ取り直す。それ以外の失敗（つながらない・壊れた JSON・思わぬ形）は取り直さずに返す（Python と同じ）
//! - 失敗の文は Python の例外の文と同じにしてある（ログチャンネルの「エラー内容」に出る）
//!
//! **鍵は URL に入る**（`?api_key=…`）。失敗の文に URL を入れない（[`MetalError`] の文はログチャンネルへ出る）。
//! 金属をまとめて指定するときの区切りの `,` は、Python（aiohttp が使う yarl）と同じく逃がさずに送る（reqwest の
//! `query` は `%2C` にする。MetalpriceAPI が `%2C` を戻すかは確かめていないので、Python と同じ文字にした）。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use tracing::{debug, warn};

use crate::env::Env;
use crate::python_repr::{python_repr, python_str};

/// 1 トロイオンスのグラム数。Python の `TROY_OUNCE_GRAMS`。
pub const TROY_OUNCE_GRAMS: f64 = 31.1035;
/// API の場所の既定。Python の `METALPRICE_BASE_URL`。
pub const DEFAULT_BASE_URL: &str = "https://api.metalpriceapi.com/v1/latest";
/// 1 回の要求の待ち時間。Python の `aiohttp.ClientTimeout(total=12)`。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
/// 値段を覚えておく秒数の既定（30 分）。
pub const DEFAULT_CACHE_TTL_SECONDS: i64 = 1800;

/// 金属のコード → 1 グラムあたりの円（Python の dict と同じく、入れた順）。
pub type PricesByCode = IndexMap<String, f64>;

/// 設定。環境変数の名前・既定・下限は Python（config.py）と同じ。
#[derive(Clone)]
pub struct MetalConfig {
    /// API の鍵（`METALPRICE_API_KEY`）。無ければ取りに行かずに失敗にする。
    pub api_key: Option<String>,
    /// 値段を覚えておく秒数（`METALPRICE_CACHE_TTL_SECONDS`、既定 1800・下限 0。0 なら覚えない）。
    pub cache_ttl_seconds: f64,
    /// API の場所（`METALPRICE_BASE_URL`。Python では定数。テストや手元の確認で偽物に向ける）。
    pub base_url: String,
    /// 1 回の要求の待ち時間（本番は 12 秒。テストで短くする）。
    pub timeout: Duration,
}

/// 鍵は表示しない（設定をログに出しても漏れないように）。
impl std::fmt::Debug for MetalConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetalConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("cache_ttl_seconds", &self.cache_ttl_seconds)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl MetalConfig {
    /// 環境変数から読む。
    pub fn from_env(env: &Env) -> Self {
        Self {
            api_key: env.raw("METALPRICE_API_KEY"),
            cache_ttl_seconds: env.int(
                "METALPRICE_CACHE_TTL_SECONDS",
                DEFAULT_CACHE_TTL_SECONDS,
                Some(0),
                None,
            ) as f64,
            base_url: env.string("METALPRICE_BASE_URL", DEFAULT_BASE_URL),
            timeout: REQUEST_TIMEOUT,
        }
    }
}

/// 値段を取れなかった理由。表示は Python の `str(例外)` と同じ形（揃えられないものは下に書いた）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetalError {
    /// Python の `MetalPriceError`（API が断った・値段が入っていない・鍵が無い）。
    Price(String),
    /// Python の `ValueError`（JSON として読めない応答など）。**文は Python の json の文と揃えていない。**
    Value(String),
    /// それ以外（つながらない・時間切れ・応答が思わぬ形）。Python では `aiohttp` の例外や `TypeError` など。
    ///
    /// 時間切れの文は空（Python の `str(asyncio.TimeoutError())` と同じ）。つながらないときの文は
    /// aiohttp の文と揃えていない。
    Other(String),
}

impl MetalError {
    /// Python の `except (ValueError, MetalPriceError)` に入るか（金属 1 種のコマンドは、これだけを
    /// 「値段を取れなかった」として扱い、ほかはコマンドの失敗にする）。
    pub fn is_expected(&self) -> bool {
        matches!(self, Self::Price(_) | Self::Value(_))
    }
}

impl std::fmt::Display for MetalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Price(text) | Self::Value(text) | Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for MetalError {}

/// 覚えている値段と、取った時刻。
#[derive(Clone, Copy)]
struct Cached {
    price: f64,
    at: Instant,
}

/// 貴金属の値段の取り口。プロセスに 1 つだけ作って使い回す（覚えた値段を共有する）。
pub struct MetalPrices {
    config: MetalConfig,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, Cached>>,
    /// API へ 1 つずつ行くための順番待ち。Python の `_price_cache_lock`。
    gate: tokio::sync::Mutex<()>,
}

impl MetalPrices {
    /// 作る。
    pub fn new(config: MetalConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            cache: Mutex::new(HashMap::new()),
            gate: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 期限の内側の覚えがあればそれ。Python の `_cached_price`。
    fn cached(&self, code: &str) -> Option<f64> {
        let cached = *self.lock().get(code)?;
        (cached.at.elapsed().as_secs_f64() < self.config.cache_ttl_seconds).then_some(cached.price)
    }

    /// 金属 1 つの、1 グラムあたりの円。Python の `fetch_metal_price_per_gram`（覚えがあれば API を呼ばない）。
    pub async fn price_per_gram(&self, code: &str) -> Result<f64, MetalError> {
        if code.is_empty() {
            return Err(MetalError::Price(format!("{code} の価格取得に失敗した。")));
        }
        if let Some(price) = self.cached(code) {
            return Ok(price);
        }
        let _turn = self.gate.lock().await;
        // 待っている間に、他の要求が取っているかもしれない。
        if let Some(price) = self.cached(code) {
            return Ok(price);
        }
        let price = self.fetch_live(code).await?;
        self.lock().insert(
            code.to_string(),
            Cached {
                price,
                at: Instant::now(),
            },
        );
        Ok(price)
    }

    /// 複数の金属の、1 グラムあたりの円を **1 回の要求で** まとめて取る。Python の `fetch_metal_prices_per_gram`。
    ///
    /// - 空のコードと重なりは落とす（順は保つ）。1 つも無ければ何も呼ばない
    /// - 覚えている金属は API を呼ばない。全部覚えていれば何も呼ばない
    /// - まとめての要求を API が断ったら（[`MetalError::Price`]）、金属が 2 つ以上なら 1 つずつ取り直す（1 つなら
    ///   そのまま返す）。応答に入っていなかった金属も 1 つずつ取り直す。1 つずつの取り直しが断られた金属は落とす
    /// - 1 つも取れなければ `<コード,…> の価格取得に失敗した。`。それ以外の失敗は取り直さずにそのまま返す
    pub async fn prices_per_gram(&self, codes: &[&str]) -> Result<PricesByCode, MetalError> {
        let mut unique: Vec<String> = Vec::new();
        for code in codes {
            if !code.is_empty() && !unique.iter().any(|seen| seen == code) {
                unique.push((*code).to_string());
            }
        }
        let mut resolved = PricesByCode::new();
        if unique.is_empty() {
            return Ok(resolved);
        }
        let mut missing = Vec::new();
        for code in unique {
            match self.cached(&code) {
                Some(price) => {
                    resolved.insert(code, price);
                }
                None => missing.push(code),
            }
        }
        if missing.is_empty() {
            return Ok(resolved);
        }
        let _turn = self.gate.lock().await;
        // 待っている間に、他の要求が取っているかもしれない。
        let mut still_missing = Vec::new();
        for code in missing {
            match self.cached(&code) {
                Some(price) => {
                    resolved.insert(code, price);
                }
                None => still_missing.push(code),
            }
        }
        if still_missing.is_empty() {
            return Ok(resolved);
        }
        let (fetched, batch_failed) = match self.fetch_live_many(&still_missing).await {
            Ok(fetched) => (fetched, false),
            // まとめての指定を断られたときの保険。ここで諦めると、その日の記録ごと落ちる（Python の注のとおり）。
            Err(MetalError::Price(message)) if still_missing.len() > 1 => {
                warn!(
                    "金属APIのバッチ取得に失敗したため個別取得へフォールバックする codes={} err={message}",
                    still_missing.join(",")
                );
                (PricesByCode::new(), true)
            }
            Err(e) => return Err(e),
        };
        let now = Instant::now();
        for (code, price) in &fetched {
            self.lock().insert(
                code.clone(),
                Cached {
                    price: *price,
                    at: now,
                },
            );
            resolved.insert(code.clone(), *price);
        }
        let leftovers: Vec<String> = still_missing
            .iter()
            .filter(|code| !fetched.contains_key(*code))
            .cloned()
            .collect();
        for code in leftovers {
            if !batch_failed {
                warn!(
                    "金属APIのバッチ応答に {code} が含まれなかったため個別取得へフォールバックする。"
                );
            }
            // 1 つの金属の失敗で全体を落とさない（取れたぶんは残す）。断られた以外の失敗はそのまま返す。
            let single = match self.fetch_live_many(std::slice::from_ref(&code)).await {
                Ok(single) => single,
                Err(MetalError::Price(message)) => {
                    warn!(
                        "金属価格の個別取得にも失敗した（この金属は飛ばす） code={code} err={message}"
                    );
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(price) = single.get(&code).copied() {
                self.lock().insert(
                    code.clone(),
                    Cached {
                        price,
                        at: Instant::now(),
                    },
                );
                resolved.insert(code, price);
            }
        }
        if resolved.is_empty() {
            return Err(MetalError::Price(format!(
                "{} の価格取得に失敗した。",
                still_missing.join(",")
            )));
        }
        Ok(resolved)
    }

    /// API から 1 つ取る。Python の `_fetch_metal_prices_live`（金属 1 つで呼んだとき）。
    async fn fetch_live(&self, code: &str) -> Result<f64, MetalError> {
        let prices = self.fetch_live_many(&[code.to_string()]).await?;
        prices
            .get(code)
            .copied()
            .ok_or_else(|| MetalError::Price(format!("{code} の価格取得に失敗した。")))
    }

    /// API から、渡した金属をまとめて 1 回の要求で取る。Python の `_fetch_metal_prices_live`（取れた金属だけを返す。
    /// 1 つも取れなければ失敗）。
    async fn fetch_live_many(&self, codes: &[String]) -> Result<PricesByCode, MetalError> {
        if codes.is_empty() {
            return Ok(PricesByCode::new());
        }
        let Some(key) = self.config.api_key.as_deref() else {
            return Err(MetalError::Price(
                "METALPRICE_API_KEY が設定されていない。".into(),
            ));
        };
        let request = self.request(key, codes)?;
        let response = self.http.execute(request).await.map_err(transport_error)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        let body = response.bytes().await.map_err(transport_error)?;
        let data = parse_body(status, &content_type, &body)?;
        debug!("金属APIレスポンス({}): {data}", codes.join(","));
        prices_from_response(status, &data, codes)
    }

    /// 要求を組む。問い合わせは Python の `params` と同じ順（`api_key`・`base`・`currencies`）。
    ///
    /// `api_key` と `base` は reqwest の `query`（form の書き方）で付け、`currencies` は金属ごとに同じ書き方で
    /// 逃がして `,` でつなぎ、後ろに足す。金属が 1 つなら、3 つとも `query` で付けたときと同じ文字になる。
    fn request(&self, key: &str, codes: &[String]) -> Result<reqwest::Request, MetalError> {
        let mut request = self
            .http
            .get(&self.config.base_url)
            .query(&[("api_key", key), ("base", "JPY")])
            .build()
            .map_err(transport_error)?;
        let currencies = currencies_value(codes);
        let url = request.url_mut();
        let query = match url.query() {
            Some(head) if !head.is_empty() => format!("{head}&currencies={currencies}"),
            _ => format!("currencies={currencies}"),
        };
        url.set_query(Some(&query));
        Ok(request)
    }

    /// グラム数から、純度ごとの値段（円。小数は切り捨て）。Python の `calculate_metal_value`。
    pub async fn value(
        &self,
        grams: f64,
        code: &str,
        purity: &[(&'static str, f64)],
    ) -> Result<Vec<(&'static str, f64)>, MetalError> {
        if grams <= 0.0 {
            return Err(MetalError::Price("グラム数は正の値で指定せよ。".into()));
        }
        let price = self.price_per_gram(code).await?;
        purity
            .iter()
            .map(|(grade, ratio)| python_int(price * grams * ratio).map(|yen| (*grade, yen)))
            .collect()
    }
}

/// `currencies` の値（金属ごとに form の書き方で逃がし、`,` でつなぐ。`,` は逃がさない）。
fn currencies_value(codes: &[String]) -> String {
    codes
        .iter()
        .map(|code| form_encode(code))
        .collect::<Vec<_>>()
        .join(",")
}

/// `application/x-www-form-urlencoded` の書き方（reqwest の `query` が使う `form_urlencoded::byte_serialize` と同じ。
/// 英数字と `*-._` はそのまま、空白は `+`、ほかは `%XX`）。
fn form_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        match byte {
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => out.push_str(percent_encoding::percent_encode_byte(other)),
        }
    }
    out
}

/// つながらない・時間切れ。**URL は文に入れない**（鍵が入っている）。
fn transport_error(error: reqwest::Error) -> MetalError {
    if error.is_timeout() {
        // Python の `str(asyncio.TimeoutError())` は空。
        return MetalError::Other(String::new());
    }
    MetalError::Other(error.without_url().to_string())
}

/// aiohttp が JSON として読む種類か（`application/json` か `application/…+json`）。
pub fn is_json_content_type(content_type: &str) -> bool {
    static JSON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^application/(?:[\w.+-]+?\+)?json").expect("正しい正規表現"));
    JSON.is_match(content_type)
}

/// 応答の本文を JSON として読む。Python の `await resp.json()` と、読めなかったときの扱い。
///
/// - 種類が JSON でなければ `金属APIレスポンスが不正: 状態 本文の先頭 200 文字`
/// - 空（空白だけ）の本文は None（Python の aiohttp と同じ）
/// - JSON として読めなければ Python では `ValueError`
fn parse_body(status: u16, content_type: &str, body: &[u8]) -> Result<Value, MetalError> {
    if !is_json_content_type(content_type) {
        let text = String::from_utf8_lossy(body);
        let head: String = text.chars().take(200).collect();
        return Err(MetalError::Price(format!(
            "金属APIレスポンスが不正: {status} {head}"
        )));
    }
    let stripped = body.trim_ascii();
    if stripped.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(stripped).map_err(|e| MetalError::Value(e.to_string()))
}

/// Python の真偽（`if value:`）。JSON から読んだ値について（Bot の `commands::settings::python_truthy` と同じ規則）。
fn python_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// 応答から、金属ごとの 1 グラムあたりの円を取り出す。Python の `_fetch_metal_prices_live` の後ろ半分。
///
/// 並びは渡した金属の順（Python の `for code in codes`）。1 つも取れなければ `<コード,…> の価格取得に失敗した。`。
fn prices_from_response(
    status: u16,
    data: &Value,
    codes: &[String],
) -> Result<PricesByCode, MetalError> {
    let object = data.as_object();
    // Python: `data.get("success", True) if isinstance(data, dict) else False`
    let succeeded = object.is_some_and(|o| o.get("success").is_none_or(|v| python_truthy(Some(v))));
    if status != 200 || !succeeded {
        let message = match object {
            // Python: `data.get("error", {}).get("message") or str(data)`
            Some(o) => {
                let message = match o.get("error") {
                    None => None,
                    Some(Value::Object(error)) => error.get("message"),
                    Some(other) => return Err(no_attribute_get(other)),
                };
                match message {
                    Some(text) if python_truthy(message) => python_str(text),
                    _ => python_repr(data),
                }
            }
            None => String::new(),
        };
        return Err(MetalError::Price(format!(
            "金属API呼び出しに失敗 ({status}): {message}"
        )));
    }
    // ここへ来るのは辞書だけ。
    let rates = match object.and_then(|o| o.get("rates")) {
        None => None,
        Some(Value::Object(rates)) => Some(rates),
        Some(other) => return Err(no_attribute_get(other)),
    };
    let mut prices = PricesByCode::new();
    for code in codes {
        // Python: `rate = rates.get(f"JPY{code}") or 0` → `if rate:`
        let rate = rates.and_then(|r| r.get(&format!("JPY{code}")));
        let price = match rate {
            Some(value) if python_truthy(rate) => match value {
                Value::Number(n) => n.as_f64().map(|rate| rate / TROY_OUNCE_GRAMS),
                Value::Bool(_) => Some(1.0 / TROY_OUNCE_GRAMS),
                other => {
                    return Err(MetalError::Other(format!(
                        "unsupported operand type(s) for /: '{}' and 'float'",
                        python_type_name(other)
                    )));
                }
            },
            _ => None,
        };
        if let Some(price) = price {
            prices.insert(code.clone(), price);
        }
    }
    if prices.is_empty() {
        return Err(MetalError::Price(format!(
            "{} の価格取得に失敗した。",
            codes.join(",")
        )));
    }
    Ok(prices)
}

/// Python の `int(小数)`（0 へ向けて切り捨て）。数でない値は Python と同じ文の失敗にする。
fn python_int(value: f64) -> Result<f64, MetalError> {
    if value.is_nan() {
        return Err(MetalError::Value(
            "cannot convert float NaN to integer".into(),
        ));
    }
    if value.is_infinite() {
        return Err(MetalError::Other(
            "cannot convert float infinity to integer".into(),
        ));
    }
    Ok(value.trunc())
}

/// 辞書でない値に `.get` したときの Python の文（`AttributeError`）。
fn no_attribute_get(value: &Value) -> MetalError {
    MetalError::Other(format!(
        "'{}' object has no attribute 'get'",
        python_type_name(value)
    ))
}

/// JSON から読んだ値の、Python での型の名前。
fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn price(status: u16, data: Value) -> Result<f64, MetalError> {
        prices_from_response(status, &data, &["XAU".to_string()]).map(|prices| prices["XAU"])
    }

    fn codes(list: &[&str]) -> Vec<String> {
        list.iter().map(|code| (*code).to_string()).collect()
    }

    /// 値段は「1 トロイオンスの円 ÷ 31.1035」。
    #[test]
    fn the_price_is_the_rate_per_troy_ounce_divided_into_grams() {
        let got = price(
            200,
            json!({"success": true, "rates": {"JPYXAU": 622_070.0}}),
        )
        .unwrap();
        assert_eq!(got, 622_070.0 / 31.1035);
        // success が無くても成功として扱う（Python の `data.get("success", True)`）。
        assert!(price(200, json!({"rates": {"JPYXAU": 31.1035}})).is_ok());
        // 別の金属の値段しか無ければ失敗。
        assert_eq!(
            price(200, json!({"rates": {"JPYXAG": 1.0}})),
            Err(MetalError::Price("XAU の価格取得に失敗した。".into()))
        );
        assert_eq!(
            price(200, json!({"rates": {"JPYXAU": 0}})),
            Err(MetalError::Price("XAU の価格取得に失敗した。".into()))
        );
    }

    /// まとめて読むときは、渡した順に、値段のある金属だけを返す（1 つも無ければ、全部の名前で失敗）。
    #[test]
    fn a_batch_reads_every_code_in_the_order_asked() {
        let data = json!({"rates": {"JPYXPT": 186_621, "JPYXAU": 622_070.0, "JPYXAG": 0}});
        let got = prices_from_response(200, &data, &codes(&["XAG", "XPT", "XAU"])).unwrap();
        let keys: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(keys, ["XPT", "XAU"]);
        assert_eq!(got["XPT"], 186_621.0 / 31.1035);
        assert_eq!(
            prices_from_response(200, &json!({"rates": {}}), &codes(&["XAU", "XAG"])),
            Err(MetalError::Price("XAU,XAG の価格取得に失敗した。".into()))
        );
        assert_eq!(
            prices_from_response(
                200,
                &json!({"rates": {"JPYXAG": true}}),
                &codes(&["XAU", "XAG"])
            ),
            Ok(PricesByCode::from([("XAG".to_string(), 1.0 / 31.1035)]))
        );
    }

    /// API が断ったときの文: 理由の文があればそれ、無ければ応答の全体（Python の書き方）。
    #[test]
    fn refusals_carry_the_api_message_or_the_whole_response() {
        let refused =
            json!({"success": false, "error": {"statusCode": 101, "message": "Invalid API Key"}});
        assert_eq!(
            price(401, refused),
            Err(MetalError::Price(
                "金属API呼び出しに失敗 (401): Invalid API Key".into()
            ))
        );
        assert_eq!(
            price(200, json!({"success": false, "error": {"statusCode": 101}})),
            Err(MetalError::Price(
                "金属API呼び出しに失敗 (200): {'success': False, 'error': {'statusCode': 101}}"
                    .into()
            ))
        );
        // 辞書でない応答は、文なし。
        assert_eq!(
            price(200, json!([1, 2])),
            Err(MetalError::Price("金属API呼び出しに失敗 (200): ".into()))
        );
        assert_eq!(
            price(500, Value::Null),
            Err(MetalError::Price("金属API呼び出しに失敗 (500): ".into()))
        );
    }

    /// 思わぬ形の応答は、Python と同じ文の「それ以外」の失敗（金属 1 種のコマンドでは、コマンドの失敗になる）。
    #[test]
    fn unexpected_shapes_are_not_price_errors() {
        let text_rate = price(200, json!({"rates": {"JPYXAU": "1.5"}})).unwrap_err();
        assert_eq!(
            text_rate,
            MetalError::Other("unsupported operand type(s) for /: 'str' and 'float'".into())
        );
        assert!(!text_rate.is_expected());
        assert_eq!(
            price(200, json!({"rates": [1]})),
            Err(MetalError::Other(
                "'list' object has no attribute 'get'".into()
            ))
        );
        assert_eq!(
            price(400, json!({"error": "bad"})),
            Err(MetalError::Other(
                "'str' object has no attribute 'get'".into()
            ))
        );
        assert!(MetalError::Price(String::new()).is_expected());
        assert!(MetalError::Value(String::new()).is_expected());
    }

    /// 種類が JSON でない応答・空の応答・壊れた JSON。
    #[test]
    fn bodies_are_read_like_aiohttp() {
        let long = "x".repeat(300);
        assert_eq!(
            parse_body(502, "text/html; charset=utf-8", long.as_bytes()),
            Err(MetalError::Price(format!(
                "金属APIレスポンスが不正: 502 {}",
                "x".repeat(200)
            )))
        );
        assert_eq!(
            parse_body(200, "application/json", b"  \n"),
            Ok(Value::Null)
        );
        assert_eq!(
            parse_body(200, "application/problem+json", b"{\"a\":1}"),
            Ok(json!({"a": 1}))
        );
        assert!(matches!(
            parse_body(200, "application/json", b"{oops"),
            Err(MetalError::Value(_))
        ));
        for (content_type, json) in [
            ("application/json", true),
            ("application/json; charset=utf-8", true),
            ("application/vnd.api+json", true),
            ("text/json", false),
            ("", false),
            ("text/plain", false),
        ] {
            assert_eq!(is_json_content_type(content_type), json, "{content_type}");
        }
    }

    /// 小数は切り捨て。数でないものは失敗。
    #[test]
    fn values_truncate_toward_zero() {
        assert_eq!(python_int(1234.99), Ok(1234.0));
        assert_eq!(python_int(-0.5), Ok(-0.0));
        assert!(python_int(f64::NAN).unwrap_err().is_expected());
        assert!(!python_int(f64::INFINITY).unwrap_err().is_expected());
    }

    /// 既定は Python と同じ（鍵なし・30 分・本物の API）。下限は 0（覚えない）。
    #[test]
    fn the_defaults_match_python() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            Env::from_fn(move |key| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            })
        };
        let config = MetalConfig::from_env(&env(&[]));
        assert_eq!(config.api_key, None);
        assert_eq!(config.cache_ttl_seconds, 1800.0);
        assert_eq!(config.base_url, "https://api.metalpriceapi.com/v1/latest");
        assert_eq!(config.timeout, Duration::from_secs(12));
        let config = MetalConfig::from_env(&env(&[
            ("METALPRICE_API_KEY", "secret"),
            ("METALPRICE_CACHE_TTL_SECONDS", "-5"),
            ("METALPRICE_BASE_URL", "http://127.0.0.1:9/v1/latest"),
        ]));
        assert_eq!(config.cache_ttl_seconds, 0.0);
        assert_eq!(config.base_url, "http://127.0.0.1:9/v1/latest");
        let shown = format!("{config:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    fn prices_at(base_url: &str) -> MetalPrices {
        MetalPrices::new(MetalConfig {
            api_key: None,
            cache_ttl_seconds: 0.0,
            base_url: base_url.to_string(),
            timeout: Duration::from_secs(1),
        })
    }

    /// 金属 1 つの要求は、3 つとも reqwest の `query` で付けた（移す前の Bot の）文字と同じであること。鍵に記号が
    /// あっても、API の場所に問い合わせが付いていても。
    #[tokio::test]
    async fn one_code_is_asked_exactly_as_before() {
        for base in [
            "http://127.0.0.1:9/v1/latest",
            "http://127.0.0.1:9/v1/latest?x=1",
            "http://127.0.0.1:9/v1/latest?",
        ] {
            let prices = prices_at(base);
            for key in ["test-key", "k ey~/é,+&=%"] {
                let ours = prices.request(key, &codes(&["XAU"])).unwrap();
                let before = prices
                    .http
                    .get(&prices.config.base_url)
                    .query(&[("api_key", key), ("base", "JPY"), ("currencies", "XAU")])
                    .build()
                    .unwrap();
                assert_eq!(ours.url().as_str(), before.url().as_str(), "{base} {key}");
            }
        }
    }

    /// まとめて頼むときは、金属を `,` でつなぎ、`,` は逃がさない（Python の aiohttp と同じ）。
    #[tokio::test]
    async fn codes_are_joined_by_bare_commas() {
        let prices = prices_at("http://127.0.0.1:9/v1/latest");
        let batch = prices
            .request("fixture-key", &codes(&["XAU", "XAG", "XPT"]))
            .unwrap();
        assert_eq!(
            batch.url().query(),
            Some("api_key=fixture-key&base=JPY&currencies=XAU,XAG,XPT")
        );
        assert_eq!(form_encode("a b*-._~/é"), "a+b*-._%7E%2F%C3%A9");
    }

    /// 鍵が無ければ、まとめても 1 つずつでも API を呼ばずに失敗する（まとめた道は 1 つずつ取り直したうえで）。
    #[tokio::test]
    async fn without_a_key_nothing_is_asked() {
        let prices = prices_at("http://127.0.0.1:9/v1/latest");
        assert_eq!(
            prices.prices_per_gram(&["XAU", "XAG"]).await,
            Err(MetalError::Price("XAU,XAG の価格取得に失敗した。".into()))
        );
        assert_eq!(
            prices.prices_per_gram(&["XAU"]).await,
            Err(MetalError::Price(
                "METALPRICE_API_KEY が設定されていない。".into()
            ))
        );
        assert_eq!(
            prices.prices_per_gram(&["", ""]).await,
            Ok(PricesByCode::new())
        );
    }
}
