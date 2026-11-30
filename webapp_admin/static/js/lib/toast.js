/* 操作結果の通知。保存の成否はここで伝える（サーバ側 flash の置き換え）。

   見た目は daisyUI の toast（右下に積む入れ物）と alert（1 件ずつの知らせ）。alert は薄い地（alert-soft）にして、
   下のウィンドウの上でも字が読めるよう影で浮かせる。入れ物はタスクバー（高さ 48px）の上に置く。 */

import { el, icon } from "./dom.js";
import { DUR, EASE_IN, play } from "./motion.js";

/* 種類ごとの印と色。class は完全な名前で並べる（組み立てると Tailwind が拾えない）。
   種類の名前は呼び出し側との約束（"danger" は daisyUI では error）。 */
const VARIANTS = {
  success: { icon: "bi-check-circle-fill", class: "alert alert-soft alert-success" },
  danger: { icon: "bi-exclamation-circle-fill", class: "alert alert-soft alert-error" },
  warning: { icon: "bi-exclamation-triangle-fill", class: "alert alert-soft alert-warning" },
  info: { icon: "bi-info-circle-fill", class: "alert alert-soft alert-info" },
};

/* 1 件ぶんの並び: 印・文・閉じるボタン。文の列だけが伸び縮みし、長い文は折り返す。
   印と閉じるボタンは 1 行目の高さに留める（文が 2 行以上になっても上に揃う）。 */
const ALERT_LAYOUT = "w-full grid-cols-[auto_minmax(0,1fr)_auto] items-start gap-3 py-2.5 pr-2 shadow-lg";

let stackNode = null;

/** 入れ物を置く場所。モーダルのダイアログ（showModal()）が開いている間は、その中に置く。
    モーダルの外は、最上層に出たダイアログの幕の下になり、暗く沈んで押せない（閉じるボタンも効かない）ため。
    ダイアログが閉じたら、次に出すときに body へ戻す（閉じたダイアログの中は見えない）。 */
function host() {
  const modals = document.querySelectorAll("dialog:modal");
  return modals.length ? modals[modals.length - 1] : document.body;
}

function stack() {
  if (!stackNode) {
    stackNode = el("div", {
      class: "toast toast-end toast-bottom bottom-16 z-60 w-[min(24rem,calc(100vw-2rem))] items-stretch",
      "aria-live": "polite",
    });
  }
  const parent = host();
  if (stackNode.parentNode !== parent) parent.append(stackNode);
  return stackNode;
}

/** 出てきたときと同じ方向へ引いてから消す。押して消した場合も同じ動きにする。 */
function dismiss(node) {
  if (node.dataset.closing) return;
  node.dataset.closing = "1";
  play(node, [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "translateX(16px)" }],
       { duration: DUR.fast, easing: EASE_IN }).then(() => node.remove());
}

export function toast(message, variant = "info", { duration = 4000 } = {}) {
  const kind = VARIANTS[variant] || VARIANTS.info;
  const node = el(
    "div",
    { class: `${kind.class} ${ALERT_LAYOUT}`, role: "status" },
    icon(kind.icon, "mt-0.5 size-4"),
    el("div", { class: "text-sm leading-5 break-words", text: message }),
    el(
      "button",
      {
        // 押せる大きさ（32px、狭い画面は 40px）は保ちつつ、負の余白で 1 行目の高さ（20px）に収める
        class: "btn btn-ghost btn-sm btn-circle -my-1.5 max-md:-my-2.5 max-md:size-10",
        type: "button",
        "aria-label": "閉じる",
        onclick: () => dismiss(node),
      },
      icon("bi-x", "size-4")
    )
  );

  stack().append(node);
  if (duration > 0) window.setTimeout(() => dismiss(node), duration);
  return node;
}
