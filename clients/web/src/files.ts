/**
 * Remote file link classification, line-anchor parsing, HTTP `/api/files/*`
 * client, navigation history stack, and bounded Blob URL cache.
 *
 * Pure logic + Fetch API (no DOM dependencies) so `node:test` can exercise it
 * directly alongside `markdown.ts` and `file-viewer.ts`.
 */

const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f-\u009f]/;
const DIGITS_ONLY_RE = /^\d+$/;
const MAX_U32 = 0xffff_ffff;
const MAX_TERMINAL_URI_LEN = 2048;

export type MdLinkKind = "none" | "external" | "local-file";

export interface ClassifiedLink {
  kind: "external" | "local-file";
  url: string;
}

export interface FileLinkTarget {
  rawPath: string;
  lineStart: number | null;
  lineEnd: number | null;
}

export type FileKind = "image" | "markdown" | "html" | "text" | "binary";

export interface FileViewerRequest {
  rawPath: string;
  baseCwd?: string | null;
  baseFile?: string | null;
  lineStart?: number | null;
  lineEnd?: number | null;
}

export interface FileMeta {
  path: string;
  name: string;
  kind: FileKind;
  mime: string;
  size: number;
  modified_at: number | null;
  previewable: boolean;
  reason: "binary" | "too_large" | null;
}

export interface FileContentResult {
  bytes: ArrayBuffer;
  mime: string;
  path: string | null;
  kind: FileKind | null;
}

export interface FilePreviewResult {
  ticket: string;
  entry_url: string;
  path: string;
  name: string;
  kind: FileKind;
  expires_in_secs: number;
}

export type FileApiErrorCode =
  | "unsupported_server"
  | "not_found"
  | "forbidden"
  | "too_large"
  | "binary"
  | "is_directory"
  | "not_a_file"
  | "remote_host_rejected"
  | "missing_base_dir"
  | "invalid_path"
  | "unauthorized"
  | "network_error"
  | "server_error";

export class FileApiError extends Error {
  readonly code: FileApiErrorCode;
  readonly status: number;
  readonly serverCode: string | null;
  readonly limit: number | null;

  constructor(
    code: FileApiErrorCode,
    status: number,
    message: string,
    opts?: { serverCode?: string | null; limit?: number | null },
  ) {
    super(message || code);
    this.name = "FileApiError";
    this.code = code;
    this.status = status;
    this.serverCode = opts?.serverCode ?? null;
    this.limit = opts?.limit ?? null;
  }
}

export interface ResponseLike {
  ok?: boolean;
  status: number;
  headers: { get(name: string): string | null };
  text(): Promise<string>;
  arrayBuffer?(): Promise<ArrayBuffer>;
}

export interface FileApiOptions {
  fetch?: (input: string, init?: RequestInit) => Promise<ResponseLike>;
  baseUrl?: string;
  signal?: AbortSignal;
}

/* ---------- Link classification & line anchor parsing (parity with client-core/markdown.rs) ---------- */

function hexVal(code: number): number {
  if (code >= 0x30 && code <= 0x39) return code - 0x30;
  if (code >= 0x61 && code <= 0x66) return code - 0x61 + 10;
  if (code >= 0x41 && code <= 0x46) return code - 0x41 + 10;
  return -1;
}

function startsWithIgnoreAsciiCase(haystack: string, prefix: string): boolean {
  return haystack.length >= prefix.length && haystack.slice(0, prefix.length).toLowerCase() === prefix;
}

function isWindowsAbsPath(s: string): boolean {
  if (s.length < 3) return false;
  const c0 = s.charCodeAt(0);
  const isLetter = (c0 >= 0x41 && c0 <= 0x5a) || (c0 >= 0x61 && c0 <= 0x7a);
  return isLetter && s.charCodeAt(1) === 0x3a && (s.charCodeAt(2) === 0x5c || s.charCodeAt(2) === 0x2f);
}

