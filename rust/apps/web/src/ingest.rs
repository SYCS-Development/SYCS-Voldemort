//! 日次の記録（取り込み）。Python の `webapp/snapshot_service.py` の `store_snapshot`（と、その中の
//! `_fetch_all_prices`・`_rows_for_date`・`_latest_rows_before`・`_as_decimal`）。計画の 4.1。
//!
//! 1. その日の行を読む。`skip_if_exists` で行が 3 つ以上あれば何もしない（API を呼ばない）。**数えるのは表にだけある
//!    金属も含めた行の数**（Python の `len(existing_rows) >= len(TRACKED_METALS)` のまま）
//! 2. 3 つの金属の値段をまとめて取る（[`PriceSource`]。本番は `sycs_core::metal::MetalPrices`）。取れなければ
//!    `RuntimeError: すべての金属価格の取得に失敗した。`（取れなかった理由はログにだけ出す）
//! 3. 値段は `Decimal(str(float)).quantize(0.0001, ROUND_HALF_UP)`（[`Scaled4::from_float`]。`str(float)` は repr）。
//!    前日差は「その日より前で直近の行」との差（無ければ null）
//! 4. その日の行があれば書き換え（値段・前日差・金属のコード）、無ければ足す（金・銀・プラチナの順）。1 つの
//!    トランザクションで commit する（API を待つ間もトランザクションを開いたまま。Python のセッションと同じ）
//!
//! 突き合わせは基準 `store_pg` の取り込みの step（空の Postgres に本物の `store_snapshot` を回した前後の表）。

use std::future::Future;
use std::pin::Pin;

use chrono::NaiveDate;
use sqlx::PgPool;
use sycs_core::metal::{MetalError, MetalPrices, PricesByCode};
use sycs_core::python_repr::repr_float;
use tracing::error;

use crate::dates::iso;
use crate::jobs::JobError;

/// 記録する金属（鍵とコード。Python の `TRACKED_METALS`＝`config.METAL_COMMANDS` の並び）。
pub const TRACKED: [(&str, &str); 3] = [("gold", "XAU"), ("silver", "XAG"), ("platinum", "XPT")];

/// 1 つも取れなかったときの文（Python の `_fetch_all_prices` の `RuntimeError`）。
pub const ALL_FAILED: &str = "すべての金属価格の取得に失敗した。";

/// Python の `decimal.InvalidOperation` の `str()`。
const INVALID_OPERATION: &str = "[<class 'decimal.InvalidOperation'>]";

/// その日の行（Python の `_rows_for_date`）。
const ROWS_FOR_DATE_SQL: &str = "SELECT id, metal_key, price_per_gram::text, delta_from_previous::text \
    FROM metal_price_daily WHERE snapshot_date = ($1)::text::date ORDER BY id";
/// その日より前で直近の行の値段（Python の `_latest_rows_before`。GROUP BY のサブクエリと JOIN）。
const LATEST_BEFORE_SQL: &str = "SELECT m.metal_key, m.price_per_gram::text \
    FROM metal_price_daily AS m \
    JOIN (SELECT metal_key, max(snapshot_date) AS latest_date \
    FROM metal_price_daily WHERE snapshot_date < ($1)::text::date GROUP BY metal_key) AS latest \
    ON m.metal_key = latest.metal_key AND m.snapshot_date = latest.latest_date";
/// 書き換え（ORM が `existing.price_per_gram = …` などを UPDATE にするのと同じ列）。
const UPDATE_SQL: &str = "UPDATE metal_price_daily SET price_per_gram = ($2)::text::numeric, \
    delta_from_previous = ($3)::text::numeric, metal_code = $4 WHERE id = $1";
/// 足す（`created_at` は表の既定の `now()`。ORM も書かない）。
const INSERT_SQL: &str = "INSERT INTO metal_price_daily \
    (metal_key, metal_code, snapshot_date, price_per_gram, delta_from_previous) \
    VALUES ($1, $2, ($3)::text::date, ($4)::text::numeric, ($5)::text::numeric)";

