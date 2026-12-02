// アプリの置き場（api/・sw.js・static/ の 1 つ上）。このスクリプト自身の URL（<置き場>/static/app.js）から決める。
//
// 以前は「いま開いているページの URL」を置き場と見なしていた。/index.html や、存在しない URL（/fdfsdfd など）で
// 開くと、API を /index.html/api/… や /fdfsdfd/api/… へ取りに行き、返ってきた画面の HTML を JSON として読もうと
// して「Unexpected token '<', "<!doctype "... is not valid JSON」が画面に出ていた。
const APP_SCRIPT_URL = document.currentScript ? document.currentScript.src : "";
const APP_BASE = APP_SCRIPT_URL ? new URL("../", APP_SCRIPT_URL) : new URL("./", document.baseURI);

// 金属ごとの表示。色はテーマ（tools/tailwind/theme.css）の金属の色を使う:
//   colorVar   グラフの線の色を読む CSS 変数（配色を切り替えると値が変わる。fallbackColor は CSS が読めないとき）
//   textClass  文字の色の class（Tailwind が拾えるように、完全な名前で書く）
const METALS = {
  gold: {
    label: "金 (Gold)",
    icon: "bi-coin",
    colorVar: "--metal-gold",
    fallbackColor: "#8a6100",
    textClass: "text-gold",
    containerId: "goldChart",
  },
  silver: {
    label: "銀 (Silver)",
    icon: "bi-award",
    colorVar: "--metal-silver",
    fallbackColor: "#586578",
    textClass: "text-silver",
    containerId: "silverChart",
  },
  platinum: {
    label: "プラチナ (Platinum)",
    icon: "bi-gem",
    colorVar: "--metal-platinum",
    fallbackColor: "#00696f",
    textClass: "text-platinum",
    containerId: "platinumChart",
  },
};

// 上げ・下げ・横ばいの見た目（class は完全な名前で書く。"badge-" + kind のように組み立てると Tailwind が拾えない）。
//   pill   価格の横の小さな印（前日差・予測の幅）
//   chip   予測の見出しの印（USD/JPY 週次）
//   text   文字だけ（値段の帯・予測の根拠の値）
const TREND_STYLES = {
  up: {
    pill: "badge badge-soft badge-success gap-1 font-semibold",
    chip: "badge badge-soft badge-success gap-1.5",
    text: "text-success",
  },
  down: {
    pill: "badge badge-soft badge-error gap-1 font-semibold",
    chip: "badge badge-soft badge-error gap-1.5",
    text: "text-error",
  },
  flat: {
    pill: "badge badge-ghost gap-1 font-semibold",
    chip: "badge gap-1.5 text-base-content/70",
    text: "text-base-content/60",
  },
};

function trendOf(value) {
  return value > 0 ? "up" : value < 0 ? "down" : "flat";
}

// 価格の字の大きさ。予測のレンジ表示は数値が長くなるため、点の値より小さくして折り返しに耐えるようにする。
const WIDGET_PRICE_CLASS = "text-2xl font-bold tracking-tight tabular-nums sm:text-3xl";
const WIDGET_PRICE_RANGE_CLASS = "text-xl font-bold tabular-nums sm:text-2xl";

// metalKeyごとに { chart, priceSeries, deltaSeries, forecastSeries, maSeries, forecastBoundary } を保持する。
const charts = {};
let purityOptions = {};
let swRegistration = null;
let pushEnabledByServer = false;
let pushPublicKey = null;
let pushNotifyTimeJst = "11:00";
let latestHistoryPayload = null;
let latestForecastPayload = null;
let lastForecastGeneratedAt = null;
let forecastRefreshTimerId = null;
let forecastRefreshInFlight = false;
let currentMarketView = "summary";

// 外部CDNへは依存せず、自ホストにバンドルしたLightweight Chartsのみを読み込む
// (CSPをdefault-src 'self'寄りに保つため)。
const CHART_CDN_LIST = [
  "static/vendor/lightweight-charts/lightweight-charts.standalone.production.js?v=5.2.1",
];
const SW_SCRIPT_VERSION = "20260820-12";
const FORECAST_AUTO_REFRESH_INTERVAL_MS = 5 * 60 * 1000;
const THEME_STORAGE_KEY = "metalDailyTheme";
const DAYS_RANGE_STORAGE_KEY = "metalDailyDaysRange";

function appUrl(path) {
  return new URL(path.replace(/^\/+/, ""), APP_BASE).toString();
}

function appScopePath() {
  return new URL("./", APP_BASE).pathname;
}

// API の答えを JSON として読む。JSON でない答え（途中の機器が返す HTML の誤りのページなど）のときは、ブラウザの
// 読み取りの誤り（Unexpected token '<' …）ではなく、failureMessage で失敗させる。誤りの文はそのまま画面に出るので、
// 人が読める文だけを投げる（元の誤りはコンソールに残す）。
async function readJson(response, failureMessage) {
  try {
    return await response.json();
  } catch (error) {
    console.error(error);
    throw new Error(failureMessage);
  }
}

function loadExternalScript(src) {
  return new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = src;
    script.async = true;
    script.crossOrigin = "anonymous";
    script.onload = () => resolve();
    script.onerror = () => reject(new Error(`script load failed: ${src}`));
    document.head.appendChild(script);
  });
}

async function ensureChartLibrary() {
  if (window.LightweightCharts) {
    return;
  }

  let lastError = null;
  for (const src of CHART_CDN_LIST) {
    try {
      await loadExternalScript(src);
      if (window.LightweightCharts) {
        return;
      }
    } catch (err) {
      lastError = err;
    }
  }
  throw lastError || new Error("Lightweight Chartsの読み込みに失敗しました。");
}

function formatYen(value) {
  if (value === null || value === undefined) {
    return "-";
  }
  return `${new Intl.NumberFormat("ja-JP", { maximumFractionDigits: 2 }).format(value)} 円/g`;
}

function formatYenPlain(value) {
  // レンジ表示で「◯◯ 〜 ◯◯ 円/g」と繋げるため、単位を付けない数値だけを返す。
  if (value === null || value === undefined) {
    return "-";
  }
  return new Intl.NumberFormat("ja-JP", { maximumFractionDigits: 2 }).format(value);
}

function formatYenInt(value) {
  if (value === null || value === undefined) {
    return "-";
  }
  return `${new Intl.NumberFormat("ja-JP").format(value)} 円`;
}

function formatDelta(value) {
  if (value === null || value === undefined) {
    return "初回データ";
  }
  const sign = value > 0 ? "+" : "";
  return `${sign}${new Intl.NumberFormat("ja-JP", { maximumFractionDigits: 2 }).format(value)} 円`;
}

function formatPercent(value, digits = 2) {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return "-";
  }
  const sign = value > 0 ? "+" : "";
  return `${sign}${new Intl.NumberFormat("ja-JP", { maximumFractionDigits: digits }).format(value)}%`;
}

function parseIsoDate(isoDate) {
  const [year, month, day] = isoDate.split("-").map(Number);
  return new Date(Date.UTC(year, month - 1, day));
}

