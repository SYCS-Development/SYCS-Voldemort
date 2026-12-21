/* スキーマの1項目を入力欄にする。
   widget ごとの差はここだけに閉じ込め、呼び出し側は get/set/setError だけを使う。

   見た目は daisyUI の部品（input・select・textarea・toggle・checkbox）。見出し・入力欄・補足の縦の並びは
   lib/dom.js の field() で組む（切り替えだけは、見出しを箱の右に置くので自分で組む）。

   状態の見せ方:
     誤り   … 入力欄に *-error（枠が赤くなる）と aria-invalid、下に赤い文（aria-describedby で結ぶ）
     無効   … 入力欄を disabled にし、行全体に data-disabled（見出しと補足も薄くする） */

import { el, icon, field as fieldRow } from "../lib/dom.js";

const ID_WIDGETS = new Set(["channel", "voice_channel", "role", "snowflake"]);

/* 期間の単位。大きい順に見て、割り切れる一番大きい単位で表示する。
   サーバ側 webapp_admin/schema/duration.py と同じ規則。 */
const DURATION_UNITS = [["日", 86400], ["時間", 3600], ["分", 60], ["秒", 1]];

/* 部品の class。大きさは管理画面の窓の中の決まり（小さめの段）に揃える。
   - スマホの幅（md 未満。窓が画面いっぱいになる）では、指で押せるよう中の段（高さ 40px）にする。
   - 字は 14px（text-sm）。*-sm の段のままだと値の字だけ 12px になり、同じパネルの見出し・切り替えの字（14px）と
     そろわない（作り直す前も、入力欄の字は 14px だった）。高さは *-sm のまま。 */
const INPUT = "input input-sm max-md:input-md w-full text-sm";
const SELECT = "select select-sm max-md:select-md w-full text-sm";
const TEXTAREA = "textarea textarea-sm max-md:textarea-md w-full rounded-box text-sm";
/* 期間の欄（数と単位を join でつなぐ）。大きさと字は上と同じ。 */
const DURATION_AMOUNT = "input input-sm max-md:input-md join-item w-full min-w-0 text-sm";
const DURATION_UNIT = "select select-sm max-md:select-md join-item w-24 shrink-0 text-sm";
/* 切り替えの行・チェックの一覧の行。行のどこを押しても切り替わるので、スマホの幅では行の高さを 40px にとる
   （部品は小さいまま、行の真ん中に置く）。 */
const TOGGLE_ROW = "flex cursor-pointer items-start gap-3 text-sm max-md:min-h-10 max-md:items-center";
const CHECK_ROW = "flex cursor-pointer items-start gap-2 text-sm max-md:min-h-10 max-md:items-center";
/* 切り替えとチェック。
   - 誤りのとき: daisyUI の toggle-error が赤くするのは「入」のときだけなので、「切」でも赤くなるよう、
     aria-invalid のあいだは色の変数（--input-color）を error にする。
   - 無効のとき: daisyUI は部品を 0.3（チェックは 0.2）まで薄くする。行も薄くする（ROW_STATE）ので、掛け合わせると
     0.18 になって形が消える。部品の側を 0.5 にとどめる（行と合わせて 0.3）。 */
const TOGGLE = "toggle toggle-primary toggle-sm aria-invalid:[--input-color:var(--color-error)] disabled:opacity-50";
const CHECKBOX = "checkbox checkbox-primary checkbox-sm rounded-md disabled:opacity-50";
/* 行の外枠（lib/dom.js の field() と同じもの）。切り替えの行も、補足と誤りの間隔を他の行と揃える。 */
const ROW = "fieldset py-0";
/* 無効のときは、見出しと補足も一緒に薄くする（入力欄だけ薄いと、押せない理由が読み取りにくい）。
   ただし、誤りが出ている行は薄くしない（赤い誤りの文まで薄くなって、読めなくなる）。 */
const ROW_STATE = "transition-opacity duration-200 motion-reduce:transition-none " +
                  "data-[disabled]:[&:not(:has([aria-invalid]))]:opacity-60";