/// 値段のまとめ取りの future。
pub type PriceFuture<'a> =
    Pin<Box<dyn Future<Output = Result<PricesByCode, MetalError>> + Send + 'a>>;

/// 値段の取り口（Python の `fetch_metal_prices_per_gram`。テストは偽物を差す）。
pub trait PriceSource: Send + Sync {
    /// 金属のコードの並びから、取れた値段（1 グラムあたりの円）。
    fn fetch_prices<'a>(&'a self, codes: &'a [&'a str]) -> PriceFuture<'a>;
}

impl PriceSource for MetalPrices {
    fn fetch_prices<'a>(&'a self, codes: &'a [&'a str]) -> PriceFuture<'a> {
        Box::pin(self.prices_per_gram(codes))
    }
}

/// 小数 4 桁の数（numeric(18,4) と、Python の `quantize(Decimal("0.0001"))` の値。1 万分の 1 を単位にした整数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Scaled4(i128);

impl Scaled4 {
    /// numeric の文字（`21345.6789`・`-0.0001`。Postgres が書いた形）を読む。
    pub fn parse(text: &str) -> Result<Self, JobError> {
        let unreadable = || {
            JobError::new(
                "ValueError",
                format!("小数 4 桁の数として読めません（{text:?}）"),
            )
        };
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > 4 {
            return Err(unreadable());
        }
        let whole: i128 = whole.parse().map_err(|_| unreadable())?;
        let fraction: i128 = format!("{fraction:0<4}")
            .parse()
            .map_err(|_| unreadable())?;
        let units = whole
            .checked_mul(10_000)
            .and_then(|units| units.checked_add(fraction))
            .ok_or_else(unreadable)?;
        Ok(Self(if negative { -units } else { units }))
    }

    /// Python の `Decimal(str(value)).quantize(Decimal("0.0001"), rounding=ROUND_HALF_UP)`（`_as_decimal`）。
    ///
    /// `str(float)` は repr（[`repr_float`]。`1e-05` などの指数の形も）。半分ちょうどは 0 から遠い方へ。丸めたあとの
    /// 仮数が 28 桁を超えると（Python の既定の文脈の精度）、Python と同じく `InvalidOperation`。
    pub fn from_float(value: f64) -> Result<Self, JobError> {
        let invalid = || JobError::new("InvalidOperation", INVALID_OPERATION);
        let text = repr_float(value);
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.as_str()),
        };
        let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => {
                (mantissa, exponent.parse::<i64>().map_err(|_| invalid())?)
            }
            None => (unsigned, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        // `inf`・`nan` は数字でないのでここで断る（Python も quantize で InvalidOperation か NaN）。
        if whole.is_empty() || !digits(whole) || !digits(fraction) {
            return Err(invalid());
        }
        let coefficient: u128 = format!("{whole}{fraction}")
            .parse()
            .map_err(|_| invalid())?;
        let fraction_len = i64::try_from(fraction.len()).map_err(|_| invalid())?;
        let shift = exponent - fraction_len + 4;
        let units: u128 = if shift >= 0 {
            u32::try_from(shift)
                .ok()
                .and_then(|shift| 10u128.checked_pow(shift))
                .and_then(|scale| coefficient.checked_mul(scale))
                .ok_or_else(invalid)?
        } else {
            let drop = u32::try_from(-shift).map_err(|_| invalid())?;
            match 10u128.checked_pow(drop) {
                Some(divisor) => {
                    let quotient = coefficient / divisor;
                    let remainder = coefficient % divisor;
                    // ROUND_HALF_UP: 落とす部分が半分以上なら繰り上げる。
                    if remainder * 2 >= divisor {
                        quotient + 1
                    } else {
                        quotient
                    }
                }
                // 10^39 以上で割る（仮数は 17 桁までなので、半分に届かず 0）。
                None => 0,
            }
        };
        if units >= 10u128.pow(28) {
            return Err(invalid());
        }
        let units = i128::try_from(units).map_err(|_| invalid())?;
        Ok(Self(if negative { -units } else { units }))
    }

    /// `self - other`（どちらも 4 桁なので、Python の引き算と quantize は丸めない）。
    pub fn minus(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }

    /// Python の `str(Decimal)`（小数 4 桁の形。`0.0001`・`-123.4500`）。0 は符号を付けない。
    pub fn text(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let magnitude = self.0.unsigned_abs();
        format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000)
    }
}

