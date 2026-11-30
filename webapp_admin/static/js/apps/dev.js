/* 開発者パネル。本番データに直接影響する操作をまとめた画面。
   操作はすべて /admin/api/dev/* を叩き、結果はトーストで返す。

   見た目は Tailwind CSS と daisyUI の class だけで付ける（docs/DESIGN_SYSTEM.ja.md）。class は完全な名前で
   書く（"btn-" + 種類 のように組み立てると、Tailwind が拾えない）。 */

import * as api from "../lib/api.js";
import { el, icon, clear, loading, field } from "../lib/dom.js";
import { createTabs } from "../lib/tabs.js";
import { toast } from "../lib/toast.js";

const BASE = "/admin/api/dev";

/* ── 見た目の決まり ─────────────────────────────────────────
   同じ役割には同じ class を使う。部品は小さめの段（btn-sm・input-sm・select-sm・table-sm）。
   ただし画面の幅が md 未満（スマホ。窓が画面いっぱいになる幅）では、指で押せるように中の段（40px）にする
   （max-md:btn-md など。境目は窓の幅ではなく画面の幅で、wm/window.js と同じ）。 */

const INPUT = "input input-sm max-md:input-md w-full";
const SELECT = "select select-sm max-md:select-md w-full";
// textarea は丸薬の形（--radius-field）だと角が大きすぎるので、カードと同じ丸みにする
const TEXTAREA = "textarea textarea-sm max-md:textarea-md w-full rounded-box";
const BTN = "btn btn-sm max-md:btn-md";
const BTN_PRIMARY = "btn btn-sm max-md:btn-md btn-primary";
// 取り消せない操作の入口（確かめは、押したあとに window.confirm で取る）
const BTN_DANGER = "btn btn-sm max-md:btn-md btn-error btn-soft";

// 一覧: 線で囲んだ箱に、行を区切り線で並べる
const LIST = "divide-y divide-base-300 overflow-hidden rounded-box border border-base-300";
const LIST_ROW = "flex items-center gap-3 px-3 py-2";
const SUB = "text-xs text-base-content/70";
const MONO_SUB = "font-mono text-xs text-base-content/70";

// 表: 横にあふれたら、箱の中で横に送る
const TABLE_BOX = "overflow-x-auto rounded-box border border-base-300";
const TABLE = "table table-sm";

// 等幅の読み物（設定の JSON・ログ）: 地を変えた面に等幅の小さな字。長い行は折り返さずに横へ送る
const VIEWER = "overflow-auto rounded-box bg-base-200 p-3 font-mono text-xs leading-relaxed whitespace-pre";

const BADGE = "badge badge-sm badge-soft whitespace-nowrap";
const BADGE_ERROR = "badge badge-sm badge-soft badge-error whitespace-nowrap";
const BADGE_SUCCESS = "badge badge-sm badge-soft badge-success whitespace-nowrap";
const BADGE_INFO = "badge badge-sm badge-soft badge-info whitespace-nowrap";

/* ── 小さな部品 ─────────────────────────────────────────── */

function input(props = {}) {
  return el("input", { class: INPUT, type: "text", ...props });
}

/** 線で囲むカード 1 枚（見出しと中身）。 */
// カードの見出しは、欄の見出し（field() の text-sm font-medium）より 1 段大きくする。同じ大きさだと、日本語の
// 書体では太さの差が出にくく、どちらがカードの見出しか見分けにくかった
const PANEL_TITLE = "text-base font-semibold";

function panel(title, ...children) {
  return el(
    "section",
    { class: "card card-border border-base-300 bg-base-100" },
    el("div", { class: "card-body gap-3 p-4" },
       el("h2", { class: PANEL_TITLE, text: title }),
       children)
  );
}

/** 窓が広いとき（2 列に並べたとき）に、2 列ぶんの幅を取るカード。 */
function widePanel(title, ...children) {
  const node = panel(title, ...children);
  node.classList.add("@3xl:col-span-2");
  return node;
}

/** カードの下に、右へ寄せて置く操作の並び。 */
function actions(...buttons) {
  return el("div", { class: "flex flex-wrap justify-end gap-2" }, buttons);
}

/** 何も無いときの文（中央に薄い字）。読ませる字なので、白い下地との差が 4.5:1 に届く 70% より薄くしない。 */
function emptyNote(text) {
  return el("p", { class: "py-6 text-center text-sm text-base-content/70", text });
}

/** その場に出す誤り。印は 1 行目の高さに留め、長い文は折り返す（トーストと同じ並び）。 */
function errorNote(text) {
  return el(
    "div",
    { class: "alert alert-soft alert-error grid-cols-[auto_minmax(0,1fr)] items-start gap-2 text-sm", role: "alert" },
    icon("bi-exclamation-circle-fill", "mt-0.5 size-4"),
    el("span", { class: "break-words", text })
  );
}

const buttonIcon = (name) => icon(name, "size-4");

/** 押している間は無効化し、結果をトーストで返すボタン。 */
/** confirm は固定文字列のほか、クリック時点の状態で文言を変えたい場合は
    関数（() => string）でも渡せる。 */
function actionButton(label, iconName, handler, { className = BTN, confirm = null } = {}) {
  const button = el("button", { class: className, type: "button" }, buttonIcon(iconName), label);
  button.addEventListener("click", async () => {
    const message = typeof confirm === "function" ? confirm() : confirm;
    if (message && !window.confirm(message)) return;
    const original = button.textContent;
    button.disabled = true;
    try {
      const result = await handler();
      if (result && result.message) toast(result.message, "success");
    } catch (error) {
      toast(error.message || "失敗しました", "danger", { duration: 6000 });
    } finally {
      button.disabled = false;
      button.textContent = original;
      button.prepend(buttonIcon(iconName));
    }
  });
  return button;
}

