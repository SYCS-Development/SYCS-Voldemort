/* ウィンドウ内タブ。項目の多いパネル（TTS・開発者パネル）で使う。

   見た目は daisyUI の tabs（下線の型 tabs-border）。選んでいるタブは aria-selected="true" と tab-active で示す
   （daisyUI はどちらでも選んでいる見た目にする。読み上げには aria-selected が要る）。

   返す el の作り:
     div（縦に並べる flex）
       div.tabs[role=tablist]   … タブのボタン（多いときは横に送る）
       div                      … 中身（items[].node を並べ、選んでいないものは hidden）
   ウィンドウの高さいっぱいに広げて中身だけを送りたいときは、使う側で el に flex-1 を、中身の div
   （el.lastElementChild）に overflow-y-auto を足す。 */

import { el } from "./dom.js";
import { DUR, EASE_OUT, play } from "./motion.js";

/* 選んでいないタブの字の色（tab-active が付いていないあいだだけ効く）。SQL エディタの結果のタブも同じものを使う。 */
export const TAB_IDLE = "[&:not(.tab-active)]:text-base-content/70 [&:not(.tab-active)]:hover:text-base-content";
const TAB = `shrink-0 whitespace-nowrap aria-selected:text-primary ${TAB_IDLE}`;

/**
 * @param {{title: string, node: Node, badge?: string|number, onShow?: () => void}[]} items
 * @returns {{el: HTMLElement, select: (index:number)=>void, setBadge: (index:number, value:any)=>void}}
 */
export function createTabs(items) {
  const badges = [];
  const buttons = items.map((item, index) => {
    const badge = el("span", { class: "badge badge-sm badge-soft badge-primary ml-2",
                               hidden: item.badge === undefined || item.badge === null },
                     String(item.badge ?? ""));
    badges.push(badge);
    return el(
      "button",
      {
        // 選んでいるタブは字を primary に（下線は字の色を使うので、下線も primary になる）。
        // 選んでいないタブは、daisyUI のまま（字の色の 50%）だと下地との差が 3.2:1 しか無く読みにくいので、
        // 補足の字と同じ 70% にする（TAB_IDLE）。
        // shrink-0: タブが多くて帯からあふれるとき（スマホ幅の開発者パネルなど）、縮ませずに横へ送る。縮むと、
        // 数の印が題の下の行へ落ちる。
        class: index === 0 ? `tab tab-active ${TAB}` : `tab ${TAB}`,
        type: "button",
        role: "tab",
        "aria-selected": index === 0 ? "true" : "false",
        onclick: () => select(index),
      },
      item.title,
      badge
    );
  });

  const panels = items.map((item, index) => {
    item.node.hidden = index !== 0;
    return item.node;
  });

  function select(index) {
    const changed = panels[index] && panels[index].hidden;
    buttons.forEach((button, i) => {
      button.classList.toggle("tab-active", i === index);
      button.setAttribute("aria-selected", i === index ? "true" : "false");
    });
    panels.forEach((panel, i) => { panel.hidden = i !== index; });
    // 中身が入れ替わったことが分かるように、出てきた側だけを一度ふわっと出す
    if (changed) play(panels[index], [{ opacity: 0 }, { opacity: 1 }], { duration: DUR.base, easing: EASE_OUT });
    items[index]?.onShow?.();
  }

  function setBadge(index, value) {
    const badge = badges[index];
    if (!badge) return;
    const empty = value === undefined || value === null || value === 0 || value === "";
    badge.hidden = empty;
    badge.textContent = empty ? "" : String(value);
  }

  return {
    el: el("div", { class: "flex min-h-0 flex-col" },
           el("div", { class: "tabs tabs-border shrink-0 flex-nowrap overflow-x-auto", role: "tablist" }, buttons),
           el("div", { class: "min-h-0 flex-1 pt-4" }, panels)),
    select,
    setBadge,
  };
}
