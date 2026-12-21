/* デスクトップの起動。
   タイル一覧を API から取り、前回の配置を復元し、ディープリンクを開く。 */

import * as api from "./lib/api.js";
import { el, measureScrollbar } from "./lib/dom.js";
import { toast } from "./lib/toast.js";
import { Desktop } from "./wm/desktop.js";
import { applyStoredWallpaper } from "./wm/wallpaper.js";

function targetFromLocation() {
  // 設定ページへ直接アクセスした場合、サーバが /admin/overview?open=<id> へ寄せる。
  // 以降のディープリンクはハッシュ（#tts）で扱う。
  const params = new URLSearchParams(window.location.search);
  const opened = params.get("open");
  if (opened) {
    params.delete("open");
    const query = params.toString();
    window.history.replaceState(null, "", window.location.pathname + (query ? `?${query}` : ""));
    return opened;
  }
  return window.location.hash.replace("#", "");
}

async function boot() {
  // 利用者が選んだ壁紙を、何より先に敷く（アプリ一覧を待つと、その間だけ既定の壁紙が見える）
  applyStoredWallpaper();

  // スクロールバーの太さを CSS 変数（--scrollbar）へ渡す（送り先の外にある要素を揃えるため）
  measureScrollbar();

  let target = targetFromLocation();
  // Access のログイン（/admin/dev）から戻ってきたら（管理画面は #dev で戻す）、開きたかった窓を開く（SQL エディタなど）。
  const returned = target === "dev" ? api.takeAccessReturn() : null;
  if (returned) target = returned;

  let groups;
  try {
    ({ groups } = await api.get("/admin/api/apps"));
  } catch (error) {
    // 壁紙の上の方に、横の真ん中へ寄せて出す（スタートは使えないので、案内より目立たせる）
    document.getElementById("desktop").append(
      el("div", { class: "absolute inset-x-4 top-6 mx-auto max-w-lg alert alert-error shadow-lg" },
         `アプリ一覧を取得できませんでした（${error.message}）`)
    );
    return;
  }

  const desktop = new Desktop({ groups, afterAccess: Boolean(returned) });

  const layout = Desktop.loadLayout();
  if (layout.length) {
    await desktop.restore(layout);
  }
  // open() は存在しない/権限が無い appId なら null を返す（トーストは open() 側で出す）。
  // その場合にスタートメニューも出さずに終わると、何も開かれていないのに
  // 真っ白な画面のまま放置される。
  const targetOpened = target ? Boolean(await desktop.open(target)) : false;
  if (!desktop.windows.size && !layout.length && (!target || !targetOpened)) {
    desktop.openStartMenu();
  }

  window.addEventListener("hashchange", () => {
    const id = window.location.hash.replace("#", "");
    if (id) desktop.open(id);
  });
}

boot().catch((error) => {
  console.error(error);
  toast(`起動に失敗しました（${error.message}）`, "danger", { duration: 0 });
});