/**
 * Validates a `file://` URI against local-only rules matching Rust `is_safe_local_file_uri`:
 * - `file:///` (empty host) or `file://localhost/` (case-insensitive)
 * - non-empty path after the leading `/`
 * - no raw or percent-encoded ASCII control characters
 * - rejects UNC / remote-host evasions (`file://evil.com/...`, `file:////...`,
 *   `file:///\...`, `file:///%2F...`, `file:///%5C%5C...`)
 */
export function isSafeLocalFileUri(uri: string): boolean {
  if (!uri || CONTROL_CHAR_RE.test(uri)) return false;
  if (!startsWithIgnoreAsciiCase(uri, "file://")) return false;

  const rest = uri.slice(7);
  const hashPos = rest.indexOf("#");
  const withoutFrag = hashPos >= 0 ? rest.slice(0, hashPos) : rest;
  const queryPos = withoutFrag.indexOf("?");
  const withoutQuery = queryPos >= 0 ? withoutFrag.slice(0, queryPos) : withoutFrag;

  const slashIdx = withoutQuery.indexOf("/");
  if (slashIdx < 0) return false;

  const authority = withoutQuery.slice(0, slashIdx);
  if (authority !== "" && authority.toLowerCase() !== "localhost") {
    return false;
  }

  const pathPart = withoutQuery.slice(slashIdx);
  if (pathPart.length <= 1) return false;

  const afterSlash = pathPart.slice(1);
  let firstDecoded: number;
  if (afterSlash.startsWith("%")) {
    if (afterSlash.length < 3) return false;
    const hi = hexVal(afterSlash.charCodeAt(1));
    const lo = hexVal(afterSlash.charCodeAt(2));
    if (hi < 0 || lo < 0) return false;
    firstDecoded = (hi << 4) | lo;
  } else {
    firstDecoded = afterSlash.charCodeAt(0);
  }
  if (firstDecoded === 0x2f || firstDecoded === 0x5c) {
    return false;
  }

  for (let i = 0; i < pathPart.length; i++) {
    if (pathPart.charCodeAt(i) === 0x25) {
      if (i + 2 >= pathPart.length) return false;
      const hi = hexVal(pathPart.charCodeAt(i + 1));
      const lo = hexVal(pathPart.charCodeAt(i + 2));
      if (hi < 0 || lo < 0) return false;
      const decoded = (hi << 4) | lo;
      if (decoded <= 0x1f || decoded === 0x7f) return false;
      i += 2;
    }
  }

  return true;
}

/**
 * Classifies a Markdown link or image destination into `"external"`,
 * `"local-file"`, or `null` when empty, unsafe, or a pure fragment.
 */
export function classifyLink(raw: string | undefined | null): ClassifiedLink | null {
  if (!raw || CONTROL_CHAR_RE.test(raw)) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;

  for (const scheme of ["https://", "http://", "mailto:"]) {
    if (startsWithIgnoreAsciiCase(trimmed, scheme)) {
      return trimmed.length > scheme.length ? { kind: "external", url: trimmed } : null;
    }
  }

  if (startsWithIgnoreAsciiCase(trimmed, "file://")) {
    return isSafeLocalFileUri(trimmed) ? { kind: "local-file", url: trimmed } : null;
  }

  if (trimmed.startsWith("#") || trimmed.startsWith("?")) return null;
  if (trimmed.startsWith("//") || trimmed.startsWith("\\") || trimmed.startsWith("/\\")) {
    return null;
  }

  if (trimmed.startsWith("/") || isWindowsAbsPath(trimmed)) {
    return { kind: "local-file", url: trimmed };
  }

  let firstDelim = trimmed.length;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === "/" || ch === "?" || ch === "#") {
      firstDelim = i;
      break;
    }
  }
  if (trimmed.slice(0, firstDelim).includes(":")) return null;

  return { kind: "local-file", url: trimmed };
}

/**
 * Validates and classifies terminal OSC 8 hyperlinks matching Rust `is_safe_hyperlink_uri`:
 * allows only `https://`, `http://`, `mailto:`, and safe local `file://` URIs up to 2048 chars.
 */
