/* サーバーのデータ。何を持っていて、どうすれば消えるかを1枚にする。

   消す口（DELETE /admin/api/guild-data）は先に入っていたが、叩く画面が無く、
   ドキュメントに書いてある「管理UIの『このサーバーのデータを削除』」がどこにも
   無い状態だった。ここがその画面。

   **確認はサーバーIDそのものを打たせる。** 押す前に番号を写しているあいだ、
   どのサーバーを消そうとしているのかを見ることになる。はい/いいえの窓を
   重ねて出さないのは、それが「読まずに押す」操作だから——写して打つより
   弱い確認を足しても、強くはならない。

   判断はサーバーが最終的にやり直す（打った文字列は confirm として送られ、
   API 側で guild_id と突き合わせる）。ここで押せなくしているのは、間違いを
   送る前に気づかせるための補助でしかない。 */

import * as api from "../lib/api.js";
import { el, icon, clear, field } from "../lib/dom.js";
import { toast } from "../lib/toast.js";

const ENDPOINT = "/admin/api/guild-data";

/** シェルが <meta> に埋めた値を読む。無ければ空文字。 */
function meta(name) {
  const node = document.querySelector(`meta[name="${name}"]`);
  return node ? node.getAttribute("content") || "" : "";
}

/* 一覧の 1 行（題と補足）と、その右に置くもの。地を変えた面の中に、細い線で区切って並べる。 */
const LIST = "list rounded-box bg-base-200";
const ROW = "list-row items-center gap-3 px-3 py-2.5";

function listRow(title, note, tail = null) {
  return el("li", { class: ROW },
            el("div", { class: "list-col-grow min-w-0" },
               el("div", { class: "truncate text-sm", text: title }),
               el("div", { class: "text-xs text-base-content/70", text: note })),
            tail);
}

/** 「設定 1 件 / 履歴 42 件」のように、消えた実数を並べる。
 *
 *  0 件のものも省かずに出す。「履歴」の行が無いと、履歴が元から無かったのか
 *  消し損ねたのかが読み手には分からない。 */
function removedRows(removed) {
  const counts = removed || {};
  return [
    ["設定", counts.settings, "settings.json のこのサーバー分"],
    ["監査履歴", counts.events, "入退室・ロール変更などの記録"],
    ["現在の状態", counts.states, "ユーザーごとの最新の状態"],
  ].map(([label, count, note]) =>
    listRow(label, note,
            el("span", { class: "whitespace-nowrap font-mono text-xs", text: `${Number(count) || 0} 件` })));
}

