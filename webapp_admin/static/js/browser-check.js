/* 対応していないブラウザで開いたときに、崩れた画面の代わりに「使用できません」の案内だけを出す。

   画面の見た目は Tailwind CSS v4 と daisyUI 5 で作ってあり、新しい CSS の機能（color-mix()・@property・:has()）を
   前提にしている。それらが無いブラウザ（Chrome と Edge は 110 以前、Safari は 16.3 以前、Firefox は 127 以前）では、
   色も配置も付かず、何の画面なのか分からない形で出る。崩れたまま操作させるより、使えないことをはっきり伝える。

   どのページも、<head> でこのファイルを最初に読み込む（type="module" や defer は付けない。古いブラウザは
   モジュールを読めないので、付けるとこの案内そのものが出ない）。

   このファイルだけは、古いブラウザで動くことが目的なので、古い書き方（ES5）で書く。const・let・アロー関数・
   テンプレート文字列を使わない。見た目も CSS の class では付けられない（その CSS が効かないブラウザのための
   案内なので）。要るぶんだけを、ここで要素に直接入れる。

   貴金属サイト（webapp/static/browser-check.js）と管理画面（webapp_admin/static/js/browser-check.js）に、
   同じ中身のファイルを置いてある（ホストが別なので、1 つを共有できない）。直すときは両方を同じにする
   （tests/test_admin_static_assets.py が、同じであることを見る）。 */
(function () {
  "use strict";

  /* 画面の CSS が前提にしている機能が、全部あるか。
     - color-mix(): 色の濃淡（Chrome 111・Safari 16.2・Firefox 113 から）
     - :has(): daisyUI の部品の状態（Chrome 105・Safari 15.4・Firefox 121 から）
     - CSS.registerProperty: @property と同じ時期に入った口（Chrome 78・Safari 16.4・Firefox 128 から）。
       @property そのものは、スクリプトから有無を聞けない */
  function supported() {
    try {
      return !!(
        window.CSS &&
        typeof window.CSS.supports === "function" &&
        window.CSS.supports("color", "color-mix(in oklab, red, red)") &&
        window.CSS.supports("selector(:has(*))") &&
        typeof window.CSS.registerProperty === "function"
      );
    } catch (error) {
      return false;
    }
  }

  if (supported()) {
    return;
  }

  function line(tag, text, size) {
    var node = document.createElement(tag);
    node.appendChild(document.createTextNode(text));
    node.style.margin = "0 0 16px";
    node.style.fontSize = size;
    node.style.fontWeight = tag === "h1" ? "bold" : "normal";
    node.style.lineHeight = "1.7";
    return node;
  }

  /* ページの中身を全部外して、案内だけを置く（崩れた画面を残さない）。 */
  function show() {
    var body = document.body;
    if (!body || body.getAttribute("data-unsupported-browser")) {
      return;
    }
    while (body.firstChild) {
      body.removeChild(body.firstChild);
    }
    body.className = "";
    body.setAttribute("data-unsupported-browser", "true");
    body.style.margin = "0";
    body.style.padding = "15vh 24px 24px";
    body.style.fontFamily = "sans-serif";
    body.style.color = "#1f1f1f";
    body.style.background = "#ffffff";
    /* 地の色は <html> にも入れる（body は中身の高さしか無いので、画面の残りに元の地の色が出る）。 */
    document.documentElement.style.background = "#ffffff";

    var box = document.createElement("div");
    box.setAttribute("role", "alert");
    box.style.maxWidth = "32em";
    box.style.margin = "0 auto";
    box.appendChild(line("h1", "このブラウザでは使用できません", "22px"));
    box.appendChild(
      line(
        "p",
        "お使いのブラウザは、このページの表示に必要な機能に対応していません。" +
          "最新の Chrome・Edge・Safari・Firefox でお試しください" +
          "（Chrome と Edge は 111 以降、Safari は 16.4 以降、Firefox は 128 以降）。",
        "15px"
      )
    );
    box.appendChild(line("p", "This browser is not supported. Please use a recent version of Chrome, Edge, Safari or Firefox.", "13px"));
    body.appendChild(box);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", show);
  } else {
    show();
  }
  /* ほかのスクリプトが、あとから画面を描き足すことがある（管理画面のデスクトップなど）。読み込みが全部済んだ
     あとにも、もう一度、案内だけにする。 */
  window.addEventListener("load", function () {
    var body = document.body;
    if (body) {
      body.removeAttribute("data-unsupported-browser");
    }
    show();
  });
})();