export function classifyTerminalHyperlink(uri: string | undefined | null): ClassifiedLink | null {
  if (!uri || uri.length > MAX_TERMINAL_URI_LEN || CONTROL_CHAR_RE.test(uri)) {
    return null;
  }
  for (const scheme of ["https://", "http://", "mailto:"]) {
    if (startsWithIgnoreAsciiCase(uri, scheme)) {
      return uri.length > scheme.length ? { kind: "external", url: uri } : null;
    }
  }
  return isSafeLocalFileUri(uri) ? { kind: "local-file", url: uri } : null;
}

function parsePositiveLine(s: string): number | null {
  if (!DIGITS_ONLY_RE.test(s)) return null;
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < 1 || n > MAX_U32) return null;
  return n;
}

function parseNonNegU32(s: string): number | null {
  if (!DIGITS_ONLY_RE.test(s)) return null;
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < 0 || n > MAX_U32) return null;
  return n;
}

function parseHashLineAnchor(s: string): FileLinkTarget | null {
  const hashIdx = s.lastIndexOf("#");
  if (hashIdx <= 0) return null;
  const pathPart = s.slice(0, hashIdx);
  const frag = s.slice(hashIdx + 1);
  if (!frag.startsWith("L")) return null;
  const rest = frag.slice(1);
  if (!rest) return null;

  const dashIdx = rest.indexOf("-");
  if (dashIdx >= 0) {
    const startStr = rest.slice(0, dashIdx);
    const endRaw = rest.slice(dashIdx + 1);
    const endStr = endRaw.startsWith("L") ? endRaw.slice(1) : endRaw;
    const start = parsePositiveLine(startStr);
    const end = parsePositiveLine(endStr);
    if (start === null || end === null || end < start) return null;
    return { rawPath: pathPart, lineStart: start, lineEnd: end };
  }

  const start = parsePositiveLine(rest);
  if (start === null) return null;
  return { rawPath: pathPart, lineStart: start, lineEnd: null };
}

function parseColonLineAnchor(s: string): FileLinkTarget | null {
  const sepEnd = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\")) + 1;
  const segment = s.slice(sepEnd);
  if (segment.includes("#") || segment.includes("?")) return null;

  if (sepEnd === 0 && segment.length >= 2) {
    const c0 = segment.charCodeAt(0);
    const isLetter = (c0 >= 0x41 && c0 <= 0x5a) || (c0 >= 0x61 && c0 <= 0x7a);
    if (isLetter && segment.charCodeAt(1) === 0x3a) return null;
  }

  const lastColon = segment.lastIndexOf(":");
  if (lastColon <= 0) return null;

  const beforeLast = segment.slice(0, lastColon);
  const afterLast = segment.slice(lastColon + 1);

  // Check `<file>:<line>:<col>` first so `:0:8` rejects cleanly without falling through.
  if (DIGITS_ONLY_RE.test(afterLast)) {
    const prevColon = beforeLast.lastIndexOf(":");
    if (prevColon >= 0) {
      const lineStr = beforeLast.slice(prevColon + 1);
      if (DIGITS_ONLY_RE.test(lineStr)) {
        if (prevColon === 0) return null;
        const line = parsePositiveLine(lineStr);
        const col = parseNonNegU32(afterLast);
        if (line === null || col === null) return null;
        return { rawPath: s.slice(0, sepEnd + prevColon), lineStart: line, lineEnd: null };
      }
    }
  }

  // Check `<file>:<start>-<end>`.
  const dashIdx = afterLast.indexOf("-");
  if (dashIdx >= 0) {
    const startStr = afterLast.slice(0, dashIdx);
    const endStr = afterLast.slice(dashIdx + 1);
    if (DIGITS_ONLY_RE.test(startStr) && DIGITS_ONLY_RE.test(endStr)) {
      const prevColon = beforeLast.lastIndexOf(":");
      if (prevColon >= 0 && DIGITS_ONLY_RE.test(beforeLast.slice(prevColon + 1))) {
        return null;
      }
      const start = parsePositiveLine(startStr);
      const end = parsePositiveLine(endStr);
      if (start === null || end === null || end < start) return null;
      return { rawPath: s.slice(0, sepEnd + lastColon), lineStart: start, lineEnd: end };
    }
    return null;
  }

  // Check `<file>:<line>`.
  const line = parsePositiveLine(afterLast);
  if (line === null) return null;
  return { rawPath: s.slice(0, sepEnd + lastColon), lineStart: line, lineEnd: null };
}