/// `store_snapshot` が返す 1 行（Python の `MetalPriceDaily`。値段と前日差は `str(Decimal)`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRow {
    /// 金属の鍵。
    pub metal_key: String,
    /// 日付。
    pub snapshot_date: NaiveDate,
    /// 1 グラムあたりの値段。
    pub price_per_gram: String,
    /// 前の行との差（無ければ `None`）。
    pub delta_from_previous: Option<String>,
}

/// その日の 1 行（id・金属・値段・前日差）。
type ExistingRow = (i32, String, String, Option<String>);

/// sqlx の失敗を、定期の仕事の失敗にする。
fn db(error: sqlx::Error) -> JobError {
    JobError::from_sqlx(&error)
}

/// 3 つの金属の値段をまとめて取り、4 桁に丸める（Python の `_fetch_all_prices`）。
async fn fetch_all_prices(
    source: &dyn PriceSource,
) -> Result<Vec<(&'static str, Scaled4)>, JobError> {
    let codes: Vec<&str> = TRACKED.iter().map(|(_, code)| *code).collect();
    let by_code = match source.fetch_prices(&codes).await {
        Ok(by_code) => by_code,
        Err(e) => {
            error!("価格取得に失敗した。（{e}）");
            return Err(JobError::new("RuntimeError", ALL_FAILED));
        }
    };
    let mut prices = Vec::new();
    for (key, code) in TRACKED {
        match by_code.get(code) {
            Some(value) => prices.push((key, Scaled4::from_float(*value)?)),
            None => error!("価格取得に失敗: {key} ({code})"),
        }
    }
    if prices.is_empty() {
        return Err(JobError::new("RuntimeError", ALL_FAILED));
    }
    Ok(prices)
}

