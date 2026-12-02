//! 貴金属の公開サイト（rust-05）の API。Python の `webapp/`（`web_main.py` → uvicorn → `webapp.app:app`）を置き換える。
//!
//! nginx の後ろに立ち、`/api/*` と `/health` に Python の Web と同じ答えを返す（`/static/*`・`/`・`/sw.js`・
//! `/manifest.webmanifest`・SPA の受け皿は nginx が返す。計画 `PLAN.ja.md` の 7. と 11. の 2）。この塊（W3-1）は骨組みで、
//! Python の層を外から順に同じに写している（計画の 1.2）:
//!
//! 1. `ServerErrorMiddleware`（拾えなかった例外は素の 500。見出しは付かない）
//! 2. `GZipMiddleware`（圧縮は nginx に任せる〔11. の 4〕。Python と同じく `Vary: Accept-Encoding` だけを付ける）
//! 3. `SecurityHeadersMiddleware`（見出し 8 つ。[`security`]）
//! 4. `RateLimitMiddleware`（`/api/` だけ。Valkey の ZSET とプロセス内の窓。[`ratelimit`]）
//! 5. `TrustedHostMiddleware`（`ALLOWED_HOSTS`。[`hosts`]）
//! 6. `ExceptionMiddleware` と経路（FastAPI の `HTTPException`・422・404・405。[`errors`]・[`routes`]）
//!
//! - [`app`] 層の組み立てと、経路の係が受け取るもの（[`app::Req`]）・返すもの（`Reply`・[`errors::Failure`]）
//! - [`routes`] 経路の表（Python の登録の順。塊ごとに 1 行ずつ足す）と、SPA の受け皿（予約の先頭は 404）
//! - [`config`] 環境変数（Python と同じ名前・既定・下限）
//! - [`clock`] 時計（JST の今日と、Python の `time.monotonic()` と同じ時計）
//! - [`shared`] 共有キャッシュ（Valkey。Python の `services/shared_cache.py`。遮断器つき）
//! - [`cache`] 応答のキャッシュ（一次＝プロセス内・二次＝Valkey。Python の `webapp/cache.py`）
//! - [`params`] FastAPI の `Query` の読み方と pydantic の検証の言葉（str・float・int・bool・date）
//! - [`dates`] pydantic の date の読み方（speedate の写し）と、Python の `date` の範囲・書き方
//! - [`decimal`] Python の `Decimal`（28 桁の文脈・偶数への丸め・`int()`・`.4f`）
//! - [`metals`] 金属と純度の表（Python の `config.METAL_COMMANDS`）
//! - [`store`] 値段の置き場の口（本物は [`store_pg`]。テストは偽物）
//! - [`store_pg`] Postgres の `metal_price_daily` の読み方（Python の `webapp/snapshot_service.py`）
//! - [`db`] Postgres への接続の束（`POSTGRES_*`）と、表の版（Alembic の `0005`）の確かめ
//! - [`schema`] 相場の DB の表の形と、空の DB に作る口（Python の `init_db`・Alembic の `0001〜0005` の形。R2-schema）
//! - [`prices`] `/api/purity/options`・`/api/prices/calculate` と最新の値段（`_get_latest_prices`）
//! - [`history`] `/api/prices/history`（範囲の計算・date の検証）
//! - [`push`] VAPID の鍵と `/api/push/*`（購読の表・本文の JSON の読み方・送り先の確かめ。W3-7）
//! - [`forecast`] 予測の計算（純粋な関数。Python の `forecast_series`・`forecast_models`。DB も外も使わない）
//! - [`ingest`] 日次の取り込み（Python の `store_snapshot`。値段の API は `sycs_core::metal` のまとめ取り）
//! - [`repair`] 相場の表の修復（Python の `repair_metalprice_integrity`）
//! - [`scheduler`] 定期の仕事の時計（APScheduler 3.11.3 の CronTrigger・IntervalTrigger・取りこぼし・同時 1 つの写し）
//! - [`jobs`] 定期の仕事の中身と表・起動時の仕事の順・DB の誤りでの 1 回の再試行・予測と Web Push の口
//! - [`background`] 定期の仕事の担当（advisory lock・見張り・引き継ぎ）と、起動と終わりの順
//! - [`webpush`] Web Push の送り方（RFC 8291 の暗号・RFC 8292 の署名）と日次の配信・起動時のテスト（W3-8）

pub mod app;
pub mod background;
pub mod cache;
pub mod clock;
pub mod config;
pub mod dates;
pub mod db;
pub mod decimal;
pub mod errors;
pub mod forecast;
pub mod history;
pub mod hosts;
pub mod ingest;
pub mod jobs;
pub mod metals;
pub mod params;
pub mod prices;
pub mod push;
pub mod ratelimit;
pub mod repair;
pub mod routes;
pub mod scheduler;
pub mod schema;
pub mod security;
pub mod shared;
pub mod store;
pub mod store_pg;
pub mod turnstile;
pub mod webpush;

/// ログの名前（`web.log`・`web.jsonl`。Python の `web_main.py` と同じ）。
pub const APP_NAME: &str = "web";

/// 心拍の台の名前の最後の選択肢（`web-<pid>`。Python の `report_forever(f"web-{os.getpid()}", …)` と同じ形）。
/// `METRICS_INSTANCE`・`HOSTNAME` があればそちら（`sycs_core::metrics::instance_name`。アプリの名前は `web`）。
pub fn metrics_name() -> String {
    format!("{APP_NAME}-{}", std::process::id())
}