function toIsoDate(date) {
  const year = date.getUTCFullYear();
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

const JST_DATETIME_FORMATTER = new Intl.DateTimeFormat("ja-JP", {
  timeZone: "Asia/Tokyo",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
});

function formatJstDateTime(isoString) {
  if (!isoString) {
    return "-";
  }
  const date = new Date(isoString);
  if (Number.isNaN(date.getTime())) {
    return "-";
  }
  return JST_DATETIME_FORMATTER.format(date);
}

const JST_DATE_PARTS_FORMATTER = new Intl.DateTimeFormat("en-CA", {
  timeZone: "Asia/Tokyo",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
});

function todayJstIso() {
  // en-CAロケールはYYYY-MM-DD形式を返すため、そのままISO日付として使える。
  return JST_DATE_PARTS_FORMATTER.format(new Date());
}

function enumerateDailyAxis(startIso, endIso) {
  const start = parseIsoDate(startIso);
  const end = parseIsoDate(endIso);
  const dates = [];
  for (let cursor = start; cursor.getTime() <= end.getTime(); cursor = new Date(cursor.getTime() + 86400000)) {
    dates.push(toIsoDate(cursor));
  }
  return dates;
}

function formatDailyLabel(isoDate) {
  const [, month, day] = isoDate.split("-");
  return `${Number(month)}/${Number(day)}`;
}

function escapeHtml(value) {
  return String(value)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");
}

// 待ちの印（daisyUI の loading）は、SVG の中の動き（SMIL）で回っていて、CSS からは止められない。動きを抑える設定の
// 人には出さない（motion-reduce:hidden。隣に「…中」の文があるので、待っていることは文で分かる）。
function loadingInlineMarkup(text) {
  return `<span class="inline-flex items-center gap-2"><span class="loading loading-spinner loading-xs motion-reduce:hidden" role="status" aria-hidden="true"></span>${escapeHtml(text)}</span>`;
}

function setMarketView(view) {
  const summaryButton = document.getElementById("marketViewSummary");
  const forecastButton = document.getElementById("marketViewForecast");
  if (!summaryButton || !forecastButton) {
    return;
  }

  const normalizedView = view === "forecast" ? "forecast" : "summary";
  const isSummary = normalizedView === "summary";
  // 選んでいる側の見た目は aria-selected から付く（daisyUI の tab と aria-selected: の class）。
  summaryButton.setAttribute("aria-selected", isSummary ? "true" : "false");
  forecastButton.setAttribute("aria-selected", isSummary ? "false" : "true");
  summaryButton.setAttribute("tabindex", isSummary ? "0" : "-1");
  forecastButton.setAttribute("tabindex", isSummary ? "-1" : "0");

  currentMarketView = normalizedView;
  const meta = document.getElementById("forecastMeta");
  if (meta) {
    meta.hidden = isSummary;
  }
  updateMarketWidgets();

  // 7日予測線は「最新価格」表示中はノイズになるため、予測モードの時だけ出す。
  Object.values(charts).forEach((entry) => {
    if (!entry?.forecastSeries) {
      return;
    }
    entry.forecastSeries.applyOptions({ visible: !isSummary });
    // 赤い境界線も予測線と同じ表示状態に揃える。最新価格表示では実績だけを見せるため、
    // 境界ラベルも残さない。
    entry.forecastBoundary?.setBoundary(
      entry.forecastStartDate,
      !isSummary,
      entry.forecastAnchorDate
    );
    entry.forecastBand?.setBand(entry.forecastBandPoints, !isSummary);
  });
}

function getStoredTheme() {
  try {
    return localStorage.getItem(THEME_STORAGE_KEY);
  } catch (_) {
    return null;
  }
}

function setStoredTheme(theme) {
  try {
    localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch (_) {}
}

function getPreferredTheme() {
  const stored = getStoredTheme();
  if (stored === "light" || stored === "dark") {
    return stored;
  }
  return window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// 配色（"light"・"dark"）と、<html data-theme> に付ける daisyUI のテーマの名前（tools/tailwind/theme.css）。
// 保存する値（metalDailyTheme）は以前と同じ "light"・"dark" のまま。
const THEME_NAMES = { light: "sycs-light", dark: "sycs-dark" };

function currentTheme() {
  return document.documentElement.getAttribute("data-theme") === THEME_NAMES.dark ? "dark" : "light";
}

// テーマの色を、そのときの配色で読む（CSS 変数。値は theme.css に書いた色）。CSS が読めていないときは fallback。
function readThemeColor(name, fallback) {
  try {
    const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return value || fallback;
  } catch (_) {
    return fallback;
  }
}

let colorProbe = null;

// 色を [r, g, b] にする。テーマの色は #rgb・#rrggbb で書いてあるので、まずそれを読む。ほかの書き方
// （oklch() など）に変わっても崩れないように、読めないものは 1 画素の canvas に塗って取り出す。
function colorToRgb(color) {
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(color);
  if (hex) {
    const digits = hex[1].length === 3 ? hex[1].replace(/./g, (digit) => digit + digit) : hex[1];
    const number = parseInt(digits, 16);
    return [(number >> 16) & 255, (number >> 8) & 255, number & 255];
  }
  try {
    if (!colorProbe) {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      colorProbe = canvas.getContext("2d", { willReadFrequently: true });
    }
    colorProbe.clearRect(0, 0, 1, 1);
    colorProbe.fillStyle = "#000000";
    colorProbe.fillStyle = color;
    colorProbe.fillRect(0, 0, 1, 1);
    const [red, green, blue] = colorProbe.getImageData(0, 0, 1, 1).data;
    return [red, green, blue];
  } catch (_) {
    return [128, 128, 128];
  }
}

// Lightweight Charts は CSS の color-mix() を読めないので、透かした色は rgba() で渡す。
function withAlpha(color, alpha) {
  const [red, green, blue] = colorToRgb(color);
  return `rgba(${red}, ${green}, ${blue}, ${alpha})`;
}

// Lightweight Chartsはcanvasに描くためCSSを見てくれない。テーマの色（CSS 変数）をここで読み、配色を切り替えたら
// applyChartsTheme() で全部の系列と軸に渡し直す。予測の境界線・帯（プリミティブ）も描くたびにここの色を使う。
function getChartThemeColors() {
  const content = readThemeColor("--color-base-content", "#1f1f1f");
  const primary = readThemeColor("--color-primary", "#0b57d0");
  const success = readThemeColor("--color-success", "#146c2e");
  const error = readThemeColor("--color-error", "#b3261e");
  const metals = {};
  Object.entries(METALS).forEach(([key, meta]) => {
    const line = readThemeColor(meta.colorVar, meta.fallbackColor);
    metals[key] = { line, fill: withAlpha(line, 0.18) };
  });
  let fontFamily = "";
  try {
    fontFamily = getComputedStyle(document.body || document.documentElement).fontFamily;
  } catch (_) {}
  return {
    text: withAlpha(content, 0.7),
    grid: withAlpha(content, 0.08),
    background: readThemeColor("--color-base-100", "#ffffff"),
    crosshair: withAlpha(content, 0.35),
    fontFamily: fontFamily || "system-ui, sans-serif",
    movingAverage: primary,
    deltaUp: withAlpha(success, 0.55),
    deltaDown: withAlpha(error, 0.55),
    boundary: error,
    boundaryText: readThemeColor("--color-error-content", "#ffffff"),
    bandFill: withAlpha(primary, 0.14),
    bandEdge: withAlpha(primary, 0.45),
    metals,
  };
}

let chartPalette = null;

function currentChartPalette() {
  if (!chartPalette) {
    chartPalette = getChartThemeColors();
  }
  return chartPalette;
}

// 前日差の棒は、点ごとに色を持つ（上げ・下げ）。配色を切り替えたら、同じ値で色だけ塗り直す。
function colorDeltaPoints(points, palette) {
  return points.map(({ time, value }) => ({
    time,
    value,
    color: value >= 0 ? palette.deltaUp : palette.deltaDown,
  }));
}

function applyChartsTheme() {
  chartPalette = getChartThemeColors();
  const colors = chartPalette;
  Object.entries(charts).forEach(([metalKey, entry]) => {
    if (!entry?.chart) {
      return;
    }
    const metalColors = colors.metals[metalKey];
    entry.chart.applyOptions({
      layout: {
        textColor: colors.text,
        background: { type: "solid", color: colors.background },
      },
      grid: {
        vertLines: { color: colors.grid },
        horzLines: { color: colors.grid },
      },
      crosshair: {
        vertLine: { color: colors.crosshair, labelBackgroundColor: metalColors.line },
        horzLine: { color: colors.crosshair, labelBackgroundColor: metalColors.line },
      },
    });
    entry.priceSeries.applyOptions({ lineColor: metalColors.line, topColor: metalColors.fill });
    entry.forecastSeries.applyOptions({ color: metalColors.line });
    entry.maSeries.applyOptions({ color: colors.movingAverage });
    if (Array.isArray(entry.deltaData)) {
      entry.deltaData = colorDeltaPoints(entry.deltaData, colors);
      entry.deltaSeries.setData(entry.deltaData);
    }
  });
}

function applyTheme(theme) {
  document.documentElement.setAttribute("data-theme", theme === "dark" ? THEME_NAMES.dark : THEME_NAMES.light);
  // ブラウザの枠（アドレスバーなど）の色も、上の帯（base-100）に合わせる。
  document
    .querySelector('meta[name="theme-color"]')
    ?.setAttribute("content", readThemeColor("--color-base-100", theme === "dark" ? "#1e1f20" : "#ffffff"));
  const toggle = document.getElementById("themeToggle");
  if (toggle) {
    const icon = toggle.querySelector("i");
    if (icon) {
      icon.className = theme === "dark" ? "bi bi-sun text-lg" : "bi bi-moon-stars text-lg";
    }
    toggle.setAttribute("aria-pressed", theme === "dark" ? "true" : "false");
  }
  applyChartsTheme();
}

function initializeThemeToggle() {
  applyTheme(getPreferredTheme());

  const toggle = document.getElementById("themeToggle");
  if (toggle) {
    toggle.addEventListener("click", () => {
      const next = currentTheme() === "dark" ? "light" : "dark";
      setStoredTheme(next);
      applyTheme(next);
    });
  }

  // ユーザーが一度も手動切り替えしていない間だけ、OS側のテーマ変更に追従する。
  if (window.matchMedia) {
    window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", (event) => {
      if (!getStoredTheme()) {
        applyTheme(event.matches ? "dark" : "light");
      }
    });
  }
}

// チャートの道具のボタンは data-chart（どの金属か）と data-chart-action（何をするか）で探す。
// 押している見た目は aria-pressed から付く（daisyUI の btn と aria-pressed: の class）。
function initializeChartTools() {
  document.querySelectorAll('[data-chart][data-chart-action="ma"]').forEach((button) => {
    button.addEventListener("click", () => {
      const entry = charts[button.dataset.chart];
      if (!entry?.maSeries) {
        return;
      }
      const nextVisible = !entry.maSeries.options().visible;
      entry.maSeries.applyOptions({ visible: nextVisible });
      button.setAttribute("aria-pressed", nextVisible ? "true" : "false");
    });
  });

  document.querySelectorAll('[data-chart][data-chart-action="delta"]').forEach((button) => {
    button.addEventListener("click", () => {
      const entry = charts[button.dataset.chart];
      if (!entry?.deltaSeries) {
        return;
      }
      const nextVisible = !entry.deltaSeries.options().visible;
      entry.deltaSeries.applyOptions({ visible: nextVisible });
      button.setAttribute("aria-pressed", nextVisible ? "true" : "false");
    });
  });

  document.querySelectorAll('[data-chart][data-chart-action="zoom-reset"]').forEach((button) => {
    button.addEventListener("click", () => {
      const entry = charts[button.dataset.chart];
      if (entry?.chart) {
        entry.chart.timeScale().fitContent();
      }
    });
  });
}

// 「別ウィンドウで最大化」の代わりに、同一ページ内の全画面のダイアログ（<dialog>）へ
// data-chart-block の塊(チャート本体+統計バー)そのものをDOM移動する方式にしている。
// Lightweight Chartsのインスタンスを再生成しないため、ズーム位置・Δ/MA7の表示状態・
// 予測開始の境界線などがすべてそのまま維持される。autoSize:trueのResizeObserverが
// コンテナのサイズ変化を検知して自動で拡縮するので、明示的なresize呼び出しも不要。
// 移している間は塊に data-maximized を付ける（付いている間だけ、グラフが縦いっぱいに伸びる。index.html の class）。
let maximizedChartState = null; // { metalKey, parent, nextSibling } | null

// 塊を移すとグラフの幅が変わる。Lightweight Charts は幅が変わっても棒の間隔を保つので、見えている期間がずれていた
// （全画面にすると左半分が空き、戻すと右の一部しか見えない）。移す前に見えていた範囲を、大きさが変わったあとに
// 付け直す（ズームの状態を保つ、という拡大表示の約束どおりにする）。大きさが変わらなかったときは、少し待って外す。
function keepVisibleRangeAcrossResize(metalKey) {
  const timeScale = charts[metalKey]?.chart?.timeScale();
  if (!timeScale || typeof timeScale.subscribeSizeChange !== "function") {
    return;
  }
  const range = timeScale.getVisibleLogicalRange();
  if (!range) {
    return;
  }
  let timerId = null;
  const restore = () => {
    timeScale.unsubscribeSizeChange(restore);
    window.clearTimeout(timerId);
    timeScale.setVisibleLogicalRange(range);
  };
  timeScale.subscribeSizeChange(restore);
  timerId = window.setTimeout(() => timeScale.unsubscribeSizeChange(restore), 1000);
}

function restoreMaximizedChartBlock() {
  if (!maximizedChartState) {
    return;
  }
  const { metalKey, parent, nextSibling } = maximizedChartState;
  const slot = document.getElementById("chartMaximizeSlot");
  const block = slot?.firstElementChild || null;
  maximizedChartState = null;
  if (block && parent) {
    keepVisibleRangeAcrossResize(metalKey);
    block.removeAttribute("data-maximized");
    parent.insertBefore(block, nextSibling || null);
  }
}

function openChartMaximize(metalKey) {
  const meta = METALS[metalKey];
  const block = document.querySelector(`[data-chart-block="${metalKey}"]`);
  const modalEl = document.getElementById("chartMaximizeModal");
  const slot = document.getElementById("chartMaximizeSlot");
  if (!meta || !block || !modalEl || !slot || typeof modalEl.showModal !== "function") {
    return;
  }

  // 通常はモーダルを閉じてからでないと次を開けないが、念のため先に元へ戻しておく。
  restoreMaximizedChartBlock();

  maximizedChartState = {
    metalKey,
    parent: block.parentElement,
    nextSibling: block.nextElementSibling,
  };
  keepVisibleRangeAcrossResize(metalKey);
  block.setAttribute("data-maximized", "");
  slot.append(block);

  const titleEl = document.getElementById("chartMaximizeModalTitle");
  const iconEl = document.getElementById("chartMaximizeModalIcon");
  if (titleEl) {
    titleEl.textContent = meta.label;
  }
  if (iconEl) {
    iconEl.className = `bi ${meta.icon || "bi-graph-up"} ${meta.textClass}`;
  }

  if (!modalEl.open) {
    modalEl.showModal();
  }
}

function initializeChartMaximize() {
  document.querySelectorAll('[data-chart][data-chart-action="maximize"]').forEach((button) => {
    button.addEventListener("click", () => openChartMaximize(button.dataset.chart));
  });

  // ダイアログを閉じた瞬間(ESC・×ボタンのどちらも close が来る)に
  // 元の位置へ戻す。開いている間にウィンドウが閉じられる操作は無いため、この1箇所で十分。
  const modalEl = document.getElementById("chartMaximizeModal");
  if (modalEl) {
    modalEl.addEventListener("close", restoreMaximizedChartBlock);
  }
}

function initializeMarketToggle() {
  const buttons = document.querySelectorAll("[data-market-view]");
  if (!buttons.length) {
    return;
  }

  buttons.forEach((button) => {
    button.addEventListener("click", () => {
      setMarketView(button.dataset.marketView);
    });
    button.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") {
        return;
      }
      event.preventDefault();
      const nextView = event.key === "ArrowRight" ? "forecast" : "summary";
      setMarketView(nextView);
      document.querySelector(`[data-market-view="${nextView}"]`)?.focus();
    });
  });

  setMarketView("forecast");
}

