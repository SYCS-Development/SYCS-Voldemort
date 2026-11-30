/* ウィンドウ本体。中身は iframe ではなく DOM なので、
   未保存の変更を持ったまま閉じようとしたら確認できる。

   見た目（Tailwind と daisyUI）。状態は data 属性で持ち、見た目はそれを読む class で付ける:
     data-focused    … いちばん手前（影を深くし、題を濃くする。desktop.js が付け外しする）
     data-maximized  … 最大化（置き場いっぱい。位置と大きさは style に残したまま、class の !important で上書きする。
                       元に戻すと、style に残しておいた位置と大きさがそのまま効く）
     data-minimized  … 最小化（出さない）
   狭い画面（md 未満）では、状態にかかわらず置き場いっぱいに出す（1 画面 1 アプリ）。

   中身の入れ物（win.body）は、送る（スクロールする）面で、四方に 16px の余白がある。使う側が付けられる印:
     win.body.dataset.plain = ""  … 余白を無くす（中身が自分で端まで使うとき）
     win.body.dataset.fill = ""   … 縦に並べる flex にして、入れ物そのものは送らない（中身の一部だけを送るとき）
   入れ物は container（@container）なので、中身は画面の幅ではなくウィンドウの幅で並びを変えられる
   （@md:grid-cols-2 など。md: は画面の幅を見るので、ウィンドウの中では使わない）。 */

import { el, icon } from "../lib/dom.js";
import { DUR, EASE_IN, EASE_OUT, deltaTransform, play, stopAnimations } from "../lib/motion.js";

/** 置き場の大きさを整数で返す。

    getBoundingClientRect() は小数を返しうる。その値を上限に clamp して
    style へ書くと、端に当たった窓だけが小数 px になってにじむ。使う手前で
    丸め、窓の座標と大きさは常に整数に保つ。 */
function boundsOf(element) {
  const box = element.getBoundingClientRect();
  return { w: Math.round(box.width), h: Math.round(box.height) };
}

const MIN_W = 320;
const MIN_H = 200;

/** 狭い画面（1 画面 1 アプリにする幅）。Tailwind の md（48rem）未満と同じ境目にする。
    class の側（max-md:）と JS の側で境目がずれると、その間の幅だけ「最大化していないのに画面いっぱい」になる。 */
const NARROW = "(width < 48rem)";

const clamp = (value, min, max) => Math.max(min, Math.min(value, max));

/* ウィンドウの各部の class。状態（data-*）を読むものは、ウィンドウの group（group/window）を通す。 */
const WINDOW_CLASS =
  "group/window absolute flex min-h-50 min-w-80 flex-col rounded-box border border-base-300 bg-base-100 " +
  "shadow-md transition-shadow duration-200 data-[focused]:shadow-2xl data-[minimized]:hidden " +
  "data-[maximized]:inset-0! data-[maximized]:h-auto! data-[maximized]:w-auto! data-[maximized]:rounded-none " +
  "data-[maximized]:border-0 data-[maximized]:shadow-none " +
  "max-md:inset-0! max-md:h-auto! max-md:w-auto! max-md:min-w-0 max-md:rounded-none max-md:border-0 max-md:shadow-none";
const TITLEBAR_CLASS =
  "flex h-11 shrink-0 cursor-grab touch-none items-center gap-2 rounded-t-box pr-1.5 pl-4 select-none " +
  "active:cursor-grabbing group-data-[maximized]/window:cursor-default group-data-[maximized]/window:rounded-none " +
  "max-md:cursor-default max-md:rounded-none max-md:pr-1";
const TITLE_CLASS =
  "truncate text-sm font-medium text-base-content/70 group-data-[focused]/window:text-base-content";
const CONTROL_CLASS = "btn btn-ghost btn-sm btn-circle text-base-content/70 hover:text-base-content max-md:size-10";
const BODY_CLASS =
  "@container relative min-h-0 flex-1 overflow-auto rounded-b-box border-t border-base-300 p-4 " +
  "group-data-[maximized]/window:rounded-none group-data-[interacting]/desktop:pointer-events-none max-md:rounded-none " +
  "data-[plain]:p-0 data-[fill]:flex data-[fill]:flex-col data-[fill]:overflow-hidden";
/* 右下の隅のつまみ。見えるのは L 字の小さな印だけ（角の丸みの内側に収まる位置に置く）。 */
const GRIP_CLASS =
  "absolute right-0 bottom-0 z-10 size-5 cursor-nwse-resize rounded-br-box " +
  "after:absolute after:right-2 after:bottom-2 after:size-2 after:border-r-2 after:border-b-2 " +
  "after:border-base-content/30 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary " +
  "group-data-[maximized]/window:hidden max-md:hidden";