/**
 * Extracts an optional trailing 1-based line anchor (`#L42`, `#L10-L25`, `#L10-25`,
 * `:42`, `:42:8`, `:10-20`) while preserving Windows drive colons and `#` in path names.
 */
export function parseFileLinkTarget(raw: string): FileLinkTarget {
  const trimmed = raw.trim();
  const parsed = parseHashLineAnchor(trimmed) ?? parseColonLineAnchor(trimmed);
  if (parsed) return parsed;
  return { rawPath: trimmed, lineStart: null, lineEnd: null };
}

/* ---------- Navigation history stack ---------- */

export interface FileHistoryEntry {
  request: FileViewerRequest;
  canonicalPath: string | null;
  kind: FileKind | null;
  name: string | null;
}

export class FileHistoryStack {
  private entries: FileHistoryEntry[] = [];

  get length(): number {
    return this.entries.length;
  }

  get canGoBack(): boolean {
    return this.entries.length > 1;
  }

  current(): FileHistoryEntry | null {
    return this.entries.length > 0 ? this.entries[this.entries.length - 1] : null;
  }

  push(
    req: FileViewerRequest,
    opts?: { canonicalPath?: string | null; kind?: FileKind | null; name?: string | null; inheritBase?: boolean },
  ): FileHistoryEntry {
    const prev = this.current();
    const inherit = opts?.inheritBase ?? true;
    const normalized: FileViewerRequest = {
      rawPath: req.rawPath,
      baseCwd: req.baseCwd ?? (inherit ? prev?.request.baseCwd ?? null : null),
      baseFile: req.baseFile ?? (inherit ? prev?.canonicalPath ?? null : null),
      lineStart: req.lineStart ?? null,
      lineEnd: req.lineEnd ?? null,
    };
    const entry: FileHistoryEntry = {
      request: normalized,
      canonicalPath: opts?.canonicalPath ?? null,
      kind: opts?.kind ?? null,
      name: opts?.name ?? null,
    };
    this.entries.push(entry);
    return entry;
  }

  updateCurrent(patch: { canonicalPath?: string | null; kind?: FileKind | null; name?: string | null }): void {
    const top = this.current();
    if (!top) return;
    if (patch.canonicalPath !== undefined) top.canonicalPath = patch.canonicalPath;
    if (patch.kind !== undefined) top.kind = patch.kind;
    if (patch.name !== undefined) top.name = patch.name;
  }

  pop(): FileHistoryEntry | null {
    if (this.entries.length <= 1) return null;
    this.entries.pop();
    return this.current();
  }

  clear(): void {
    this.entries = [];
  }
}

/* ---------- HTTP API client & error parsing ---------- */

const VALID_KINDS = new Set<FileKind>(["image", "markdown", "html", "text", "binary"]);

function normalizeBaseUrl(baseUrl?: string): string {
  if (!baseUrl) return "";
  return baseUrl.replace(/\/+$/, "");
}

function resolveFetch(opts?: FileApiOptions): (input: string, init?: RequestInit) => Promise<ResponseLike> {
  return opts?.fetch ?? ((input, init) => globalThis.fetch(input, init));
}

function tryParseErrorJson(text: string): { error?: string; message?: string; limit?: number } | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("{")) return null;
  try {
    const parsed = JSON.parse(trimmed);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as { error?: string; message?: string; limit?: number };
    }
  } catch {
    // Non-JSON payload (e.g., plain text 404 or SPA HTML fallback)
  }
  return null;
}

/**
 * Classifies an HTTP error or unexpected SPA fallback response from `/api/files/*`.
 * Explicitly distinguishes `unsupported_server` (non-JSON 404 or `200 text/html`
 * fallback from older servers) from JSON `404 { error: "not_found" }`.
 */