function compareIsoDate(a, b) {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}

// 読み込み中の幕は、カードの aria-busy から出る（index.html の group-aria-busy/metal:opacity-100）。
function setChartLoadingState(isLoading) {
  Object.values(METALS).forEach(({ containerId }) => {
    const container = document.getElementById(containerId);
    const card = container?.closest("article[data-metal]");
    if (!card) {
      return;
    }
    card.setAttribute("aria-busy", isLoading ? "true" : "false");
  });
}

function setForecastLoadingState() {
  const meta = document.getElementById("forecastMeta");
  if (meta) {
    meta.innerHTML = loadingInlineMarkup("予測データを読み込み中...");
  }
  const source = document.getElementById("forecastSource");
  if (source) {
    source.innerHTML = loadingInlineMarkup("予想ソースを取得中...");
  }
}

function setDashboardLoadingState() {
  const generated = document.getElementById("generatedAt");
  if (generated) {
    generated.innerHTML = loadingInlineMarkup("価格データを読み込み中...");
  }
  setForecastLoadingState();
  setChartLoadingState(true);
}

function setCalcLoadingState() {
  const meta = document.getElementById("calcMeta");
  const result = document.getElementById("calcResult");
  if (meta) {
    meta.innerHTML = loadingInlineMarkup("純度計算データを読み込み中...");
  }
  if (result) {
    result.setAttribute("aria-busy", "true");
    result.innerHTML =
      '<div class="inline-flex items-center gap-2 text-sm text-base-content/70"><span class="loading loading-spinner loading-xs motion-reduce:hidden" role="status" aria-hidden="true"></span>計算中...</div>';
  }
}

function buildTicker(latest) {
  const track = document.getElementById("priceTickerTrack");
  if (!track) {
    return;
  }
  const itemsHtml = Object.entries(METALS)
    .map(([key, meta]) => {
      const data = latest[key] || {};
      const delta = data.delta_from_previous;
      const trend = TREND_STYLES[trendOf(delta)];
      const deltaIcon = delta > 0 ? "bi-caret-up-fill" : delta < 0 ? "bi-caret-down-fill" : "bi-dash";
      return `
        <span class="flex shrink-0 items-center gap-2 border-e border-base-300 px-5 py-2.5 text-sm whitespace-nowrap" data-metal="${key}">
          <i class="bi ${meta.icon || "bi-gem"} ${meta.textClass}" aria-hidden="true"></i>
          <span class="font-medium text-base-content/70">${meta.label}</span>
          <span class="font-semibold tabular-nums">${formatYen(data.price_per_gram)}</span>
          <span class="inline-flex items-center gap-0.5 text-xs font-semibold tabular-nums ${trend.text}"><i class="bi ${deltaIcon}"></i>${formatDelta(delta)}</span>
        </span>
      `;
    })
    .join("");
  // マーキー表示のため2セット連結し、CSSアニメーション(animate-marquee)で-50%スクロールしてループさせる。
  track.innerHTML = itemsHtml + itemsHtml;
}

// summaryCards/forecastCardsという別カードには分けず、マーケットビュートグルの状態に応じて
// 各金属のチャートウィジェット(価格行)を書き換える一つの関数に統合している(情報の重複を避けるため)。
function renderForecastReasonBox(noteEl, metalKey, item) {
  if (!noteEl) {
    return;
  }

  const drivers = Array.isArray(item?.drivers)
    ? item.drivers.map((driver) => String(driver || "").trim()).filter(Boolean)
    : [];
  // 保存済みの旧予測には drivers がない場合があるため、AI所見があれば理由として補う。
  const llmRationale = String(latestForecastPayload?.signals?.llm?.rationales?.[metalKey] || "").trim();
  if (llmRationale && !drivers.some((driver) => driver.includes(llmRationale))) {
    drivers.push(`AI判定所見: ${llmRationale}`);
  }
  // SARIMAXの係数や合成シグナル値など専門的な箇条書きは分かりにくいというフィードバックを
  // 受け、Groqが生成した平易な要約文(item.summary)があればそちらを主表示にする。
  // 要約が無い(生成失敗/無効化/旧キャッシュ)場合は従来通り箇条書きをそのまま見せる。
  const summary = String(item?.summary || "").trim();
  const breakdown = Array.isArray(item?.driver_breakdown) ? item.driver_breakdown : [];

  noteEl.replaceChildren();
  noteEl.hidden = drivers.length === 0 && breakdown.length === 0 && !summary;
  if (noteEl.hidden) {
    return;
  }

  const title = document.createElement("div");
  title.className = "mb-1 flex items-center gap-1.5 text-xs font-semibold";
  const icon = document.createElement("i");
  icon.className = "bi bi-lightbulb text-primary";
  icon.setAttribute("aria-hidden", "true");
  const titleText = document.createElement("span");
  titleText.textContent = "予測の根拠";
  title.append(icon, titleText);
  noteEl.append(title);

  // 構造化された内訳(driver_breakdown)があれば役割ごとに描き分ける。
  // role: primary=実際に予測値を決めた要因 / signal=寄与した入力シグナル /
  //       reference=参考値(今回の計算には直接効いていない)
  // 以前は全部を同じ箇条書きで並べていたため、「項目はほぼプラスなのに予測はマイナス」
  // という状態が理解不能に見えていた。
  const ROLE_LABEL = { primary: "決定要因", signal: "寄与シグナル", reference: "参考値" };
  // 役割ごとの見た目（class は完全な名前で書く）。参考値は「今回の計算に効いていない」ことが一目で分かるよう控えめにする。
  const ROLE_STYLE = {
    primary: { badge: "badge badge-sm badge-primary shrink-0", label: "font-bold", value: "font-bold" },
    signal: { badge: "badge badge-sm badge-outline badge-primary shrink-0", label: "font-semibold", value: "font-bold" },
    reference: {
      badge: "badge badge-sm shrink-0 text-base-content/70",
      label: "font-semibold opacity-65",
      value: "font-semibold opacity-65",
    },
  };

  const buildBreakdownList = () => {
    const list = document.createElement("ul");
    list.className = "mt-1 divide-y divide-base-300";
    breakdown.slice(0, 9).forEach((row) => {
      const role = ROLE_LABEL[row.role] ? row.role : "reference";
      const style = ROLE_STYLE[role];
      const listItem = document.createElement("li");
      listItem.className = "flex flex-wrap items-baseline gap-x-2 gap-y-1 py-1.5";

      const badge = document.createElement("span");
      badge.className = style.badge;
      badge.textContent = ROLE_LABEL[role];

      const label = document.createElement("span");
      label.className = `text-base-content ${style.label}`;
      label.textContent = row.label ?? "";

      listItem.append(badge, label);

      const value = row.value_pct_per_day;
      if (typeof value === "number" && Number.isFinite(value)) {
        const valueEl = document.createElement("span");
        valueEl.className = `tabular-nums ${style.value} ${TREND_STYLES[trendOf(value)].text}`;
        valueEl.textContent = `${value > 0 ? "+" : ""}${value.toFixed(3)}%/日`;
        listItem.append(valueEl);
      }

      if (row.detail) {
        const detail = document.createElement("span");
        detail.className = "basis-full text-xs text-base-content/60";
        detail.textContent = row.detail;
        listItem.append(detail);
      }
      list.append(listItem);
    });
    return list;
  };

  const buildPlainList = () => {
    const list = document.createElement("ul");
    list.className = "mt-1 list-disc space-y-0.5 ps-5";
    // 旧キャッシュ(構造化内訳が無い)向けのフォールバック表示。
    drivers.slice(0, 9).forEach((driver) => {
      const listItem = document.createElement("li");
      listItem.textContent = driver;
      list.append(listItem);
    });
    return list;
  };

  const buildList = () => (breakdown.length > 0 ? buildBreakdownList() : buildPlainList());

  if (summary) {
    const summaryEl = document.createElement("p");
    summaryEl.className = "text-base-content/70";
    summaryEl.textContent = summary;
    noteEl.append(summaryEl);

    if (drivers.length > 0 || breakdown.length > 0) {
      // 開閉はブラウザの <details>。印（▸）は向きが変わるアイコンにする（開いている間は下を向く）。
      const details = document.createElement("details");
      details.className = "group/details mt-1";
      const detailsLabel = document.createElement("summary");
      detailsLabel.className =
        "inline-flex min-h-10 cursor-pointer list-none items-center gap-1 rounded-field py-1 pe-2 text-xs font-semibold text-primary focus-visible:outline-2 focus-visible:outline-primary sm:min-h-0 [&::-webkit-details-marker]:hidden";
      const detailsIcon = document.createElement("i");
      detailsIcon.className =
        "bi bi-chevron-right transition-transform group-open/details:rotate-90 motion-reduce:transition-none";
      detailsIcon.setAttribute("aria-hidden", "true");
      detailsLabel.append(detailsIcon, document.createTextNode("詳細を見る"));
      details.append(detailsLabel, buildList());
      noteEl.append(details);
    }
  } else {
    noteEl.append(buildList());
  }
}