/// 指定した日の値段を書く（Python の `store_snapshot(session, snapshot_date, skip_if_exists=…)`）。
///
/// 返すのは、何もしなかったときはその日の行（金属の鍵の順）、書いたときは書いた行（金・銀・プラチナの順）。
pub async fn store_snapshot(
    pool: &PgPool,
    source: &dyn PriceSource,
    snapshot_date: NaiveDate,
    skip_if_exists: bool,
) -> Result<Vec<SnapshotRow>, JobError> {
    let day = iso(snapshot_date);
    let mut tx = pool.begin().await.map_err(db)?;
    let existing: Vec<ExistingRow> = sqlx::query_as(ROWS_FOR_DATE_SQL)
        .bind(day.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    if skip_if_exists && existing.len() >= TRACKED.len() {
        let mut rows: Vec<SnapshotRow> = existing
            .into_iter()
            .map(|(_, metal_key, price, delta)| SnapshotRow {
                metal_key,
                snapshot_date,
                price_per_gram: price,
                delta_from_previous: delta,
            })
            .collect();
        // Python の `sorted(…, key=lambda row: row.metal_key)`（文字の順。DB の照合順ではない）。
        rows.sort_by(|a, b| a.metal_key.cmp(&b.metal_key));
        return Ok(rows);
    }
    let prices = fetch_all_prices(source).await?;
    let previous: Vec<(String, String)> = sqlx::query_as(LATEST_BEFORE_SQL)
        .bind(day.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    let mut records = Vec::new();
    for (key, code) in TRACKED {
        let Some(price) = prices.iter().find(|(k, _)| *k == key).map(|(_, p)| *p) else {
            continue;
        };
        let delta = match previous.iter().find(|(k, _)| k == key) {
            Some((_, before)) => Some(price.minus(Scaled4::parse(before)?)),
            None => None,
        };
        let delta_text = delta.map(Scaled4::text);
        match existing.iter().find(|(_, k, _, _)| k == key) {
            Some((id, _, _, _)) => {
                sqlx::query(UPDATE_SQL)
                    .bind(*id)
                    .bind(price.text())
                    .bind(delta_text.clone())
                    .bind(code)
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            }
            None => {
                sqlx::query(INSERT_SQL)
                    .bind(key)
                    .bind(code)
                    .bind(day.clone())
                    .bind(price.text())
                    .bind(delta_text.clone())
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            }
        }
        records.push(SnapshotRow {
            metal_key: key.to_string(),
            snapshot_date,
            price_per_gram: price.text(),
            delta_from_previous: delta_text,
        });
    }
    tx.commit().await.map_err(db)?;
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 値段の丸めは Python の `Decimal(str(float)).quantize(0.0001, ROUND_HALF_UP)` と同じ（半分ちょうどは上へ、
    /// 指数の形も読む、28 桁を超えれば InvalidOperation）。
    #[test]
    fn floats_are_quantized_half_up_like_python() {
        for (value, want) in [
            (10123.45678, "10123.4568"),
            (151.00005, "151.0001"),
            (151.00004, "151.0000"),
            (5012.3, "5012.3000"),
            (5e-05, "0.0001"),
            (1e-05, "0.0000"),
            (123456789.12345679, "123456789.1235"),
            (-2.00005, "-2.0001"),
            (1e20, "100000000000000000000.0000"),
            (622070.0 / 31.1035, "20000.0000"),
        ] {
            assert_eq!(Scaled4::from_float(value).unwrap().text(), want, "{value}");
        }
        for bad in [1e24, f64::INFINITY, f64::NAN] {
            assert_eq!(
                Scaled4::from_float(bad).unwrap_err().message,
                "[<class 'decimal.InvalidOperation'>]",
                "{bad}"
            );
        }
    }

    /// numeric の文字を読み、差を 4 桁の文字で書く。
    #[test]
    fn numerics_are_read_and_subtracted_exactly() {
        let a = Scaled4::parse("21345.6789").unwrap();
        let b = Scaled4::parse("21469.1289").unwrap();
        assert_eq!(a.minus(b).text(), "-123.4500");
        assert_eq!(b.minus(b).text(), "0.0000");
        assert_eq!(Scaled4::parse("-0.0001").unwrap().text(), "-0.0001");
        assert_eq!(Scaled4::parse("7").unwrap().text(), "7.0000");
        assert_eq!(
            Scaled4::parse("99999999999999.9999").unwrap().text(),
            "99999999999999.9999"
        );
        for bad in ["", "NaN", "1.23456", "1e5", "--1"] {
            assert!(Scaled4::parse(bad).is_err(), "{bad}");
        }
    }

    /// 記録する金属の鍵とコードが Python の config.py と同じこと（並びも）。
    #[test]
    fn the_tracked_metals_match_config_py() {
        let config = include_str!("../../../../config.py");
        let mut last = 0;
        for (key, code) in TRACKED {
            let spec = format!(
                "    \"{key}\": MetalSpec(\n        key=\"{key}\",\n        code=\"{code}\","
            );
            let at = config
                .find(&spec)
                .unwrap_or_else(|| panic!("{spec:?} が config.py に無い"));
            assert!(at > last, "{key} の並びが config.py と違う");
            last = at;
        }
        let keys: Vec<&str> = crate::metals::METALS
            .iter()
            .map(|metal| metal.key)
            .collect();
        let tracked: Vec<&str> = TRACKED.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, tracked);
        let python = include_str!("../../../../webapp/snapshot_service.py");
        for line in [
            "return Decimal(str(value)).quantize(PRICE_SCALE, rounding=ROUND_HALF_UP)",
            "if skip_if_exists and len(existing_rows) >= len(TRACKED_METALS):",
            "raise RuntimeError(\"すべての金属価格の取得に失敗した。\")",
            ".where(MetalPriceDaily.snapshot_date < snapshot_date)",
        ] {
            assert!(python.contains(line), "{line}");
        }
    }
}
