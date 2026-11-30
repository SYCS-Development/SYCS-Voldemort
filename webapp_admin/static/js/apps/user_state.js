/* ユーザー状態監査。
   絞り込みとページ送りはサーバ側（/admin/api/users/state）に任せ、
   クライアントは受け取った行を並べるだけにする。 */

import * as api from "../lib/api.js";
import { el, icon, clear, loading } from "../lib/dom.js";
import { toast } from "../lib/toast.js";

const PAGE_SIZE = 25;
const EVENT_LIMIT = 100;

/* 状態の印の色。tone は API が決める（success・warning・danger。表に無い状態は accent＝主な色）。
   class は Tailwind が文字として拾うので、組み立てずに完全な名前を並べる。知らない tone は色を付けない。 */
const TONE_BADGE = {
  success: "badge-success",
  warning: "badge-warning",
  danger: "badge-error",
  info: "badge-info",
  accent: "badge-primary",
};

/* ボタンと入力欄の大きさ。パソコンでは窓の中の決まり（小さめの段）、スマホの幅（md 未満）では指で押せる
   中の段（40px）。 */
const BUTTON = "btn btn-sm max-md:btn-md";

function statusBadge(label, tone) {
  return el("span", { class: `badge badge-sm badge-soft whitespace-nowrap ${TONE_BADGE[tone] || ""}`, text: label });
}

/** 何も無いとき・取れなかったときの、真ん中の文。 */
function empty(text) {
  return el("div", { class: "py-8 text-center text-sm text-base-content/70", text });
}

/** 取れなかったときの知らせ（その場に出す）。 */
function failure(text) {
  return el("div", { class: "alert alert-soft alert-error text-sm", role: "alert" },
            icon("bi-exclamation-circle-fill", "size-4"), el("span", { text }));
}