function rows(items, render, emptyText) {
  if (!items.length) return emptyNote(emptyText);
  return el("div", { class: LIST }, items.map(render));
}

/** 見出しの行と中身の行から、線で囲んだ表を作る（横にあふれたら箱の中で送る）。 */
function table(headings, bodyRows) {
  return el(
    "div",
    { class: TABLE_BOX },
    el("table", { class: TABLE },
       headings ? el("thead", {}, el("tr", {}, headings)) : null,
       el("tbody", {}, bodyRows))
  );
}

/** ギルドを選ぶと中身が入れ替わるチャンネル選択欄。
 *
 *  ID を手で打たせないための部品。ただし一覧を取れないとき
 *  （Bot トークン未設定・Discord 側の不調）に空のドロップダウンだけを出すと
 *  設定する手段が無くなるので、その場合は ID の手入力へ切り替える。
 *  設定パネル側 (forms/widgets.js) と同じ考え方。
 *
 *  @returns {{el: HTMLElement, value: () => string, reload: Function,
 *             setDisabled: Function, clear: Function}}
 */
function channelPicker(guildSelect, { voice = false, placeholder = "チャンネルを選択", allGuildsValue = null } = {}) {
  const select = el("select", { class: SELECT });
  const manual = input({ placeholder: "チャンネルID", inputmode: "numeric" });
  // 手入力へ切り替えた理由。空のあいだは場所を取らない（empty:hidden）
  const note = el("p", { class: "text-xs text-warning empty:hidden" });
  const box = el("div", { class: "flex flex-col gap-1.5" }, select, manual, note);

  let manualMode = false;
  let forcedDisabled = false;

  const showSelect = () => { manualMode = false; manual.hidden = true; select.hidden = false; };
  const showManual = (reason) => {
    manualMode = true;
    manual.hidden = false;
    select.hidden = true;
    note.textContent = reason;
  };
  const placeholderOnly = (text) => {
    clear(select).append(el("option", { value: "", text }));
  };

  const guildOf = () => {
    const value = guildSelect.value;
    if (!value || (allGuildsValue && value === allGuildsValue)) return "";
    return value;
  };

  async function reload() {
    note.textContent = "";
    const guildId = guildOf();
    if (!guildId) {
      showSelect();
      placeholderOnly("先にギルドを選択");
      select.disabled = true;
      return;
    }
    showSelect();
    placeholderOnly("読み込み中…");
    select.disabled = true;
    try {
      const result = await api.get(`${BASE}/channels?guild_id=${encodeURIComponent(guildId)}`);
      const list = (voice ? result.voice_channels : result.channels) || [];
      if (!list.length) {
        showManual(voice
          ? "ボイスチャンネルが見つかりませんでした。ID を直接入力できます。"
          : "テキストチャンネルが見つかりませんでした。ID を直接入力できます。");
        return;
      }
      placeholderOnly(placeholder);
      // DOM の append は配列を平坦化しない（dom.js の el() 経由とは別物）。展開して渡す。
      select.append(...list.map((c) =>
        el("option", { value: c.id, text: voice ? c.name : `# ${c.name}` })));
      select.disabled = forcedDisabled;
    } catch (error) {
      showManual(`一覧を取得できませんでした（${error.message}）。ID を直接入力できます。`);
    }
  }

  guildSelect.addEventListener("change", reload);
  placeholderOnly("先にギルドを選択");
  select.disabled = true;
  manual.hidden = true;

  return {
    el: box,
    value: () => (manualMode ? manual.value.trim() : select.value),
    reload,
    setDisabled(disabled) {
      forcedDisabled = disabled;
      select.disabled = disabled || !guildOf();
      manual.disabled = disabled;
    },
    clear() {
      select.value = "";
      manual.value = "";
    },
  };
}

/* ── 本体 ───────────────────────────────────────────────── */

export async function mount(win) {
  clear(win.body).append(loading());
  const data = await api.get(`${BASE}/overview`);

  const guildOptions = data.guilds.map((guild) =>
    el("option", { value: guild.id, text: `${guild.name}（${guild.id}）` })
  );

  // 窓の高さいっぱいをタブの中身に使う（ログが窓の半分しか映らなかった）。
  // 窓の入れ物は縦に並べる flex にして送らず、タブの中身の面だけを送る。
  win.body.dataset.fill = "";
  const logs = logsTab(win);

  const tabs = createTabs([
    { title: "送信", node: sendTab(data, guildOptions) },
    { title: "地震", node: earthquakeTab(guildOptions) },
    { title: "タスク", node: tasksTab(data), badge: data.pending_signals.length || null },
    { title: "設定", node: settingsTab(data) },
    { title: "キャッシュ", node: cacheTab(data), badge: data.cache.entries.length || null },
    { title: "通知テスト", node: notifyTab(guildOptions) },
    { title: "調査", node: lookupTab(data) },
    { title: "ログ", node: logs.node, onShow: logs.onShow },
  ]);
  // 窓 → タブ → タブの中身、と順に高さを渡す（どこか 1 つでも高さが決まらないと、ログが伸びない）。
  // 送り先（タブの中身）は溝を常に取っておく。中身が伸びて送れるようになった瞬間に、右端が飛ばないように。
  // タブの帯は送り先の外にあるので、スクロールバーの幅だけ右を空けて、右端を中身と揃える。
  tabs.el.classList.add("flex-1");
  tabs.el.firstElementChild.classList.add("mr-(--scrollbar)");
  tabs.el.lastElementChild.classList.add("overflow-y-auto", "[scrollbar-gutter:stable]");

  const bot = data.bot_user || {};
  clear(win.body).append(
    el(
      "div",
      { class: "flex min-h-0 flex-1 flex-col gap-3" },
      el(
        "div",
        { class: "flex shrink-0 items-center gap-2" },
        el("span", { class: BADGE_ERROR, text: "DEV ONLY" }),
        el("span", { class: "min-w-0 grow truncate text-xs text-base-content/70",
                     text: `${bot.global_name || bot.username || "Bot"} / ${data.guilds.length} ギルド` })
      ),
      tabs.el
    )
  );

  // guilds が0件なのは「Bot が本当にどこにも参加していない」のか
  // 「Discord API から取得できなかった」のか、見た目だけでは区別できない。
  // サーバー側が理由を返しているときは、黙って「0 ギルド」と表示しない。
  if (data.discord_error) toast(data.discord_error, "danger", { duration: 8000 });
}

