/* SQL エディタ（開発者専用）。

   左にオブジェクトの木、右上にエディタ、右下に結果。pgAdmin でよくやることを
   ひととおり: 表を覗く・DDL を見る・SQL を書いて実行する・結果を CSV に出す。

   実行は既定で読み取り専用（Postgres 側の READ ONLY トランザクション）。
   書き込みは明示的に切り替えたときだけで、切り替えは1回ごとに確認する。

   見た目は Tailwind と daisyUI の class だけで付ける（この画面だけの CSS は持たない）。
   ウィンドウの中身いっぱいに広げ（win.body の data-plain で余白を無くす）、木・エディタ・結果がそれぞれの中で
   送る。狭い画面（md 未満。スマホではウィンドウが画面いっぱい）では、木を畳んでエディタと結果だけにする。
   境目は窓の幅ではなく画面の幅で決める（パソコンで窓を狭くしても木は出したまま。畳むと出し直す手段が無いため）。 */

import * as api from "../lib/api.js";
import { el, icon, clear, loading } from "../lib/dom.js";
import { TAB_IDLE } from "../lib/tabs.js";
import { toast } from "../lib/toast.js";

const BASE = "/admin/api/sql";
const PREF_KEY = "sycs.sql.prefs";
const DRAFT_KEY = "sycs.sql.draft";
const HISTORY_KEY = "sycs.sql.history";
const HISTORY_MAX = 50;

/* ── 覚え書き（この画面の設定と下書き） ─────────────────── */

function readStore(key, fallback) {
  try {
    return JSON.parse(window.localStorage.getItem(key) || "") ?? fallback;
  } catch {
    return fallback;
  }
}

function writeStore(key, value) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    /* 保存できなくても画面は動く */
  }
}

/* ── 見た目の部品（class を組み立てずに、完全な名前で並べておく。Tailwind は文字として拾う） ── */

/* キーボードで来たときの輪。地の無いボタン（木の行・履歴の行）は daisyUI の btn ではないので、自分で付ける。 */
const FOCUS_RING = "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary";

/* エディタの 3 枚（行番号・色付きの下地・透明な文字の入力欄）と、字の幅を測る印。
   色付きの下地と入力欄を重ねるので、字の形・大きさ・行送り・余白・タブの幅を完全に揃えること
   （ずれると別物に見える）。余白（上下 6px・左右 10px）は、入力補完の候補を置く位置の計算（caretPosition）と同じ。 */
const CODE_FONT = "font-mono text-sm/5 [tab-size:2]";
const CODE_LAYER = `${CODE_FONT} m-0 px-2.5 py-1.5 whitespace-pre`;

/* SQL の色分け（字の種類 → 色）。キーワードは主な色の太字、文字列は success、数は warning、注釈は弱めの斜体
   （補足の字と同じ 70%。1 行目の注釈が、キー操作のただ 1 つの案内なので、読める濃さにする）。 */
const TOKEN_CLASS = {
  k: "font-semibold text-primary",
  s: "text-success",
  n: "text-warning",
  c: "italic text-base-content/70",
  o: "text-base-content/60",
};

/* 結果の表のます。長い値は 1 行で切って「…」にする（幅の上限は 28rem）。 */
const CELL = "max-w-md truncate border-r border-base-content/10 align-top";
/* 行番号の列（横に送っても左に留まる）。 */
const ROWNUM = "sticky left-0 z-1 bg-base-200 text-right tabular-nums text-base-content/50";

/* 結果の上のタブ。選んでいるものは字と下線が primary、選んでいないものは窓のタブと同じ濃さ（TAB_IDLE）。
   エラーのタブは、いつも error の色。 */
const RESULT_TAB = `tab gap-1.5 whitespace-nowrap [&.tab-active]:text-primary ${TAB_IDLE}`;
const ERROR_TAB = "tab gap-1.5 whitespace-nowrap text-error";

/* 読み取り専用と書き込みの切り替えのボタン（いまの状態を書く）。読み取り専用は地の無いボタン、書き込みは
   危ない側（error の薄い地に赤い字）。スマホ幅では 40px。
   aria-pressed は付けない: 字が状態で変わるボタンに付けると、読み上げが「読み取り専用、オフ」のように、逆の意味に
   聞こえる（スイッチにしたときと同じ取り違え）。作り直す前も付けていなかった。いまの状態は、ボタンの字が言う。 */
const MODE_READ = "btn btn-sm btn-ghost max-md:btn-md";
const MODE_WRITE = "btn btn-sm btn-error btn-soft max-md:btn-md";

/* 上の帯の数の欄の、名前と欄を包む label（名前は補足の字と同じ 70%）。 */
const NUMBER_LABEL = "flex items-center gap-1.5 text-xs whitespace-nowrap text-base-content/70";

/* 結果・履歴・メッセージの上の細い帯（件数や状態と、CSV・消すのボタン）。 */
const RESULT_HEAD =
  "flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b border-base-300 px-3 py-1.5 " +
  "text-xs text-base-content/70 tabular-nums";
/* 何も無いときの文（案内なので、補足の字と同じ 70%）。 */
const EMPTY = "px-4 py-8 text-center text-sm text-base-content/70";

/* ── SQL の色分け ────────────────────────────────────────── */

const KEYWORDS = new Set(`
  select from where group by having order limit offset insert into values update set delete
  create alter drop table view index unique primary key foreign references constraint
  join inner left right full outer cross on using union all except intersect distinct
  and or not null is in like ilike between exists case when then else end as asc desc
  with recursive returning conflict do nothing begin commit rollback explain analyze
  analyse verbose grant revoke truncate cascade restrict default check column add rename
  materialized refresh function trigger sequence schema database extension if else
  count sum avg min max coalesce nullif cast now current_timestamp current_date interval
  array unnest generate_series jsonb_agg json_agg string_agg row_number over partition
  true false lateral offset fetch first next rows only window filter
`.trim().split(/\s+/));

const TOKEN = /(--[^\n]*|\/\*[\s\S]*?\*\/)|('(?:[^']|'')*'|\$\$[\s\S]*?\$\$|"(?:[^"]|"")*")|(\b\d+(?:\.\d+)?\b)|([A-Za-z_][A-Za-z0-9_$]*)|(\s+)|([^\s\w])/g;

