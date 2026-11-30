/* 公開ページ（ランディング）の小さな挙動。モバイルナビの開閉のみ。

   テンプレート（landing.html）は Rust が描き、要素と class のほかの属性を変えられない（テストが基準と比べる）。
   そのため、ナビに hidden 属性を足せず、閉じた状態は Tailwind の hidden の class で作ってある。開閉はその class を
   付け外しする。掴む目印は、見た目を持たない js- の class にする（見た目の class を直しても、ここが外れない）。

   ナビには md:hidden も付けてあるので、開いたまま画面を広げても、広い画面では出ない。 */

const toggle = document.querySelector(".js-menu-toggle");
const nav = document.querySelector(".js-mobile-nav");

if (toggle && nav) {
  toggle.addEventListener("click", () => {
    // toggle は、付けたら true を返す（＝閉じた）。
    const open = !nav.classList.toggle("hidden");
    toggle.setAttribute("aria-expanded", open ? "true" : "false");
  });
}