/* ── 送信 ───────────────────────────────────────────────── */

function sendTab(data, guildOptions) {
  // 送信先はこのタブ共通のギルドから選ぶ。以前は ID を手打ちさせ、別枠の
  // 「チャンネルIDを調べる」でコピーする作りだったが、選ばせれば済む話だった。
  const guildSelect = el("select", { class: SELECT },
                         el("option", { value: "", text: "ギルドを選択" }),
                         guildOptions.map((o) => o.cloneNode(true)));

  const messageChannel = channelPicker(guildSelect, { placeholder: "送信先チャンネルを選択" });
  const content = el("textarea", { class: TEXTAREA, placeholder: "送信するメッセージ" });

  const messageUrl = input({ placeholder: "https://discord.com/channels/…" });
  const targetChannel = channelPicker(guildSelect, { placeholder: "転送先チャンネルを選択" });

  const newsQuery = input({ placeholder: "検索クエリ（例: 生成AI）" });
  const newsChannel = channelPicker(guildSelect, { placeholder: "送信先チャンネルを選択" });

  // 窓が広ければ、転送とニュースを横に並べる（ギルドとメッセージ送信は 2 列ぶんの幅）
  return el(
    "div",
    { class: "grid items-start gap-4 @3xl:grid-cols-2" },
    widePanel(
      "送信先ギルド",
      field("ギルド", guildSelect, "選ぶと、このタブのチャンネル一覧が入れ替わります。")
    ),
    widePanel(
      "メッセージ送信",
      field("チャンネル", messageChannel.el),
      field("内容", content),
      actions(
        actionButton("送信", "bi-send", async () => {
          const result = await api.post(`${BASE}/send-message`, {
            channel_id: messageChannel.value(), content: content.value,
          });
          content.value = "";
          return result;
        }, { className: BTN_PRIMARY, confirm: "このメッセージを送信しますか？" }))
    ),
    panel(
      "メッセージ転送",
      field("元メッセージURL", messageUrl),
      field("転送先チャンネル", targetChannel.el),
      actions(
        actionButton("転送", "bi-arrow-right", () =>
          api.post(`${BASE}/forward-message`, {
            message_url: messageUrl.value, target_channel_id: targetChannel.value(),
          })))
    ),
    panel(
      "ニュース送信テスト",
      field("検索クエリ", newsQuery),
      field("チャンネル", newsChannel.el),
      actions(
        actionButton("取得して送信", "bi-newspaper", () =>
          api.post(`${BASE}/news-send`, { query: newsQuery.value, channel_id: newsChannel.value() })))
    )
  );
}

/* ── 地震リプレイ ───────────────────────────────────────── */

const _ALL_GUILDS = "__all__";