export class AppWindow {
  constructor({ appId, title, iconName, width, height, layer, rect, manager }) {
    this.appId = appId;
    this.title = title;
    this.manager = manager;
    this.minimized = false;
    this.maximized = false;
    this.dirty = false;
    /** 最大化・最小化していないときの矩形。保存と「元に戻す」の行き先になる。
        最小化中は display:none で offsetWidth が 0 になるため、実測は使えない。 */
    this.normalRect = null;
    /** 閉じる前に確認したいときに差し替える。false を返すと閉じない。 */
    this.beforeClose = null;
    /** 閉じたときに止めたい処理（タイマーなど）を登録する。 */
    this.cleanups = [];

    /* 置き場の大きさは小数になりうる（ブラウザの拡大や、端数の出る画面）。
       それを上限にして clamp すると、窓が端に当たったときだけ大きさや位置が
       小数 px になり、枠と文字がにじむ。実測で height:572.594px が出た。
       測った時点で整数に丸めておく。 */
    const bounds = boundsOf(layer);
    const w = clamp(rect?.w ?? width ?? 760, MIN_W, Math.max(MIN_W, bounds.w));
    const h = clamp(rect?.h ?? height ?? 620, MIN_H, Math.max(MIN_H, bounds.h));
    const x = clamp(rect?.x ?? 0, 0, Math.max(0, bounds.w - w));
    const y = clamp(rect?.y ?? 0, 0, Math.max(0, bounds.h - h));

    this.titleEl = el("span", { class: TITLE_CLASS, text: title });
    // ● の字面は書体ごとに上下するので、字は見せずに丸（daisyUI の status）を描いて中心を決める
    this.dirtyEl = el("span", { class: "status status-warning shrink-0 overflow-hidden text-[0px]", hidden: true,
                                title: "未保存の変更があります" }, "●");
    this.body = el("div", { class: BODY_CLASS });

    this.maximizeButton = el("button", { class: `${CONTROL_CLASS} max-md:hidden`, type: "button",
                                         title: "最大化 / 元に戻す", "aria-label": "最大化",
                                         onclick: (e) => { e.stopPropagation(); this.toggleMaximize(); } },
                             icon("bi-fullscreen", "size-3.5"));
    this.controlsEl = el(
      "div",
      { class: "ml-auto flex shrink-0 items-center gap-0.5" },
      el("button", { class: CONTROL_CLASS, type: "button", title: "最小化", "aria-label": "最小化",
                     onclick: (e) => { e.stopPropagation(); this.minimize(); } }, icon("bi-dash-lg", "size-4")),
      this.maximizeButton,
      el("button", { class: `${CONTROL_CLASS} hover:bg-error/10 hover:text-error`, type: "button", title: "閉じる",
                     "aria-label": "閉じる", onclick: (e) => { e.stopPropagation(); this.close(); } },
         icon("bi-x-lg", "size-4"))
    );
    this.titlebarEl = el(
      "div",
      { class: TITLEBAR_CLASS },
      icon(iconName || "bi-app", "size-4 text-primary"),
      this.titleEl,
      this.dirtyEl,
      this.controlsEl
    );
    this.gripEl = el("div", {
      class: GRIP_CLASS,
      title: "ドラッグでリサイズ（矢印キーでも変えられます）",
      // マウス以外でも大きさを変えられるようにする。最大化・最小化は
      // ボタンで押せるが、任意の大きさにする手段がドラッグしか無かった。
      tabindex: "0",
      role: "slider",
      "aria-label": "ウィンドウの大きさ",
    });

    this.el = el(
      "div",
      {
        class: WINDOW_CLASS,
        style: { left: `${x}px`, top: `${y}px`, width: `${w}px`, height: `${h}px` },
        dataset: { appId },
      },
      this.titlebarEl,
      this.body,
      this.gripEl
    );

    layer.append(this.el);
    this.#remember();
    this.#wire();

    if (rect?.maximized || this.#isNarrow()) this.maximize({ silent: true, animate: false });
    if (rect?.minimized) this.minimize({ silent: true, animate: false });
    else {
      // 開くときは、少し下から浮かび上がる（最大化した窓も同じ）
      play(this.el, [{ opacity: 0, transform: "translateY(8px) scale(.98)" }, { opacity: 1, transform: "none" }],
           { duration: DUR.base, easing: EASE_OUT });
    }
  }

  #isNarrow() {
    return window.matchMedia(NARROW).matches;
  }

