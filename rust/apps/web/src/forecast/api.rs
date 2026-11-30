//! 予測の API（`GET /api/prices/forecast-weekly`）。Python の `webapp/app.py` の `weekly_forecast`（W3-6。計画の 2.）。
//!
//! - 入力: `days` int 1〜7（既定 7。FastAPI の `Query(default=7, ge=1, le=7)`。422 は pydantic の言葉）
//! - キャッシュ（`forecast:<JST の今日>:<days>`。期限は `FORECAST_CACHE_SECONDS`、既定 1800 秒）を先に見る。無ければ
//!   保存済みの予測（`load_stored_weekly_forecast(days=days)`。日数で切ったもの）を読み、キャッシュに入れて返す
//! - 保存済みが無ければ 503「予測データがまだありません。次回の予測更新後に利用できます。」（キャッシュに入れない）
//! - Cache-Control はいつも no-store（日中に作り直したものを、ブラウザや CDN に古いまま覚えさせない）

use std::sync::Arc;

use sycs_web::reply::Reply;

use crate::app::{Req, WebApp};
use crate::dates::iso;
use crate::errors::{Failure, HttpError};
use crate::params::{self, Field, IntBounds};
use crate::security::NO_STORE;

/// 保存済みの予測が無いときの文（503）。
pub const NO_FORECAST: &str = "予測データがまだありません。次回の予測更新後に利用できます。";
/// `days` の既定（`Query(default=7)`）。
pub const DEFAULT_DAYS: i64 = 7;
/// `days` の下限（`ge=1`）。
pub const MIN_DAYS: i64 = 1;
/// `days` の上限（`le=7`）。
pub const MAX_DAYS: i64 = 7;

/// `GET /api/prices/forecast-weekly`（Python の `weekly_forecast`）。
pub async fn weekly_forecast(app: Arc<WebApp>, req: Req) -> Result<Reply, Failure> {
    let query = req.query_params();
    let mut errors = Vec::new();
    let bounds = IntBounds {
        ge: Some(i128::from(MIN_DAYS)),
        le: Some(i128::from(MAX_DAYS)),
    };
    let days = params::int_value(
        &mut errors,
        Field::query("days"),
        query.get("days"),
        Some(i128::from(DEFAULT_DAYS)),
        bounds,
    );
    // 範囲の中に収まった `days` は `i64` に入る（入らなければ、上の検証で誤りになっている）。
    let days = days
        .and_then(|days| days.get())
        .and_then(|days| i64::try_from(days).ok());
    let (Some(days), true) = (days, errors.is_empty()) else {
        return Err(Failure::Validation(errors));
    };
    let headers = [("Cache-Control", NO_STORE)];
    let cache_key = format!("forecast:{}:{days}", iso(app.clock().today_jst()));
    if let Some(cached) = app.caches().forecast.get(&cache_key).await {
        return Ok(Reply::json_with_headers(200, &cached, &headers));
    }
    let Some(payload) = app.prices().load_stored_weekly_forecast(days).await? else {
        return Err(HttpError::new(503, NO_FORECAST).into());
    };
    app.caches()
        .forecast
        .set(&cache_key, payload.clone(), None)
        .await;
    Ok(Reply::json_with_headers(200, &payload, &headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 503 の文・引数の範囲・no-store が Python の app.py のとおりであること。
    #[test]
    fn the_route_follows_app_py() {
        let python = include_str!("../../../../../webapp/app.py");
        for line in [
            "@app.get(\"/api/prices/forecast-weekly\")",
            "    days: int = Query(default=7, ge=1, le=7),",
            "    cache_key = f\"forecast:{datetime.now(JST).date().isoformat()}:{days}\"",
            "            detail=\"予測データがまだありません。次回の予測更新後に利用できます。\",",
            "        headers={\"Cache-Control\": \"no-store, no-cache, must-revalidate, max-age=0\"},",
        ] {
            assert!(python.contains(line), "{line}");
        }
        assert_eq!(NO_STORE, "no-store, no-cache, must-revalidate, max-age=0");
    }
}