/** 色分けした断片を <pre> に流し込む（innerHTML は使わない）。 */
function paint(target, sql) {
  const parts = [];
  let match;
  TOKEN.lastIndex = 0;
  while ((match = TOKEN.exec(sql)) !== null) {
    const [text, comment, literal, number, word, space, symbol] = match;
    if (comment) parts.push(["c", text]);
    else if (literal) parts.push(["s", text]);
    else if (number) parts.push(["n", text]);
    else if (word) parts.push([KEYWORDS.has(text.toLowerCase()) ? "k" : "", text]);
    else if (space) parts.push(["", text]);
    else if (symbol) parts.push(["o", text]);
  }
  clear(target).append(
    ...parts.map(([kind, text]) =>
      kind ? el("span", { class: TOKEN_CLASS[kind], text }) : document.createTextNode(text)
    ),
    // 最終行が空でも行の高さを保つ
    document.createTextNode("\n")
  );
}

/* ── 小さな部品 ─────────────────────────────────────────── */

const bytes = (n) => {
  if (!n) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value >= 10 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
};

const KIND_LABEL = { r: "テーブル", p: "テーブル", v: "ビュー", m: "マテビュー", f: "外部表" };

/* 木の欄は狭いので、Postgres の長い型名は短い別名で出す（psql の表記に寄せる）。 */
const TYPE_ALIAS = [
  ["timestamp with time zone", "timestamptz"],
  ["timestamp without time zone", "timestamp"],
  ["time with time zone", "timetz"],
  ["character varying", "varchar"],
  ["double precision", "float8"],
  ["boolean", "bool"],
  ["integer", "int4"],
  ["bigint", "int8"],
  ["smallint", "int2"],
];

function shortType(type) {
  for (const [long, short] of TYPE_ALIAS) {
    if (type.startsWith(long)) return short + type.slice(long.length);
  }
  return type;
}

/** 予約語や大文字を含む名前だけ引用符で包む。 */
function ident(name) {
  return /^[a-z_][a-z0-9_]*$/.test(name) && !KEYWORDS.has(name) ? name : `"${name.replace(/"/g, '""')}"`;
}

/** 結果の帯に置く、控えめなボタン（CSV・消す）。スマホ幅では押しやすい 40px にし、帯の高さ（44px）は
    変えないよう、上下にはみ出させる。 */
function toolButton(label, iconName, onclick) {
  return el("button", { class: "btn btn-sm btn-ghost max-md:btn-md max-md:-my-1", type: "button", onclick },
            icon(iconName), label);
}

/* ── 本体 ───────────────────────────────────────────────── */

export async function mount(win) {
  // 余白を無くし、中身（木・エディタ・結果）がウィンドウの端まで使う
  win.body.dataset.plain = "";
  clear(win.body).append(loading("接続先を調べています…"));

  let servers;
  try {
    ({ servers } = await api.get(`${BASE}/servers`));
  } catch (error) {
    clear(win.body).append(el("div", { class: "alert alert-soft alert-error m-4 text-sm" },
      icon("bi-exclamation-triangle-fill", "size-4"), `接続先を取得できませんでした（${error.message}）`));
    return;
  }
  if (!servers.length) {
    clear(win.body).append(el("div", { class: EMPTY, text: "接続先が設定されていません。" }));
    return;
  }

  const prefs = readStore(PREF_KEY, {});
  const state = {
    servers,
    server: servers.find((s) => s.id === prefs.server) || servers[0],
    database: null,
    limit: Number(prefs.limit) || 500,
    timeout: Number(prefs.timeout) || 15,
    write: false,          // 書き込みは開くたびに切る
    objects: null,
    running: null,
    results: [],
  };
  const databases = state.server.databases.map((d) => d.name);
  state.database = databases.includes(prefs.database) ? prefs.database : (databases[0] || state.server.defaultDatabase);

  const ui = buildLayout(win, state);
  clear(win.body).append(ui.root);
  ui.setServer(state.server, state.database);
  await ui.loadObjects();
  ui.editor.focus();
}