function updateMarketWidgets() {
  const latest = latestHistoryPayload?.latest || {};
  const forecast = latestForecastPayload?.forecast || {};
  const isForecast = currentMarketView === "forecast";

  Object.keys(METALS).forEach((key) => {
    const priceEl = document.getElementById(`${key}WidgetPrice`);
    const deltaEl = document.getElementById(`${key}WidgetDelta`);
    const metaEl = document.getElementById(`${key}WidgetMeta`);
    const noteEl = document.getElementById(`${key}WidgetForecastNote`);
    if (!priceEl || !deltaEl || !metaEl) {
      return;
    }

    if (isForecast) {
      const item = forecast[key];
      if (!item) {
        priceEl.className = WIDGET_PRICE_CLASS;
        priceEl.textContent = "-";
        deltaEl.textContent = "-";
        deltaEl.className = TREND_STYLES.flat.pill;
        metaEl.textContent = "予測データがありません";
        if (noteEl) {
          noteEl.hidden = true;
          noteEl.replaceChildren();
        }
        return;
      }
      // 点予測は実測でランダムウォークに負けていたため、レンジを主表示にして
      // 中心値は参考として小さく添える(1週間先の向きは断定できないという事実を素直に出す)。
      const changePct = Number(item.projected_change_pct_7d || 0);
      const confidencePct = Number(item.confidence || 0) * 100;
      const lower = item.projected_lower_per_gram;
      const upper = item.projected_upper_per_gram;
      const lowerPct = item.projected_lower_change_pct;
      const upperPct = item.projected_upper_change_pct;
      const hasRange = Number.isFinite(lower) && Number.isFinite(upper);
      const intervalPct = Math.round(Number(item.interval_prob || 0.8) * 100);

      if (hasRange) {
        priceEl.className = WIDGET_PRICE_RANGE_CLASS;
        priceEl.textContent = `${formatYenPlain(lower)} 〜 ${formatYenPlain(upper)} 円/g`;
        // レンジが0をまたぐなら向きを断定しない。
        const straddles = Number(lowerPct) < 0 && Number(upperPct) > 0;
        const rangeTrend = straddles ? "flat" : Number(lowerPct) > 0 ? "up" : "down";
        const rangeIcon = straddles
          ? "bi-arrows-expand-vertical"
          : Number(lowerPct) > 0 ? "bi-arrow-up-short" : "bi-arrow-down-short";
        deltaEl.className = TREND_STYLES[rangeTrend].pill;
        deltaEl.innerHTML =
          `<i class="bi ${rangeIcon}"></i>${intervalPct}%の確率で ` +
          `${formatPercent(Number(lowerPct), 1)} 〜 ${formatPercent(Number(upperPct), 1)}`;
      } else {
        // 区間を持たない旧キャッシュ向けのフォールバック。
        priceEl.className = WIDGET_PRICE_CLASS;
        const deltaIcon = changePct > 0 ? "bi-arrow-up-short" : changePct < 0 ? "bi-arrow-down-short" : "bi-dash";
        priceEl.textContent = formatYen(item.projected_price_per_gram);
        deltaEl.className = TREND_STYLES[trendOf(changePct)].pill;
        deltaEl.innerHTML = `<i class="bi ${deltaIcon}"></i>予測変化: ${formatPercent(changePct, 3)}`;
      }

      const confidenceText = `信頼度: ${new Intl.NumberFormat("ja-JP", { maximumFractionDigits: 1 }).format(confidencePct)}%`;
      metaEl.textContent = hasRange
        ? `中心 ${formatYen(item.projected_price_per_gram)} / ${confidenceText}`
        : confidenceText;
      renderForecastReasonBox(noteEl, key, item);
    } else {
      const data = latest[key] || {};
      const delta = data.delta_from_previous;
      const deltaIcon = delta > 0 ? "bi-arrow-up-short" : delta < 0 ? "bi-arrow-down-short" : "bi-dash";

      // 予測のレンジ表示で付けた小さい字を戻す。ここで戻していなかったので、
      // 一度でも「1週間予測」を見たあとは、最新価格へ戻しても価格が
      // 小さい字のまま表示され続けていた。
      priceEl.className = WIDGET_PRICE_CLASS;
      priceEl.textContent = formatYen(data.price_per_gram);
      deltaEl.className = TREND_STYLES[trendOf(delta)].pill;
      deltaEl.innerHTML = `<i class="bi ${deltaIcon}"></i>前日差: ${formatDelta(delta)}`;
      metaEl.textContent = `基準日: ${data.date || "-"}`;
      if (noteEl) {
        noteEl.hidden = true;
        noteEl.replaceChildren();
      }
    }
  });
}

/** 読み込み・更新の失敗を画面の中に出す。
 *
 *  以前はここだけ alert() を使っていた。同じ画面の中で、予測の取得失敗は
 *  カード内に、純度計算の失敗は計算欄に出しているのに、ダッシュボードの
 *  失敗だけが操作を止めるダイアログになっていた。 */
function showAppAlert(message) {
  const box = document.getElementById("appAlert");
  const text = document.getElementById("appAlertText");
  if (!box || !text) return;
  text.textContent = message;
  box.hidden = false;
}

function hideAppAlert() {
  const box = document.getElementById("appAlert");
  if (box) box.hidden = true;
}

document.getElementById("appAlertClose")?.addEventListener("click", hideAppAlert);

function setForecastError(message) {
  const meta = document.getElementById("forecastMeta");
  if (meta) {
    meta.textContent = message;
  }
  const source = document.getElementById("forecastSource");
  if (source) {
    source.textContent = "予想ソース: 取得に失敗しました";
  }
}

function updateForecastSourceFooter(payload) {
  const source = document.getElementById("forecastSource");
  if (!source) {
    return;
  }
  const usdSource = payload?.signals?.usd_jpy?.source || "Frankfurter (ECB)";
  const newsSource = payload?.signals?.news?.source || "Google News RSS";
  const llm = payload?.signals?.llm || {};
  const llmLabel = llm?.available
    ? `・AI判定(${llm.model || "openai/gpt-oss-120b"})`
    : "";
  const asOfDate = payload?.as_of_date || "-";
  source.textContent = `予想ソース: USD/JPY(${usdSource})・ニュース(${newsSource})${llmLabel} / 基準日: ${asOfDate}`;
}

function updateForecastMeta(payload) {
  const meta = document.getElementById("forecastMeta");
  if (!meta) {
    return;
  }
  const usdJpy = payload?.signals?.usd_jpy || {};
  const horizonDays = Number(payload?.horizon_days || 7);
  const generatedAt = formatJstDateTime(payload?.generated_at);
  const fxAvailable = !!usdJpy.available;
  const fxValue = Number(usdJpy.weekly_change_pct || 0);
  const fxChip = TREND_STYLES[fxAvailable ? trendOf(fxValue) : "flat"].chip;
  const fxText = fxAvailable ? formatPercent(fxValue, 2) : "取得失敗";
  const plainChip = TREND_STYLES.flat.chip;

  meta.innerHTML = [
    `<span class="${plainChip}"><i class="bi bi-clock-history" aria-hidden="true"></i>生成 ${escapeHtml(generatedAt)} (JST)</span>`,
    `<span class="${plainChip}"><i class="bi bi-calendar-range" aria-hidden="true"></i>予測期間 ${horizonDays}日</span>`,
    `<span class="${fxChip}"><i class="bi bi-currency-exchange" aria-hidden="true"></i>USD/JPY週次 ${escapeHtml(fxText)}</span>`,
  ].join("");
  updateForecastSourceFooter(payload);
}

async function loadWeeklyForecast() {
  const response = await fetch(appUrl("api/prices/forecast-weekly?days=7"));
  if (!response.ok) {
    let message = "1週間予測データの取得に失敗しました。";
    try {
      const payload = await response.json();
      if (payload?.detail) {
        message = String(payload.detail);
      }
    } catch (_) {}
    throw new Error(message);
  }
  return await readJson(response, "1週間予測データの取得に失敗しました。");
}

async function refreshForecastSnapshot({ forceApply = false } = {}) {
  if (forecastRefreshInFlight || !latestHistoryPayload) {
    return;
  }
  forecastRefreshInFlight = true;
  try {
    const forecastPayload = await loadWeeklyForecast();
    const generatedAt = String(forecastPayload?.generated_at || "");
    const hasChanged = forceApply || !latestForecastPayload || generatedAt !== lastForecastGeneratedAt;
    latestForecastPayload = forecastPayload;
    lastForecastGeneratedAt = generatedAt;
    if (hasChanged) {
      updateForecastMeta(forecastPayload);
      renderDashboardFromPayload(latestHistoryPayload, forecastPayload);
    }
  } catch (error) {
    console.error(error);
  } finally {
    forecastRefreshInFlight = false;
  }
}

function startForecastAutoRefresh() {
  if (forecastRefreshTimerId !== null) {
    window.clearInterval(forecastRefreshTimerId);
  }
  forecastRefreshTimerId = window.setInterval(() => {
    if (document.visibilityState !== "visible") {
      return;
    }
    refreshForecastSnapshot().catch((error) => {
      console.error(error);
    });
  }, FORECAST_AUTO_REFRESH_INTERVAL_MS);
}

function fillMetalSelector() {
  const selector = document.getElementById("calcMetal");
  selector.innerHTML = "";
  Object.entries(purityOptions).forEach(([key, item]) => {
    const option = document.createElement("option");
    option.value = key;
    option.textContent = `${item.display_name} (${key})`;
    selector.appendChild(option);
  });
}

