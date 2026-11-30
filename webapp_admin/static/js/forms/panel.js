/* スキーマ（/admin/api/apps/{id}）からウィンドウの中身を描く。

   保存は明示保存。変更された項目だけを PUT し、結果はその応答で画面に反映する
   （リダイレクトもリロードもしない）。追加・削除だけは即時実行する。

   見た目（Tailwind と daisyUI）:
     窓の中身 … 送る面（節を縦に並べる。宣言がタブならタブ）と、その下に留まる保存の帯
     節       … 線で囲むカード（card card-border）。見出しの帯と、入力の行を並べる本体
     一覧     … daisyUI の list（行ごとに 編集・削除）。追加の入力は地を変えた面に置き、窓が広ければ横に並べる
     確かめ   … <dialog class="modal">（下の confirmDialog） */

import * as api from "../lib/api.js";
import { el, icon, clear, loading } from "../lib/dom.js";
import { toast } from "../lib/toast.js";
import { createTabs } from "../lib/tabs.js";
import { createWidget } from "./widgets.js";

/* checklist（複数選択）は「どれが選ばれているか」という集合であって、並び順に
   意味は無い。並び順まで比べると、サーバー側の順序がたまたま変われば
   （例: dict の元が frozenset で、文字列ハッシュのランダム化により反復順序が
   起動のたびに変わる）、中身が同じでも「変更あり」と誤検知し続け、保存しても
   ずっと未保存のまま、という不具合になる。配列同士は集合として比べる。 */
function same(a, b) {
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false;
    const bSet = new Set(b);
    return a.every((v) => bSet.has(v));
  }
  return JSON.stringify(a ?? null) === JSON.stringify(b ?? null);
}

/* 確かめのダイアログ。window.confirm() と同じく、はい（true）・いいえ（false）を返す（Promise で）。

   window.confirm() はブラウザが描く箱で、画面の見た目に揃えられない。daisyUI の modal を <dialog> で出す
   （showModal() は最上層に出るので窓の中に閉じ込められず、フォーカスを中に留める・Esc で閉じるはブラウザがする）。
   Esc・外を押す・「キャンセル」は、いいえ。最初のフォーカスは実行のボタンに置く（window.confirm() で Enter が
   OK になるのと同じ操作のしかたにする）。
   lib/ に確かめの口が無いので、ここに置いている（ほかの画面も使うなら lib/ へ移すとよい）。 */
let dialogSequence = 0;

/* ボタンの大きさ。パソコンでは窓の中の決まり（小さめの段）、スマホの幅（md 未満）では指で押せる中の段（40px）。
   アイコンだけの丸いボタンは、スマホの幅で 40px の丸にする。 */
const BUTTON = "btn btn-sm max-md:btn-md";
const ICON_BUTTON = "btn btn-sm btn-circle max-md:size-10";

function confirmDialog(message, confirmLabel) {
  return new Promise((resolve) => {
    const messageId = `panel-confirm-${++dialogSequence}`;
    const dialog = el(
      "dialog",
      { class: "modal", "aria-labelledby": messageId },
      el(
        "form",
        { method: "dialog", class: "modal-box max-w-sm" },
        el("p", { class: "text-sm", id: messageId, text: message }),
        el(
          "div",
          { class: "modal-action" },
          el("button", { class: BUTTON, type: "submit", value: "" }, "キャンセル"),
          el("button", { class: `${BUTTON} btn-error`, type: "submit", value: "ok", autofocus: true }, confirmLabel)
        )
      ),
      // 外（幕）を押したら閉じる。キーボードでは Esc と「キャンセル」があるので、Tab では止めない
      el("form", { method: "dialog", class: "modal-backdrop" },
         el("button", { type: "submit", value: "", tabindex: "-1" }, "閉じる"))
    );
    dialog.addEventListener("close", () => {
      resolve(dialog.returnValue === "ok");
      dialog.remove();
    }, { once: true });
    document.body.append(dialog);
    dialog.showModal();
  });
}

export async function mountPanel(win, app) {
  win.body.replaceChildren(loading());
  const schema = await api.get(`/admin/api/apps/${app.id}`);
  if (schema.kind === "custom") {
    await mountCustom(win, schema);
    return;
  }
  renderPanel(win, schema);
}

/** スキーマから描けない画面の描画先を、パネルの client 宣言で振り分ける。 */
async function mountCustom(win, schema) {
  if (schema.client && schema.client !== "iframe") {
    const module = await import(`../apps/${schema.client}.js`);
    module.mount(win, schema);
    return;
  }
  mountLegacy(win, schema);
}

