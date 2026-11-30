/* 出る・消える・行き先を測ってから動く、の動き（Web Animations API）。

   色が変わる・地が付く、のような状態の移り変わりは、画面の側の class（transition-colors・duration-200）で書く
   （CSS のファイルは持たない。決まりは docs/DESIGN_SYSTEM.ja.md の 5.）。
   ここに来るのは、要素が出てくる・消える動きと、「タスクバーのボタンの位置」「最大化前の矩形」のように、
   実際に測らないと終点が決まらない動き。

   拍と曲線は Material Design 3 の標準（standard）に寄せた、落ち着いたもの（跳ねない・行き過ぎない）。
   動きを抑える設定では即座に終わったものとして扱う（CSS の側は motion-reduce: で止めるが、
   Web Animations API はメディアクエリを見ないため、ここで明示的に降りる）。 */

const REDUCED = window.matchMedia("(prefers-reduced-motion: reduce)");

/** 長さ（ミリ秒）。CSS の transition に書くときは duration-100・duration-200 と揃える。 */
export const DUR = { fast: 100, base: 200, move: 250 };
/** 出てくる・止まる側（減速）。M3 の standard decelerate に近いもの。 */
export const EASE_OUT = "cubic-bezier(.2, 0, 0, 1)";
/** 消える・出ていく側（加速）。M3 の standard accelerate。 */
export const EASE_IN = "cubic-bezier(.3, 0, 1, 1)";

export const reducedMotion = () => REDUCED.matches;

/**
 * 要素を動かし、終わったら解決する Promise を返す。
 * 動きを抑える設定・アニメーション未対応の環境では、何もせず即座に解決する。
 * @returns {Promise<void>}
 */
export function play(node, keyframes, { duration = DUR.base, easing = EASE_OUT, fill = "both" } = {}) {
  if (!node || REDUCED.matches || typeof node.animate !== "function") return Promise.resolve();
  const animation = node.animate(keyframes, { duration, easing, fill });
  return animation.finished.catch(() => {}).then(() => {
    // fill を残したままだと以降の style 変更が効かなくなる
    try {
      animation.cancel();
    } catch {
      /* すでに要素が外れている */
    }
  });
}

/** 走っている動きを止める。次の動きを始める前に呼び、途中の姿勢を残さない。 */
export function stopAnimations(node) {
  if (!node || typeof node.getAnimations !== "function") return;
  for (const animation of node.getAnimations()) {
    try {
      animation.cancel();
    } catch {
      /* 終了済み */
    }
  }
}

/** 矩形 from から to への差分を transform で表す（FLIP の F と I）。 */
export function deltaTransform(from, to) {
  const sx = from.width / Math.max(to.width, 1);
  const sy = from.height / Math.max(to.height, 1);
  return `translate(${from.left - to.left}px, ${from.top - to.top}px) scale(${sx}, ${sy})`;
}
