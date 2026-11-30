/* デスクトップの壁紙を、利用者ごとに選ぶ。

   選べるもの: 用意した壁紙（テーマの色だけで作ったグラデーションと単色）と、自分の画像 1 枚。
   覚えておく場所はブラウザの localStorage で、利用者ごとに別の鍵（voldemort.desktop.wallpaper.v1.<利用者の ID>）。
   同じ端末を別の利用者が使っても混ざらない。サーバーには送らない（この端末のこのブラウザだけの好み）。

     値: {"kind":"preset","id":"…"} か {"kind":"image","data":"data:image/jpeg;base64,…"}。無ければ既定。

   利用者の ID は shell.html の <meta name="sycs-user-id">。読めなければ anonymous の鍵にする。

   画像は、ブラウザの中で縮めて（長い辺 1920px・JPEG）data: の URL にし、#desktop の style.backgroundImage に入れる
   （管理画面の CSP は img-src に data: を許している。blob: は許していないので、<img> と object URL は使わない。
   読み込みは createImageBitmap）。保存できる量を超えたら、もう一段小さくして試し、それでも駄目なら元の壁紙のまま。

   見た目の class は、下の表に完全な形で並べる（Tailwind は文字として拾うので、組み立てた名前は CSS に入らない）。 */

import { el, icon } from "../lib/dom.js";
import { toast } from "../lib/toast.js";

const KEY_PREFIX = "voldemort.desktop.wallpaper.v1.";

/** 用意した壁紙。1 つ目が既定（shell.html の #desktop に最初から書いてある class と同じ）。
    どれも、テーマの色を薄く重ねるだけにする（ライトでもダークでも、上の文字と窓が読めるように）。 */
export const PRESETS = [
  { id: "default", name: "既定", class: "bg-linear-to-br from-secondary/70 via-base-200 to-primary/20" },
  { id: "wakaba", name: "若葉", class: "bg-linear-to-br from-success/30 via-base-200 to-info/20" },
  { id: "yuyake", name: "夕焼け", class: "bg-linear-to-br from-warning/30 via-base-200 to-error/20" },
  { id: "umi", name: "海", class: "bg-linear-to-b from-info/30 via-base-200 to-platinum/30" },
  { id: "kogane", name: "黄金", class: "bg-linear-to-br from-gold/30 via-base-200 to-platinum/30" },
  { id: "gin", name: "銀", class: "bg-linear-to-tr from-silver/30 via-base-200 to-base-300" },
  { id: "muji", name: "無地", class: "bg-base-200" },
  { id: "ishi", name: "石", class: "bg-base-300" },
];
const DEFAULT_ID = PRESETS[0].id;

/** 自分の画像を敷くときの class（画面いっぱいに切り取って敷く。読み込むまでの地は base-200）。 */
const IMAGE_CLASS = "bg-base-200 bg-cover bg-center bg-no-repeat";

/** 付け外しする class の全部（どの壁紙から切り替えても、前のものが残らないように）。 */
const ALL_CLASSES = [...new Set([...PRESETS.flatMap((preset) => preset.class.split(" ")), ...IMAGE_CLASS.split(" ")])];

/** 縮める段（長い辺・JPEG の品質）。1 段目で保存できる量を超えたら、2 段目で試す。 */
const IMAGE_STEPS = [
  { side: 1920, quality: 0.82 },
  { side: 1280, quality: 0.7 },
];
/** 読み込む前に断るファイルの大きさ（これより大きい画像は、縮める前の展開で端末を重くする）。 */
const MAX_FILE_BYTES = 40 * 1024 * 1024;
/** url("…") に入れてよい data: の URL の形。保存された値は利用者が書き換えられるので、この形だけを受け付ける。 */
const DATA_URL = /^data:image\/(?:jpeg|png|webp);base64,[A-Za-z0-9+/]+=*$/;

/* ── 覚えておく ─────────────────────────────────────────── */

function storageKey() {
  const id = document.querySelector('meta[name="sycs-user-id"]')?.content?.trim() || "";
  return KEY_PREFIX + (/^[\w-]+$/.test(id) ? id : "anonymous");
}

/** 受け付ける形に揃える。形の合わない値は null。 */
function normalize(value) {
  if (value?.kind === "preset" && PRESETS.some((preset) => preset.id === value.id)) {
    return { kind: "preset", id: value.id };
  }
  if (value?.kind === "image" && typeof value.data === "string" && DATA_URL.test(value.data)) {
    return { kind: "image", data: value.data };
  }
  return null;
}