function earthquakeTab(guildOptions) {
  const eventJson = el("textarea", { class: `${TEXTAREA} font-mono`, placeholder: "地震イベントJSON", rows: 8 });
  const historyList = el("div", { class: "flex flex-col gap-2" }, emptyNote("「直近の地震を取得」を押してください。"));

  // 送信先を必ず選ばせる（未選択のまま実行できないようにする）。
  // 全サーバー送信は一覧の最後に置いた明示的な選択肢としてだけ残す
  // ―― 誤って全サーバーへ届いて情報が錯乱するのを防ぐため。
  const guildSelect = el(
    "select",
    { class: SELECT },
    el("option", { value: "", text: "送信先のギルドを選択…" }),
    guildOptions.map((o) => o.cloneNode(true)),
    el("option", { value: _ALL_GUILDS, text: "⚠️ 全サーバーへ送信（本番相当・注意）" })
  );

  // 指定ギルドの「地震アラート」設定（チャンネル・最小震度・通知タイプ）を
  // 一切見ずに、このチャンネルへ直接送る。本番用の設定を作っていない
  // ギルドでも中身を確認できるようにする DEV 専用の抜け道。
  // 全サーバー送信を選んでいる間は「どのギルドのチャンネルか」が定まらない
  // ため使えない（disabled にして無効な組み合わせを作れなくする）。
  const channelPick = channelPicker(guildSelect, {
    placeholder: "未選択なら地震アラート設定のチャンネルへ",
    allGuildsValue: _ALL_GUILDS,
  });
  channelPick.setDisabled(true);
  guildSelect.addEventListener("change", () => {
    const off = !guildSelect.value || guildSelect.value === _ALL_GUILDS;
    channelPick.setDisabled(off);
    if (off) channelPick.clear();
  });

  const loadButton = actionButton("直近の地震を取得", "bi-arrow-clockwise", async () => {
    clear(historyList).append(loading());
    try {
      const result = await api.get(`${BASE}/earthquakes`);
      // サーバは失敗しても200で返す（理由は error に入る）。原因を画面にも出す。
      clear(historyList).append(
        !result.events.length && result.error
          ? errorNote(`取得できませんでした: ${result.error}`)
          : rows(
            result.events,
            (event) =>
              el(
                "div",
                { class: LIST_ROW },
                el("div", { class: "min-w-0 grow" },
                   el("div", { class: "truncate", text: `${event.place}（${event.scale_label}）` }),
                   el("div", { class: SUB, text: `${event.time || "-"} / M${event.magnitude ?? "-"}` })),
                el("button", {
                  class: BTN, type: "button",
                  onclick: () => { eventJson.value = event.json; toast("JSONを読み込みました", "success", { duration: 2000 }); },
                }, "選ぶ")
              ),
            "地震情報がありません。"
          )
      );
    } catch (error) {
      // ここで戻さないと、リストが「読み込み中…」のまま固まって見える
      // （ボタン側のトーストは数秒で消えるため、それだけでは気づけない）。
      clear(historyList).append(errorNote(`取得できませんでした（${error.message}）`));
      throw error;
    }
    return null;
  });

  const replayButton = actionButton(
    "リプレイをキューに追加", "bi-broadcast-pin",
    () => {
      const guildId = guildSelect.value === _ALL_GUILDS ? "" : guildSelect.value;
      const channelId = guildId ? channelPick.value() : "";
      return api.post(`${BASE}/earthquake-replay`, { event_json: eventJson.value, guild_id: guildId, channel_id: channelId });
    },
    {
      className: BTN_PRIMARY,
      confirm: () => {
        if (guildSelect.value === _ALL_GUILDS) return "この地震速報を全サーバーへ実際に通知しますか？";
        const guildLabel = guildSelect.selectedOptions[0]?.textContent || guildSelect.value;
        const channelId = channelPick.value();
        return channelId
          ? `この地震速報を「${guildLabel}」のチャンネル ${channelId} へ直接送りますか？`
              + "（地震アラート設定のチャンネル・閾値・通知タイプは無視します）"
          : `この地震速報を「${guildLabel}」へ実際に通知しますか？`;
      },
    }
  );
  // 送信先を選ぶまでは押せない（全サーバーへの誤爆をここでも防ぐ）。
  replayButton.disabled = true;
  guildSelect.addEventListener("change", () => { replayButton.disabled = !guildSelect.value; });

  // 窓が広ければ、一覧（選ぶ側）とリプレイ（送る側）を左右に並べる
  return el(
    "div",
    { class: "grid items-start gap-4 @4xl:grid-cols-2" },
    panel("直近の地震から選ぶ", el("div", { class: "flex" }, loadButton), historyList),
    panel(
      "リプレイ実行",
      field("送信先", guildSelect, "テスト用の通知を実際に送るギルドを選びます。"),
      field(
        "送信先チャンネル（DEV専用・省略可）", channelPick.el,
        "選ぶと、そのギルドの「地震アラート」設定（チャンネル・最小震度・通知タイプ）を無視して" +
        "このチャンネルへ直接送ります。本番用の設定を作っていないギルドでも見た目を確認できます。"
      ),
      field("イベントJSON", eventJson, "earthquake / hypocenter キーを含む P2PQuake 形式の JSON。"),
      actions(replayButton)
    )
  );
}

/* ── タスク ─────────────────────────────────────────────── */

function tasksTab(data) {
  const pendingEl = el("div", { class: "flex flex-col gap-2" });

  function renderPending(signals) {
    clear(pendingEl).append(
      signals.length
        ? el("div", { class: LIST }, signals.map((name) =>
            el("div", { class: LIST_ROW }, icon("bi-hourglass-split", "size-4 text-base-content/70"),
               el("span", { class: "min-w-0 grow truncate font-mono text-xs", text: name }),
               el("span", { class: BADGE_INFO, text: "待機中" }))))
        : emptyNote("待機中のシグナルはありません。")
    );
  }
  renderPending(data.pending_signals);

  const taskRows = Object.entries(data.tasks).map(([task, label]) =>
    el("tr", {},
       el("td", { text: label }),
       // 操作の列は中身（ボタン）の幅だけ取る。日本語はどこでも折り返せるので、ボタンの字を折らせない
       el("td", { class: "w-0 whitespace-nowrap text-right" },
          actionButton("実行", "bi-play-fill", async () => {
            const result = await api.post(`${BASE}/signal/${task}`, {});
            renderPending(result.pending_signals || []);
            return result;
          }, { confirm: `「${label}」を実行しますか？` })))
  );

  return el(
    "div",
    { class: "grid items-start gap-4 @3xl:grid-cols-2" },
    panel("待機中のシグナル", pendingEl),
    panel("タスクを実行", table(null, taskRows))
  );
}

/* ── ギルド設定 ─────────────────────────────────────────── */