/** 未移行の画面（ユーザー状態監査・開発者パネル）は既存ページを埋め込む。 */
function mountLegacy(win, schema) {
  win.body.dataset.plain = "";
  win.body.replaceChildren(
    el("iframe", { class: "block size-full border-0 bg-base-100", src: schema.path, title: schema.title,
                   loading: "eager" })
  );
}

/* 保存の帯の、状態の文の見た目。保存に失敗した印は、次に保存を押すまで残る（未保存の件数の文に戻っても赤のまま）。 */
const STATUS_CLASS = {
  idle: "min-w-0 truncate text-sm text-base-content/70",
  dirty: "min-w-0 truncate text-sm font-medium text-warning",
  failed: "min-w-0 truncate text-sm font-medium text-error",
};

function renderPanel(win, schema) {
  const url = `/admin/api/apps/${schema.id}`;
  const widgets = new Map();
  const baseline = { ...schema.values };

  /* 中身と保存バーを分ける。

     以前は保存バーも中身と一緒に流れていて、position:sticky で下に貼り付けて
     いた。すると開いた直後から、画面に入りきらない項目の上にバーが重なる
     （実測で「クールダウン（秒）」の見出しごと 22px、その欄が 48px 隠れていた）。
     しかも本体の下パディング 15px ぶんだけバーが浮くので、その隙間から隠れた
     欄が覗く。「途中で切れている」ように見えるのはこれ。

     送るのは中身だけにして、保存バーは下に置いたままにする。窓の中身の入れ物（win.body）は、余白を無くし
     （data-plain）、縦に並べて入れ物そのものは送らない（data-fill）。余白は送る面の側に持たせる
     （スクロールバーが窓の右端に来るように）。
     送る面には溝を常に確保しておく（[scrollbar-gutter:stable]。項目が増えて縦に溢れた瞬間に、右端が
     飛ばないように）。 */
  const scroller = el("div", { class: "min-h-0 flex-1 overflow-y-auto p-4 [scrollbar-gutter:stable]" });
  const sections = schema.sections.map((section) =>
    renderSection(section, schema, widgets, () => onChange())
  );

  if (schema.layout === "tabs" && sections.length > 1) {
    scroller.append(
      createTabs(schema.sections.map((section, index) => ({ title: section.title, node: sections[index] }))).el
    );
  } else {
    scroller.append(el("div", { class: "flex flex-col gap-4" }, sections));
  }

  /* ── 保存バー ─────────────────────────────────────────── */
  const status = el("span", { class: STATUS_CLASS.idle, text: "変更はありません" });
  const saveButton = el("button", { class: `${BUTTON} btn-primary`, type: "button", disabled: true },
                        icon("bi-check-lg", "size-4"), "保存");
  const discardButton = el("button", { class: BUTTON, type: "button", disabled: true }, "変更を破棄");
  const hasFields = widgets.size > 0;
  let statusDirty = false;
  let statusFailed = false;

  function paintStatus() {
    status.className = statusFailed ? STATUS_CLASS.failed : statusDirty ? STATUS_CLASS.dirty : STATUS_CLASS.idle;
  }

  win.body.dataset.plain = "";
  win.body.dataset.fill = "";
  clear(win.body).append(scroller);
  if (hasFields) {
    /* 帯は送る面の外にあるので、送る面のスクロールバーの幅だけ、中身を内側へ寄せる（右端を節のカードと
       揃える。--scrollbar は lib/dom.js の measureScrollbar が測る）。線と地は窓の端まで引く。 */
    win.body.append(
      el(
        "div",
        { class: "shrink-0 border-t border-base-300 bg-base-100 px-4 py-3" },
        el("div", { class: "mr-(--scrollbar) flex items-center gap-2" },
           status, el("span", { class: "grow" }), discardButton, saveButton)
      )
    );
  }

  // 値を読めなかった項目（services 側の失敗）は、既定値に見えてしまうので明示する
  for (const [key, message] of Object.entries(schema.errors || {})) {
    widgets.get(key)?.setError(`現在の値を読み取れませんでした（${message}）`);
  }

  function changedKeys() {
    return [...widgets.keys()].filter((key) => !same(widgets.get(key).get(), baseline[key]));
  }

  function applyEnabledWhen() {
    for (const [, widget] of widgets) {
      const dependency = widget.field.enabled_when;
      if (!dependency) continue;
      const source = widgets.get(dependency);
      if (source) widget.setEnabled(Boolean(source.get()));
    }
  }

  function onChange() {
    const dirty = changedKeys();
    saveButton.disabled = dirty.length === 0;
    discardButton.disabled = dirty.length === 0;
    statusDirty = dirty.length > 0;
    paintStatus();
    status.textContent = dirty.length ? `未保存の変更 ${dirty.length} 件` : "変更はありません";
    win.setDirty(dirty.length > 0);
    applyEnabledWhen();
  }

  function applyResult(payload) {
    const saved = new Set(payload.saved || []);
    const errors = payload.errors || {};
    const dirtyBefore = new Set(changedKeys());

    for (const [key, widget] of widgets) {
      if (errors[key]) {
        widget.setError(errors[key]);
        continue;
      }
      widget.setError("");
      if (payload.values && key in payload.values) {
        baseline[key] = payload.values[key];
        if (saved.has(key) || !dirtyBefore.has(key)) widget.set(payload.values[key]);
      }
    }
    onChange();
  }

  async function save() {
    const dirty = changedKeys();
    if (!dirty.length) return;

    const values = {};
    for (const key of dirty) values[key] = widgets.get(key).get();

    saveButton.disabled = true;
    statusFailed = false;
    paintStatus();
    status.textContent = "保存中…";

    try {
      const result = await api.put(url, { values });
      applyResult(result);
      toast(`${result.saved.length} 件を保存しました`, "success");
    } catch (error) {
      if (error.status === 422 && error.payload) {
        applyResult(error.payload);
        statusFailed = true;
        paintStatus();
        toast("保存できなかった項目があります。内容を確認してください。", "danger");
      } else {
        statusFailed = true;
        paintStatus();
        status.textContent = "保存に失敗しました";
        toast(`保存に失敗しました（${error.message}）`, "danger");
      }
      onChange();
    }
  }

  saveButton.addEventListener("click", save);
  discardButton.addEventListener("click", () => {
    for (const [key, widget] of widgets) {
      widget.set(baseline[key]);
      widget.setError("");
    }
    onChange();
  });

  win.beforeClose = async () => {
    if (!changedKeys().length) return true;
    return confirmDialog("未保存の変更があります。破棄して閉じますか？", "破棄して閉じる");
  };

  applyEnabledWhen();
  onChange();
}