export function mount(win) {
  const guildId = meta("guild-id");
  const guildName = meta("guild-name") || "このサーバー";

  // ── 何を持っているか ──────────────────────────────────
  const stored = el(
    "section", { class: "card card-border border-base-300 bg-base-100" },
    el("div", { class: "card-body gap-3 p-4" },
       el("div", { class: "flex items-center gap-2" },
          icon("bi-database-fill", "size-4 text-base-content/70"),
          el("h2", { class: "text-sm font-semibold", text: "このサーバーについて保存しているもの" })),
       el("ul", { class: LIST },
          listRow("設定", "各画面で保存した内容（通知先・ロール・読み上げなど）"),
          listRow("ユーザー状態の監査履歴", "入退室・ロール変更・タイムアウトなどの記録と、その最新の状態")),
       el("p", { class: "text-xs text-base-content/70", text:
         "使っている限り、何年経っても勝手には消えません。自動で消えるのは "
         + "「Bot がこのサーバーに居ない」かつ「設定が10年間まったく触られていない」"
         + "ものだけです。片方だけでは消しません。" }))
  );

  // ── 消す ──────────────────────────────────────────────
  // 打った ID は等幅で見せる（写した桁を見比べやすい）。見本の文（placeholder）は、ほかの欄と同じ書体のままにする。
  // 大きさは、パソコンでは窓の中の小さめの段、スマホの幅（md 未満）では指で押せる中の段（40px）。
  const confirmInput = el("input", {
    class: "input input-sm max-md:input-md w-full font-mono placeholder:font-sans",
    type: "text", inputMode: "numeric", autocomplete: "off",
    // 見本として ID そのものを placeholder に置かない。空欄なのに入力済みに
    // 見えて、押せないボタンの理由が「打っていないから」だと分からなくなる。
    placeholder: "サーバーIDを入力", "aria-label": "確認のためのサーバーID",
  });
  // 取り消せない操作の入口なので error の淡いボタン（確かめは、上の ID を写して打つこと）
  const deleteButton = el("button", {
    class: "btn btn-sm max-md:btn-md btn-error btn-soft", type: "button", disabled: true,
    // 押せない理由を title に置く。理由の書いていない無効なボタンは、
    // 「壊れている」のか「まだ条件を満たしていない」のかが区別できない。
    title: "上のサーバーIDを一字一句そのまま入力すると押せます",
  }, icon("bi-trash"), "このサーバーのデータを削除");

  const dangerBody = el(
    "div", { class: "flex flex-col gap-3" },
    el("p", { class: "text-xs text-base-content/70", text:
      "設定と監査履歴をまとめて消します。監査履歴だけを消す方法は用意していません"
      + "——消したつもりで消し残る、という形にしないためです。" }),
    el("ul", { class: LIST },
       listRow(guildName, "いま開いているサーバー",
               el("code", { class: "whitespace-nowrap rounded-field bg-base-100 px-2.5 py-1 font-mono text-xs",
                            text: guildId }))),
    field("確認のため、上のサーバーIDを入力してください", confirmInput,
          "一字でも違うと削除のボタンは押せません。"),
    el("div", { class: "flex justify-end" }, deleteButton)
  );

  // 線を error の色にして、ほかの節と見分ける（題も error の色）
  const danger = el(
    "section", { class: "card card-border border-error/50 bg-base-100" },
    el("div", { class: "card-body gap-3 p-4" },
       el("div", { class: "flex items-start gap-2" },
          icon("bi-exclamation-triangle-fill", "mt-0.5 size-4 text-error"),
          el("div", { class: "min-w-0" },
             el("h2", { class: "text-sm font-semibold text-error", text: "このサーバーのデータを削除" }),
             el("p", { class: "text-xs text-base-content/70", text: "取り消しはできません。" }))),
       dangerBody)
  );

  clear(win.body).append(el("div", { class: "flex flex-col gap-4" }, stored, danger));

  /** 打たれた文字列が ID と1文字も違わないときだけ押せるようにする。 */
  function refresh() {
    deleteButton.disabled = confirmInput.value.trim() !== guildId;
  }
  confirmInput.addEventListener("input", refresh);

  /** 消えたあとの画面。**同じ操作をもう一度できる形で残さない。**
   *
   *  設定はもう無いので、この窓に居続けても意味が無い。何がいくつ消えたかを
   *  出して、サーバー選択へ戻る道だけを置く。 */
  function showResult(removed) {
    clear(dangerBody).append(
      el("p", { class: "text-sm", text: `${guildName}（${guildId}）のデータを削除しました。` }),
      el("ul", { class: LIST }, removedRows(removed)),
      el("div", { class: "flex justify-end" },
         el("a", { class: "btn btn-sm max-md:btn-md", href: "/admin/guilds" },
            icon("bi-arrow-left-right"), "サーバー選択へ戻る"))
    );
  }

  async function remove() {
    /* 押してから返ってくるまでの手応えを出す。監査履歴は別のデータベースに
       あるので、そちらが遠い/落ちているときは数秒から数十秒かかる。無言で
       止まると、押せていないと思って押し直すことになる。 */
    deleteButton.disabled = true;
    deleteButton.replaceChildren(el("span", { class: "loading loading-spinner loading-xs motion-reduce:hidden" }),
                                 document.createTextNode("削除中…"));
    try {
      const result = await api.del(`${ENDPOINT}?confirm=${encodeURIComponent(confirmInput.value.trim())}`);
      showResult(result.removed);
      toast("このサーバーのデータを削除しました", "success", { duration: 8000 });
    } catch (error) {
      toast(`削除できませんでした（${error.message}）`, "danger", { duration: 0 });
      deleteButton.replaceChildren(icon("bi-trash"), document.createTextNode("このサーバーのデータを削除"));
      refresh();
    }
  }
  deleteButton.addEventListener("click", remove);

  refresh();
}