function renderPurityResult(payload) {
  const rows = Object.entries(payload.by_purity || {})
    .map(
      ([grade, value]) =>
        `<tr class="hover:bg-base-200"><td>${escapeHtml(grade)}</td><td class="text-end tabular-nums">${formatYenInt(value)}</td></tr>`
    )
    .join("");
  document.getElementById("calcResult").innerHTML = `
    <div class="overflow-x-auto rounded-box border border-base-300">
      <table class="table table-zebra">
        <thead>
          <tr><th>純度</th><th class="text-end">価格</th></tr>
        </thead>
        <tbody>
          <tr class="hover:bg-base-200"><td class="font-semibold">純金属換算</td><td class="text-end font-semibold tabular-nums">${formatYenInt(payload.pure_value)}</td></tr>
          ${rows}
        </tbody>
      </table>
    </div>
  `;
}

async function loadPurityOptions() {
  const response = await fetch(appUrl("api/purity/options"));
  if (!response.ok) {
    throw new Error("純度情報の取得に失敗しました。");
  }
  const payload = await readJson(response, "純度情報の取得に失敗しました。");
  purityOptions = payload.metals || {};
  fillMetalSelector();
}

// APIの `detail` はサーバーの実装次第で「文字列」または「バリデーションエラーのオブジェクト配列」
// (FastAPI/Pydanticが自動生成する形式) のどちらかになり得る。無条件に String() 化すると
// 配列の場合に "[object Object]" のような表示になってしまうため、形に応じて安全に取り出す。
function extractErrorMessage(detail) {
  if (!detail) return "";
  if (typeof detail === "string") return detail;
  if (Array.isArray(detail)) {
    const first = detail[0];
    if (first && typeof first === "object" && typeof first.msg === "string") {
      return first.msg;
    }
    return "";
  }
  if (typeof detail === "object" && typeof detail.msg === "string") {
    return detail.msg;
  }
  return "";
}

async function calculatePurityPrice() {
  const metal = document.getElementById("calcMetal").value;
  const grams = Number(document.getElementById("calcGrams").value);
  const meta = document.getElementById("calcMeta");
  const result = document.getElementById("calcResult");
  if (!metal || Number.isNaN(grams) || grams <= 0) {
    meta.textContent = "グラムは 0 より大きい値を入力してください。";
    return;
  }

  setCalcLoadingState();
  const query = new URLSearchParams({ metal, grams: String(grams) });
  const response = await fetch(`${appUrl("api/prices/calculate")}?${query.toString()}`);
  if (!response.ok) {
    let message = "純度計算に失敗しました。";
    try {
      const errorPayload = await response.json();
      message = extractErrorMessage(errorPayload.detail) || message;
    } catch (_) {}
    throw new Error(message);
  }

  const payload = await readJson(response, "純度計算に失敗しました。");
  result?.setAttribute("aria-busy", "false");
  meta.textContent = `基準価格日: ${payload.snapshot_date} / 単価: ${formatYen(payload.price_per_gram)} / グラム: ${payload.grams}g`;
  renderPurityResult(payload);
}

function computeMovingAverage(values, windowSize) {
  const result = new Array(values.length).fill(null);
  for (let i = windowSize - 1; i < values.length; i++) {
    let sum = 0;
    let hasGap = false;
    for (let j = i - windowSize + 1; j <= i; j++) {
      const value = values[j];
      if (value === null || value === undefined) {
        hasGap = true;
        break;
      }
      sum += value;
    }
    result[i] = hasGap ? null : sum / windowSize;
  }
  return result;
}

function updateChartStats(metalKey, prices) {
  const values = prices.filter((value) => value !== null && value !== undefined);
  const highEl = document.getElementById(`${metalKey}ChartHigh`);
  const lowEl = document.getElementById(`${metalKey}ChartLow`);
  const avgEl = document.getElementById(`${metalKey}ChartAvg`);
  if (!values.length) {
    if (highEl) highEl.textContent = "-";
    if (lowEl) lowEl.textContent = "-";
    if (avgEl) avgEl.textContent = "-";
    return;
  }
  const high = Math.max(...values);
  const low = Math.min(...values);
  const avg = values.reduce((sum, value) => sum + value, 0) / values.length;
  if (highEl) highEl.textContent = formatYen(high);
  if (lowEl) lowEl.textContent = formatYen(low);
  if (avgEl) avgEl.textContent = formatYen(avg);
}

// Lightweight Chartsの各シリーズは [{time, value}, ...] の疎データ配列を受け取る形式のため、
// Chart.js時代の「日付ごとに値かnullが並ぶ配列」からnullを除いて変換する。
function toSeriesData(dailyAxis, values) {
  const points = [];
  dailyAxis.forEach((date, index) => {
    const value = values[index];
    if (value === null || value === undefined) {
      return;
    }
    points.push({ time: date, value });
  });
  return points;
}

function toDeltaSeriesData(dailyAxis, deltas) {
  const points = [];
  dailyAxis.forEach((date, index) => {
    const value = deltas[index];
    if (value === null || value === undefined) {
      return;
    }
    points.push({ time: date, value });
  });
  return colorDeltaPoints(points, currentChartPalette());
}

// Lightweight ChartsのTime型は "YYYY-MM-DD" 文字列で渡すと内部でBusinessDayオブジェクトに
// 変換されて返ってくることがあるため、両方の形をISO文字列へ正規化する。
function lightweightTimeToIsoDate(time) {
  if (typeof time === "string") {
    return time;
  }
  if (time && typeof time === "object" && "year" in time) {
    const month = String(time.month).padStart(2, "0");
    const day = String(time.day).padStart(2, "0");
    return `${time.year}-${month}-${day}`;
  }
  return null;
}

function initializeChartTooltip(metalKey, chart, priceSeries, deltaSeries) {
  const tooltipEl = document.getElementById(`${metalKey}ChartTooltip`);
  const container = document.getElementById(METALS[metalKey].containerId);
  if (!tooltipEl || !container) {
    return;
  }

  chart.subscribeCrosshairMove((param) => {
    const priceData = param.point && param.time ? param.seriesData.get(priceSeries) : null;
    if (!param.point || !param.time || !priceData || param.point.x < 0 || param.point.y < 0) {
      tooltipEl.hidden = true;
      return;
    }

    const isoDate = lightweightTimeToIsoDate(param.time);
    let html = `<div class="mb-0.5 text-base-content/60">${escapeHtml(isoDate || "")}</div>` +
      `<div class="text-sm font-bold tabular-nums">${escapeHtml(formatYen(priceData.value))}</div>`;

    if (deltaSeries.options().visible) {
      const deltaData = param.seriesData.get(deltaSeries);
      if (deltaData) {
        const deltaClass = deltaData.value >= 0 ? "text-success" : "text-error";
        html += `<div class="mt-0.5 font-semibold tabular-nums ${deltaClass}">前日差: ${escapeHtml(formatDelta(deltaData.value))}</div>`;
      }
    }

    tooltipEl.innerHTML = html;
    tooltipEl.hidden = false;

    // 位置はカーソルで決まる（実行時にしか決まらない値なので、ここで style に入れる）。
    const containerWidth = container.clientWidth;
    const tooltipWidth = tooltipEl.offsetWidth;
    let left = param.point.x + 14;
    if (left + tooltipWidth > containerWidth) {
      left = param.point.x - tooltipWidth - 14;
    }
    tooltipEl.style.setProperty("left", `${Math.max(0, left)}px`);
    tooltipEl.style.setProperty("top", `${Math.max(0, param.point.y - 10)}px`);
  });

  container.addEventListener("mouseleave", () => {
    tooltipEl.hidden = true;
  });
}

// 「1週間予測」表示時、実績データと予測データが同じ線でつながって見えるため、予測値を
// 本日の実績と誤認しやすいというフィードバックを受けて追加した境界線プリミティブ。
// Lightweight Charts v5のプラグインAPI(attachPrimitive)で価格系列に重ね描画する。
// 色はテーマの error（線と札）と error-content（札の字）。描くたびに currentChartPalette() から読むので、
// 配色を切り替えると次に描くときから新しい色になる。
function createForecastBoundaryPrimitive() {
  let chartRef = null;
  let requestUpdateFn = null;
  const state = { forecastStartTime: null, anchorTime: null, visible: false, x: null };

  const paneView = {
    zOrder() {
      return "top";
    },
    update() {
      if (!chartRef || !state.visible || state.forecastStartTime === null) {
        state.x = null;
        return;
      }

      const forecastX = chartRef.timeScale().timeToCoordinate(state.forecastStartTime);
      const anchorX =
        state.anchorTime !== null ? chartRef.timeScale().timeToCoordinate(state.anchorTime) : null;
      // 実績最終日と予測初日のちょうど中間に置くことで、どちらの点にも重ならない
      // 「区切り線」として見える。実績側の座標が取れない場合は予測初日に合わせる。
      state.x =
        forecastX !== null && forecastX !== undefined && anchorX !== null && anchorX !== undefined
          ? (forecastX + anchorX) / 2
          : forecastX;
    },
    renderer() {
      const { x, visible } = state;
      return {
        draw(target) {
          if (!visible || x === null || x === undefined) {
            return;
          }
          target.useMediaCoordinateSpace(({ context, mediaSize }) => {
            const palette = currentChartPalette();
            context.save();
            context.strokeStyle = palette.boundary;
            context.lineWidth = 1.5;
            context.setLineDash([4, 3]);
            context.beginPath();
            context.moveTo(x + 0.5, 0);
            context.lineTo(x + 0.5, mediaSize.height);
            context.stroke();

            context.setLineDash([]);
            const label = "予測開始";
            context.font = `600 11px ${palette.fontFamily}`;
            const textWidth = context.measureText(label).width;
            const paddingX = 6;
            const boxWidth = textWidth + paddingX * 2;
            const boxHeight = 18;
            const boxX = Math.max(2, Math.min(x - boxWidth / 2, mediaSize.width - boxWidth - 2));
            context.fillStyle = palette.boundary;
            context.beginPath();
            if (typeof context.roundRect === "function") {
              context.roundRect(boxX, 2, boxWidth, boxHeight, 4);
            } else {
              context.rect(boxX, 2, boxWidth, boxHeight);
            }
            context.fill();
            context.fillStyle = palette.boundaryText;
            context.textBaseline = "middle";
            context.fillText(label, boxX + paddingX, 2 + boxHeight / 2 + 1);
            context.restore();
          });
        },
      };
    },
  };

  return {
    attached({ chart, requestUpdate }) {
      chartRef = chart;
      requestUpdateFn = requestUpdate;
      paneView.update();
    },
    detached() {
      chartRef = null;
      requestUpdateFn = null;
    },
    updateAllViews() {
      paneView.update();
    },
    paneViews() {
      return [paneView];
    },
    // forecastStartTime: 予測初日のISO日付。anchorTime: 最終実績日のISO日付。
    // visible: この瞬間に線を描画するか。
    setBoundary(forecastStartTime, visible, anchorTime = null) {
      state.forecastStartTime = forecastStartTime || null;
      state.anchorTime = anchorTime || null;
      state.visible = Boolean(visible && state.forecastStartTime);
      paneView.update();
      if (requestUpdateFn) {
        requestUpdateFn();
      }
    },
  };
}