/* 補足（field() の補足と同じ見た目）。項目の説明のあとに置く断り書き（取得できなかった・許容範囲）に使う。 */
const NOTE = "label whitespace-normal text-xs text-base-content/70";

function splitDuration(seconds) {
  const value = Math.max(0, Math.round(seconds));
  if (value <= 0) return [value, "秒"];
  for (const [label, factor] of DURATION_UNITS) {
    if (value % factor === 0) return [value / factor, label];
  }
  return [value, "秒"];
}

function humanizeDuration(seconds) {
  const [value, label] = splitDuration(seconds);
  return `${value}${label}`;
}

let sequence = 0;
const nextId = (key) => `f${++sequence}-${key}`;

function optionsFor(field, choices) {
  if (Array.isArray(field.choices)) return field.choices;
  if (field.choice_source) return choices[field.choice_source] || [];
  return [];
}

/* 入力欄 1 つに、誤りの見た目を付け外しする。部品ごとに class の名前が違う（Tailwind が拾えるよう、完全な名前で書く）。
   切り替えとチェックは、色の class（*-primary）が daisyUI の CSS で *-error より後にあり、両方付けると primary が
   勝つ（実測で、誤りのチェックの枠が青いままだった）。誤りのあいだは primary を外す。 */
function markInvalid(node, failed) {
  if (node.classList.contains("toggle")) {
    node.classList.toggle("toggle-primary", !failed);
    node.classList.toggle("toggle-error", failed);
  } else if (node.classList.contains("checkbox")) {
    node.classList.toggle("checkbox-primary", !failed);
    node.classList.toggle("checkbox-error", failed);
  } else if (node.tagName === "SELECT") {
    node.classList.toggle("select-error", failed);
  } else if (node.tagName === "TEXTAREA") {
    node.classList.toggle("textarea-error", failed);
  } else {
    node.classList.toggle("input-error", failed);
  }
  if (failed) node.setAttribute("aria-invalid", "true");
  else node.removeAttribute("aria-invalid");
}

/**
 * @returns {{el: HTMLElement, get: Function, set: Function, setError: Function,
 *            setEnabled: Function, onInput: Function}}
 */
