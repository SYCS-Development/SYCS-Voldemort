/* 管理API への薄いラッパー。
   CSRF トークンはページの <meta name="csrf-token"> から読み、
   書き込み系リクエストに X-CSRFToken ヘッダとして付ける（サーバ側の検証と同じ経路）。 */

export class ApiError extends Error {
  constructor(status, payload) {
    super((payload && (payload.detail || payload.message)) || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.payload = payload || {};
  }

  /** フィールド単位のエラー（422 のとき） */
  get fieldErrors() {
    return this.payload.errors || {};
  }
}

function csrfToken() {
  const meta = document.querySelector('meta[name="csrf-token"]');
  return meta ? meta.getAttribute("content") || "" : "";
}

/* 開発者パネルと SQL エディタの API は、本番では Cloudflare Access が前に立つ（docs/ADMIN.ja.md の「開発者パネル」）。
   Access のログインが切れていると、fetch は Access のログイン画面（別のオリジン）へ転送されて CORS で TypeError に
   なり、画面には「Failed to fetch」としか出ない。そのときは、ログインし直す道を案内する。 */
export const ACCESS_PATHS = ["/admin/api/dev", "/admin/api/sql"];
export const ACCESS_LOGIN_PATH = "/admin/dev";
export const ACCESS_MESSAGE =
  "開発者パネルの Cloudflare Access のログインが切れています。" +
  `${ACCESS_LOGIN_PATH} を開いてログインし直してから、もう一度試してください。`;
// 確かめに読む道（GET で読むだけ。ログイン済みなら転送されずに答える）。窓を開くとすぐあとに中身を読むので、
// Discord に尋ねる道（overview など）を使わない。続けて 2 回尋ねると、2 回目が 429 で断られる。
const ACCESS_PROBE = "/admin/api/dev/access";

/* Access の後ろの道を叩く窓（開発者パネルと SQL エディタ。どちらも開発者だけのパネル）。管理画面の中から開くときも、
   開く前に Access を通ったかを確かめ、通っていなければ ACCESS_LOGIN_PATH（Access のログイン）へ移る（本人の指示
   2026-12-21。窓だけ開いて中身が「ログインし直して」で止まるのをやめ、Access を必ず通らせる）。 */
export const ACCESS_APPS = ["dev", "sql"];
// ログインへ移るときに、戻ってから開く窓を覚えておく場所（sessionStorage。タブごと）。
export const ACCESS_RETURN_KEY = "sycs-admin-access-return";
// 戻ってきたと見なす長さ（これより前に覚えたものは捨てる。ログインをやめたあとで、別の時に開き直さないように）。
const ACCESS_RETURN_TTL_MS = 10 * 60 * 1000;

/** 今の Access のログインで、Access の後ろの道を読めるか。転送された（ログインが要る）・通信に失敗した・断られたら
    false（開かせない側に倒す）。転送は追わない（Access のログインは別のオリジンで、追うと CORS で失敗する）。 */
export async function accessPassed() {
  try {
    const probe = await fetch(ACCESS_PROBE, {
      redirect: "manual",
      credentials: "same-origin",
      cache: "no-store",
      headers: { Accept: "application/json" },
    });
    return probe.ok;
  } catch {
    return false;
  }
}

/** Access のログイン（ACCESS_LOGIN_PATH）へ移る。ログインのあと管理画面は #dev で戻るので、開きたかった窓を覚えておく。 */
export function goThroughAccess(appId) {
  try {
    window.sessionStorage.setItem(ACCESS_RETURN_KEY, JSON.stringify({ appId, at: Date.now() }));
  } catch {
    /* 覚えられなくても、戻ったときに開発者パネルが開くだけ */
  }
  window.location.assign(ACCESS_LOGIN_PATH);
}

/** Access のログインから戻ってきたところなら、開きたかった窓の ID（1 回だけ読める）。でなければ null。 */
export function takeAccessReturn() {
  let saved = null;
  try {
    saved = JSON.parse(window.sessionStorage.getItem(ACCESS_RETURN_KEY) || "null");
    window.sessionStorage.removeItem(ACCESS_RETURN_KEY);
  } catch {
    return null;
  }
  if (!saved || !ACCESS_APPS.includes(saved.appId)) return null;
  if (!(Date.now() - Number(saved.at) < ACCESS_RETURN_TTL_MS)) return null;
  return saved.appId;
}

function underAccess(url) {
  const path = new URL(url, window.location.origin).pathname;
  return ACCESS_PATHS.some((base) => path === base || path.startsWith(`${base}/`));
}

/* 失敗が Access の転送によるものか。転送を追わずに読み直し、転送された（opaqueredirect）なら Access。
   管理画面のセッション切れも転送（/admin/login）だが、同じオリジンなので最初の fetch が追えて TypeError にならない。
   読み直しも失敗したら、ふつうの通信の失敗として扱う。 */
async function accessExpired(url) {
  if (!underAccess(url)) return false;
  try {
    const probe = await fetch(ACCESS_PROBE, { redirect: "manual", credentials: "same-origin", cache: "no-store" });
    return probe.type === "opaqueredirect";
  } catch {
    return false;
  }
}

async function request(method, url, body) {
  const options = {
    method,
    credentials: "same-origin",
    cache: "no-store",
    headers: { Accept: "application/json" },
  };
  if (method !== "GET") options.headers["X-CSRFToken"] = csrfToken();
  if (body !== undefined) {
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }

  let response;
  try {
    response = await fetch(url, options);
  } catch (error) {
    if (error instanceof TypeError && (await accessExpired(url))) {
      throw new ApiError(401, { detail: ACCESS_MESSAGE });
    }
    throw error;
  }

  // セッション切れはログイン画面へリダイレクトされる。JSONとして読もうとせず、
  // そのまま画面遷移させる（黙って失敗するより分かりやすい）。
  if (response.redirected && new URL(response.url).pathname.startsWith("/admin/login")) {
    window.location.href = response.url;
    throw new ApiError(401, { detail: "セッションが切れました。ログインし直してください。" });
  }

  let payload = null;
  if (response.status !== 204) {
    try {
      payload = await response.json();
    } catch {
      payload = null;
    }
  }

  if (!response.ok) throw new ApiError(response.status, payload);
  return payload || {};
}

export const get = (url) => request("GET", url);
export const post = (url, body) => request("POST", url, body);
export const put = (url, body) => request("PUT", url, body);
export const del = (url) => request("DELETE", url);