export async function parseFileApiError(resp: ResponseLike): Promise<FileApiError> {
  const contentType = (resp.headers.get("content-type") ?? "").toLowerCase();
  const isHtml = contentType.includes("text/html");
  let rawText = "";
  try {
    rawText = await resp.text();
  } catch {
    rawText = "";
  }
  const body = isHtml ? null : tryParseErrorJson(rawText);
  const serverCode = typeof body?.error === "string" ? body.error : null;
  const message = typeof body?.message === "string" && body.message ? body.message : rawText.slice(0, 200);
  const limit = typeof body?.limit === "number" && Number.isFinite(body.limit) ? body.limit : null;

  if (resp.status === 200 && isHtml) {
    return new FileApiError("unsupported_server", 200, "Server does not support /api/files");
  }
  if (resp.status === 404 || resp.status === 405) {
    if (!serverCode) {
      return new FileApiError("unsupported_server", resp.status, "Server does not support /api/files");
    }
    if (serverCode === "not_found") {
      return new FileApiError("not_found", resp.status, message, { serverCode });
    }
  }
  if (resp.status === 401 || serverCode === "unauthorized") {
    return new FileApiError("unauthorized", resp.status, message, { serverCode });
  }
  if (resp.status === 403) {
    return new FileApiError("forbidden", resp.status, message, { serverCode });
  }
  if (resp.status === 413 || serverCode === "too_large") {
    return new FileApiError("too_large", resp.status, message, { serverCode, limit });
  }
  if (resp.status === 415 || serverCode === "binary") {
    return new FileApiError("binary", resp.status, message, { serverCode });
  }
  if (resp.status === 400) {
    switch (serverCode) {
      case "is_directory":
        return new FileApiError("is_directory", 400, message, { serverCode });
      case "not_a_file":
        return new FileApiError("not_a_file", 400, message, { serverCode });
      case "remote_host_rejected":
        return new FileApiError("remote_host_rejected", 400, message, { serverCode });
      case "missing_base_dir":
        return new FileApiError("missing_base_dir", 400, message, { serverCode });
      default:
        return new FileApiError("invalid_path", 400, message, { serverCode });
    }
  }
  if (resp.status === 200 && !body) {
    return new FileApiError("unsupported_server", 200, "Unexpected non-JSON response from /api/files");
  }
  return new FileApiError("server_error", resp.status, message, { serverCode });
}

function buildFileQuery(req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">): string {
  const params = new URLSearchParams({ path: req.rawPath });
  if (req.baseCwd) params.set("cwd", req.baseCwd);
  if (req.baseFile) params.set("base_file", req.baseFile);
  return params.toString();
}