function buildLayout(win, state) {
  /* ── 上部の操作列 ─────────────────────────────────────── */
  /* 押す所はパソコンでは小さい段（*-sm）、スマホ幅（md 未満）では 40px の中の段にする。
     選択の幅は中身に合わせる（最小 7rem・最大 11rem）。スマホでは 1 段目の幅に合わせて伸び縮みする
     （入らない名前は … で切る）。 */
  const serverSelect = el(
    "select",
    {
      class: "select select-sm w-auto max-w-44 min-w-28 max-md:select-md max-md:min-w-0 max-md:grow",
      onchange: () => selectServer(serverSelect.value),
    },
    state.servers.map((server) =>
      el("option", { value: server.id, text: server.label, selected: server.id === state.server.id })
    )
  );
  const databaseSelect = el("select", {
    class: "select select-sm w-auto max-w-44 min-w-28 max-md:select-md max-md:min-w-0 max-md:grow",
    onchange: () => selectDatabase(databaseSelect.value),
  });
  /* 数の欄は、名前を欄の前に置く（作り直す前と同じ）。幅は桁数（上限は 4 桁・秒は 3 桁）と、上下の矢印の分。
     字の色は、名前（70%）を継がないよう、欄で戻す。 */
  const limitInput = el("input", {
    class: "input input-sm w-16 px-2 text-base-content tabular-nums max-md:input-md",
    type: "number", min: "1", max: "5000", value: String(state.limit),
    title: "取り出す行の上限",
    onchange: () => { state.limit = clampNumber(limitInput, 1, 5000, 500); savePrefs(); },
  });
  const timeoutInput = el("input", {
    class: "input input-sm w-14 px-2 text-base-content tabular-nums max-md:input-md",
    type: "number", min: "1", max: "120", value: String(state.timeout),
    title: "1文あたりの制限時間（秒）",
    onchange: () => { state.timeout = clampNumber(timeoutInput, 1, 120, 15); savePrefs(); },
  });

  /* 読み取り専用と書き込みの切り替え。いまの状態を書いたボタン（作り直す前と同じ）。書き込みのあいだは
     COMMIT するので、危ない側（error）の色にし、エディタの上に注意の帯を出す。書き込みにするときだけ、
     毎回確かめのダイアログを挟む（toggleMode）。見た目と字は renderMode が入れる。 */
  const modeButton = el("button", { class: MODE_READ, type: "button", onclick: toggleMode });
  const writeNotice = el(
    "div",
    { class: "alert alert-soft alert-warning shrink-0 items-start rounded-none border-x-0 border-t-0 px-3 py-2 " +
             "text-sm",
      hidden: true },
    // 文が 2 行になっても（スマホ幅）、印は 1 行目の高さに置く
    icon("bi-exclamation-triangle-fill", "mt-0.5 size-4"),
    // alert は 2 つ目の子を広げる作りなので、見出しと文は 1 つにまとめる（分けると文が右端へ寄る）
    el("span", {},
       el("span", { class: "me-2 font-semibold", text: "書き込みモード" }),
       "実行した SQL はコミットされ、元に戻せません。")
  );

  const runButton = el("button", { class: "btn btn-sm btn-primary max-md:btn-md", type: "button", onclick: run },
                       icon("bi-play-fill"), "実行");
  const cancelButton = el("button", { class: "btn btn-sm btn-error btn-soft max-md:btn-md", type: "button",
                                      hidden: true, onclick: cancel },
                          icon("bi-slash-circle-fill"), "中止");
  /* 状態の字は、残りの幅に収める（段を増やさない）。入らない分は … で切り、全文は title に入れる（setStatus）。
     スマホの幅では残りが 40px ほどしか無く、「0 文・…」としか出ない（title も、指では見られない）。そこだけは
     作り直す前と同じく、下の段に回して全文を出す（まだ何も流していないあいだは、段を作らない）。 */
  const status = el("span", {
    class: "min-w-0 flex-1 truncate text-right text-xs text-base-content/70 tabular-nums " +
           "empty:hidden max-md:basis-full max-md:text-left",
  });

  /* 接続先と実行の組（スマホでは、この組だけで 1 段目にし、選択を縮めて 1 段に収める）と、実行のしかた・状態
     （2 段目）。パソコンの窓の幅では、全部が 1 段に並ぶ。 */
  const bar = el(
    "div",
    { class: "flex shrink-0 flex-wrap items-center gap-2 border-b border-base-300 px-3 py-2" },
    el("div", { class: "flex flex-wrap items-center gap-2 max-md:w-full max-md:flex-nowrap" },
       serverSelect,
       databaseSelect,
       el("button", {
         class: "btn btn-sm btn-ghost btn-circle max-md:size-10", type: "button", title: "オブジェクトを読み直す",
         "aria-label": "オブジェクトを読み直す", onclick: () => loadObjects(true),
       }, icon("bi-arrow-clockwise", "size-4")),
       // 区切りの線（スマホでは幅を詰めるために出さない）
       el("span", { class: "h-5 w-px bg-base-300 max-md:hidden", "aria-hidden": "true" }),
       runButton,
       cancelButton),
    modeButton,
    el("label", { class: NUMBER_LABEL }, "上限", limitInput),
    el("label", { class: NUMBER_LABEL }, "秒", timeoutInput),
    status
  );

  /* ── 左: オブジェクトの木 ─────────────────────────────── */
  const filter = el("input", {
    type: "search", placeholder: "テーブルを絞り込み…",
    oninput: () => renderTree(),
  });
  const tree = el("div", { class: "min-h-0 flex-1 overflow-auto px-1.5 pt-1 pb-3" });
  // スマホ（画面の幅が md 未満）では畳む。パソコンでは、窓を狭くしても出したまま（root の列も同じ境目）
  const side = el(
    "div",
    { class: "hidden min-h-0 flex-col border-r border-base-300 md:flex" },
    el("div", { class: "shrink-0 border-b border-base-300 p-2" },
       el("label", { class: "input input-sm w-full" }, icon("bi-search", "size-3.5 opacity-60"), filter)),
    tree
  );

  /* ── 右上: エディタ ───────────────────────────────────── */
  const gutter = el("div", {
    class: `${CODE_FONT} w-12 shrink-0 overflow-hidden border-r border-base-300 bg-base-200 py-1.5 pr-2 ` +
           "text-right text-base-content/50 select-none",
    "aria-hidden": "true",
  });
  const highlight = el("pre", {
    class: `${CODE_LAYER} pointer-events-none absolute inset-0 origin-top-left overflow-hidden text-base-content ` +
           "group-data-[composing]/code:invisible",
    "aria-hidden": "true",
  });
  const editor = el("textarea", {
    class: `${CODE_LAYER} absolute inset-0 size-full resize-none overflow-auto border-0 bg-transparent ` +
           "text-transparent caret-primary outline-none selection:bg-primary/30 " +
           "group-data-[composing]/code:text-base-content",
    spellcheck: "false", autocomplete: "off", autocapitalize: "off",
    wrap: "off", "aria-label": "SQL",
    oninput: sync,
    onscroll: syncScroll,
    onkeydown: onKeyDown,
    onclick: () => closeSuggest(),
    // 変換中は下地（色付き）を隠して素の文字を見せる。透明のままだと
    // 日本語を打っている最中だけ何も見えなくなる。
    oncompositionstart: () => { code.dataset.composing = ""; },
    oncompositionend: () => { delete code.dataset.composing; sync(); },
  });
  // 地はエディタと同じなので、縁は字の色の 20% にして、ダークでも箱の形が見えるようにする
  const suggest = el("div", {
    class: "absolute z-10 max-h-52 min-w-40 overflow-auto rounded-box border border-base-content/20 bg-base-100 " +
           "p-1 shadow-lg",
    hidden: true,
  });
  /* エディタの枠。フォーカスがあるあいだは、内側に細い primary の線を引く（入力欄が透明で輪が見えないため）。 */
  const code = el(
    "div",
    {
      class: "group/code relative flex h-56 min-h-[90px] shrink-0 overflow-hidden bg-base-100 " +
             "after:pointer-events-none after:absolute after:inset-0 after:ring-primary/50 after:ring-inset " +
             "focus-within:after:ring-2",
    },
    gutter,
    el("div", { class: "relative min-w-0 flex-1" }, highlight, editor, suggest)
  );

  /* ── 右下: 結果 ───────────────────────────────────────── */
  // スマホ幅では、タブの高さを 40px に（中の段）
  const resultTabs = el("div", {
    class: "tabs tabs-border tabs-sm shrink-0 flex-nowrap overflow-x-auto border-b border-base-300 px-1.5 " +
           "[scrollbar-width:none] empty:hidden max-md:tabs-md",
  });
  const resultBody = el("div", { class: "min-h-0 flex-1 overflow-hidden" });
  const results = el("div", { class: "flex min-h-0 flex-1 flex-col" }, resultTabs, resultBody);

  const splitter = el("div", {
    class: "relative h-2 shrink-0 cursor-row-resize touch-none border-y border-base-300 bg-base-200 " +
           "transition-colors duration-100 hover:bg-primary/20 max-md:h-4 " +
           "after:absolute after:top-1/2 after:left-1/2 after:h-1 after:w-8 after:-translate-1/2 " +
           "after:rounded-full after:bg-base-content/20",
    title: "ドラッグで高さを変える",
  });
  const main = el("div", { class: "flex min-h-0 min-w-0 flex-col" }, bar, writeNotice, code, splitter, results);

  /* 書き込みに切り替える前の確かめ（ダイアログは最上層に出るので、ウィンドウに閉じ込められない）。
     最初のフォーカスは「切り替える」（作り直す前の window.confirm() と同じく、Enter で OK になる）。 */
  const confirmDialog = el(
    "dialog",
    { class: "modal" },
    el("div", { class: "modal-box max-w-md" },
       el("h3", { class: "flex items-center gap-2 text-base font-semibold" },
          icon("bi-exclamation-triangle-fill", "size-5 text-error"), "書き込みモードに切り替えます。"),
       el("p", { class: "pt-3 text-sm text-base-content/80", text: "実行した SQL はコミットされ、元に戻せません。よろしいですか？" }),
       el("div", { class: "modal-action" },
          el("button", { class: "btn btn-sm max-md:btn-md", type: "button",
                         onclick: () => confirmDialog.close("cancel") }, "キャンセル"),
          el("button", { class: "btn btn-sm btn-error max-md:btn-md", type: "button", autofocus: true,
                         onclick: () => confirmDialog.close("ok") }, "切り替える"))),
    // 幕を押したら閉じる（切り替えない）。Tab では止まらない（閉じるのは Esc とキャンセルで足りる）
    el("form", { class: "modal-backdrop", method: "dialog" },
       el("button", { type: "submit", tabindex: "-1" }, "閉じる"))
  );

  const root = el(
    "div",
    { class: "grid h-full min-h-0 grid-cols-1 bg-base-100 text-sm md:grid-cols-[16rem_minmax(0,1fr)]" },
    side,
    main,
    confirmDialog
  );

  wireSplitter(splitter, code);

  /* ── 状態と描画 ───────────────────────────────────────── */

  function savePrefs() {
    writeStore(PREF_KEY, {
      server: state.server.id, database: state.database, limit: state.limit, timeout: state.timeout,
    });
  }

  function draftKey() {
    return `${DRAFT_KEY}.${state.server.id}.${state.database}`;
  }

  function setServer(server, database) {
    state.server = server;
    state.database = database;
    clear(databaseSelect).append(
      ...(server.databases.length ? server.databases : [{ name: database }]).map((db) =>
        el("option", {
          value: db.name,
          text: db.bytes ? `${db.name}（${bytes(db.bytes)}）` : db.name,
          selected: db.name === database,
        })
      )
    );
    editor.value = readStore(draftKey(), "") || defaultQuery();
    sync();
    renderMode();
    if (server.error) toast(`${server.label}: ${server.error}`, "danger", { duration: 8000 });
    savePrefs();
  }

  function selectServer(id) {
    const server = state.servers.find((s) => s.id === id);
    if (!server) return;
    const first = server.databases[0]?.name || server.defaultDatabase;
    setServer(server, first);
    loadObjects();
  }

  function selectDatabase(name) {
    saveDraft();
    state.database = name;
    editor.value = readStore(draftKey(), "") || defaultQuery();
    sync();
    savePrefs();
    loadObjects();
  }

  function defaultQuery() {
    return "-- Ctrl+Enter で実行（選択範囲があればその部分だけ）\nSELECT now();\n";
  }

  function saveDraft() {
    writeStore(draftKey(), editor.value);
  }

  /* ── 木 ───────────────────────────────────────────────── */

  async function loadObjects(notify = false) {
    clear(tree).append(loading("オブジェクトを読み込み中…"));
    try {
      state.objects = await api.get(
        `${BASE}/objects?server=${encodeURIComponent(state.server.id)}&database=${encodeURIComponent(state.database)}`
      );
      renderTree();
      if (notify) toast("オブジェクトを読み直しました", "success");
    } catch (error) {
      state.objects = null;
      clear(tree).append(el("div", { class: "alert alert-soft alert-error m-1.5 text-xs", text: error.message }));
    }
  }

  function renderTree() {
    if (!state.objects) return;
    const needle = filter.value.trim().toLowerCase();
    const nodes = [];
    for (const schema of state.objects.schemas) {
      const tables = schema.tables.filter(
        (table) => !needle || table.name.toLowerCase().includes(needle)
                || table.columns.some((column) => column.name.toLowerCase().includes(needle))
      );
      if (!tables.length) continue;
      nodes.push(
        el("div", { class: "flex items-center gap-1.5 px-2.5 pt-3 pb-1 text-xs font-semibold text-base-content/70" },
           icon("bi-boxes", "size-3.5"), schema.name,
           el("span", { class: "badge badge-sm badge-soft ms-auto tabular-nums", text: String(tables.length) })),
        ...tables.map((table) => tableNode(schema.name, table))
      );
    }
    clear(tree).append(
      ...(nodes.length ? nodes : [el("div", { class: EMPTY, text: needle ? "見つかりません" : "テーブルがありません" })])
    );
  }

  function tableNode(schemaName, table) {
    const columns = el("div", { class: "pt-0.5 pb-1.5", hidden: true });
    const head = el(
      "div",
      {
        class: "group/table flex items-center rounded-field hover:bg-base-200",
        title: `${KIND_LABEL[table.kind] || ""} 約 ${table.approxRows.toLocaleString()} 行 / ${bytes(table.bytes)}`,
      },
      el("button", {
        class: "flex min-w-0 flex-1 items-center gap-1.5 truncate rounded-field py-1.5 pr-1 pl-3 text-left text-sm " +
               `group-data-[open]/table:font-semibold ${FOCUS_RING}`,
        type: "button",
        onclick: () => {
          if (!columns.children.length) {
            columns.append(...table.columns.map(columnRow));
          }
          columns.hidden = !columns.hidden;
          head.toggleAttribute("data-open", !columns.hidden);
        },
      }, icon(table.kind === "v" || table.kind === "m" ? "bi-file-text" : "bi-list", "size-3.5 text-base-content/60"),
         el("span", { class: "truncate", text: table.name })),
      // 上に乗ったとき・中にフォーカスがあるときだけ出す
      el("span", { class: "flex gap-0.5 pr-1 opacity-0 group-focus-within/table:opacity-100 group-hover/table:opacity-100" },
         el("button", {
           class: "btn btn-xs btn-ghost btn-square", type: "button", title: "先頭の行を見る", "aria-label": "先頭の行を見る",
           onclick: () => runSnippet(`SELECT * FROM ${ident(schemaName)}.${ident(table.name)} LIMIT ${state.limit};`),
         }, icon("bi-play-fill", "size-3.5")),
         el("button", {
           class: "btn btn-xs btn-ghost btn-square", type: "button", title: "定義（DDL）", "aria-label": "定義（DDL）",
           onclick: () => showDdl(schemaName, table.name),
         }, icon("bi-file-text", "size-3.5")))
    );
    return el("div", {}, head, columns);
  }

  function columnRow(column) {
    return el(
      "button",
      {
        class: "flex w-full items-baseline gap-2 rounded-field py-1 pr-2.5 pl-8 text-left text-xs " +
               `text-base-content/70 hover:bg-base-200 hover:text-base-content ${FOCUS_RING}`,
        type: "button",
        title: `${column.name} ${column.type}${column.default ? `（既定値: ${column.default}）` : ""}`,
        onclick: () => insertAtCaret(column.name),
      },
      // 幅が足りないときは、名前より先に型のほうを削る
      el("span", { class: "min-w-0 flex-auto truncate font-mono", text: column.name }),
      el("span", { class: "min-w-0 flex-initial truncate text-base-content/50", text: shortType(column.type) }),
      column.pk ? el("span", { class: "badge badge-xs badge-soft badge-primary shrink-0", text: "PK" }) : null,
      !column.pk && column.notNull ? el("span", { class: "badge badge-xs badge-ghost shrink-0", text: "NN" }) : null
    );
  }

  async function showDdl(schemaName, table) {
    try {
      const { ddl } = await api.get(
        `${BASE}/ddl?server=${encodeURIComponent(state.server.id)}&database=${encodeURIComponent(state.database)}`
        + `&schema=${encodeURIComponent(schemaName)}&table=${encodeURIComponent(table)}`
      );
      showMessage(
        el("pre", {
          class: "m-3 min-h-0 flex-1 overflow-auto rounded-box bg-base-200 p-3 font-mono text-xs/5 whitespace-pre",
          text: ddl,
        }),
        `${schemaName}.${table} の定義`
      );
    } catch (error) {
      toast(error.message, "danger");
    }
  }

  /* ── エディタ ─────────────────────────────────────────── */

  function sync() {
    paint(highlight, editor.value);
    const lines = editor.value.split("\n").length;
    if (gutter.childElementCount !== lines) {
      clear(gutter).append(
        ...Array.from({ length: lines }, (_, i) => el("div", { text: String(i + 1) }))
      );
    }
    syncScroll();
    saveDraft();
  }

  function syncScroll() {
    highlight.style.transform = `translate(${-editor.scrollLeft}px, ${-editor.scrollTop}px)`;
    gutter.scrollTop = editor.scrollTop;
  }

  /** 木の列名をクリックして挿す。続けて別の列を押しても読めるよう、
      直前が識別子の文字（英数字・_・"・]）のときだけ ", " を前置する。
      "table1." の直後や空白の直後はそのまま挿すので、修飾名を組み立てたり
      SELECT の直後に置いたりする分には区切りが増えない。 */
  function insertAtCaret(text) {
    const start = editor.selectionStart;
    const end = editor.selectionEnd;
    const before = editor.value.slice(Math.max(0, start - 1), start);
    const insert = /[\w"\]]/.test(before) ? `, ${text}` : text;
    editor.setRangeText(insert, start, end, "end");
    editor.focus();
    sync();
  }

  function selectedSql() {
    const { selectionStart, selectionEnd, value } = editor;
    const picked = value.slice(selectionStart, selectionEnd).trim();
    return picked || value;
  }

  function onKeyDown(event) {
    if (suggestOpen() && handleSuggestKey(event)) return;

    if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
      event.preventDefault();
      run();
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.code === "Space") {
      event.preventDefault();
      openSuggest();
      return;
    }
    if (event.key === "Tab") {
      event.preventDefault();
      indent(event.shiftKey);
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.key === "/") {
      event.preventDefault();
      toggleComment();
    }
  }

  function indent(back) {
    const { selectionStart, selectionEnd, value } = editor;
    if (selectionStart === selectionEnd && !back) {
      editor.setRangeText("  ", selectionStart, selectionEnd, "end");
      sync();
      return;
    }
    const from = value.lastIndexOf("\n", selectionStart - 1) + 1;
    const to = value.indexOf("\n", selectionEnd);
    const end = to === -1 ? value.length : to;
    const block = value.slice(from, end);
    const next = block
      .split("\n")
      .map((line) => (back ? line.replace(/^ {1,2}/, "") : "  " + line))
      .join("\n");
    editor.setRangeText(next, from, end, "select");
    sync();
  }

  function toggleComment() {
    const { selectionStart, selectionEnd, value } = editor;
    const from = value.lastIndexOf("\n", selectionStart - 1) + 1;
    const to = value.indexOf("\n", selectionEnd);
    const end = to === -1 ? value.length : to;
    const lines = value.slice(from, end).split("\n");
    const commented = lines.every((line) => !line.trim() || line.trimStart().startsWith("--"));
    const next = lines
      .map((line) => (commented ? line.replace(/^(\s*)-- ?/, "$1") : line.trim() ? `-- ${line}` : line))
      .join("\n");
    editor.setRangeText(next, from, end, "select");
    sync();
  }

  /* ── 入力補完（Ctrl+Space） ───────────────────────────── */

  let suggestItems = [];
  let suggestIndex = 0;

  const suggestOpen = () => !suggest.hidden;

  function currentWord() {
    const upto = editor.value.slice(0, editor.selectionStart);
    const match = /[A-Za-z_][A-Za-z0-9_]*$/.exec(upto);
    return match ? match[0] : "";
  }

  function candidates(word) {
    const needle = word.toLowerCase();
    const names = new Set();
    for (const schema of state.objects?.schemas || []) {
      names.add(schema.name);
      for (const table of schema.tables) {
        names.add(table.name);
        for (const column of table.columns) names.add(column.name);
      }
    }
    for (const keyword of KEYWORDS) names.add(keyword.toUpperCase());
    return [...names]
      .filter((name) => name.toLowerCase().startsWith(needle) && name.toLowerCase() !== needle)
      .sort((a, b) => a.length - b.length || a.localeCompare(b))
      .slice(0, 12);
  }

  function openSuggest() {
    const word = currentWord();
    suggestItems = candidates(word);
    if (!suggestItems.length) {
      closeSuggest();
      return;
    }
    suggestIndex = 0;
    clear(suggest).append(
      ...suggestItems.map((name, index) =>
        el("button", {
          // 選んでいる候補は data-active（矢印キーで動かす）。地は primary の 20%（ダークでも、ほかの候補と見分ける）
          class: "block w-full rounded-field px-2 py-1 text-left font-mono text-sm hover:bg-base-200 " +
                 "data-[active]:bg-primary/20 data-[active]:text-primary",
          type: "button",
          "data-active": index === 0 ? "" : null,
          onclick: () => acceptSuggest(index),
        }, name)
      )
    );
    const { line, column } = caretPosition();
    suggest.style.left = `${column}px`;
    suggest.style.top = `${line}px`;
    suggest.hidden = false;
  }

  function closeSuggest() {
    suggest.hidden = true;
    suggestItems = [];
  }

  function caretPosition() {
    const upto = editor.value.slice(0, editor.selectionStart);
    const lines = upto.split("\n");
    const metrics = charMetrics();
    /* 1文字の幅は「10文字を測って10で割った」小数。行数・桁数に掛けるので、
       下の行・長い行ほど誤差が積もり、候補がキャレットから離れていく。
       置く直前に丸める。 */
    return {
      line: Math.round(lines.length * metrics.height + 6 - editor.scrollTop),
      column: Math.round(
        (lines[lines.length - 1].length) * metrics.width + 10 - editor.scrollLeft),
    };
  }

  let metricsCache = null;
  function charMetrics() {
    if (metricsCache) return metricsCache;
    // エディタと同じ字で 10 文字を測る（absolute なので block になり、高さは行送りと同じ 20px になる）
    const probe = el("span", { class: `${CODE_FONT} invisible absolute whitespace-pre`, text: "0000000000" });
    code.append(probe);
    const rect = probe.getBoundingClientRect();
    metricsCache = { width: rect.width / 10, height: rect.height };
    probe.remove();
    return metricsCache;
  }

  function handleSuggestKey(event) {
    if (event.key === "Escape") { closeSuggest(); event.preventDefault(); return true; }
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const delta = event.key === "ArrowDown" ? 1 : -1;
      suggestIndex = (suggestIndex + delta + suggestItems.length) % suggestItems.length;
      [...suggest.children].forEach((node, index) => node.toggleAttribute("data-active", index === suggestIndex));
      return true;
    }
    if (event.key === "Enter" || event.key === "Tab") {
      event.preventDefault();
      acceptSuggest(suggestIndex);
      return true;
    }
    return false;
  }

  function acceptSuggest(index) {
    const name = suggestItems[index];
    if (!name) return;
    const word = currentWord();
    const start = editor.selectionStart - word.length;
    editor.setRangeText(name, start, editor.selectionStart, "end");
    closeSuggest();
    editor.focus();
    sync();
  }

  /* ── 実行 ─────────────────────────────────────────────── */

  function renderMode() {
    clear(modeButton).append(
      icon(state.write ? "bi-pencil" : "bi-shield-check"),
      state.write ? "書き込み" : "読み取り専用"
    );
    modeButton.className = state.write ? MODE_WRITE : MODE_READ;
    modeButton.title = state.write
      ? "COMMIT します。切り替えると読み取り専用に戻ります。"
      : "READ ONLY トランザクションで実行し、必ずロールバックします。";
    writeNotice.hidden = !state.write;
  }

  /** 書き込みに切り替えてよいかを、ダイアログで聞く（はい: true。いいえ・Esc・幕を押した: false）。 */
  function confirmWrite() {
    return new Promise((resolve) => {
      confirmDialog.returnValue = "";
      confirmDialog.addEventListener("close", () => resolve(confirmDialog.returnValue === "ok"), { once: true });
      confirmDialog.showModal();
    });
  }

  /** 書き込みにするときだけ確かめる。読み取り専用に戻すときは、確かめずに戻す（作り直す前と同じ）。 */
  async function toggleMode() {
    if (!state.write) {
      const ok = await confirmWrite();
      if (!ok) return;
    }
    state.write = !state.write;
    renderMode();
  }

  function runSnippet(sql) {
    editor.value = sql.endsWith("\n") ? sql : sql + "\n";
    sync();
    run();
  }

  async function run() {
    if (state.running) return;
    const sql = selectedSql().trim();
    if (!sql) {
      toast("SQL が空です", "danger");
      return;
    }
    closeSuggest();

    const token = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    state.running = token;
    state.lastStatus = null;
    runButton.disabled = true;
    cancelButton.hidden = false;
    const startedAt = performance.now();
    status.textContent = status.title = "実行中…";

    try {
      const payload = await api.post(`${BASE}/query`, {
        server: state.server.id,
        database: state.database,
        sql,
        write: state.write,
        limit: state.limit,
        timeout: state.timeout,
        token,
      });
      renderResults(payload);
      rememberHistory(sql, payload);
    } catch (error) {
      showMessage(
        el("div", { class: "alert alert-soft alert-error m-3 items-start text-sm" },
           icon("bi-exclamation-triangle-fill", "mt-0.5 size-4"),
           el("p", { class: "font-mono wrap-break-word", text: error.message })),
        "エラー"
      );
      setStatus("失敗しました");
      toast(error.message, "danger", { duration: 6000 });
    } finally {
      state.running = null;
      runButton.disabled = false;
      cancelButton.hidden = true;
      // 結果側で状態を出していなければ、せめて所要時間を出す
      if (!state.lastStatus) setStatus(`${Math.round(performance.now() - startedAt)} ms`);
    }
  }

  async function cancel() {
    if (!state.running) return;
    try {
      const { message } = await api.post(`${BASE}/cancel`, { token: state.running });
      toast(message, "info");
    } catch (error) {
      toast(error.message, "danger");
    }
  }

  /** 上の帯の状態の字。幅が足りないと … で切れるので、全文を title にも入れる。 */
  function setStatus(text) {
    state.lastStatus = text;
    status.textContent = status.title = text;
  }

  /* ── 結果 ─────────────────────────────────────────────── */

  function renderResults(payload) {
    state.results = payload.results || [];
    clear(resultTabs);
    clear(resultBody);

    const tabs = [];
    state.results.forEach((result, index) => {
      tabs.push(
        el("button", {
          class: index === 0 ? `${RESULT_TAB} tab-active` : RESULT_TAB, type: "button",
          onclick: () => selectResult(index),
        }, `結果 ${index + 1}`,
           el("span", { class: "badge badge-sm badge-soft font-mono font-normal", text: result.status }))
      );
    });
    if (payload.error) {
      tabs.push(
        el("button", {
          class: state.results.length ? ERROR_TAB : `${ERROR_TAB} tab-active`, type: "button",
          // エラーのタブの目印（showError が選ぶ）
          "data-error": "",
          onclick: () => showError(payload.error),
        }, icon("bi-exclamation-triangle-fill"), "エラー")
      );
    }
    tabs.push(
      el("button", { class: RESULT_TAB, type: "button", onclick: showHistory },
         icon("bi-hourglass-split"), "履歴")
    );
    resultTabs.append(...tabs);

    if (payload.error && !state.results.length) {
      showError(payload.error);
    } else if (state.results.length) {
      selectResult(0);
    }

    const total = state.results.reduce((sum, r) => sum + r.rowCount, 0);
    const mode = payload.outsideTransaction
      ? "トランザクション外で実行"
      : (payload.committed ? "コミット" : "ロールバック");
    setStatus(`${state.results.length} 文・${total.toLocaleString()} 行・${payload.elapsedMs} ms・${mode}`);
    if (payload.error) {
      toast(payload.error.message, "danger", { duration: 8000 });
    } else if (payload.committed) {
      toast(`コミットしました（${total.toLocaleString()} 行）`, "success");
    }
  }

  function selectResult(index) {
    [...resultTabs.children].forEach((tab, i) => tab.classList.toggle("tab-active", i === index));
    const result = state.results[index];
    if (!result) return;
    clear(resultBody).append(resultView(result));
  }

  function resultView(result) {
    const head = el(
      "div",
      { class: RESULT_HEAD },
      `${result.status}・${result.rowCount.toLocaleString()} 行・${result.elapsedMs} ms`,
      result.truncated
        ? el("span", { class: "badge badge-sm badge-soft badge-warning", text: `先頭 ${state.limit} 行だけ表示` })
        : null,
      result.rows.length
        ? el("span", { class: "ms-auto" }, toolButton("CSV", "bi-file-text", () => downloadCsv(result)))
        : null
    );

    if (!result.columns.length) {
      return el("div", { class: "flex h-full min-h-0 flex-col" }, head,
                el("div", { class: EMPTY, text: "この文は行を返しません。" }));
    }

    /* 見出しの行は上に留め（table-pin-rows）、行番号の列は左に留める。行と列が多いので、字は等幅の小さめ。 */
    const table = el(
      "table",
      { class: "table table-sm table-pin-rows w-auto min-w-full rounded-none font-mono text-xs" },
      // 見出しは、送ってきた行番号の列（z-1）より上に重ねる
      el("thead", { class: "z-10 text-xs" }, el("tr", { class: "bg-base-200" },
        el("th", { class: `${CELL} ${ROWNUM}` }, "#"),
        ...result.columns.map((column) =>
          el("th", { class: CELL },
             el("span", { class: "block font-semibold text-base-content", text: column.name }),
             el("span", { class: "block font-normal text-base-content/70", text: column.type }))
        )
      )),
      el("tbody", {}, result.rows.map((row, index) =>
        el("tr", { class: "hover:bg-base-200/60" }, el("td", { class: `${CELL} ${ROWNUM}`, text: String(index + 1) }),
           ...row.map((value) => cellView(value)))
      ))
    );
    return el("div", { class: "flex h-full min-h-0 flex-col" }, head,
              el("div", { class: "min-h-0 flex-1 overflow-auto" }, table));
  }

  /* 値の種類で見分ける: NULL は薄い斜体、数は右寄せ（桁を揃える）、真偽は success、JSON（配列・オブジェクト）は info。 */
  function cellView(value) {
    if (value === null || value === undefined) {
      return el("td", { class: `${CELL} italic text-base-content/50` }, "NULL");
    }
    if (typeof value === "number" || (typeof value === "string" && /^-?\d+(\.\d+)?$/.test(value))) {
      return el("td", { class: `${CELL} text-right tabular-nums`, text: String(value) });
    }
    if (typeof value === "boolean") {
      return el("td", { class: `${CELL} text-success`, text: String(value) });
    }
    if (typeof value === "object") {
      return el("td", { class: `${CELL} text-info`, text: JSON.stringify(value) });
    }
    return el("td", { class: CELL, text: String(value) });
  }

  function showError(error) {
    [...resultTabs.children].forEach((tab) => tab.classList.toggle("tab-active", "error" in tab.dataset));
    const where = Number.isInteger(error.statementIndex) ? `${error.statementIndex + 1} 文目` : "";
    clear(resultBody).append(
      el("div", { class: "flex h-full min-h-0 flex-col gap-3 overflow-auto p-4" },
         el("div", { class: "alert alert-soft alert-error items-start text-sm" },
            icon("bi-exclamation-triangle-fill", "mt-0.5 size-4"),
            el("p", { class: "font-mono font-semibold wrap-break-word", text: error.message })),
         el("dl", { class: "grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 px-1 text-sm" },
            ...pair("状態", error.sqlstate),
            ...pair("位置", error.position ? `${where ? where + " の " : ""}${error.position} 文字目` : where),
            ...pair("詳細", error.detail),
            ...pair("ヒント", error.hint)))
    );
    if (error.position) markErrorPosition(error);
  }

  function pair(label, value) {
    if (!value) return [];
    return [
      el("dt", { class: "text-base-content/70", text: label }),
      el("dd", { class: "font-mono text-xs/5 wrap-anywhere", text: String(value) }),
    ];
  }

  /** エラー位置へキャレットを移す（何文目かを踏まえて数える）。 */
  function markErrorPosition(error) {
    const sql = selectedSql();
    const statements = sql.split(";");
    const index = Number.isInteger(error.statementIndex) ? error.statementIndex : 0;
    const offset = statements.slice(0, index).reduce((sum, part) => sum + part.length + 1, 0);
    const at = Math.min(offset + error.position - 1, editor.value.length);
    editor.focus();
    editor.setSelectionRange(at, at);
  }

  function showMessage(node, title) {
    clear(resultTabs).append(
      el("button", { class: `${RESULT_TAB} tab-active`, type: "button" }, title),
      el("button", { class: RESULT_TAB, type: "button", onclick: showHistory },
         icon("bi-hourglass-split"), "履歴")
    );
    clear(resultBody).append(el("div", { class: "flex h-full min-h-0 flex-col" }, node));
  }

  /* ── 履歴 ─────────────────────────────────────────────── */

  function rememberHistory(sql, payload) {
    const history = readStore(HISTORY_KEY, []);
    history.unshift({
      sql,
      at: new Date().toISOString(),
      database: `${state.server.label}/${state.database}`,
      ok: !payload.error,
      rows: (payload.results || []).reduce((sum, r) => sum + r.rowCount, 0),
      ms: payload.elapsedMs,
    });
    writeStore(HISTORY_KEY, history.slice(0, HISTORY_MAX));
  }

  function showHistory() {
    const history = readStore(HISTORY_KEY, []);
    [...resultTabs.children].forEach((tab) => tab.classList.remove("tab-active"));
    resultTabs.lastElementChild?.classList.add("tab-active");
    clear(resultBody).append(
      el("div", { class: "flex h-full min-h-0 flex-col" },
         el("div", { class: RESULT_HEAD }, `直近 ${history.length} 件`,
            history.length
              ? el("span", { class: "ms-auto" },
                   toolButton("消す", "bi-trash", () => { writeStore(HISTORY_KEY, []); showHistory(); }))
              : null),
         history.length
           ? el("div", { class: "min-h-0 flex-1 overflow-auto" }, history.map(historyRow))
           : el("div", { class: EMPTY, text: "まだありません" }))
    );
  }

  function historyRow(entry) {
    return el(
      "button",
      {
        // スマホ幅では、行の高さを 40px に（py-3）
        class: "flex w-full items-center gap-3 border-b border-base-300 px-3 py-2 text-left hover:bg-base-200 " +
               `max-md:py-3 ${FOCUS_RING}`,
        type: "button",
        onclick: () => { editor.value = entry.sql; sync(); editor.focus(); },
      },
      // 成功は success、失敗は error の丸（daisyUI の status）
      el("span", { class: entry.ok ? "status status-success shrink-0" : "status status-error shrink-0" }),
      el("code", { class: "min-w-0 flex-1 truncate font-mono text-xs", text: entry.sql.replace(/\s+/g, " ").slice(0, 160) }),
      el("span", { class: "shrink-0 text-xs whitespace-nowrap text-base-content/70 tabular-nums",
                   text: `${new Date(entry.at).toLocaleString("ja-JP")}・${entry.rows} 行・${entry.ms} ms` })
    );
  }

  /* ── CSV ──────────────────────────────────────────────── */

  function downloadCsv(result) {
    const escape = (value) => {
      if (value === null || value === undefined) return "";
      const text = typeof value === "object" ? JSON.stringify(value) : String(value);
      return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
    };
    const lines = [result.columns.map((c) => escape(c.name)).join(",")];
    for (const row of result.rows) lines.push(row.map(escape).join(","));
    const blob = new Blob(["﻿" + lines.join("\r\n")], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = el("a", { href: url, download: `query-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, "")}.csv` });
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  win.addCleanup(() => {
    saveDraft();
    closeSuggest();
  });

  showHistory();

  return { root, editor, setServer, loadObjects };
}

function clampNumber(input, min, max, fallback) {
  const value = Number(input.value);
  const next = Number.isFinite(value) ? Math.max(min, Math.min(max, Math.round(value))) : fallback;
  input.value = String(next);
  return next;
}

/* 引いているあいだ、ページ全体を「上下に引く」形のポインタにし、文字が選ばれないようにする
   （<body> に足して、離したら外す。どちらも Tailwind の class）。 */
const RESIZING_BODY = ["cursor-row-resize", "select-none"];

/** エディタと結果の境目をドラッグで動かす。 */
function wireSplitter(splitter, code) {
  let startY = 0;
  let startHeight = 0;

  const onMove = (event) => {
    // 実測値（小数）を基準に足し引きするので、書き出す前に丸める。
    // 丸めないと境界線がにじんだまま残る。
    const next = Math.round(Math.max(90, Math.min(
      startHeight + (event.clientY - startY), splitter.parentElement.clientHeight - 160)));
    code.style.height = `${next}px`;
  };
  const onUp = () => {
    document.removeEventListener("pointermove", onMove);
    document.removeEventListener("pointerup", onUp);
    document.body.classList.remove(...RESIZING_BODY);
  };

  splitter.addEventListener("pointerdown", (event) => {
    startY = event.clientY;
    startHeight = code.getBoundingClientRect().height;
    document.body.classList.add(...RESIZING_BODY);
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onUp);
    event.preventDefault();
  });
}