function renderSection(section, schema, widgets, onChange) {
  const body = el("div", { class: "flex flex-col gap-4 p-4" });

  for (const field of section.fields) {
    const widget = createWidget(field, schema.values[field.key], schema.choices || {});
    widget.onInput(onChange);
    widgets.set(field.key, widget);
    body.append(widget.el);
  }

  for (const collection of section.collections) {
    body.append(renderCollection(collection, schema));
  }

  return el(
    "section",
    { class: "card card-border border-base-300 bg-base-100" },
    el(
      "div",
      { class: "flex flex-col gap-0.5 border-b border-base-300 px-4 py-3" },
      el("h2", { class: "text-sm font-semibold", text: section.title }),
      section.help ? el("p", { class: "text-xs text-base-content/70", text: section.help }) : null
    ),
    body
  );
}

/* ── コレクション（追加・削除は即時実行） ─────────────────── */

function labelFor(field, value, choices) {
  if (value === null || value === undefined || value === "") return "未設定";
  const options = Array.isArray(field.choices)
    ? field.choices
    : field.choice_source
      ? choices[field.choice_source] || []
      : [];
  const hit = options.find((option) => option.value === String(value));
  return hit ? hit.label : String(value);
}

function renderCollection(collection, schema) {
  const url = `/admin/api/apps/${schema.id}/collections/${collection.key}`;
  const choices = schema.choices || {};
  const listEl = el("div");
  const countChip = el("span", { class: "badge badge-sm badge-soft shrink-0" });
  let items = schema.collections?.[collection.key] || [];
  let editingId = null;

  const formWidgets = collection.fields.map((field) => createWidget(field, null, choices));
  const submitButton = el("button", { class: `${BUTTON} btn-primary`, type: "button" },
                          icon("bi-plus-lg", "size-4"), "追加");
  const cancelButton = el("button", { class: BUTTON, type: "button", hidden: true }, "取消");

  function resetForm() {
    editingId = null;
    for (const widget of formWidgets) {
      widget.set(widget.field.default ?? null);
      widget.setError("");
    }
    submitButton.replaceChildren(icon("bi-plus-lg", "size-4"), document.createTextNode("追加"));
    cancelButton.hidden = true;
  }

  function startEdit(item) {
    editingId = String(item[collection.id_key] ?? item.id);
    for (const widget of formWidgets) widget.set(item[widget.field.key] ?? null);
    submitButton.replaceChildren(icon("bi-check-lg", "size-4"), document.createTextNode("更新"));
    cancelButton.hidden = false;
    formWidgets[0]?.focus();
  }

  function renderRows() {
    clear(listEl);
    countChip.textContent = collection.max_items
      ? `${items.length} / ${collection.max_items} 件`
      : `${items.length} 件`;

    if (!items.length) {
      // 読み取りに失敗したときの空欄は「まだ無い」と区別が付かない
      const failure = schema.errors?.[collection.key];
      listEl.append(
        failure
          ? el("div", { class: "alert alert-soft alert-error text-sm" },
               icon("bi-exclamation-triangle-fill", "size-4"),
               el("span", { text: `一覧を読み取れませんでした（${failure}）` }))
          : el("p", { class: "rounded-box bg-base-200 px-4 py-6 text-center text-sm text-base-content/70",
                      text: `${collection.item_label}はまだありません。` })
      );
    } else {
      const rows = items.map((item) => {
        const [first, ...rest] = collection.fields;
        const main = labelFor(first, item[first.key], choices);
        const sub = rest
          .map((field) => `${field.label}: ${labelFor(field, item[field.key], choices)}`)
          .join(" / ");
        const id = String(item[collection.id_key] ?? item.id);
        return el(
          "li",
          { class: "list-row items-center gap-2 px-4 py-2 hover:bg-base-content/5" },
          el(
            "div",
            // 1 列目を伸ばす（daisyUI の list は既定で 2 列目を伸ばす）。min-w-0 で、長い名前を省略できるようにする
            { class: "list-col-grow min-w-0" },
            el("div", { class: "truncate text-sm", text: main }),
            sub ? el("div", { class: "truncate text-xs text-base-content/70", text: sub }) : null
          ),
          collection.can_update
            ? el("button", { class: `${BUTTON} btn-ghost`, type: "button", onclick: () => startEdit(item) },
                 icon("bi-pencil", "size-3.5"), "編集")
            : null,
          // 削除のアイコンは 16px にする（14px だと、淡い赤の地の上で線が 1px に届かず、dark では押せないように見えた）
          collection.can_remove
            ? el("button", {
                class: `${ICON_BUTTON} btn-soft btn-error`, type: "button", title: "削除", "aria-label": "削除",
                onclick: () => remove(id, main),
              }, icon("bi-trash", "size-4"))
            : null
        );
      });
      listEl.append(el("ul", { class: "list rounded-box border border-base-300" }, rows));
    }

    const full = collection.max_items !== undefined && items.length >= collection.max_items;
    submitButton.disabled = full && editingId === null;
  }

  async function submit() {
    const values = {};
    for (const widget of formWidgets) {
      widget.setError("");
      values[widget.field.key] = widget.get();
    }

    // resetForm() が editingId を消すので、どちらの操作だったかを先に控える
    const wasEditing = editingId !== null;
    submitButton.disabled = true;
    try {
      const result = wasEditing
        ? await api.put(`${url}/${encodeURIComponent(editingId)}`, { values })
        : await api.post(url, { values });
      items = result.items || [];
      resetForm();
      renderRows();
      toast(wasEditing ? "更新しました" : "追加しました", "success");
    } catch (error) {
      if (error.status === 422) {
        const errors = error.fieldErrors;
        for (const widget of formWidgets) {
          if (errors[widget.field.key]) widget.setError(errors[widget.field.key]);
        }
        if (errors.__all__) toast(errors.__all__, "danger");
        if (error.payload.items) { items = error.payload.items; renderRows(); }
      } else {
        toast(`保存に失敗しました（${error.message}）`, "danger");
      }
    } finally {
      // 押せるかどうかは件数で決まる。ここで一律に戻すと、満杯でも押せてしまう
      renderRows();
    }
  }

  async function remove(id, label) {
    if (!(await confirmDialog(`「${label}」を削除しますか？`, "削除"))) return;
    try {
      const result = await api.del(`${url}/${encodeURIComponent(id)}`);
      items = result.items || [];
      if (editingId === id) resetForm();
      renderRows();
      toast("削除しました", "success");
    } catch (error) {
      toast(`削除に失敗しました（${error.message}）`, "danger");
    }
  }

  submitButton.addEventListener("click", submit);
  cancelButton.addEventListener("click", () => { resetForm(); renderRows(); });

  resetForm();
  renderRows();

  return el(
    "div",
    { class: "flex flex-col gap-3" },
    el("div", { class: "flex items-center gap-2" },
       el("span", { class: "grow text-sm font-medium", text: collection.label }),
       countChip),
    collection.help ? el("p", { class: "-mt-1 text-xs text-base-content/70", text: collection.help }) : null,
    listEl,
    collection.can_add
      ? el(
          "div",
          // 追加の入力は、一覧と見分けが付くよう地を変えた面に置く。窓が狭ければ縦に 1 列、広ければ横に並べる
          { class: "flex flex-col gap-3 rounded-box bg-base-200 p-4" },
          el("div", { class: "grid items-start gap-3 @lg:auto-cols-fr @lg:grid-flow-col" },
             formWidgets.map((widget) => widget.el)),
          el("div", { class: "flex justify-end gap-2" }, cancelButton, submitButton)
        )
      : null
  );
}