function settingsTab(data) {
  const viewer = el("pre", { class: `${VIEWER} max-h-80`, hidden: true });
  const filePicker = el("input", { type: "file", accept: "application/json", hidden: true });

  async function show(guildId) {
    viewer.hidden = false;
    showFailure(false);
    viewer.textContent = "読み込み中…";
    // 取れているあいだだけ guildId を持たせる。ここで消しておかないと、
    // 前回表示していた別ギルドの成功状態が残ったまま「書き出し」に
    // 「取得できた」と誤解させてしまう。
    delete viewer.dataset.guildId;
    try {
      const result = await api.get(`${BASE}/settings/${guildId}`);
      viewer.textContent = JSON.stringify(result.settings, null, 2);
      viewer.dataset.guildId = guildId;
    } catch (error) {
      viewer.textContent = `取得できませんでした（${error.message}）`;
      showFailure(true);
    }
  }

  /* 取れなかったときは、同じ面に誤りの色で出し、文は折り返す（JSON は折り返さずに横へ送る）。 */
  function showFailure(failed) {
    viewer.classList.toggle("text-error", failed);
    viewer.classList.toggle("whitespace-pre-wrap", failed);
    viewer.classList.toggle("whitespace-pre", !failed);
  }

  function download(guildId) {
    const blob = new Blob([viewer.textContent], { type: "application/json" });
    const link = el("a", { href: URL.createObjectURL(blob), download: `guild_${guildId}.json` });
    document.body.append(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(link.href);
  }

  let importTarget = null;
  filePicker.addEventListener("change", async () => {
    const file = filePicker.files?.[0];
    if (!file || !importTarget) return;
    try {
      const settings = JSON.parse(await file.text());
      const result = await api.post(`${BASE}/settings/${importTarget}/import`, { settings });
      toast(result.message, "success");
      show(importTarget);
    } catch (error) {
      toast(`インポートに失敗しました（${error.message}）`, "danger", { duration: 6000 });
    } finally {
      filePicker.value = "";
      importTarget = null;
    }
  });

  const list = rows(
    data.settings_guild_ids,
    (guildId) => {
      const guild = data.guilds.find((g) => g.id === guildId);
      // 狭い窓では、ボタンの 3 つ組を名前の下の行へ回す
      return el(
        "div",
        { class: "flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2" },
        el("div", { class: "min-w-0 grow basis-40" },
           el("div", { class: "truncate", text: guild ? guild.name : "（Bot 不参加）" }),
           el("div", { class: MONO_SUB, text: guildId })),
        el(
          "div",
          { class: "flex shrink-0 gap-2" },
          el("button", { class: BTN, type: "button", onclick: () => show(guildId) }, "表示"),
          el("button", {
            class: BTN, type: "button",
            onclick: async () => {
              await show(guildId);
              // 取得に失敗していたら、エラー文言そのものを「設定」として
              // ダウンロードさせてしまわないよう書き出しを取りやめる。
              if (viewer.dataset.guildId === guildId) download(guildId);
              else toast("設定を取得できなかったため、書き出しを中止しました。", "danger");
            },
          }, "書き出し"),
          el("button", {
            class: BTN_DANGER, type: "button",
            onclick: () => {
              if (!window.confirm(`ギルド ${guildId} の設定をファイルで置き換えますか？（元に戻せません）`)) return;
              importTarget = guildId;
              filePicker.click();
            },
          }, "取り込み")
        )
      );
    },
    "保存された設定がありません。"
  );

  return el("div", { class: "flex flex-col gap-4" }, panel("ギルド設定", list, filePicker, viewer));
}

/* ── キャッシュ ─────────────────────────────────────────── */

function cacheTab(data) {
  const listEl = el("div", { class: "flex flex-col gap-2" });

  function render(entries) {
    clear(listEl).append(
      entries.length
        ? table(
          [
            el("th", { text: "タイトル" }),
            el("th", { text: "状態" }),
            el("th", {}, el("span", { class: "sr-only", text: "削除" })),
          ],
          entries.map((entry) =>
            el(
              "tr",
              {},
              // 大きさとギルドは、題の下に小さく添える（狭い窓でも、状態と削除のボタンが横にはみ出さないように）。
              // 表の枠は max-width を見ないので、題は中に置いた箱で切り詰める。
              el("td", {},
                 el("div", { class: "max-w-36 truncate @md:max-w-72 @2xl:max-w-xl", text: entry.title }),
                 el("div", { class: `wrap-anywhere ${SUB}`, text: `${entry.size_mb} MB / guild:${entry.guild_id || "-"}` })),
              el("td", {}, entry.expired
                ? el("span", { class: BADGE_ERROR, text: "期限切れ" })
                : el("span", { class: BADGE_SUCCESS, text: "有効" })),
              el("td", { class: "w-0 whitespace-nowrap text-right" },
                 el("button", {
                   class: "btn btn-sm btn-circle btn-error btn-soft max-md:size-10", type: "button", title: "削除", "aria-label": "削除",
                   onclick: async () => {
                     if (!window.confirm("このキャッシュを削除しますか？")) return;
                     try {
                       const result = await api.del(`${BASE}/cache/${encodeURIComponent(entry.token)}`);
                       render(result.entries || []);
                       toast(result.message, "success");
                     } catch (error) {
                       toast(`削除に失敗しました（${error.message}）`, "danger");
                     }
                   },
                 }, icon("bi-trash", "size-4")))
            )
          )
        )
        : emptyNote("キャッシュはありません。")
    );
  }
  render(data.cache.entries);

  return el(
    "div",
    { class: "flex flex-col gap-4" },
    panel(
      "DJAudio キャッシュ",
      el("div", { class: "flex flex-wrap items-center gap-2" },
         el("span", { class: `grow ${SUB}`, text: `期限切れ ${data.cache.expired} 件` }),
         actionButton("期限切れを掃除", "bi-trash", async () => {
           const result = await api.post(`${BASE}/cache/purge`, {});
           render(result.entries || []);
           return result;
         }, { className: BTN_DANGER, confirm: "期限切れキャッシュをすべて削除しますか？" })),
      listEl
    )
  );
}

/* ── 通知テスト ─────────────────────────────────────────── */

function notifyTab(guildOptions) {
  const guildSelect = el("select", { class: SELECT },
                         el("option", { value: "", text: "ギルドを選択" }), guildOptions.map((o) => o.cloneNode(true)));

  // 指定すると、そのギルドの本番用チャンネル設定（ウェルカム / VC通知）を
  // 一切見ずに直接そこへ送る。設定していないギルドでもテストできるように
  // する DEV 専用の抜け道（地震リプレイと同じ考え方）。ギルド未選択の間は
  // 「どのギルドのチャンネルか」が定まらないため使えない。
  const channelPick = channelPicker(guildSelect, { placeholder: "未選択なら設定済みチャンネルへ" });
  channelPick.setDisabled(true);
  guildSelect.addEventListener("change", () => {
    const off = !guildSelect.value;
    channelPick.setDisabled(off);
    if (off) channelPick.clear();
  });

  const send = (kind) => () => {
    const channelId = guildSelect.value ? channelPick.value() : "";
    return api.post(`${BASE}/test-notify/${kind}`, { guild_id: guildSelect.value, channel_id: channelId });
  };

  // 通知を出す機能はここに全部並べる。以前はウェルカムとVC通知しか無く、
  // 残りは「本番で誰かが参加/退出するまで確かめられない」状態だった。
  const kinds = [
    ["welcome",        "ウェルカム",        "bi-person-plus"],
    ["goodbye",        "お別れ",            "bi-person-dash"],
    ["vc",             "VC通知",            "bi-mic"],
    ["logging",        "ログ出力",          "bi-journal-text"],
    ["sticky",         "スティッキー",      "bi-pin-angle"],
    ["reaction_roles", "リアクションロール", "bi-emoji-smile"],
    ["tts",            "読み上げ",          "bi-volume-up"],
  ];

  return el(
    "div",
    { class: "flex flex-col gap-4" },
    panel(
      "通知テスト",
      field("対象ギルド", guildSelect, "設定済みのチャンネルへテスト通知を送ります。"),
      field("送信先チャンネル（DEV専用・省略可）", channelPick.el,
            "指定すると、その機能のチャンネル設定を無視してこのチャンネルへ直接送ります。"),
      el("div", { class: "flex flex-wrap gap-2" },
         kinds.map(([kind, label, iconName]) => actionButton(label, iconName, send(kind)))),
      el("p", { class: SUB, text:
        "スティッキー・リアクションロール・読み上げは、設定が無い場合でも" +
        "「設定が無いので本番でも何も起きない」ことをその場に返します。" }),
      el("p", { class: SUB, text:
        "リアクションロールと読み上げは、送信先チャンネルを指定してください" +
        "（どちらも、機能の側に送り先のチャンネルの設定がありません）。" })
    )
  );
}

/* ── 調査（ユーザー / スティッキー / 環境変数） ───────────── */

function lookupTab(data) {
  const userId = input({ class: "input input-sm max-md:input-md min-w-0 flex-1", placeholder: "ユーザーID", inputmode: "numeric" });
  // 結果が無いあいだは場所を取らない（empty:hidden）
  const userResult = el("div", { class: "flex flex-col gap-2 empty:hidden" });

  const lookup = actionButton("調べる", "bi-search", async () => {
    clear(userResult).append(loading());
    try {
      const user = await api.get(`${BASE}/user?user_id=${encodeURIComponent(userId.value.trim())}`);
      clear(userResult).append(
        el("div", { class: "flex flex-wrap items-center gap-3 rounded-box border border-base-300 px-3 py-2" },
           user.avatar_url
             ? el("img", { class: "size-10 shrink-0 rounded-full", src: user.avatar_url, alt: "" })
             : el("span", { class: "grid size-10 shrink-0 place-items-center rounded-full bg-base-200" },
                  icon("bi-person", "size-5 text-base-content/70")),
           el("div", { class: "min-w-0 grow" },
              el("div", { class: "truncate", text: user.global_name || user.username || "-" }),
              el("div", { class: MONO_SUB, text: user.id })),
           user.bot ? el("span", { class: BADGE, text: "BOT" }) : null,
           el("span", { class: SUB, text: `作成 ${user.created_at}` }))
      );
    } catch (error) {
      clear(userResult).append(errorNote(error.message));
    }
    return null;
  });

  // 名前は "_" の後ろで折り返せるようにする（狭い窓で、長い名前が表を横にはみ出させないように）。
  // <wbr> は字ではないので、写して貼った名前は元のまま。
  const breakableKey = (key) =>
    String(key).split("_").map((part, index, parts) => (index < parts.length - 1 ? [`${part}_`, el("wbr")] : part));
  // 値は、サーバーが伏せた形（秘密は先頭だけ残して * に置き換えたもの）をそのまま出す。
  // 値の列の幅の上限は窓の幅ごとに決める。スマホ幅（窓が @sm 未満）で 96px 取ると、表が枠から横にあふれた
  const envRows = data.env_rows.map((row) =>
    el("tr", {},
       el("td", { class: "font-mono text-xs" }, breakableKey(row.key)),
       el("td", {}, el("div", { class: `max-w-16 truncate @sm:max-w-24 @md:max-w-40 @2xl:max-w-72 ${MONO_SUB}`,
                                text: row.value || "—" })),
       el("td", {}, el("span", {
         class: row.status === "missing" ? BADGE_ERROR : row.status === "set" ? BADGE_SUCCESS : BADGE,
         text: row.status === "set" ? "設定済み" : row.status === "default" ? "既定値" : "未設定",
       })))
  );

  const stickyRows = rows(
    data.stickies,
    (sticky) =>
      el("div", { class: LIST_ROW },
         el("div", { class: "min-w-0 grow" },
            el("div", { class: "truncate", text: sticky.content || "(空)" }),
            el("div", { class: MONO_SUB, text: `guild:${sticky.guild_id} / ch:${sticky.channel_id}` })),
         sticky.pending_delete ? el("span", { class: BADGE_ERROR, text: "削除保留" }) : null),
    "スティッキーはありません。"
  );

  return el(
    "div",
    { class: "flex flex-col gap-4" },
    panel("ユーザーを調べる",
          el("div", { class: "flex items-center gap-2" }, userId, lookup),
          userResult),
    panel("環境変数", table(
      [el("th", { text: "名前" }), el("th", { text: "値" }), el("th", { text: "状態" })],
      envRows
    )),
    panel("全ギルドのスティッキー", stickyRows)
  );
}

/* ── ログ ───────────────────────────────────────────────── */

/* 重大度から色の class へ。JSONL では level がそのまま入っているが、JSONL が
   まだ無いプロセス（旧いコンテナ、初回起動）ではテキストを正規表現で割るので
   両方に要る。class は完全な名前で並べる（Tailwind が拾えるように）。
   INFO は地の字のまま（いちばん多い行を色で塗ると、色の付いた行が目立たなくなる）。
   DEBUG と時刻は薄くするが、読ませる字なので 70% より薄くしない（60% は白い下地との差が 4.5:1 に届かない）。 */
const LOG_LEVEL = /\b(CRITICAL|ERROR|WARNING|WARN|INFO|DEBUG)\b/;
const LEVEL_CLASS = {
  CRITICAL: "text-error", ERROR: "text-error", WARNING: "text-warning", WARN: "text-warning",
  INFO: "", DEBUG: "text-base-content/70",
};
/* JSONL のカテゴリの列の色。重大度の色が無い行（INFO など）は info の色にして、列を目で縦に追えるようにする。 */
const CATEGORY_CLASS = {
  CRITICAL: "text-error", ERROR: "text-error", WARNING: "text-warning", WARN: "text-warning",
  DEBUG: "text-base-content/70",
};

const LOG_SOURCES = [["bot", "Bot"], ["admin", "管理画面"], ["web", "公開サイト"], ["cdn", "CDN"]];
const LOG_LEVELS = ["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"];

/* テキストログ（JSONL が無いときの退避経路）の描画。
   形式は "2026-08-24 03:00:00 [ERROR] [security] logger: 本文"。level が読めない行
   （例外のスタックトレースなど）は、直前の行の色を引き継いで1つのまとまりに見せる。
   行は折り返さない（入れ物の <pre> が横に送る）。 */
function renderLogLines(target, lines) {
  let carried = "";
  const nodes = lines.map((line) => {
    const level = LOG_LEVEL.exec(line.slice(0, 80));
    if (level) carried = LEVEL_CLASS[level[1].toUpperCase()] ?? "";
    return el("div", { class: carried, text: line || " " });
  });
  clear(target).append(...nodes);
}

/* JSONL の描画。時刻・カテゴリ・本文を列に分けるので、テキストと違って
   「直前の色を引き継ぐ」小細工が要らない（例外は同じ1件の中に入っている）。
   grid にしてあるのは、本文が複数行（例外のスタックトレース）になっても
   時刻とカテゴリの列が崩れないため。本文だけ折り返す（pre-wrap でないと、例外の改行が消える）。 */
function renderLogRows(target, rows) {
  const nodes = rows.map((row) => {
    const body = row.exc ? `${row.message}\n${row.exc}` : row.message || "";
    return el(
      "div",
      { class: `grid grid-cols-[6.5em_8.5em_minmax(0,1fr)] items-baseline gap-x-2.5 ${LEVEL_CLASS[row.level] ?? ""}`.trim() },
      // 日付は捨てて時刻だけ出す。末尾を追いかける使い方では、同じ日付が
      // 全行に並ぶだけで本文を押し出す。
      el("span", { class: "text-base-content/70 tabular-nums", text: String(row.time || "").slice(11, 23) }),
      // カテゴリは幅を固定して、目で縦に追えるようにする。はみ出す長い名前は省略する
      // ——折り返すと、その1件だけ行の高さが変わって走査しづらくなる。
      el("span", { class: `truncate ${CATEGORY_CLASS[row.level] ?? "text-info"}`,
                   text: row.category || "-", title: row.logger || "" }),
      el("span", { class: "whitespace-pre-wrap wrap-anywhere", text: body })
    );
  });
  clear(target).append(...nodes);
}

/* カテゴリの選択肢を入れ替える。いま選んでいる値は、サーバーが返した一覧に
   無くても残す——絞り込んだ結果その窓に1件も無いだけ、という状況で選択が
   勝手に「すべて」へ戻ると、絞ったつもりのまま全件を見ることになる。 */
function syncCategoryOptions(select, categories) {
  const chosen = select.value;
  const wanted = ["", ...categories, ...(chosen && !categories.includes(chosen) ? [chosen] : [])];
  const current = Array.from(select.options).map((o) => o.value);
  if (current.length === wanted.length && current.every((v, i) => v === wanted[i])) return;
  clear(select).append(
    ...wanted.map((value) => el("option", { value, text: value || "すべてのカテゴリ" }))
  );
  select.value = chosen;
}

const REFRESH_MS = 5000;
const SEARCH_DEBOUNCE_MS = 400;

// 道具の帯の選択欄。幅は中身に合わせ、狭くなりすぎないように下限を置く。
// スマホ幅では欄が中の段に大きくなって行が割れるので、割れた行の残りの幅まで伸ばす（右に半端な隙間を残さない。
// 中身の幅のままだと、中の段の選択欄は字と ▾ がくっつく）
const LOG_SELECT = "select select-sm max-md:select-md w-auto min-w-30 max-md:grow";

/**
 * ログ表示。開いた時点で自動で読み込み、開いている間だけ一定間隔で追いかける。
 * @returns {{node: HTMLElement, onShow: () => void}}
 */
function logsTab(win) {
  const source = el("select", { class: LOG_SELECT, "aria-label": "ログの種類" },
                    ...LOG_SOURCES.map(([value, text]) => el("option", { value, text })));
  const level = el("select", { class: LOG_SELECT, "aria-label": "重大度" },
                   ...LOG_LEVELS.map((value) => el("option", { value, text: value === "DEBUG" ? "すべて" : `${value} 以上` })));
  const category = el("select", { class: LOG_SELECT, "aria-label": "カテゴリ" },
                      el("option", { value: "", text: "すべてのカテゴリ" }));
  // 検索だけはほかの入力より広く取る（狭いと語の途中までしか見えない）
  const search = el("input", { class: "input input-sm max-md:input-md w-45 max-md:grow", type: "search",
                               placeholder: "本文を検索" });
  const lines = el("input", { class: "input input-sm max-md:input-md w-21", type: "number", value: "500", min: "10",
                              max: "1000", "aria-label": "行数" });
  const follow = el("input", { class: "checkbox checkbox-sm max-md:checkbox-md checkbox-primary rounded-md",
                               type: "checkbox", checked: true });
  const output = el("pre", { class: `${VIEWER} min-h-30 flex-1`, text: "読み込み中…" });
  const status = el("span", { class: "ml-auto whitespace-nowrap text-xs text-base-content/70 tabular-nums" });

  let busy = false;
  let timer = null;
  let searchTimer = null;
  // タブを開いた最初の1回が失敗すると、output は初期値の「読み込み中…」の
  // ままになる。status（小さな隅の文字）だけでは気づきにくく、いつまでも
  // 読み込み中に見えてしまうので、まだ一度も表示できていないときだけ
  // output 側にも失敗を出す（表示済みのログを定期更新の失敗で消しはしない）。
  let loaded = false;

  /* 絞り込みの3つは JSONL があるときだけ意味がある。テキストへ倒れている
     間は、押しても何も変わらない操作を出しておかない。 */
  function setFilterEnabled(enabled) {
    for (const control of [level, category, search]) control.disabled = !enabled;
  }

  function query() {
    const params = new URLSearchParams({
      source: source.value,
      lines: String(lines.value || 500),
      level: level.value,
      category: category.value,
      q: search.value.trim(),
    });
    return `${BASE}/logs?${params}`;
  }

  async function load({ quiet = false } = {}) {
    if (busy) return;
    busy = true;
    try {
      const result = await api.get(query());
      // 読んでいる途中で下へ飛ばされると邪魔なので、いちばん下に居るときだけ追尾する
      const atBottom = output.scrollHeight - output.scrollTop - output.clientHeight < 24;
      setFilterEnabled(result.structured);
      if (result.structured) {
        syncCategoryOptions(category, result.categories || []);
        if (result.rows.length) renderLogRows(output, result.rows);
        else clear(output).append(el("div", { class: "text-base-content/70", text: "（条件に合う記録がありません）" }));
        status.textContent =
          `${result.rows.length} / ${result.matched} 件（${result.scanned} 行を走査${result.truncated ? "・上限まで" : ""}）` +
          `・${new Date().toLocaleTimeString("ja-JP")} 更新`;
      } else {
        if (result.lines.length) renderLogLines(output, result.lines);
        else clear(output).append(el("div", { class: "text-base-content/70", text: "（空です）" }));
        status.textContent = `${result.lines.length} 行・JSONL なし・${new Date().toLocaleTimeString("ja-JP")} 更新`;
      }
      if (atBottom) output.scrollTop = output.scrollHeight;
      loaded = true;
    } catch (error) {
      status.textContent = `読み込めません（${error.message}）`;
      // 入れ物はログのために折り返さない（whitespace-pre）。誤りの文は、狭い窓でも読めるように折り返す
      if (!loaded) {
        clear(output).append(el("div", { class: "whitespace-pre-wrap wrap-anywhere text-error",
                                         text: `読み込めませんでした（${error.message}）` }));
      }
      if (!quiet) toast(error.message, "danger");
    } finally {
      busy = false;
    }
  }

  // タブの中身の高さいっぱいに広げ、ログの面（output）だけが伸び縮みする
  const node = el(
    "div",
    { class: "flex h-full min-h-0 flex-col" },
    el(
      "section",
      { class: "card card-border border-base-300 min-h-0 flex-1 bg-base-100" },
      el(
        "div",
        { class: "card-body min-h-0 gap-3 p-4" },
        el("h2", { class: PANEL_TITLE, text: "ログ" }),
        el("div", { class: "flex shrink-0 flex-wrap items-center gap-2" },
           source,
           level,
           category,
           search,
           lines,
           // 行のどこを押しても切り替わるので、スマホ幅では行の高さを押せる大きさ（40px）にする
           el("label", { class: "flex shrink-0 cursor-pointer items-center gap-2 text-sm whitespace-nowrap max-md:min-h-10" },
              follow, el("span", { text: "自動更新" })),
           actionButton("再読み込み", "bi-arrow-clockwise", () => load().then(() => null)),
           status),
        output
      )
    )
  );

  // タブが表に出ている間だけ動かす。裏に居るとき・窓を閉じたあとは何もしない。
  timer = window.setInterval(() => {
    if (!follow.checked || node.hidden || document.hidden || !node.isConnected) return;
    load({ quiet: true });
  }, REFRESH_MS);
  win.addCleanup(() => {
    window.clearInterval(timer);
    window.clearTimeout(searchTimer);
  });

  for (const control of [source, level, category, lines]) {
    control.addEventListener("change", () => load());
  }
  // 1文字ごとに叩くと、20/minute のレート制限に自分で当たる。
  search.addEventListener("input", () => {
    window.clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => load(), SEARCH_DEBOUNCE_MS);
  });

  return { node, onShow: () => load({ quiet: true }) };
}
