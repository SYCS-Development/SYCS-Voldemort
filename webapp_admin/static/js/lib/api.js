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
// 確かめに読む道（GET で読むだけ。ログイン済みなら転送されずに答える）。
const ACCESS_PROBE = "/admin/api/dev/overview";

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