function decodeHeaderPath(raw: string | null): string | null {
  if (!raw) return null;
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function parseFileKindHeader(raw: string | null): FileKind | null {
  if (!raw) return null;
  const trimmed = raw.trim().toLowerCase() as FileKind;
  return VALID_KINDS.has(trimmed) ? trimmed : null;
}

export async function fetchFileMeta(
  token: string,
  req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">,
  opts?: FileApiOptions,
): Promise<FileMeta> {
  const fetchFn = resolveFetch(opts);
  const url = `${normalizeBaseUrl(opts?.baseUrl)}/api/files/meta?${buildFileQuery(req)}`;
  let resp: ResponseLike;
  try {
    resp = await fetchFn(url, {
      headers: { Authorization: `Bearer ${token}` },
      signal: opts?.signal,
    });
  } catch (err) {
    if (opts?.signal?.aborted) throw err;
    throw new FileApiError("network_error", 0, err instanceof Error ? err.message : String(err));
  }

  const contentType = (resp.headers.get("content-type") ?? "").toLowerCase();
  if (!resp.ok || contentType.includes("text/html")) {
    throw await parseFileApiError(resp);
  }

  let body: unknown;
  try {
    body = JSON.parse(await resp.text());
  } catch {
    throw new FileApiError("unsupported_server", resp.status, "Invalid JSON from /api/files/meta");
  }

  if (
    !body ||
    typeof body !== "object" ||
    typeof (body as Record<string, unknown>).path !== "string" ||
    !VALID_KINDS.has((body as Record<string, unknown>).kind as FileKind)
  ) {
    throw new FileApiError("unsupported_server", resp.status, "Unexpected schema from /api/files/meta");
  }

  const data = body as Record<string, unknown>;
  const reason = data.reason === "binary" || data.reason === "too_large" ? data.reason : null;
  return {
    path: data.path as string,
    name: typeof data.name === "string" ? data.name : "",
    kind: data.kind as FileKind,
    mime: typeof data.mime === "string" ? data.mime : "application/octet-stream",
    size: typeof data.size === "number" && Number.isFinite(data.size) ? data.size : 0,
    modified_at: typeof data.modified_at === "number" ? data.modified_at : null,
    previewable: data.previewable === true,
    reason,
  };
}

export async function fetchFileContent(
  token: string,
  req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">,
  opts?: FileApiOptions,
): Promise<FileContentResult> {
  const fetchFn = resolveFetch(opts);
  const url = `${normalizeBaseUrl(opts?.baseUrl)}/api/files/content?${buildFileQuery(req)}`;
  let resp: ResponseLike;
  try {
    resp = await fetchFn(url, {
      headers: { Authorization: `Bearer ${token}` },
      signal: opts?.signal,
    });
  } catch (err) {
    if (opts?.signal?.aborted) throw err;
    throw new FileApiError("network_error", 0, err instanceof Error ? err.message : String(err));
  }

  if (!resp.ok) {
    throw await parseFileApiError(resp);
  }

  const contentType = (resp.headers.get("content-type") ?? "").toLowerCase();
  const kind = parseFileKindHeader(resp.headers.get("x-gateterm-file-kind"));
  // Older servers fall through to static_handler and return 200 text/html without X-Gateterm-File-Kind.
  if (contentType.includes("text/html") && kind === null) {
    throw new FileApiError("unsupported_server", resp.status, "Server does not support /api/files/content");
  }

  const bytes = resp.arrayBuffer ? await resp.arrayBuffer() : new TextEncoder().encode(await resp.text()).buffer;
  return {
    bytes,
    mime: resp.headers.get("content-type") || "application/octet-stream",
    path: decodeHeaderPath(resp.headers.get("x-gateterm-file-path")),
    kind,
  };
}

export async function createFilePreview(
  token: string,
  req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">,
  opts?: FileApiOptions,
): Promise<FilePreviewResult> {
  const fetchFn = resolveFetch(opts);
  const url = `${normalizeBaseUrl(opts?.baseUrl)}/api/files/preview`;
  const payload: { path: string; cwd?: string; base_file?: string } = { path: req.rawPath };
  if (req.baseCwd) payload.cwd = req.baseCwd;
  if (req.baseFile) payload.base_file = req.baseFile;

  let resp: ResponseLike;
  try {
    resp = await fetchFn(url, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify(payload),
      signal: opts?.signal,
    });
  } catch (err) {
    if (opts?.signal?.aborted) throw err;
    throw new FileApiError("network_error", 0, err instanceof Error ? err.message : String(err));
  }

  const contentType = (resp.headers.get("content-type") ?? "").toLowerCase();
  if (!resp.ok || contentType.includes("text/html")) {
    throw await parseFileApiError(resp);
  }

  let body: unknown;
  try {
    body = JSON.parse(await resp.text());
  } catch {
    throw new FileApiError("unsupported_server", resp.status, "Invalid JSON from /api/files/preview");
  }

  const data = body as Record<string, unknown>;
  if (
    !data ||
    typeof data !== "object" ||
    typeof data.ticket !== "string" ||
    typeof data.entry_url !== "string" ||
    !data.entry_url.startsWith("/preview/") ||
    CONTROL_CHAR_RE.test(data.entry_url) ||
    typeof data.path !== "string"
  ) {
    throw new FileApiError("unsupported_server", resp.status, "Unexpected schema from /api/files/preview");
  }

  const kind = VALID_KINDS.has(data.kind as FileKind) ? (data.kind as FileKind) : "html";
  return {
    ticket: data.ticket,
    entry_url: data.entry_url,
    path: data.path,
    name: typeof data.name === "string" ? data.name : "",
    kind,
    expires_in_secs: typeof data.expires_in_secs === "number" ? data.expires_in_secs : 600,
  };
}

