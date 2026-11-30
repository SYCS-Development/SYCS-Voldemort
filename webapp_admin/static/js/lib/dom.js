/* DOM 生成の小さなヘルパー。
   文字列 HTML は組み立てない（テキストは必ず textContent 経由）。
   サーバから来る名前や利用者の入力をそのまま innerHTML に流さないための方針。 */

export function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);

  for (const [key, value] of Object.entries(props || {})) {
    if (value === null || value === undefined || value === false) continue;
    if (key === "class") node.className = value;
    else if (key === "text") node.textContent = value;
    else if (key === "dataset") Object.assign(node.dataset, value);
    else if (key === "style") Object.assign(node.style, value);
    else if (key.startsWith("on") && typeof value === "function") {
      node.addEventListener(key.slice(2).toLowerCase(), value);
    } else if (value === true) node.setAttribute(key, "");
    else node.setAttribute(key, value);
  }

  append(node, children);
  return node;
}

export function append(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    parent.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return parent;
}

const SPRITE_URL = "/static/icons/sprite.svg";
const SVG_NS = "http://www.w3.org/2000/svg";

/* アイコンの既定の見た目。字と同じ色で塗り、並びの中で縮まない。
   Tailwind の土台（preflight）は svg を block にするので、文の中に置いても行が割れないよう inline-block に戻す
   （flex の中では、どちらでも同じ）。
   大きさは、渡された class に大きさ（size-*・w-*・h-*。md: などの前置きつきも）が無いときだけ、字の大きさ（1em）
   にして、字の並びの中で下がり過ぎないよう少し持ち上げる。大きさの class を 2 つ並べると、どちらが勝つかは
   CSS の並び順しだいになるので、重ねない。 */
const ICON_BASE = "inline-block shrink-0 fill-current";
const ICON_TEXT_SIZE = "size-[1em] align-[-0.125em]";
const ICON_SIZED = /(?:^|\s)(?:[\w-]+:)*(?:size|w|h)-/;

/** アイコン。webfont ではなく、同梱した SVG スプライトを参照する。
    名前は "bi-x-lg" でも "x-lg" でも受け付ける。
    extraClass は足す class（色・大きさなど）。大きさを書けば、既定の 1em の代わりにそれを使う。 */
export function icon(name, extraClass = "") {
  const id = String(name || "app").replace(/^bi-/, "");
  const extra = String(extraClass || "").trim();
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", [ICON_BASE, ICON_SIZED.test(extra) ? "" : ICON_TEXT_SIZE, extra].filter(Boolean).join(" "));
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const use = document.createElementNS(SVG_NS, "use");
  use.setAttribute("href", `${SPRITE_URL}#${id}`);
  svg.append(use);
  return svg;
}

export function clear(node) {
  node.replaceChildren();
  return node;
}

/** 読み込み中の印（回る輪と文）。置いた場所の幅いっぱいに、真ん中へ寄せて出す。

    動きを抑える設定の人には、輪を出さず、文だけにする（motion-reduce:hidden）。daisyUI の輪は SVG の中で
    回っていて、CSS の animation を止める書き方（motion-reduce:animate-none）では止まらない。 */
export function loading(message = "読み込み中…") {
  return el("div", { class: "flex items-center justify-center gap-3 p-8 text-sm text-base-content/70" },
    el("span", { class: "loading loading-spinner loading-sm text-primary motion-reduce:hidden" }), message);
}

/* 入力欄1つぶんの枠。ラベル・入力欄・補足を縦に並べる。

   ラベルは必ず <label for> で入力欄に結び付ける。ただの <span> にすると、
   見た目は同じでも、読み上げでは「編集（空欄）」としか読まれず、ラベルを
   押してもフォーカスが移らない。開発者パネルと録音パネルが、それぞれ自前で
   同じ field() を <span> で持っていて、両方ともこの状態だった（スキーマ駆動の
   forms/widgets.js は最初から <label for> を使っている）。

   同じものを2箇所に置くと、片方だけ直して取りこぼす。ここ1つにまとめる。 */
let fieldSequence = 0;

const CONTROLS = "input, select, textarea";

/* 見た目は daisyUI の fieldset（見出し・入力欄・補足を縦に並べる）。要素は <fieldset> にせず <div> のまま
   にする: <fieldset> は「まとまり」として読み上げられるが、ここは入力欄 1 つで、名前は <label for> が持つ。
   補足は daisyUI の label。label は折り返さない作りなので、長い補足のために折り返しを戻す。字の色は、
   label のまま（60%）だと白い下地との差が 4.35:1 で足りないので、ほかの補足と同じ 70% にする。 */
const FIELD = "fieldset py-0";
const FIELD_LABEL = "fieldset-legend mb-0 py-0 text-sm font-medium";
const FIELD_HELP = "label whitespace-normal text-xs text-base-content/70";

export function field(label, control, help) {
  const tail = help ? el("p", { class: FIELD_HELP, text: help }) : null;

  // 入力欄そのものを渡された場合。素直に <label for> で結ぶ。
  if (typeof control.matches === "function" && control.matches(CONTROLS)) {
    if (!control.id) control.id = `fld${++fieldSequence}`;
    return el("div", { class: FIELD },
      el("label", { class: FIELD_LABEL, for: control.id, text: label }),
      control, tail);
  }

  /* 入れ物を渡された場合（一覧から選ぶ <select> と、一覧を取れないときの
     手入力 <input> を切り替えて使う欄など）。<label for> は1つしか指せず、
     しかも指した先が隠れているほうかもしれないので、中のそれぞれに名前を
     付ける。見出しは <span> のままにする（何も指さない <label> を置くと、
     押しても反応しない見せかけの関連付けになる）。 */
  const inner = control.querySelectorAll ? control.querySelectorAll(CONTROLS) : [];
  for (const node of inner) {
    if (!node.getAttribute("aria-label")) node.setAttribute("aria-label", label);
  }
  return el("div", { class: FIELD },
    el("span", { class: FIELD_LABEL, text: label }),
    control, tail);
}

/* スクロールバーが場所を取るかどうかは端末で違う。

   Windows の Chrome は幅を持つ（実測 10px）。macOS や headless の Chromium は
   中身に重ねて描くので 0px。この差が、送り先の外にある要素との間にズレを生む
   ——保存バーは送り先の外にあるので幅いっぱいに伸びるが、中の設定項目は
   スクロールバーのぶん狭くなり、右端が 10px ずれる。

   headless では 0px なので、検査では気づけなかった。値を1回測って CSS 変数
   （--scrollbar）に渡す。送り先の外の要素は、Tailwind の mr-(--scrollbar) で
   同じだけ内側へ寄せられる（送り先には [scrollbar-gutter:stable] を付けて、溝を常に確保しておく）。 */
export function measureScrollbar() {
  // 測る側も送り先と同じ条件にすること。scrollbar-gutter: stable を
  // 付けずに測ると、中身に重ねて描く環境で 0px と出るのに、実際の送り先は
  // 溝を確保していて食い違う（headless がまさにそうだった）。
  const probe = el("div", {
    style: {
      position: "absolute", top: "-9999px", width: "100px", height: "100px",
      overflow: "scroll", scrollbarGutter: "stable", visibility: "hidden",
    },
  });
  document.body.append(probe);
  const width = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  document.documentElement.style.setProperty("--scrollbar", `${width}px`);
  return width;
}
