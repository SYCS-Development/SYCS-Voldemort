/* システム監視。ホストメトリクスと監視履歴を定期取得して表示する。
   旧デスクトップでは背景に貼り付いたウィジェットだったが、
   他のアプリと同じくウィンドウの1つとして扱う。 */

import * as api from "../lib/api.js";
import { el, icon, clear } from "../lib/dom.js";

const METRICS_INTERVAL = 5000;
const INCIDENTS_INTERVAL = 15000;

const SEVERITY_LABEL = { critical: "重大", warning: "注意", info: "情報" };
const KIND_ICON = {
  downtime: "bi-power",
  exception: "bi-bug",
  http_error: "bi-exclamation-octagon",
  resource_alert: "bi-activity",
};

/* 色の選び分け。class は Tailwind が文字として拾うので、組み立てずに完全な名前を並べる。
   メトリクスの tone は API が決める（success・warning・danger。無ければ accent＝主な色）。 */
const METER_TONE = {
  success: "progress-success",
  warning: "progress-warning",
  danger: "progress-error",
  info: "progress-primary",
  accent: "progress-primary",
};
// 値の字に色を付けるのは danger だけ（しきい値を越えたものだけを目立たせる。前の作りと同じ）
const VALUE_TONE = { danger: "text-error" };

/* インシデントの重さ。印の丸（地と字）と、重さの言葉の印。表に無い重さは色を付けない。 */
const SEVERITY_TONE = {
  critical: { mark: "bg-error/10 text-error", badge: "badge-error" },
  warning: { mark: "bg-warning/10 text-warning", badge: "badge-warning" },
  info: { mark: "bg-info/10 text-info", badge: "badge-info" },
};
const SEVERITY_NONE = { mark: "bg-base-200 text-base-content/70", badge: "" };

// 見出しの右の小さな印（更新の時刻・件数）。取れなかったときは error の色にする。
const CHIP = "badge badge-sm badge-soft whitespace-nowrap";

/** 線で囲んだ節（見出しの帯と中身）。 */
function section(title, iconName, chip, ...children) {
  return el(
    "section",
    { class: "card card-border border-base-300 bg-base-100" },
    el(
      "div",
      { class: "card-body gap-3 p-4" },
      el("div", { class: "flex items-center gap-2" },
         icon(iconName, "size-4 text-base-content/70"),
         el("h2", { class: "grow text-sm font-semibold", text: title }), chip),
      ...children
    )
  );
}

export function mount(win) {
  const updatedEl = el("span", { class: CHIP, text: "読み込み中" });
  // 狭い窓（スマホ）は 2 列、広がったら 4 つを 1 列に並べる（窓の幅で決める）
  const metricsEl = el("div", { class: "grid grid-cols-2 gap-3 @2xl:grid-cols-4" });
  const runtimeEl = el("p", { class: "text-xs text-base-content/70" });
  const countEl = el("span", { class: CHIP, text: "読み込み中" });
  const incidentsEl = el("div", { class: "flex flex-col" });

  clear(win.body).append(
    el(
      "div",
      { class: "flex flex-col gap-4" },
      section("ホストメトリクス", "bi-activity", updatedEl, metricsEl, runtimeEl),
      section("監視履歴", "bi-journal-text", countEl, incidentsEl)
    )
  );

  async function loadMetrics() {
    try {
      const payload = await api.get("/admin/api/metrics");
      clear(metricsEl);
      for (const [key, metric] of Object.entries(payload.metrics || {})) {
        const percent = Math.max(0, Math.min(Number(metric.percent) || 0, 100));
        const tone = metric.tone || "accent";
        metricsEl.append(
          el(
            "article",
            { class: "flex min-w-0 flex-col gap-2 rounded-box bg-base-200 p-3", dataset: { metric: key } },
            el("span", { class: "truncate text-xs text-base-content/70", text: metric.label || key }),
            el("span", {
              class: `text-xl font-semibold tabular-nums leading-tight ${VALUE_TONE[tone] || ""}`,
              text: metric.display || `${percent}%`,
            }),
            // 帯の長さは value で渡す（幅を style で入れない）。色は tone で選ぶ
            el("progress", {
              class: `progress h-1.5 ${METER_TONE[tone] || "progress-primary"}`,
              value: String(percent), max: "100", "aria-label": metric.label || key,
            }),
            el("p", { class: "break-words text-xs text-base-content/70", text: metric.detail || "" })
          )
        );
      }
      updatedEl.textContent = `更新 ${payload.updated_at || "--:--:--"}`;
      updatedEl.classList.remove("badge-error");
      const runtime = payload.runtime || {};
      runtimeEl.textContent = `管理UI 稼働 ${runtime.admin_app || "-"} / ホスト稼働 ${runtime.host || "-"}`;
    } catch (error) {
      updatedEl.textContent = "取得失敗";
      updatedEl.classList.add("badge-error");
    }
  }

  async function loadIncidents() {
    try {
      const payload = await api.get("/admin/api/incidents");
      const incidents = Array.isArray(payload.incidents) ? payload.incidents : [];
      countEl.textContent = `${incidents.length} 件`;
      countEl.classList.remove("badge-error");
      clear(incidentsEl);

      if (!incidents.length) {
        incidentsEl.append(
          el("div", { class: "flex flex-col items-center gap-2 py-8 text-center text-sm text-base-content/70" },
             icon("bi-shield-check", "size-6"), "記録された異常はありません。")
        );
        return;
      }

      const rows = incidents.slice(0, 20).map((incident) => {
        const tone = SEVERITY_TONE[incident.severity || "info"] || SEVERITY_NONE;
        const when = incident.duration ? `${incident.created_at} / ${incident.duration}` : incident.created_at || "";
        return el(
          "li",
          // 左右の余白は 0（見出しと上の節の左端にそろえる。daisyUI の list-row は 16px の余白を持つ）
          { class: "list-row items-center gap-3 px-0 py-2.5" },
          el("span", { class: `flex size-8 items-center justify-center rounded-full ${tone.mark}` },
             icon(KIND_ICON[incident.kind] || "bi-info-circle", "size-4")),
          el(
            "div",
            { class: "min-w-0" },
            el("div", { class: "truncate text-sm font-medium", text: incident.title || "Incident" }),
            el("div", { class: "break-words text-xs text-base-content/70", text: incident.message || "" })
          ),
          el(
            "div",
            { class: "flex flex-col items-end gap-1 whitespace-nowrap text-xs text-base-content/70" },
            el("span", {
              class: `badge badge-sm badge-soft ${tone.badge}`,
              text: SEVERITY_LABEL[incident.severity] || incident.severity || "",
            }),
            // 時刻が無いときは置かない（空の行の分だけ、重さの印が上へずれて見えるので）
            when ? el("span", { class: "tabular-nums", text: when }) : null
          )
        );
      });
      incidentsEl.append(el("ul", { class: "list" }, rows));
    } catch (error) {
      countEl.textContent = "取得失敗";
      countEl.classList.add("badge-error");
    }
  }

  loadMetrics();
  loadIncidents();
  const metricsTimer = window.setInterval(loadMetrics, METRICS_INTERVAL);
  const incidentsTimer = window.setInterval(loadIncidents, INCIDENTS_INTERVAL);

  // ウィンドウを閉じたら取得を止める（閉じたのに裏で叩き続けないように）
  win.addCleanup(() => {
    window.clearInterval(metricsTimer);
    window.clearInterval(incidentsTimer);
  });
}