// 予測レンジ(予測区間)をチャート上に帯として塗るプリミティブ。
// 点予測はランダムウォークに負けることが実測で分かったため、UI上も「幅」を主役にする。
// 境界線プリミティブと同じ Lightweight Charts v5 のプラグイン方式。価格→座標の変換に
// series.priceToCoordinate() を使うため、価格系列に attach して用いる。
// 色はテーマの primary を透かしたもの（境界線と同じく、描くたびに currentChartPalette() から読む）。
function createForecastBandPrimitive() {
  let chartRef = null;
  let seriesRef = null;
  let requestUpdateFn = null;
  const state = { points: [], visible: false, coords: [] };

  const paneView = {
    zOrder() {
      return "bottom";
    },
    update() {
      if (!chartRef || !seriesRef || !state.visible || state.points.length === 0) {
        state.coords = [];
        return;
      }
      const timeScale = chartRef.timeScale();
      const coords = [];
      state.points.forEach((point) => {
        const x = timeScale.timeToCoordinate(point.time);
        const lower = seriesRef.priceToCoordinate(point.lower);
        const upper = seriesRef.priceToCoordinate(point.upper);
        if (x !== null && lower !== null && upper !== null) {
          coords.push({ x, lower, upper });
        }
      });
      state.coords = coords;
    },
    renderer() {
      const coords = state.coords;
      const visible = state.visible;
      return {
        draw(target) {
          if (!visible || coords.length < 2) {
            return;
          }
          target.useMediaCoordinateSpace(({ context }) => {
            const palette = currentChartPalette();
            context.save();
            context.beginPath();
            context.moveTo(coords[0].x, coords[0].upper);
            for (let i = 1; i < coords.length; i++) {
              context.lineTo(coords[i].x, coords[i].upper);
            }
            for (let i = coords.length - 1; i >= 0; i--) {
              context.lineTo(coords[i].x, coords[i].lower);
            }
            context.closePath();
            context.fillStyle = palette.bandFill;
            context.fill();

            context.strokeStyle = palette.bandEdge;
            context.lineWidth = 1;
            context.setLineDash([3, 3]);
            for (const edge of ["upper", "lower"]) {
              context.beginPath();
              context.moveTo(coords[0].x, coords[0][edge]);
              for (let i = 1; i < coords.length; i++) {
                context.lineTo(coords[i].x, coords[i][edge]);
              }
              context.stroke();
            }
            context.restore();
          });
        },
      };
    },
  };

  return {
    attached({ chart, series, requestUpdate }) {
      chartRef = chart;
      seriesRef = series;
      requestUpdateFn = requestUpdate;
      paneView.update();
    },
    detached() {
      chartRef = null;
      seriesRef = null;
      requestUpdateFn = null;
    },
    updateAllViews() {
      paneView.update();
    },
    paneViews() {
      return [paneView];
    },
    // points: [{ time, lower, upper }, ...] / visible: この瞬間に帯を描くか
    setBand(points, visible) {
      state.points = Array.isArray(points) ? points : [];
      state.visible = Boolean(visible && state.points.length >= 2);
      paneView.update();
      if (requestUpdateFn) {
        requestUpdateFn();
      }
    },
  };
}

function buildForecastBandPoints(forecastItem, anchorDate, anchorPrice) {
  const daily = Array.isArray(forecastItem?.daily) ? forecastItem.daily : [];
  const points = [];
  // 実績最終日を起点に含めると帯が価格線から連続して見える。
  if (anchorDate && Number.isFinite(anchorPrice)) {
    points.push({ time: anchorDate, lower: anchorPrice, upper: anchorPrice });
  }
  daily.forEach((item) => {
    const lower = item?.lower_price_per_gram;
    const upper = item?.upper_price_per_gram;
    if (item?.date && Number.isFinite(lower) && Number.isFinite(upper)) {
      points.push({ time: item.date, lower, upper });
    }
  });
  return points.length >= 2 ? points : [];
}

function renderMetalChart(metalKey, history, dailyAxis, forecastItem = null, historyEndDate = null) {
  const meta = METALS[metalKey];
  if (!meta || !window.LightweightCharts) {
    return;
  }

  const dailyMap = new Map(history.map((item) => [item.date, item]));
  const prices = dailyAxis.map((date) => dailyMap.get(date)?.price_per_gram ?? null);
  const deltas = dailyAxis.map((date) => dailyMap.get(date)?.delta_from_previous ?? null);
  const movingAverage = computeMovingAverage(prices, 7);
  updateChartStats(metalKey, prices);

  const forecastMap = new Map(
    Array.isArray(forecastItem?.daily)
      ? forecastItem.daily.map((item) => [item.date, item.price_per_gram])
      : []
  );
  const forecastPrices = dailyAxis.map(() => null);
  const latestActual = [...history]
    .reverse()
    .find((item) => item?.date && item.price_per_gram !== null && item.price_per_gram !== undefined);
  const anchorDate =
    historyEndDate && dailyMap.get(historyEndDate)?.price_per_gram !== null &&
    dailyMap.get(historyEndDate)?.price_per_gram !== undefined
      ? historyEndDate
      : latestActual?.date || null;
  const anchorIndex = anchorDate ? dailyAxis.indexOf(anchorDate) : -1;
  if (anchorIndex >= 0 && prices[anchorIndex] !== null && prices[anchorIndex] !== undefined && forecastMap.size > 0) {
    forecastPrices[anchorIndex] = prices[anchorIndex];
  }
  dailyAxis.forEach((date, index) => {
    const value = forecastMap.get(date);
    if (value !== undefined) {
      forecastPrices[index] = value;
    }
  });
  const forecastStartDate = Array.isArray(forecastItem?.daily)
    ? forecastItem.daily.find(
        (item) =>
          item?.date &&
          item.price_per_gram !== null &&
          item.price_per_gram !== undefined &&
          (!anchorDate || compareIsoDate(item.date, anchorDate) > 0)
      )?.date || null
    : null;

  const container = document.getElementById(meta.containerId);
  if (!container) {
    return;
  }

  const anchorPrice = anchorIndex >= 0 ? prices[anchorIndex] : null;
  const bandPoints = buildForecastBandPoints(forecastItem, anchorDate, anchorPrice);

  const priceData = toSeriesData(dailyAxis, prices);
  const deltaData = toDeltaSeriesData(dailyAxis, deltas);
  const forecastData = toSeriesData(dailyAxis, forecastPrices);
  const maData = toSeriesData(dailyAxis, movingAverage);

  const existing = charts[metalKey];
  if (existing) {
    existing.priceSeries.setData(priceData);
    existing.deltaSeries.setData(deltaData);
    existing.deltaData = deltaData;
    existing.forecastSeries.setData(forecastData);
    existing.forecastSeries.applyOptions({ visible: currentMarketView === "forecast" });
    existing.maSeries.setData(maData);
    existing.chart.timeScale().fitContent();
    existing.forecastStartDate = forecastStartDate;
    existing.forecastAnchorDate = anchorDate;
    existing.forecastBoundary?.setBoundary(
      forecastStartDate,
      currentMarketView === "forecast",
      anchorDate
    );
    existing.forecastBandPoints = bandPoints;
    existing.forecastBand?.setBand(bandPoints, currentMarketView === "forecast");
    return;
  }

  const themeColors = currentChartPalette();
  const metalColors = themeColors.metals[metalKey];
  const LC = window.LightweightCharts;
  const chart = LC.createChart(container, {
    // autoSize: コンテナのResizeObserverをライブラリ側が内蔵しており、サイドバー開閉や
    // ウィンドウ幅変更に自動追従してくれる(固定幅+横スクロールだった従来方式が丸ごと不要になる)。
    autoSize: true,
    layout: {
      textColor: themeColors.text,
      background: { type: "solid", color: themeColors.background },
      // 字は画面と同じ書体（テーマの font-sans。端末の書体）。
      fontFamily: themeColors.fontFamily,
      attributionLogo: false,
    },
    grid: {
      vertLines: { color: themeColors.grid },
      horzLines: { color: themeColors.grid },
    },
    crosshair: {
      mode: LC.CrosshairMode.Normal,
      vertLine: { color: themeColors.crosshair, labelBackgroundColor: metalColors.line },
      horzLine: { color: themeColors.crosshair, labelBackgroundColor: metalColors.line },
    },
    rightPriceScale: { borderVisible: false },
    timeScale: {
      borderVisible: false,
      tickMarkFormatter: (time) => formatDailyLabel(lightweightTimeToIsoDate(time) || ""),
    },
    localization: {
      priceFormatter: (value) => new Intl.NumberFormat("ja-JP").format(value),
    },
  });

  const priceSeries = chart.addSeries(LC.AreaSeries, {
    lineType: LC.LineType.WithSteps,
    lineColor: metalColors.line,
    topColor: metalColors.fill,
    bottomColor: "rgba(0, 0, 0, 0)",
    lineWidth: 2,
    priceScaleId: "right",
    priceLineVisible: false,
    crosshairMarkerRadius: 3,
  });

  // 前日差は価格と桁が違うため専用スケールに分離している(スケール自体は常に非表示にし、
  // 軸ラベルは出さずツールチップでのみ値を見せる)。Δ・MA7とも初期状態から情報量を
  // 最大化する方針でデフォルト表示にしている(Δボタン/MA7ボタンでいつでも非表示にできる)。
  const deltaSeries = chart.addSeries(LC.HistogramSeries, {
    priceScaleId: "delta",
    priceLineVisible: false,
    lastValueVisible: false,
    visible: true,
  });
  chart.priceScale("delta").applyOptions({
    scaleMargins: { top: 0.75, bottom: 0 },
    visible: false,
  });

  const forecastSeries = chart.addSeries(LC.LineSeries, {
    color: metalColors.line,
    lineStyle: LC.LineStyle.Dashed,
    lineWidth: 2,
    priceScaleId: "right",
    priceLineVisible: false,
    lastValueVisible: false,
    visible: currentMarketView === "forecast",
  });

  const maSeries = chart.addSeries(LC.LineSeries, {
    color: themeColors.movingAverage,
    lineStyle: LC.LineStyle.Dashed,
    lineWidth: 1,
    priceScaleId: "right",
    priceLineVisible: false,
    lastValueVisible: false,
    visible: true,
  });

  priceSeries.setData(priceData);
  deltaSeries.setData(deltaData);
  forecastSeries.setData(forecastData);
  maSeries.setData(maData);
  chart.timeScale().fitContent();

  // v5以降ではプリミティブを系列へ安全に重ねられる。古いライブラリが読み込まれた場合は
  // 境界線なしで通常のチャート表示を続け、画面全体の初期化を失敗させない。
  const supportsPrimitives = typeof priceSeries.attachPrimitive === "function";
  const forecastBoundary = createForecastBoundaryPrimitive();
  const forecastBand = createForecastBandPrimitive();
  if (supportsPrimitives) {
    // 帯を先にattachして価格線より下に来るようにする(zOrderもbottom指定)。
    priceSeries.attachPrimitive(forecastBand);
    priceSeries.attachPrimitive(forecastBoundary);
    forecastBand.setBand(bandPoints, currentMarketView === "forecast");
    forecastBoundary.setBoundary(forecastStartDate, currentMarketView === "forecast", anchorDate);
  }

  charts[metalKey] = {
    chart,
    priceSeries,
    deltaSeries,
    forecastSeries,
    maSeries,
    deltaData,
    forecastBoundary: supportsPrimitives ? forecastBoundary : null,
    forecastBand: supportsPrimitives ? forecastBand : null,
    forecastStartDate,
    forecastAnchorDate: anchorDate,
    forecastBandPoints: bandPoints,
  };
  initializeChartTooltip(metalKey, chart, priceSeries, deltaSeries);
}