  /** いまの見た目の矩形を「通常時の姿」として覚える。 */
  #remember() {
    if (this.maximized || this.minimized) return;
    this.normalRect = {
      x: this.el.offsetLeft,
      y: this.el.offsetTop,
      w: this.el.offsetWidth,
      h: this.el.offsetHeight,
    };
  }

  /** タスクバーのピルへ吸い込む / から出てくる変形。ピルが無ければその場で縮む。 */
  #pillTransform() {
    const from = this.el.getBoundingClientRect();
    const pill = this.pill?.getBoundingClientRect();
    if (!from.width || !pill?.width) return "scale(.9)";
    const dx = pill.left + pill.width / 2 - (from.left + from.width / 2);
    const dy = pill.top + pill.height / 2 - (from.top + from.height / 2);
    return `translate(${dx}px, ${dy}px) scale(.12)`;
  }

  #wire() {
    this.el.addEventListener("pointerdown", () => this.focus(), true);

    const titlebar = this.titlebarEl;
    titlebar.addEventListener("dblclick", (event) => {
      if (this.controlsEl.contains(event.target)) return;
      this.toggleMaximize();
    });
    titlebar.addEventListener("pointerdown", (event) => {
      if (this.controlsEl.contains(event.target) || this.maximized) return;
      this.#startDrag(event);
    });

    const grip = this.gripEl;
    grip.addEventListener("pointerdown", (event) => {
      this.#startResize(event);
    });
    grip.addEventListener("keydown", (event) => this.#resizeByKey(event));
  }

  /** 矢印キーでの大きさ変更。Shift で粗く動かす。
   *
   *  つまみは pointerdown だけで動いていたので、キーボードだけの利用者は
   *  ウィンドウを任意の大きさにできなかった（最大化・最小化はボタンで
   *  できる）。フェーダーやパンつまみと同じ扱いに揃える。 */
  #resizeByKey(event) {
    const STEP = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
    const move = STEP[event.key];
    if (!move) return;
    event.preventDefault();

    const amount = event.shiftKey ? 48 : 12;
    const { w, h } = this.#dragBounds();
    this.el.style.width =
      `${clamp(this.el.offsetWidth + move[0] * amount, MIN_W, Math.max(MIN_W, w - this.el.offsetLeft))}px`;
    this.el.style.height =
      `${clamp(this.el.offsetHeight + move[1] * amount, MIN_H, Math.max(MIN_H, h - this.el.offsetTop))}px`;
    this.#remember();
    this.manager.persist();
  }

  #dragBounds() {
    return boundsOf(this.el.parentElement);
  }

  #startDrag(event) {
    event.preventDefault();
    this.focus();
    this.manager.setInteracting(true);

    const startX = event.clientX;
    const startY = event.clientY;
    const startLeft = this.el.offsetLeft;
    const startTop = this.el.offsetTop;
    const { w, h } = this.#dragBounds();

    const onMove = (e) => {
      this.el.style.left = `${clamp(startLeft + e.clientX - startX, 0, Math.max(0, w - this.el.offsetWidth))}px`;
      this.el.style.top = `${clamp(startTop + e.clientY - startY, 0, Math.max(0, h - this.el.offsetHeight))}px`;
    };
    const onUp = () => {
      this.manager.setInteracting(false);
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onUp);
      this.#remember();
      this.manager.persist();
    };
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onUp);
  }

  #startResize(event) {
    event.preventDefault();
    event.stopPropagation();
    this.focus();
    this.manager.setInteracting(true);

    const startX = event.clientX;
    const startY = event.clientY;
    const startW = this.el.offsetWidth;
    const startH = this.el.offsetHeight;
    const { w, h } = this.#dragBounds();

    const onMove = (e) => {
      this.el.style.width = `${clamp(startW + e.clientX - startX, MIN_W, w - this.el.offsetLeft)}px`;
      this.el.style.height = `${clamp(startH + e.clientY - startY, MIN_H, h - this.el.offsetTop)}px`;
    };
    const onUp = () => {
      this.manager.setInteracting(false);
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onUp);
      this.#remember();
      this.manager.persist();
    };
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onUp);
  }

  /** 最大化/復帰の切り替えを、対のアイコンで示す。
      名前は "bi-" 付きで渡すこと（tools/build_icon_sprite.py がこの書式で
      参照を集めるため、接頭辞が無いとスプライトに含まれず無言で消える）。 */
  #setMaximizeIcon(name) {
    const button = this.maximizeButton;
    button.replaceChildren(icon(name, "size-3.5"));
    button.title = name === "bi-fullscreen-exit" ? "元のサイズに戻す" : "最大化";
    button.setAttribute("aria-label", button.title);
  }

  focus() {
    this.manager.focus(this);
  }

  setDirty(dirty) {
    this.dirty = dirty;
    this.dirtyEl.hidden = !dirty;
    this.manager.updateTaskbar();
  }

  setTitle(title) {
    this.title = title;
    this.titleEl.textContent = title;
    this.manager.updateTaskbar();
  }

  async minimize({ silent = false, animate = true } = {}) {
    if (this.minimized) return;
    this.#remember();
    if (animate) {
      stopAnimations(this.el);
      // タスクバーのピルへ吸い込んでから消す。先に display:none にすると行き先が測れない
      await play(this.el, [{ transform: "none", opacity: 1 },
                           { transform: this.#pillTransform(), opacity: 0 }],
                 { duration: DUR.move, easing: EASE_IN });
      stopAnimations(this.el);
    }
    this.minimized = true;
    this.el.dataset.minimized = "";
    if (!silent) this.manager.afterMinimize(this);
    this.manager.updateTaskbar();
    this.manager.persist();
  }

  restore() {
    if (!this.minimized) return;
    this.minimized = false;
    delete this.el.dataset.minimized;
    stopAnimations(this.el);
    play(this.el, [{ transform: this.#pillTransform(), opacity: 0 },
                   { transform: "none", opacity: 1 }],
         { duration: DUR.move, easing: EASE_OUT });
    this.focus();
    this.manager.persist();
  }

  maximize({ silent = false, animate = true } = {}) {
    this.#remember();
    this.maximized = true;
    this.#resize(() => { this.el.dataset.maximized = ""; }, animate);
    this.#setMaximizeIcon("bi-fullscreen-exit");
    if (!silent) this.focus();
    this.manager.persist();
  }

  unmaximize({ animate = true } = {}) {
    this.maximized = false;
    this.#resize(() => {
      delete this.el.dataset.maximized;
      const rect = this.normalRect;
      if (rect) {
        Object.assign(this.el.style, {
          left: `${rect.x}px`, top: `${rect.y}px`,
          width: `${rect.w}px`, height: `${rect.h}px`,
        });
      }
    }, animate);
    this.#setMaximizeIcon("bi-fullscreen");
    this.focus();
    this.manager.persist();
  }

  /** 大きさが変わる操作を、変化前後の矩形を測って滑らかにつなぐ（FLIP）。 */
  #resize(apply, animate) {
    if (!animate) {
      apply();
      return;
    }
    const from = this.el.getBoundingClientRect();
    stopAnimations(this.el);
    apply();
    const to = this.el.getBoundingClientRect();
    if (!to.width || !to.height) return;
    play(this.el, [{ transform: deltaTransform(from, to), transformOrigin: "top left" },
                   { transform: "none", transformOrigin: "top left" }],
         { duration: DUR.move, easing: EASE_OUT });
  }

  toggleMaximize() {
    this.maximized ? this.unmaximize() : this.maximize();
  }

  async close({ force = false } = {}) {
    if (!force && typeof this.beforeClose === "function") {
      const proceed = await this.beforeClose();
      if (!proceed) return false;
    }
    for (const cleanup of this.cleanups) {
      try {
        cleanup();
      } catch (error) {
        console.error(error);
      }
    }
    this.cleanups = [];
    stopAnimations(this.el);
    await play(this.el, [{ transform: "none", opacity: 1 },
                         { transform: "translateY(8px) scale(.98)", opacity: 0 }],
               { duration: DUR.fast, easing: EASE_IN });
    this.el.remove();
    this.manager.afterClose(this);
    return true;
  }

  addCleanup(fn) {
    this.cleanups.push(fn);
  }

  /** 保存する配置。最大化・最小化中は実測が使えないので、通常時の矩形を返す
      （最小化中は display:none で 0×0、最大化中は画面いっぱいになるため）。 */
  geometry() {
    this.#remember();
    const rect = this.normalRect || { x: 0, y: 0, w: MIN_W, h: MIN_H };
    return {
      appId: this.appId,
      x: rect.x,
      y: rect.y,
      w: rect.w,
      h: rect.h,
      maximized: this.maximized,
      minimized: this.minimized,
    };
  }
}