/** 覚えてある壁紙。無い・読めない・壊れているときは既定（壊れた値は捨てる）。 */
function load() {
  const key = storageKey();
  let raw = null;
  try {
    raw = window.localStorage.getItem(key);
  } catch {
    return { kind: "preset", id: DEFAULT_ID };
  }
  if (raw) {
    let parsed = null;
    try {
      parsed = normalize(JSON.parse(raw));
    } catch {
      /* JSON でない */
    }
    if (parsed) return parsed;
    try {
      window.localStorage.removeItem(key);
    } catch {
      /* 消せなくても、使わないだけ */
    }
  }
  return { kind: "preset", id: DEFAULT_ID };
}

/** 覚える。既定は鍵ごと消す。保存できなければ false（容量が足りない・プライベートウィンドウなど）。 */
function save(choice) {
  const key = storageKey();
  try {
    if (choice.kind === "preset" && choice.id === DEFAULT_ID) window.localStorage.removeItem(key);
    else window.localStorage.setItem(key, JSON.stringify(choice));
    return true;
  } catch {
    return false;
  }
}

/* ── 敷く ───────────────────────────────────────────────── */

let current = { kind: "preset", id: DEFAULT_ID };

function apply(choice) {
  const desktop = document.getElementById("desktop");
  if (!desktop) return;
  desktop.classList.remove(...ALL_CLASSES);
  if (choice.kind === "image") {
    desktop.classList.add(...IMAGE_CLASS.split(" "));
    desktop.style.backgroundImage = `url("${choice.data}")`;
    // 画像の上では案内の字が読めないことがあるので、字に地を敷く（shell.html の案内の class が読む）
    desktop.dataset.wallpaper = "image";
  } else {
    const preset = PRESETS.find((item) => item.id === choice.id) || PRESETS[0];
    desktop.classList.add(...preset.class.split(" "));
    desktop.style.backgroundImage = "";
    delete desktop.dataset.wallpaper;
  }
  current = choice;
}

/** 起動のときに、覚えてある壁紙を敷く。 */
export function applyStoredWallpaper() {
  apply(load());
}

/* ── 画像を縮める ───────────────────────────────────────── */