export function mount(win) {
  let offset = 0;
  let keyword = "";
  let total = 0;

  const searchInput = el("input", {
    class: "input input-sm max-md:input-md w-full",
    type: "search",
    placeholder: "ユーザー名 / 表示名 / ID",
    "aria-label": "ユーザー検索",
  });
  const countChip = el("span", { class: "badge badge-sm badge-soft whitespace-nowrap", text: "—" });
  const rowsEl = el("div", { class: "flex flex-col" });
  const pageLabel = el("span", { class: "text-xs text-base-content/70 tabular-nums", text: "" });
  const prevButton = el("button", { class: BUTTON, type: "button", disabled: true },
                        icon("bi-chevron-left"), "前へ");
  const nextButton = el("button", { class: BUTTON, type: "button", disabled: true },
                        "次へ", icon("bi-chevron-right"));
  const detailEl = el("div", { class: "flex flex-col gap-3" });

  const detailSection = el(
    "section",
    { class: "card card-border border-base-300 bg-base-100", hidden: true },
    el(
      "div",
      { class: "card-body gap-3 p-4" },
      el("div", { class: "flex items-center gap-2" },
         icon("bi-person", "size-4 text-base-content/70"),
         el("h2", { class: "grow text-sm font-semibold", text: "詳細" }),
         el("button", {
           class: `${BUTTON} btn-ghost`, type: "button",
           onclick: () => { detailSection.hidden = true; clear(detailEl); },
         }, icon("bi-x"), "閉じる")),
      detailEl
    )
  );

  clear(win.body).append(
    el(
      "div",
      { class: "flex flex-col gap-4" },
      el(
        "section",
        { class: "card card-border border-base-300 bg-base-100" },
        el(
          "div",
          { class: "card-body gap-3 p-4" },
          el("div", { class: "flex items-center gap-2" },
             icon("bi-person-lines-fill", "size-4 text-base-content/70"),
             el("h2", { class: "grow text-sm font-semibold", text: "ユーザー一覧" }), countChip),
          el("div", { class: "flex items-center gap-2" },
             el("div", { class: "min-w-0 grow" }, searchInput),
             el("button", { class: BUTTON, type: "button", onclick: () => search() },
                icon("bi-search"), "検索")),
          rowsEl,
          el("div", { class: "flex items-center gap-2" },
             pageLabel, el("span", { class: "grow" }), prevButton, nextButton)
        )
      ),
      detailSection
    )
  );

  searchInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") search();
  });
  prevButton.addEventListener("click", () => {
    offset = Math.max(0, offset - PAGE_SIZE);
    load();
  });
  nextButton.addEventListener("click", () => {
    offset += PAGE_SIZE;
    load();
  });

  function search() {
    keyword = searchInput.value.trim();
    offset = 0;
    load();
  }

  function renderRows(rows) {
    clear(rowsEl);
    if (!rows.length) {
      rowsEl.append(empty(keyword ? "一致するユーザーがいません。" : "記録がまだありません。"));
      return;
    }

    /* 列: 顔・名前と ID・状態・最後の出来事・詳細のボタン。余った幅は名前の列が持つ（w-0 の列は中身の幅）。
       狭い窓では横に送る。送っているあいだも詳細のボタンが見えているよう、最後の列だけ右端に留める
       （地を塗って、下を流れる列を隠す。隠れた列があることが分かるよう、狭い窓では左に線を引く）。 */
    rowsEl.append(
      el(
        "div",
        { class: "overflow-x-auto" },
        el(
          "table",
          // 狭い窓では升目の左右の余白を詰める（table-sm の 12px → 8px）
          { class: "table table-sm @max-xl:[&_td]:px-2" },
          el(
            "tbody",
            {},
            rows.map((row) =>
              el(
                "tr",
                {},
                el("td", { class: "w-0 pe-0" },
                   row.avatar_url
                     ? el("img", { class: "size-5 rounded-full", src: row.avatar_url, width: 20, height: 20, alt: "" })
                     : icon("bi-person", "size-5 text-base-content/70")),
                /* 表の升目には max-width が効かないので、長い名前を切る幅は中の行に持たせる。狭い窓では、
                   この列を細くして状態の印まで見えるようにする（Discord の ID は 17〜19 桁あり、切らずに折り返す）。 */
                el(
                  "td",
                  {},
                  el("div", { class: "max-w-64 truncate text-sm @max-xl:max-w-28",
                              text: row.display_name || row.username || `ID: ${row.user_id}` }),
                  el("div", {
                    class: "max-w-64 truncate font-mono text-xs text-base-content/70 "
                           + "@max-xl:max-w-28 @max-xl:whitespace-normal @max-xl:break-all",
                    text: row.user_id,
                  })
                ),
                el("td", { class: "w-0" }, statusBadge(row.status_label, row.status_tone)),
                el("td", { class: "w-0 whitespace-nowrap text-xs text-base-content/70" },
                   el("div", { text: row.last_event_label }),
                   el("div", { class: "tabular-nums", text: row.last_event_at })),
                el("td", { class: "sticky right-0 w-0 whitespace-nowrap bg-base-100 text-end "
                                  + "@max-xl:border-s @max-xl:border-base-300" },
                   el("button", {
                     class: BUTTON, type: "button",
                     onclick: () => showDetail(row.user_id),
                   }, "詳細"))
              )
            )
          )
        )
      )
    );
  }

  async function load() {
    rowsEl.replaceChildren(loading());
    try {
      const params = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String(offset) });
      if (keyword) params.set("q", keyword);
      const payload = await api.get(`/admin/api/users/state?${params}`);

      total = payload.total || 0;
      renderRows(payload.rows || []);
      countChip.textContent = `${total} 人`;
      countChip.classList.remove("badge-error");
      const from = total === 0 ? 0 : offset + 1;
      const to = offset + (payload.rows || []).length;
      pageLabel.textContent = `${from}–${to} / ${total} 人`;
      prevButton.disabled = offset === 0;
      nextButton.disabled = !payload.has_more;
    } catch (error) {
      clear(rowsEl).append(failure(`一覧を取得できませんでした（${error.message}）`));
      countChip.textContent = "取得失敗";
      countChip.classList.add("badge-error");
      prevButton.disabled = true;
      nextButton.disabled = true;
    }
  }

  /** 詳細の 1 行（見出しと値）。<dl> の中に置く。 */
  function definition(label, value) {
    return el("div", { class: "flex gap-3 py-1.5" },
              el("dt", { class: "w-32 shrink-0 text-xs leading-5 text-base-content/70", text: label }),
              el("dd", { class: "min-w-0 grow break-words text-sm", text: value || "-" }));
  }

  async function showDetail(userId) {
    detailSection.hidden = false;
    clear(detailEl).append(loading());
    try {
      const payload = await api.get(`/admin/api/users/state/${userId}?event_limit=${EVENT_LIMIT}`);
      const current = payload.current;
      clear(detailEl);

      if (current) {
        detailEl.append(
          el("div", { class: "flex items-center gap-2" },
             el("strong", { class: "min-w-0 grow truncate text-base font-semibold",
                            text: current.display_name || current.username || `ID: ${userId}` }),
             statusBadge(current.status_label, current.status_tone)),
          el(
            "dl",
            { class: "divide-y divide-base-300 rounded-box bg-base-200 px-3 py-1" },
            definition("ユーザーID", current.user_id),
            definition("初回記録", current.first_seen_at),
            definition("最終参加", current.last_joined_at),
            definition("最終退出", current.last_left_at),
            definition("タイムアウト期限", current.is_timed_out ? current.timed_out_until : "なし"),
            definition("ロール", current.roles.length ? current.roles.join(" / ") : "なし"),
            definition("権限", current.abilities.length ? current.abilities.join(" / ") : "なし")
          )
        );
      }

      const events = payload.events || [];
      detailEl.append(el("h3", { class: "pt-1 text-sm font-semibold", text: `履歴（${events.length} 件）` }));
      if (!events.length) {
        detailEl.append(empty("履歴はありません。"));
        return;
      }

      detailEl.append(
        el(
          "ul",
          { class: "list" },
          events.map((event) =>
            el(
              "li",
              // 左右の余白は 0（見出しと上の枠の左端にそろえる。daisyUI の list-row は 16px の余白を持つ）
              { class: "list-row items-center gap-3 px-0 py-2.5" },
              el(
                "div",
                { class: "list-col-grow min-w-0" },
                el("div", { class: "truncate text-sm", text: event.event_label }),
                el("div", { class: "truncate text-xs text-base-content/70",
                            text: [event.actor_name && `実行: ${event.actor_name}`, event.reason]
                              .filter(Boolean).join(" / ") })
              ),
              statusBadge(event.status_after_label, event.status_after_tone),
              el("span", { class: "whitespace-nowrap text-xs text-base-content/70 tabular-nums", text: event.event_at })
            )
          )
        )
      );
    } catch (error) {
      clear(detailEl).append(failure(`詳細を取得できませんでした（${error.message}）`));
      if (error.status !== 404) toast(`詳細の取得に失敗しました（${error.message}）`, "danger");
    }
  }

  load();
}