/* ---------- Bounded LRU Blob URL cache for inline Markdown local images ---------- */

export interface LocalImageCacheOptions {
  maxEntries?: number;
  fetch?: (input: string, init?: RequestInit) => Promise<ResponseLike>;
  baseUrl?: string;
  createObjectURL?: (blob: Blob) => string;
  revokeObjectURL?: (url: string) => void;
}

export class LocalImageCache {
  private readonly maxEntries: number;
  private readonly fetchFn?: (input: string, init?: RequestInit) => Promise<ResponseLike>;
  private readonly baseUrl?: string;
  private readonly createObjectURL: (blob: Blob) => string;
  private readonly revokeObjectURL: (url: string) => void;
  private readonly urls = new Map<string, string>();
  private readonly inflight = new Map<string, Promise<string | null>>();
  private generation = 0;

  constructor(opts?: LocalImageCacheOptions) {
    this.maxEntries = Math.max(1, opts?.maxEntries ?? 48);
    this.fetchFn = opts?.fetch;
    this.baseUrl = opts?.baseUrl;
    this.createObjectURL = opts?.createObjectURL ?? ((blob) => URL.createObjectURL(blob));
    this.revokeObjectURL = opts?.revokeObjectURL ?? ((url) => URL.revokeObjectURL(url));
  }

  private keyOf(req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">): string {
    return `${req.baseCwd ?? ""}\0${req.baseFile ?? ""}\0${req.rawPath}`;
  }

  load(
    token: string,
    req: Pick<FileViewerRequest, "rawPath" | "baseCwd" | "baseFile">,
  ): Promise<string | null> {
    const key = this.keyOf(req);
    const existing = this.urls.get(key);
    if (existing) {
      // Refresh LRU position
      this.urls.delete(key);
      this.urls.set(key, existing);
      return Promise.resolve(existing);
    }

    const pending = this.inflight.get(key);
    if (pending) return pending;

    const gen = this.generation;
    const rawTask = (async () => {
      try {
        const res = await fetchFileContent(token, req, {
          fetch: this.fetchFn,
          baseUrl: this.baseUrl,
        });
        if (gen !== this.generation) return null;
        if (res.kind !== null && res.kind !== "image") return null;
        const mime = res.mime || "application/octet-stream";
        if (res.kind === null && !mime.toLowerCase().startsWith("image/")) return null;
        const blob = new Blob([res.bytes], { type: mime });
        const url = this.createObjectURL(blob);
        if (gen !== this.generation) {
          this.revokeObjectURL(url);
          return null;
        }
        const prev = this.urls.get(key);
        if (prev) this.revokeObjectURL(prev);
        this.urls.delete(key);
        this.urls.set(key, url);
        this.evictOverflow();
        return url;
      } catch {
        return null;
      }
    })();

    const task = rawTask.finally(() => {
      if (this.inflight.get(key) === task) {
        this.inflight.delete(key);
      }
    });

    this.inflight.set(key, task);
    return task;
  }

  private evictOverflow(): void {
    while (this.urls.size > this.maxEntries) {
      const oldestKey = this.urls.keys().next().value;
      if (oldestKey === undefined) break;
      const oldUrl = this.urls.get(oldestKey);
      this.urls.delete(oldestKey);
      if (oldUrl) this.revokeObjectURL(oldUrl);
    }
  }

  clear(): void {
    this.generation++;
    this.inflight.clear();
    for (const url of this.urls.values()) {
      this.revokeObjectURL(url);
    }
    this.urls.clear();
  }
}

/* ---------- Display helpers ---------- */

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KiB", "MiB", "GiB"];
  let value = bytes / 1024;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx++;
  }
  return `${value >= 10 ? value.toFixed(1) : value.toFixed(2)} ${units[unitIdx]}`;
}

export function basenameOfPath(rawPath: string): string {
  const cleaned = rawPath.replace(/[\\/]+$/, "");
  const sep = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"));
  const base = sep >= 0 ? cleaned.slice(sep + 1) : cleaned;
  try {
    return decodeURIComponent(base) || rawPath;
  } catch {
    return base || rawPath;
  }
}