/** 長い辺を side までに縮め、JPEG の data: の URL にする。透けている画像は、ページの地の色の上に置く。 */
function encode(bitmap, { side, quality }) {
  const scale = Math.min(1, side / Math.max(bitmap.width, bitmap.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(bitmap.width * scale));
  canvas.height = Math.max(1, Math.round(bitmap.height * scale));
  const context = canvas.getContext("2d");
  context.fillStyle = window.getComputedStyle(document.body).backgroundColor || "#808080";
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.imageSmoothingQuality = "high";
  context.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  return canvas.toDataURL("image/jpeg", quality);
}

/* ── 選ぶダイアログ ─────────────────────────────────────── */

const TILE_CLASS =
  "group/tile flex cursor-pointer flex-col gap-1.5 rounded-box p-1.5 text-center text-xs text-base-content " +
  "transition-colors duration-100 hover:bg-base-content/5 focus-visible:outline-2 focus-visible:outline-primary " +
  "motion-reduce:transition-none";
/* 見本の枠。地はデスクトップと同じ base-200（薄く重ねる壁紙が、デスクトップと同じ色に見えるように）。
   選んでいるものは primary の輪と、右上のチェックの印。 */
const SWATCH_CLASS =
  "relative block aspect-[4/3] w-full overflow-hidden rounded-box bg-base-200 ring-1 ring-base-300 " +
  "ring-offset-base-100 group-aria-pressed/tile:ring-2 group-aria-pressed/tile:ring-primary " +
  "group-aria-pressed/tile:ring-offset-2";
const CHECK_CLASS =
  "badge badge-primary badge-sm absolute top-1.5 right-1.5 hidden px-1 group-aria-pressed/tile:inline-flex";
const NAME_CLASS = "group-aria-pressed/tile:font-medium group-aria-pressed/tile:text-primary";

let dialog = null;

/** 見本のボタン 1 つ。見本の中身は、用意した壁紙の class（swatchClass）か、自分の画像（image。data: の URL）。 */
function tile({ name, pressed, onclick, swatchClass, image }) {
  const swatch = el("span", { class: `block size-full ${swatchClass}` });
  if (image) swatch.style.backgroundImage = `url("${image}")`;
  return el(
    "button",
    { class: TILE_CLASS, type: "button", "aria-pressed": pressed ? "true" : "false", onclick },
    el("span", { class: SWATCH_CLASS }, swatch,
       el("span", { class: CHECK_CLASS, "aria-hidden": "true" }, icon("bi-check-lg", "size-3"))),
    el("span", { class: NAME_CLASS, text: name })
  );
}

/** 見本の並びを、いまの選択に合わせて作り直す。 */
function renderTiles(grid) {
  const tiles = PRESETS.map((preset) => tile({
    name: preset.name,
    pressed: current.kind === "preset" && current.id === preset.id,
    swatchClass: preset.class,
    onclick: () => choose({ kind: "preset", id: preset.id }),
  }));
  // 自分の画像は 1 枚だけ覚えている。使っている間だけ、見本に並べる（ほかを選ぶと、覚えている画像は消える）
  if (current.kind === "image") {
    tiles.push(tile({ name: "自分の画像", pressed: true, swatchClass: IMAGE_CLASS, image: current.data,
                      onclick: () => {} }));
  }
  grid.replaceChildren(...tiles);
}

/** 用意した壁紙を選ぶ。押した瞬間に敷き、覚える。 */
function choose(choice) {
  apply(choice);
  renderTiles(dialog.grid);
  if (!save(choice)) {
    toast("壁紙をこの端末に覚えておけませんでした（次に開いたときは元の壁紙に戻ります）。", "warning", { duration: 6000 });
  }
}

/** 自分の画像を選ぶ。縮めて覚えられたときだけ敷く（覚えられなければ、選ぶ前の壁紙のまま）。 */
async function chooseImage(file, button) {
  if (!file) return;
  if (file.size > MAX_FILE_BYTES) {
    toast(`「${file.name}」は大きすぎます（40MB まで）。`, "danger");
    return;
  }
  button.disabled = true;
  let bitmap = null;
  try {
    try {
      bitmap = await window.createImageBitmap(file);
    } catch {
      toast(`「${file.name}」は画像として読めませんでした。`, "danger");
      return;
    }
    for (const step of IMAGE_STEPS) {
      const choice = { kind: "image", data: encode(bitmap, step) };
      if (save(choice)) {
        apply(choice);
        renderTiles(dialog.grid);
        return;
      }
    }
    toast("画像を覚えておけませんでした（この端末に保存できる量を超えています）。壁紙は元のままです。", "danger",
          { duration: 8000 });
  } finally {
    bitmap?.close?.();
    button.disabled = false;
  }
}

function buildDialog() {
  const titleId = "wallpaper-title";
  const grid = el("div", { class: "grid grid-cols-3 gap-2 sm:grid-cols-4", role: "group", "aria-labelledby": titleId });
  // 見せるのは下のボタン。入力欄そのものは見えなくする（hidden〔display:none〕の入力欄は、click() で選ぶ画面を
  // 開かないブラウザがあるので、sr-only で描いたまま隠す。焦点も当てない）
  const file = el("input", { class: "sr-only", type: "file", accept: "image/*", tabindex: "-1", "aria-hidden": "true" });
  const pick = el("button", { class: "btn btn-soft btn-primary", type: "button", onclick: () => file.click() },
                  icon("bi-plus-lg", "size-4"), "画像を選ぶ…");
  file.addEventListener("change", () => {
    const [chosen] = file.files || [];
    // 同じファイルを選び直しても change が来るように、先に空にする
    file.value = "";
    chooseImage(chosen, pick);
  });

  const node = el(
    "dialog",
    { class: "modal modal-bottom sm:modal-middle", "aria-labelledby": titleId },
    el(
      "div",
      { class: "modal-box flex flex-col gap-4 sm:max-w-xl" },
      el(
        "div",
        { class: "flex items-center gap-2" },
        el("h2", { class: "text-lg font-medium", id: titleId, text: "壁紙" }),
        el("form", { method: "dialog", class: "ml-auto" },
           el("button", { class: "btn btn-ghost btn-sm btn-circle max-sm:size-10", "aria-label": "壁紙の設定を閉じる",
                          title: "閉じる" }, icon("bi-x-lg", "size-4")))
      ),
      el("p", { class: "text-sm text-base-content/70",
                text: "押すとすぐに変わります。選んだ壁紙は、この端末のこのブラウザに、利用者ごとに覚えます。" +
                      "自分の画像は 1 枚だけ覚え、ほかを選ぶと消えます。" }),
      grid,
      el("div", { class: "modal-action mt-0 flex-wrap" },
         el("button", { class: "btn btn-ghost", type: "button",
                        onclick: () => choose({ kind: "preset", id: DEFAULT_ID }) },
            icon("bi-arrow-clockwise", "size-4"), "既定に戻す"),
         pick, file)
    ),
    // 外を押すと閉じる（daisyUI の modal-backdrop。字は透明で見えない）
    el("form", { method: "dialog", class: "modal-backdrop" }, el("button", { tabindex: "-1", text: "閉じる" }))
  );
  document.body.append(node);
  return { node, grid };
}

/** 選ぶダイアログを開く。閉じたら returnFocus に焦点を戻す（開いた入口のメニューは、もう隠れているため）。 */
export function openWallpaperDialog({ returnFocus = null } = {}) {
  if (!dialog) dialog = buildDialog();
  renderTiles(dialog.grid);
  dialog.node.onclose = () => returnFocus?.focus();
  dialog.node.showModal();
}