export function createWidget(field, value, choices) {
  const id = nextId(field.key);
  const errorText = el("span");
  // 誤りが無いあいだは出さない（空の行が間隔だけ取らないように）
  const errorEl = el("p", { class: "flex items-start gap-1 text-xs text-error", id: `${id}-error`, hidden: true },
                     icon("bi-exclamation-circle-fill", "mt-0.5 size-3"), errorText);

  let wrapper;
  let control;
  let read;
  let write;
  const listeners = [];
  const notify = () => listeners.forEach((fn) => fn());

  const options = optionsFor(field, choices);
  const isSelectLike = field.widget === "select" || ID_WIDGETS.has(field.widget);
  // 一覧を取得できないとき、ID項目と free_text を許した項目は手入力へ切り替える。
  // （空のドロップダウンだけを出すと、設定する手段が無くなってしまう）
  const isFreeTextFallback =
    isSelectLike && options.length === 0 && (field.free_text || ID_WIDGETS.has(field.widget));
  // そもそも選択肢を持たない項目（メッセージIDなどの snowflake）に
  // 「一覧を取得できませんでした」と出すと、壊れていないのに壊れて見える。
  const expectsChoices = Boolean(field.choice_source) || Array.isArray(field.choices);
  let noteEl = null;

  if (field.widget === "bool") {
    // 切り替えは、箱の右に見出しを置く（行のどこを押しても切り替わるのは前と同じ）。
    // field() は見出しを入力欄の上に置くので使わず、同じ外枠で組む。
    control = el("input", { type: "checkbox", class: TOGGLE, id, oninput: notify });
    wrapper = el(
      "div",
      { class: ROW },
      el("label", { class: TOGGLE_ROW, for: id },
         control, el("span", { text: field.label }))
    );
    if (field.help) wrapper.append(el("p", { class: NOTE, text: field.help }));
    read = () => control.checked;
    write = (v) => { control.checked = Boolean(v); };
  } else if (field.widget === "checklist") {
    // 幅のある窓では 2 列に並べる（選択肢の字は短いので、1 列だと縦に間延びする）
    control = el("div", { class: "grid gap-2 pt-1 @lg:grid-cols-2", id });
    wrapper = fieldRow(field.label, control, field.help);
    // 箱は field() のあとで入れる。field() は入れ物の中の入力欄に見出しを aria-label として付けるが、
    // ここは選択肢ごとの <label> が名前を持つので、付けさせない（付くと、どの箱も同じ名前で読まれる）。
    for (const option of options) {
      control.append(
        el(
          "label",
          { class: CHECK_ROW },
          el("input", { type: "checkbox", class: CHECKBOX, value: option.value, oninput: notify }),
          el("span", { text: option.label })
        )
      );
    }
    read = () =>
      [...control.querySelectorAll("input")].filter((box) => box.checked).map((box) => box.value);
    write = (v) => {
      const selected = new Set((v || []).map(String));
      for (const box of control.querySelectorAll("input")) box.checked = selected.has(box.value);
    };
  } else if (isSelectLike && !isFreeTextFallback) {
    control = el("select", { class: SELECT, id, oninput: notify });
    if (field.nullable) control.append(el("option", { value: "", text: field.empty_label || "未設定" }));
    for (const option of options) {
      control.append(el("option", { value: option.value, text: option.label }));
    }
    // 一覧に無い値（別サーバーの残骸など）でも、現在値は選択肢として残して見せる。
    if (value !== null && value !== undefined && !options.some((o) => o.value === String(value))) {
      control.append(el("option", { value: String(value), text: `${value}（一覧にありません）` }));
    }
    /* 空に名前がある項目（読み上げの声の「既定の声」。宣言の empty_label）。空のまま保存できない（nullable でない）
       ので、名前の行は、保存されている値が空のあいだだけ先頭に置く（ほかを選んでも、保存までは選び直して戻せる）。
       保存して値が入ったら外す（選ぶと「選択してください。」で断られる行を残さない）。 */
    const emptyOption = !field.nullable && field.empty_label
      ? el("option", { value: "", text: field.empty_label })
      : null;
    wrapper = fieldRow(field.label, control, field.help);
    if (options.length === 0 && expectsChoices) {
      noteEl = el("p", { class: NOTE, text: "選択肢を取得できませんでした。" });
    }
    read = () => (control.value === "" ? null : control.value);
    write = (v) => {
      const empty = v === null || v === undefined || v === "";
      if (emptyOption && empty) control.prepend(emptyOption);
      else if (emptyOption) emptyOption.remove();
      control.value = empty ? "" : String(v);
    };
  } else if (field.widget === "textarea") {
    control = el("textarea", { class: TEXTAREA, id, rows: 4, oninput: notify });
    if (field.max_len) control.setAttribute("maxlength", field.max_len);
    wrapper = fieldRow(field.label, control, field.help);
    read = () => (control.value.trim() === "" ? null : control.value);
    write = (v) => { control.value = v === null || v === undefined ? "" : String(v); };
  } else if (field.widget === "int") {
    control = el("input", { class: INPUT, type: "number", id, oninput: notify });
    if (field.min !== undefined) control.setAttribute("min", field.min);
    if (field.max !== undefined) control.setAttribute("max", field.max);
    wrapper = fieldRow(field.label, control, field.help);
    read = () => (control.value === "" ? null : Number(control.value));
    write = (v) => { control.value = v === null || v === undefined ? "" : String(v); };
  } else if (field.widget === "duration") {
    // 値は秒でやり取りする（保存形式を変えないため）。入力だけ単位を分ける。
    // 30日を秒で打たせると 2592000 になり、桁を数える作業になってしまう。
    // 数と単位は 1 つの欄に見えるよう、daisyUI の join でつなぐ。
    const amount = el("input", { class: DURATION_AMOUNT, type: "number", id, min: "0", oninput: notify });
    const unit = el("select", { class: DURATION_UNIT, "aria-label": "単位", oninput: notify },
                    DURATION_UNITS.map(([label]) => el("option", { value: label, text: label })));
    const factorOf = (label) => (DURATION_UNITS.find(([l]) => l === label) || ["秒", 1])[1];

    control = amount;
    // 見出しは数の欄に <label for> で結ぶ（入れ物を渡すと、見出しが何も指さない字になる）。
    // 結んだあとで、数の欄を「数と単位をつないだ入れ物」に置き換える。
    wrapper = fieldRow(field.label, amount, field.help);
    const joined = el("div", { class: "join w-full" });
    amount.replaceWith(joined);
    joined.append(amount, unit);

    read = () => (amount.value === "" ? null : Math.round(Number(amount.value) * factorOf(unit.value)));
    write = (v) => {
      if (v === null || v === undefined || v === "") { amount.value = ""; return; }
      const [value, label] = splitDuration(Number(v));
      amount.value = String(value);
      unit.value = label;
    };
    // 許容範囲は単位付きで添える（秒のままだと何日なのか分からない）。
    // 項目そのものの説明を先に出したいので、help と同じ「後ろに置く」枠を使う。
    if (field.min !== undefined || field.max !== undefined) {
      const parts = [];
      if (field.min !== undefined) parts.push(`${humanizeDuration(field.min)} 以上`);
      if (field.max !== undefined) parts.push(`${humanizeDuration(field.max)} 以下`);
      noteEl = el("p", { class: NOTE, text: parts.join(" / ") });
    }
  } else {
    // text / snowflake / 選択肢を取得できなかった select のフォールバック
    control = el("input", { class: INPUT, type: "text", id, oninput: notify });
    if (field.max_len) control.setAttribute("maxlength", field.max_len);
    if (ID_WIDGETS.has(field.widget)) {
      control.setAttribute("inputmode", "numeric");
      control.setAttribute("placeholder", "18桁前後の数字ID");
    } else if (field.empty_label) {
      // 一覧が取れず手入力になった選択でも、空が何を意味するか（「既定の声」）を見せる。
      control.setAttribute("placeholder", field.empty_label);
    }
    wrapper = fieldRow(field.label, control, field.help);
    if (isFreeTextFallback && expectsChoices) {
      noteEl = el("p", {
        class: NOTE,
        text: ID_WIDGETS.has(field.widget)
          ? "一覧を取得できませんでした。ID を直接入力できます。"
          : "一覧を取得できませんでした。値を直接入力できます。",
      });
    }
    read = () => (control.value.trim() === "" ? null : control.value.trim());
    write = (v) => { control.value = v === null || v === undefined ? "" : String(v); };
  }

  wrapper.classList.add(...ROW_STATE.split(" "));
  wrapper.dataset.key = field.key;
  // 項目そのものの説明が先（field() が入力欄の直後に置く）。取得できなかったという断り書きはその後ろに置く。
  if (noteEl) wrapper.append(noteEl);
  wrapper.append(errorEl);
  write(value);

  const inputs = () => wrapper.querySelectorAll("input, select, textarea");

  return {
    el: wrapper,
    field,
    get: read,
    set: (v) => { write(v); },
    onInput: (fn) => listeners.push(fn),
    setError(message) {
      const failed = Boolean(message);
      errorText.textContent = message || "";
      errorEl.hidden = !failed;
      for (const input of inputs()) markInvalid(input, failed);
      if (failed) control.setAttribute("aria-describedby", `${id}-error`);
      else control.removeAttribute("aria-describedby");
    },
    setEnabled(enabled) {
      wrapper.toggleAttribute("data-disabled", !enabled);
      for (const input of inputs()) {
        input.disabled = !enabled;
      }
    },
    focus() {
      (control.querySelector?.("input") || control).focus?.();
    },
  };
}
