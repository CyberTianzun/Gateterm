/** 在 `readToken` 清理地址栏前提取分享链接中可选携带的设备名称(`#...&title=...` 或 `?title=...`)。 */
export function readInitialTitleFromUrl(href?: string): string {
  try {
    const rawHref = href ?? (typeof location !== "undefined" ? location.href : "");
    if (!rawHref) return "";
    const parsed = new URL(rawHref);
    const hashTitle = new URLSearchParams(parsed.hash.slice(1)).get("title");
    const raw = hashTitle ?? parsed.searchParams.get("title") ?? "";
    return raw.replace(/[\r\n]+/g, " ").trim();
  } catch {
    return "";
  }
}

/** 读取分享链接里的 token 后替换当前历史记录，避免凭据一直留在地址栏。 */
export function readToken(promptMessage: string): string {
  const params = new URLSearchParams(location.hash.slice(1));
  const fromHash = params.get("token");
  if (params.has("token")) {
    params.delete("token");
    params.delete("title");
    const hash = params.toString();
    history.replaceState(history.state, "", `${location.pathname}${location.search}${hash ? `#${hash}` : ""}`);
  }
  let saved: string | null = null;
  try { saved = localStorage.getItem("gateterm-token"); } catch { /* Storage may be unavailable. */ }
  const token = fromHash || saved || (prompt(promptMessage) ?? "").trim();
  if (token) {
    try { localStorage.setItem("gateterm-token", token); } catch { /* The caller retains it for this page. */ }
  }
  return token;
}