async function loadDashboard() {
  setDashboardLoadingState();
  // 前回の失敗表示を消す。読み直しに成功したのに赤い帯が残っていると、
  // いまも壊れているように見える。
  hideAppAlert();
  try {
    await ensureChartLibrary();
    const historyQuery = buildRangeQuery(currentRangeState);
    const response = await fetch(`${appUrl("api/prices/history")}?${historyQuery}`);
    if (!response.ok) {
      throw new Error("データ取得に失敗しました。");
    }

    const payload = await readJson(response, "データ取得に失敗しました。");
    latestHistoryPayload = payload;
    renderDashboardFromPayload(payload, null);
    setChartLoadingState(false);

    try {
      const forecastPayload = await loadWeeklyForecast();
      latestForecastPayload = forecastPayload;
      lastForecastGeneratedAt = String(forecastPayload?.generated_at || "");
      updateForecastMeta(forecastPayload);
      renderDashboardFromPayload(payload, forecastPayload);
    } catch (error) {
      console.error(error);
      latestForecastPayload = null;
      lastForecastGeneratedAt = null;
      setForecastError(error.message || "1週間予測の取得に失敗しました。");
    }
  } finally {
    setChartLoadingState(false);
  }
}

function renderDashboardFromPayload(payload, forecastPayload = latestForecastPayload) {
  if (!payload) {
    return;
  }
  let axisEnd = payload.range_end;
  if (forecastPayload?.forecast) {
    Object.keys(METALS).forEach((metalKey) => {
      const daily = forecastPayload.forecast?.[metalKey]?.daily;
      if (!Array.isArray(daily) || daily.length === 0) {
        return;
      }
      const lastDate = daily[daily.length - 1]?.date;
      if (lastDate && compareIsoDate(lastDate, axisEnd) > 0) {
        axisEnd = lastDate;
      }
    });
  }
  const dailyAxis = enumerateDailyAxis(payload.range_start, axisEnd);
  document.getElementById("generatedAt").textContent =
    `表示期間: ${payload.range_start} - ${payload.range_end}`;
  buildTicker(payload.latest || {});
  updateMarketWidgets();

  Object.keys(METALS).forEach((key) => {
    renderMetalChart(
      key,
      payload.metals?.[key] || [],
      dailyAxis,
      forecastPayload?.forecast?.[key] || null,
      payload.range_end
    );
  });
}

function urlBase64ToUint8Array(base64String) {
  const padding = "=".repeat((4 - (base64String.length % 4)) % 4);
  const base64 = (base64String + padding).replaceAll("-", "+").replaceAll("_", "/");
  const rawData = atob(base64);
  return Uint8Array.from(rawData.split("").map((char) => char.charCodeAt(0)));
}

function setPushStatus(message) {
  document.getElementById("pushStatus").textContent = message;
}

function setPushButtonState({ subscribed, disabled }) {
  const button = document.getElementById("pushButton");
  button.dataset.subscribed = subscribed ? "true" : "false";
  button.disabled = !!disabled;
  button.textContent = subscribed ? "Push通知を無効化" : "Push通知を有効化";
  const dot = document.getElementById("notifyDot");
  if (dot) {
    dot.hidden = !subscribed;
  }
}

// Push 通知の登録の前のボット除け（Cloudflare Turnstile。サーバー側は rust/apps/web/src/turnstile.rs）。
// 公開のキーが無ければ（サーバーが確かめない設定なら）、トークンを取らずに送る。
const TURNSTILE_SCRIPT = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
let turnstileSiteKeyPromise = null;
let turnstileScriptPromise = null;

function turnstileSiteKey() {
  if (!turnstileSiteKeyPromise) {
    turnstileSiteKeyPromise = fetch(appUrl("api/push/turnstile"), { cache: "no-store" })
      .then((response) => (response.ok ? response.json() : {}))
      .then((payload) => payload.site_key || null)
      .catch(() => null);
  }
  return turnstileSiteKeyPromise;
}

function loadTurnstile() {
  if (!turnstileScriptPromise) {
    turnstileScriptPromise = new Promise((resolve, reject) => {
      const script = document.createElement("script");
      script.src = TURNSTILE_SCRIPT;
      script.async = true;
      script.onload = () => resolve(window.turnstile);
      script.onerror = () => {
        turnstileScriptPromise = null;
        reject(new Error("ボット確認（Turnstile）を読み込めませんでした。"));
      };
      document.head.appendChild(script);
    });
  }
  return turnstileScriptPromise;
}

async function turnstileToken() {
  const siteKey = await turnstileSiteKey();
  if (!siteKey) {
    return null;
  }
  const turnstile = await loadTurnstile();
  let box = document.getElementById("turnstileBox");
  if (!box) {
    box = document.createElement("div");
    box.id = "turnstileBox";
    document.body.appendChild(box);
  }
  return new Promise((resolve, reject) => {
    const finish = (widgetId) => window.setTimeout(() => turnstile.remove(widgetId), 0);
    const widgetId = turnstile.render(box, {
      sitekey: siteKey,
      action: "push-subscribe",
      callback: (token) => {
        finish(widgetId);
        resolve(token);
      },
      "error-callback": () => {
        finish(widgetId);
        reject(new Error("ボット確認（Turnstile）に失敗しました。ページを読み込み直してください。"));
      },
      "timeout-callback": () => {
        finish(widgetId);
        reject(new Error("ボット確認（Turnstile）が時間切れになりました。もう一度試してください。"));
      },
    });
  });
}

async function syncPushSubscription(subscription) {
  const headers = { "Content-Type": "application/json" };
  const token = await turnstileToken();
  if (token) {
    headers["X-Turnstile-Token"] = token;
  }
  const response = await fetch(appUrl("api/push/subscribe"), {
    method: "POST",
    headers,
    body: JSON.stringify(subscription.toJSON()),
  });
  if (!response.ok) {
    throw new Error("Push購読情報の保存に失敗しました。");
  }
}

async function removePushSubscription(subscription) {
  const response = await fetch(appUrl("api/push/unsubscribe"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ endpoint: subscription.endpoint }),
  });
  if (!response.ok) {
    throw new Error("Push購読解除情報の保存に失敗しました。");
  }
}

async function enablePushNotifications() {
  if (!window.isSecureContext) {
    throw new Error("Push通知はHTTPS接続でのみ有効化できます。");
  }
  if (!swRegistration || !pushPublicKey) {
    throw new Error("Push通知は現在利用できません。");
  }
  if (Notification.permission === "denied") {
    throw new Error("通知権限がブラウザで拒否されています。");
  }

  const permission = await Notification.requestPermission();
  if (permission !== "granted") {
    throw new Error("通知権限が許可されませんでした。");
  }

  let subscription = await swRegistration.pushManager.getSubscription();
  if (!subscription) {
    subscription = await swRegistration.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: urlBase64ToUint8Array(pushPublicKey),
    });
  }

  await syncPushSubscription(subscription);
  setPushButtonState({ subscribed: true, disabled: false });
  setPushStatus(`Push通知を有効化しました。毎日 ${pushNotifyTimeJst} (JST) に通知します。`);
}

async function disablePushNotifications() {
  if (!swRegistration) {
    return;
  }
  const subscription = await swRegistration.pushManager.getSubscription();
  if (subscription) {
    try {
      await removePushSubscription(subscription);
    } catch (error) {
      // サーバー側の解除に失敗しても、ブラウザ側の購読は必ず切る
      // （利用者は「無効化した」つもりなのに通知が届き続けるほうが問題）。
      // 理由はコンソールへ残す（何も出さないと気づけない）。
      console.error(error);
    }
    await subscription.unsubscribe();
  }
  setPushButtonState({ subscribed: false, disabled: false });
  setPushStatus("Push通知を無効化しました。");
}

async function initializePwaAndPush() {
  const notifyChip = document.getElementById("notifyTimeChip");
  if (!("serviceWorker" in navigator)) {
    setPushButtonState({ subscribed: false, disabled: true });
    setPushStatus("このブラウザはService Workerに未対応です。");
    return;
  }

  try {
    swRegistration = await navigator.serviceWorker.register(
      appUrl(`sw.js?v=${SW_SCRIPT_VERSION}`),
      { scope: appScopePath() }
    );
    await navigator.serviceWorker.ready;
  } catch (error) {
    console.error(error);
    setPushButtonState({ subscribed: false, disabled: true });
    setPushStatus("Service Workerの登録に失敗しました。");
    return;
  }

  try {
    const response = await fetch(appUrl("api/push/public-key"));
    if (!response.ok) {
      throw new Error("Push設定の取得に失敗しました。");
    }
    const payload = await readJson(response, "Push設定の取得に失敗しました。");
    pushEnabledByServer = !!payload.enabled;
    pushPublicKey = payload.public_key || null;
    pushNotifyTimeJst = payload.notify_time_jst || "11:00";
    const serverReason = payload.reason || null;
    notifyChip.textContent = `通知: JST ${pushNotifyTimeJst}`;
    if (serverReason && !pushEnabledByServer) {
      setPushStatus(`Push通知は無効です: ${serverReason}`);
    }
  } catch (error) {
    console.error(error);
    setPushButtonState({ subscribed: false, disabled: true });
    setPushStatus("Push設定の取得に失敗しました。");
    return;
  }

  if (!window.isSecureContext) {
    setPushButtonState({ subscribed: false, disabled: true });
    setPushStatus("Push通知はHTTPS接続でのみ有効です。");
    return;
  }
  if (!("PushManager" in window) || !pushEnabledByServer || !pushPublicKey) {
    setPushButtonState({ subscribed: false, disabled: true });
    setPushStatus("Push通知はサーバー側で未設定です。");
    return;
  }

  const existing = await swRegistration.pushManager.getSubscription();
  if (existing) {
    let syncFailed = false;
    try {
      await syncPushSubscription(existing);
    } catch (error) {
      // ここで黙って「有効です」と言うと、サーバーが購読情報を持っていない
      // （DBが飛んだ・以前の解除が失敗した等）のに通知が来ると利用者に
      // 思わせてしまう。ブラウザ側は購読済みなので subscribed 表示は保つが、
      // 文言では同期できなかった事実を隠さない。
      console.error(error);
      syncFailed = true;
    }
    setPushButtonState({ subscribed: true, disabled: false });
    setPushStatus(
      syncFailed
        ? "Push購読情報をサーバーと同期できませんでした。通知が届かない場合は、無効化してから有効化し直してください。"
        : `Push通知は有効です。毎日 ${pushNotifyTimeJst} (JST) に通知します。`
    );
  } else {
    setPushButtonState({ subscribed: false, disabled: false });
    setPushStatus(`Push通知を有効化すると、毎日 ${pushNotifyTimeJst} (JST) に通知します。`);
  }
}

document.getElementById("reloadButton").addEventListener("click", () => {
  loadDashboard().catch((err) => {
    console.error(err);
    showAppAlert(err.message || "ダッシュボードの更新に失敗しました。");
  });
});

const DEFAULT_RANGE_STATE = { mode: "all" };
let currentRangeState = { ...DEFAULT_RANGE_STATE };

function buildRangeQuery(state) {
  if (state.mode === "all") {
    return "all=true";
  }
  if (state.mode === "custom" && state.start && state.end) {
    return `start=${encodeURIComponent(state.start)}&end=${encodeURIComponent(state.end)}`;
  }
  return `days=${Number(state.days) || 30}`;
}

function getRangeLabel(state) {
  if (state.mode === "all") {
    return "全期間";
  }
  if (state.mode === "custom" && state.start && state.end) {
    const shorten = (iso) => iso.replaceAll("-", "/").slice(2);
    return `${shorten(state.start)}〜${shorten(state.end)}`;
  }
  return `${Number(state.days) || 30}日`;
}

function isValidRangeState(state) {
  if (!state || typeof state !== "object") {
    return false;
  }
  if (state.mode === "all") {
    return true;
  }
  if (state.mode === "preset") {
    return [30, 90, 180, 365].includes(Number(state.days));
  }
  if (state.mode === "custom") {
    return typeof state.start === "string" && typeof state.end === "string" && state.start <= state.end;
  }
  return false;
}

function syncRangeUi(state) {
  const label = document.getElementById("rangeDropdownLabel");
  if (label) {
    label.textContent = getRangeLabel(state);
  }
  document.querySelectorAll("[data-range-days]").forEach((button) => {
    const isMatch =
      (state.mode === "all" && button.dataset.rangeDays === "all") ||
      (state.mode === "preset" && button.dataset.rangeDays === String(state.days));
    // 同じ見た目のトグル（移動平均・前日差）は aria-pressed を更新している。
    // 以前はここだけクラスの付け替えで済ませていたため、読み上げでは、どの期間が
    // 選ばれているのか分からなかった。いまは選んでいる見た目も aria-pressed から付く。
    button.setAttribute("aria-pressed", String(isMatch));
  });
  if (state.mode === "custom") {
    const startInput = document.getElementById("rangeStartInput");
    const endInput = document.getElementById("rangeEndInput");
    if (startInput) {
      startInput.value = state.start;
    }
    if (endInput) {
      endInput.value = state.end;
    }
  }
}

// 開くメニュー（期間の選択・通知）は <details class="dropdown">。<summary> を押すと開け閉めし、開いているかどうかは
// <summary> が支援技術に伝える（aria-expanded は書かない）。<details> は自分では閉じないので、ここで足す:
//   - 外を押したら閉じる（中を押しても閉じない。通知のメニューでボタンを押しても、開いたまま結果を読めるように）
//   - Esc で閉じて、開いたボタン（<summary>）にフォーカスを戻す
//   - 片方を開いたら、もう片方を閉じる
// popover 属性を使わないのは、対応の下限（Chrome 111・Safari 16.4・Firefox 128。browser-check.js）で動かないため。
const DROPDOWN_MENU_SELECTOR = "details.dropdown";

// メニューを閉じる。フォーカスが中に残っていたら（選んで閉じたときなど）、開いたボタンに戻す（隠れた要素に
// フォーカスを残さない）。外を押して閉じたときは、押した先にフォーカスが移っているので、そのままにする。
function closeDropdownMenu(menu, { restoreFocus = false } = {}) {
  if (!menu || !menu.open) {
    return;
  }
  const focusWasInside = menu.contains(document.activeElement);
  menu.open = false;
  if (restoreFocus || focusWasInside) {
    menu.querySelector("summary")?.focus();
  }
}

function initializeDropdownMenus() {
  const menus = Array.from(document.querySelectorAll(DROPDOWN_MENU_SELECTOR));
  if (!menus.length) {
    return;
  }
  menus.forEach((menu) => {
    menu.addEventListener("toggle", () => {
      if (!menu.open) {
        return;
      }
      menus.forEach((other) => {
        if (other !== menu) {
          closeDropdownMenu(other);
        }
      });
    });
  });
  // 押した要素が、押したあとの処理で書き換わって外れることがあるので、押した時点の道すじ（composedPath）で見る。
  document.addEventListener("click", (event) => {
    const path = event.composedPath();
    menus.forEach((menu) => {
      if (menu.open && !path.includes(menu)) {
        closeDropdownMenu(menu);
      }
    });
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") {
      return;
    }
    const openMenu = menus.find((menu) => menu.open);
    if (openMenu) {
      closeDropdownMenu(openMenu, { restoreFocus: true });
    }
  });
}

function closeRangeDropdown() {
  closeDropdownMenu(document.getElementById("rangeDropdown"));
}

function applyRangeState(state) {
  if (!isValidRangeState(state)) {
    return;
  }
  currentRangeState = state;
  try {
    localStorage.setItem(DAYS_RANGE_STORAGE_KEY, JSON.stringify(state));
  } catch (_) {}
  syncRangeUi(state);
  closeRangeDropdown();
  loadDashboard().catch((err) => {
    console.error(err);
    showAppAlert(err.message || "ダッシュボードの更新に失敗しました。");
  });
}

function restoreStoredRangeState() {
  const todayIso = todayJstIso();
  const startInput = document.getElementById("rangeStartInput");
  const endInput = document.getElementById("rangeEndInput");
  if (startInput) {
    startInput.max = todayIso;
  }
  if (endInput) {
    endInput.max = todayIso;
  }

  let stored = null;
  try {
    const raw = localStorage.getItem(DAYS_RANGE_STORAGE_KEY);
    stored = raw ? JSON.parse(raw) : null;
  } catch (_) {
    stored = null;
  }
  const state = isValidRangeState(stored) ? stored : { ...DEFAULT_RANGE_STATE };
  currentRangeState = state;
  syncRangeUi(state);
}

document.querySelectorAll("[data-range-days]").forEach((button) => {
  button.addEventListener("click", () => {
    const { rangeDays } = button.dataset;
    applyRangeState(rangeDays === "all" ? { mode: "all" } : { mode: "preset", days: Number(rangeDays) });
  });
});

document.getElementById("rangeApplyButton").addEventListener("click", () => {
  const startInput = document.getElementById("rangeStartInput");
  const endInput = document.getElementById("rangeEndInput");
  const errorEl = document.getElementById("rangeCustomError");
  const start = startInput?.value || "";
  const end = endInput?.value || "";
  const todayIso = todayJstIso();

  let errorMessage = "";
  if (!start || !end) {
    errorMessage = "開始日と終了日の両方を指定してください。";
  } else if (start > end) {
    errorMessage = "開始日は終了日より前の日付を指定してください。";
  } else if (end > todayIso) {
    errorMessage = "終了日は今日以前の日付を指定してください。";
  }

  if (errorMessage) {
    if (errorEl) {
      errorEl.textContent = errorMessage;
      errorEl.hidden = false;
    }
    return;
  }
  if (errorEl) {
    errorEl.hidden = true;
  }
  applyRangeState({ mode: "custom", start, end });
});

document.getElementById("calcButton").addEventListener("click", () => {
  calculatePurityPrice().catch((err) => {
    console.error(err);
    document.getElementById("calcMeta").textContent = err.message || "純度計算でエラーが発生しました。";
    document.getElementById("calcResult").setAttribute("aria-busy", "false");
    document.getElementById("calcResult").innerHTML = "";
  });
});

document.getElementById("pushButton").addEventListener("click", async () => {
  const button = document.getElementById("pushButton");
  if (!pushEnabledByServer) {
    setPushStatus("Push通知はサーバー側で未設定です。");
    return;
  }

  button.disabled = true;
  try {
    if (button.dataset.subscribed === "true") {
      await disablePushNotifications();
    } else {
      await enablePushNotifications();
    }
  } catch (err) {
    console.error(err);
    setPushStatus(err.message || "Push通知設定でエラーが発生しました。");
  } finally {
    button.disabled = !pushEnabledByServer;
  }
});

document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") {
    refreshForecastSnapshot().catch((error) => {
      console.error(error);
    });
  }
});

initializeThemeToggle();
initializeDropdownMenus();
initializeMarketToggle();
initializeChartTools();
initializeChartMaximize();
restoreStoredRangeState();
startForecastAutoRefresh();

loadDashboard().catch((err) => {
  console.error(err);
  showAppAlert(err.message || "初期ロードに失敗しました。");
});

setCalcLoadingState();
loadPurityOptions()
  .then(() => calculatePurityPrice())
  .catch((err) => {
    console.error(err);
    document.getElementById("calcMeta").textContent = err.message || "純度計算の初期化に失敗しました。";
    document.getElementById("calcResult").setAttribute("aria-busy", "false");
    document.getElementById("calcResult").innerHTML = "";
  });

initializePwaAndPush().catch((err) => {
  console.error(err);
  setPushStatus(err.message || "PWA初期化に失敗しました。");
});
