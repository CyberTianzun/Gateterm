/**
 * Read-only modal viewer for remote images, Markdown, HTML (sandboxed iframe),
 * and line-numbered text/code files.
 *
 * Security invariants:
 * - Zero `innerHTML` usage (DOM APIs + `textContent` only).
 * - HTML iframe strictly uses `sandbox="allow-scripts allow-forms allow-popups"`
 *   (NEVER `allow-same-origin`) and `referrerpolicy="no-referrer"`.
 * - Refreshing HTML re-calls `POST /api/files/preview` to mint a fresh ticket.
 * - Images (including SVG) render ONLY inside `<img src="blob:...">`, and every
 *   created Blob URL is revoked on file switch, re-render, refresh, or close.
 */

import { writeClipboard } from "./clipboard";
import {
  FileApiError,
  FileHistoryStack,
  basenameOfPath,
  createFilePreview,
  fetchFileContent,
  fetchFileMeta,
  formatBytes,
  parseFileLinkTarget,
  type FileApiOptions,
  type FileHistoryEntry,
  type FileKind,
  type FileMeta,
  type FileViewerRequest,
  type ResponseLike,
} from "./files";
import { type MsgKey, subscribe, t } from "./i18n";
import { createIcon } from "./icons";
import { renderMarkdown } from "./markdown";

const COPY_FEEDBACK_MS = 1500;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 8;
const ZOOM_STEP = 1.25;

const KIND_LABEL_KEY: Record<FileKind, MsgKey> = {
  image: "fv.kind.image",
  markdown: "fv.kind.markdown",
  html: "fv.kind.html",
  text: "fv.kind.text",
  binary: "fv.kind.binary",
};

export interface CreateFileViewerOptions {
  getToken: () => string;
  onCopyPath?: (path: string) => void | boolean | Promise<void | boolean>;
  onClose?: () => void;
  fetch?: (input: string, init?: RequestInit) => Promise<ResponseLike>;
  baseUrl?: string;
  createObjectURL?: (blob: Blob) => string;
  revokeObjectURL?: (url: string) => void;
}

export interface FileViewerController {
  open(req: FileViewerRequest): void;
  close(): void;
  refresh(): void;
  goBack(): void;
  readonly isOpen: boolean;
}

function formatLineBadge(lineStart?: number | null, lineEnd?: number | null): string {
  if (!lineStart || lineStart < 1) return "";
  if (lineEnd && lineEnd > lineStart) return `L${lineStart}-L${lineEnd}`;
  return `L${lineStart}`;
}

function errorMessageFor(err: FileApiError): string {
  switch (err.code) {
    case "unsupported_server":
      return t("fv.error.unsupportedServer");
    case "not_found":
      return t("fv.error.notFound");
    case "forbidden":
      if (err.serverCode === "disabled") return t("fv.error.disabled");
      if (err.serverCode === "outside_allowed_roots") return t("fv.error.outsideRoots");
      if (err.serverCode === "permission_denied") return t("fv.error.permissionDenied");
      return t("fv.error.forbidden");
    case "too_large":
      return err.limit !== null
        ? t("fv.error.tooLargeLimit", { limit: formatBytes(err.limit) })
        : t("fv.error.tooLarge");
    case "binary":
      return t("fv.error.binary");
    case "is_directory":
      return t("fv.error.isDirectory");
    case "not_a_file":
      return t("fv.error.notAFile");
    case "remote_host_rejected":
      return t("fv.error.remoteHost");
    case "missing_base_dir":
      return t("fv.error.missingBaseDir");
    case "invalid_path":
      return t("fv.error.invalidPath");
    case "unauthorized":
      return t("fv.error.unauthorized");
    case "network_error":
    case "server_error":
    default:
      return t("fv.error.loadFailed");
  }
}

function resolvePreviewUrl(baseUrl: string | undefined, entryUrl: string): string {
  if (!baseUrl) return entryUrl;
  const cleanBase = baseUrl.replace(/\/+$/, "");
  return `${cleanBase}${entryUrl.startsWith("/") ? entryUrl : `/${entryUrl}`}`;
}

function splitTextLines(text: string): string[] {
  if (text.length === 0) return [""];
  const raw = text.split(/\r\n|\n/);
  if (raw.length > 1 && raw[raw.length - 1] === "") {
    raw.pop();
  }
  return raw;
}

function clearNode(node: HTMLElement): void {
  if (typeof node.replaceChildren === "function") {
    node.replaceChildren();
  } else {
    node.textContent = "";
  }
}

export function createFileViewer(opts: CreateFileViewerOptions): FileViewerController {
  const createUrl = opts.createObjectURL ?? ((blob: Blob) => URL.createObjectURL(blob));
  const revokeUrl = opts.revokeObjectURL ?? ((url: string) => URL.revokeObjectURL(url));
  const copyPath = opts.onCopyPath ?? writeClipboard;

  const history = new FileHistoryStack();
  const activeBlobUrls = new Set<string>();
  let activeAbort: AbortController | null = null;
  let loadEpoch = 0;
  let copyResetTimer: ReturnType<typeof setTimeout> | undefined;
  let previousFocus: HTMLElement | null = null;
  let currentMeta: FileMeta | null = null;
  let currentDisplayPath = "";
  let pointerStartedInShell = false;
  let pointerResetTimer: ReturnType<typeof setTimeout> | undefined;
  let pathCopiedState = false;

  // Build modal DOM once using safe DOM APIs only.
  const dialog = document.createElement("dialog");
  dialog.className = "modal file-viewer-modal";
  dialog.setAttribute("closedby", "any");
  dialog.setAttribute("aria-label", t("fv.title"));

  const shell = document.createElement("div");
  shell.className = "fv-shell";

  const head = document.createElement("div");
  head.className = "modal-head fv-head";

  const backBtn = document.createElement("button");
  backBtn.type = "button";
  backBtn.className = "fv-btn fv-back";
  backBtn.hidden = true;
  backBtn.appendChild(createIcon("arrow-left"));
  const backText = document.createElement("span");
  backBtn.appendChild(backText);

  const titleWrap = document.createElement("div");
  titleWrap.className = "fv-title-wrap";

  const titleRow = document.createElement("div");
  titleRow.className = "fv-title-row";

  const nameEl = document.createElement("h2");
  nameEl.className = "modal-title fv-name";

  const kindBadge = document.createElement("span");
  kindBadge.className = "fv-kind-badge";
  kindBadge.hidden = true;

  const lineBadge = document.createElement("span");
  lineBadge.className = "fv-line-badge";
  lineBadge.hidden = true;

  titleRow.append(nameEl, kindBadge, lineBadge);

  const pathBtn = document.createElement("button");
  pathBtn.type = "button";
  pathBtn.className = "fv-path-btn";
  const pathText = document.createElement("span");
  pathText.className = "fv-path-text";
  pathBtn.appendChild(pathText);

  titleWrap.append(titleRow, pathBtn);

  const actions = document.createElement("div");
  actions.className = "fv-actions";

  const refreshBtn = document.createElement("button");
  refreshBtn.type = "button";
  refreshBtn.className = "fv-btn fv-icon-btn fv-refresh";
  refreshBtn.appendChild(createIcon("refresh"));

  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "modal-close fv-close";
  closeBtn.appendChild(createIcon("close"));

  actions.append(refreshBtn, closeBtn);
  head.append(backBtn, titleWrap, actions);

  const body = document.createElement("div");
  body.className = "fv-body";

  shell.append(head, body);
  dialog.appendChild(shell);

  function syncStaticLabels(): void {
    const titleLabel = nameEl.textContent || t("fv.title");
    dialog.setAttribute("aria-label", titleLabel);
    backText.textContent = t("fv.back");
    backBtn.title = t("fv.back");
    backBtn.setAttribute("aria-label", t("fv.back"));
    refreshBtn.title = t("fv.refresh");
    refreshBtn.setAttribute("aria-label", t("fv.refresh"));
    closeBtn.title = t("fv.close");
    closeBtn.setAttribute("aria-label", t("fv.close"));
    const pathTip = pathCopiedState ? t("fv.pathCopied") : t("fv.copyPath");
    pathBtn.title = pathTip;
    pathBtn.setAttribute("aria-label", pathTip);
    if (currentMeta) {
      kindBadge.textContent = t(KIND_LABEL_KEY[currentMeta.kind]);
    }
  }
  syncStaticLabels();

  subscribe(() => {
    syncStaticLabels();
  });

  function revokeActiveBlobUrls(): void {
    for (const url of activeBlobUrls) {
      try {
        revokeUrl(url);
      } catch {
        // Ignore revocation errors on already-released URLs
      }
    }
    activeBlobUrls.clear();
  }

  function abortInFlight(): void {
    if (activeAbort) {
      activeAbort.abort();
      activeAbort = null;
    }
  }

  function syncHeader(entry: FileHistoryEntry | null, meta: FileMeta | null): void {
    currentMeta = meta;
    backBtn.hidden = !history.canGoBack;

    const fallbackName = entry ? basenameOfPath(entry.request.rawPath) : t("fv.title");
    const displayName = meta?.name || fallbackName;
    nameEl.textContent = displayName;
    dialog.setAttribute("aria-label", displayName || t("fv.title"));

    if (meta) {
      kindBadge.hidden = false;
      kindBadge.textContent = t(KIND_LABEL_KEY[meta.kind]);
      kindBadge.setAttribute("data-kind", meta.kind);
    } else {
      kindBadge.hidden = true;
      kindBadge.textContent = "";
      kindBadge.removeAttribute("data-kind");
    }

    const lineText = entry ? formatLineBadge(entry.request.lineStart, entry.request.lineEnd) : "";
    lineBadge.hidden = !lineText;
    lineBadge.textContent = lineText;

    currentDisplayPath = meta?.path || entry?.canonicalPath || entry?.request.rawPath || "";
    pathCopiedState = false;
    clearTimeout(copyResetTimer);
    pathBtn.classList.remove("is-copied");
    pathText.textContent = currentDisplayPath;
    pathBtn.hidden = !currentDisplayPath;
    syncStaticLabels();
  }

  function renderStatusCard(params: {
    message: string;
    path?: string;
    metaSummary?: string;
    showRetry?: boolean;
    isError?: boolean;
  }): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-state";

    const card = document.createElement("div");
    card.className = params.isError ? "fv-card is-error" : "fv-card";

    const iconWrap = document.createElement("div");
    iconWrap.className = "fv-card-icon";
    iconWrap.appendChild(createIcon("alert-triangle"));
    card.appendChild(iconWrap);

    const msg = document.createElement("div");
    msg.className = "fv-card-title";
    msg.textContent = params.message;
    card.appendChild(msg);

    if (params.metaSummary) {
      const metaEl = document.createElement("div");
      metaEl.className = "fv-card-meta";
      metaEl.textContent = params.metaSummary;
      card.appendChild(metaEl);
    }

    if (params.path) {
      const pathEl = document.createElement("div");
      pathEl.className = "fv-card-path";
      pathEl.textContent = params.path;
      card.appendChild(pathEl);
    }

    if (params.showRetry) {
      const retry = document.createElement("button");
      retry.type = "button";
      retry.className = "fv-retry";
      retry.textContent = t("fv.retry");
      retry.addEventListener("click", () => refresh());
      card.appendChild(retry);
    }

    wrap.appendChild(card);
    body.appendChild(wrap);
  }

  function renderLoading(): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-state fv-loading";
    wrap.setAttribute("role", "status");
    wrap.textContent = t("fv.loading");
    body.appendChild(wrap);
  }

  function renderImageView(blobUrl: string, meta: FileMeta, epoch: number): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-image-view";

    const toolbar = document.createElement("div");
    toolbar.className = "fv-img-toolbar";

    const zoomOutBtn = document.createElement("button");
    zoomOutBtn.type = "button";
    zoomOutBtn.className = "fv-btn fv-icon-btn";
    zoomOutBtn.title = t("fv.zoomOut");
    zoomOutBtn.setAttribute("aria-label", t("fv.zoomOut"));
    zoomOutBtn.appendChild(createIcon("zoom-out"));

    const zoomLabel = document.createElement("span");
    zoomLabel.className = "fv-zoom-label";

    const zoomInBtn = document.createElement("button");
    zoomInBtn.type = "button";
    zoomInBtn.className = "fv-btn fv-icon-btn";
    zoomInBtn.title = t("fv.zoomIn");
    zoomInBtn.setAttribute("aria-label", t("fv.zoomIn"));
    zoomInBtn.appendChild(createIcon("zoom-in"));

    const fitBtn = document.createElement("button");
    fitBtn.type = "button";
    fitBtn.className = "fv-btn";
    fitBtn.textContent = t("fv.zoomFit");

    const actualBtn = document.createElement("button");
    actualBtn.type = "button";
    actualBtn.className = "fv-btn";
    actualBtn.textContent = t("fv.zoomActual");

    toolbar.append(zoomOutBtn, zoomLabel, zoomInBtn, fitBtn, actualBtn);

    const stage = document.createElement("div");
    stage.className = "fv-img-stage";

    // Strictly render images (including SVG) inside <img src="blob:...">, never inline SVG DOM.
    const img = document.createElement("img");
    img.className = "fv-img";
    img.src = blobUrl;
    img.alt = meta.name;
    img.setAttribute("draggable", "false");
    img.addEventListener("error", () => {
      if (epoch !== loadEpoch || !dialog.open) return;
      renderStatusCard({
        message: t("fv.error.imageDecode"),
        path: meta.path,
        metaSummary: t("fv.metaSummary", { size: formatBytes(meta.size), mime: meta.mime }),
        isError: true,
      });
      revokeActiveBlobUrls();
    });

    let fitMode = true;
    let scale = 1;
    let tx = 0;
    let ty = 0;
    let dragging = false;
    let dragMoved = false;
    let dragStartX = 0;
    let dragStartY = 0;
    let startTx = 0;
    let startTy = 0;
    let activePointerId: number | null = null;

    const effectiveScale = (): number => {
      if (!fitMode) return scale;
      return img.naturalWidth > 0 && img.clientWidth > 0
        ? img.clientWidth / img.naturalWidth
        : 1;
    };

    const applyTransform = () => {
      if (fitMode) {
        img.classList.remove("is-zoomed");
        img.style.transform = "";
        zoomLabel.textContent = t("fv.zoomFit");
        fitBtn.classList.add("is-active");
        actualBtn.classList.remove("is-active");
      } else {
        img.classList.add("is-zoomed");
        img.style.transform = `translate(${Math.round(tx)}px, ${Math.round(ty)}px) scale(${scale})`;
        zoomLabel.textContent = `${Math.round(scale * 100)}%`;
        fitBtn.classList.remove("is-active");
        actualBtn.classList.toggle("is-active", Math.abs(scale - 1) < 0.005);
      }
    };

    const setScale = (next: number) => {
      fitMode = false;
      scale = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next));
      applyTransform();
    };

    zoomInBtn.addEventListener("click", () => setScale(effectiveScale() * ZOOM_STEP));
    zoomOutBtn.addEventListener("click", () => setScale(effectiveScale() / ZOOM_STEP));
    fitBtn.addEventListener("click", () => {
      fitMode = true;
      scale = 1;
      tx = 0;
      ty = 0;
      applyTransform();
    });
    actualBtn.addEventListener("click", () => {
      tx = 0;
      ty = 0;
      setScale(1);
    });

    stage.addEventListener(
      "wheel",
      (ev: WheelEvent) => {
        ev.preventDefault();
        const factor = ev.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP;
        setScale(effectiveScale() * factor);
      },
      { passive: false },
    );

    stage.addEventListener("pointerdown", (ev: PointerEvent) => {
      if (ev.button !== 0) return;
      dragging = true;
      dragMoved = false;
      activePointerId = ev.pointerId;
      dragStartX = ev.clientX;
      dragStartY = ev.clientY;
      startTx = tx;
      startTy = ty;
      stage.setPointerCapture?.(ev.pointerId);
    });

    stage.addEventListener("pointermove", (ev: PointerEvent) => {
      if (!dragging || ev.pointerId !== activePointerId) return;
      const dx = ev.clientX - dragStartX;
      const dy = ev.clientY - dragStartY;
      if (!dragMoved) {
        if (Math.abs(dx) <= 2 && Math.abs(dy) <= 2) return;
        dragMoved = true;
        if (fitMode) {
          scale = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, effectiveScale()));
          fitMode = false;
        }
        stage.classList.add("is-dragging");
      }
      tx = startTx + dx;
      ty = startTy + dy;
      applyTransform();
    });

    const endDrag = (ev: PointerEvent) => {
      if (!dragging || ev.pointerId !== activePointerId) return;
      dragging = false;
      dragMoved = false;
      activePointerId = null;
      stage.classList.remove("is-dragging");
    };
    stage.addEventListener("pointerup", endDrag);
    stage.addEventListener("pointercancel", endDrag);

    applyTransform();
    stage.appendChild(img);
    wrap.append(toolbar, stage);
    body.appendChild(wrap);
  }

  function renderMarkdownView(text: string, meta: FileMeta, entry: FileHistoryEntry, epoch: number, signal: AbortSignal): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-markdown cb-md";

    const apiOpts: FileApiOptions = {
      fetch: opts.fetch,
      baseUrl: opts.baseUrl,
      signal,
    };

    const loadInlineImage = async (src: string): Promise<string | null> => {
      try {
        const parsed = parseFileLinkTarget(src);
        const res = await fetchFileContent(
          opts.getToken(),
          {
            rawPath: parsed.rawPath,
            baseFile: meta.path,
            baseCwd: entry.request.baseCwd ?? null,
          },
          apiOpts,
        );
        if (epoch !== loadEpoch || !dialog.open || signal.aborted) return null;
        if (res.kind !== null && res.kind !== "image") return null;
        const mime = res.mime || "application/octet-stream";
        if (res.kind === null && !mime.toLowerCase().startsWith("image/")) return null;
        const blob = new Blob([res.bytes], { type: mime });
        const url = createUrl(blob);
        if (epoch !== loadEpoch || !dialog.open || signal.aborted) {
          revokeUrl(url);
          return null;
        }
        activeBlobUrls.add(url);
        return url;
      } catch {
        return null;
      }
    };

    wrap.appendChild(
      renderMarkdown(text, {
        copyLabel: t("chat.copyCode"),
        copiedLabel: t("chat.copiedCode"),
        onCopy: writeClipboard,
        onOpenFile: (target) => {
          open({
            rawPath: target.rawPath,
            lineStart: target.lineStart,
            lineEnd: target.lineEnd,
            baseFile: meta.path,
            baseCwd: entry.request.baseCwd ?? null,
          });
        },
        loadLocalImage: loadInlineImage,
      }),
    );

    body.appendChild(wrap);
  }

  function renderHtmlView(iframeSrc: string, meta: FileMeta): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-html-wrap";

    // CRITICAL: NEVER include `allow-same-origin` — keeps remote HTML in an opaque
    // null origin isolated from localStorage Bearer tokens and parent window access.
    const iframe = document.createElement("iframe");
    iframe.className = "fv-iframe";
    iframe.setAttribute("sandbox", "allow-scripts allow-forms allow-popups");
    iframe.setAttribute("referrerpolicy", "no-referrer");
    iframe.setAttribute("title", meta.name || t("fv.title"));
    iframe.setAttribute("src", iframeSrc);

    wrap.appendChild(iframe);
    body.appendChild(wrap);
  }

  function renderTextView(text: string, entry: FileHistoryEntry): void {
    clearNode(body);
    const wrap = document.createElement("div");
    wrap.className = "fv-text-wrap";

    const table = document.createElement("table");
    table.className = "fv-code-table";
    const tbody = document.createElement("tbody");

    const lines = splitTextLines(text);
    const hlStart = entry.request.lineStart && entry.request.lineStart >= 1 ? entry.request.lineStart : null;
    const hlEnd = hlStart !== null ? Math.max(hlStart, entry.request.lineEnd ?? hlStart) : null;
    let scrollTarget: HTMLElement | null = null;
    const clampedScrollLine = hlStart !== null ? Math.min(hlStart, lines.length) : null;

    for (let i = 0; i < lines.length; i++) {
      const lineNo = i + 1;
      const tr = document.createElement("tr");
      tr.className = "fv-line";
      tr.setAttribute("data-line", String(lineNo));
      if (hlStart !== null && hlEnd !== null && lineNo >= hlStart && lineNo <= hlEnd) {
        tr.classList.add("is-highlighted");
      }
      if (clampedScrollLine === lineNo) {
        scrollTarget = tr;
      }

      const ln = document.createElement("td");
      ln.className = "fv-ln";
      ln.setAttribute("aria-hidden", "true");
      ln.textContent = String(lineNo);

      const lc = document.createElement("td");
      lc.className = "fv-lc";
      lc.textContent = lines[i];

      tr.append(ln, lc);
      tbody.appendChild(tr);
    }

    table.appendChild(tbody);
    wrap.appendChild(table);
    body.appendChild(wrap);

    if (scrollTarget && typeof scrollTarget.scrollIntoView === "function") {
      scrollTarget.scrollIntoView({ block: "center" });
    }
  }

  async function loadEntry(entry: FileHistoryEntry): Promise<void> {
    const epoch = ++loadEpoch;
    abortInFlight();
    const abort = new AbortController();
    activeAbort = abort;

    syncHeader(entry, null);
    renderLoading();
    revokeActiveBlobUrls();

    const apiOpts: FileApiOptions = {
      fetch: opts.fetch,
      baseUrl: opts.baseUrl,
      signal: abort.signal,
    };

    try {
      const meta = await fetchFileMeta(opts.getToken(), entry.request, apiOpts);
      if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) return;

      history.updateCurrent({
        canonicalPath: meta.path,
        kind: meta.kind,
        name: meta.name,
      });
      syncHeader(entry, meta);

      if (!meta.previewable) {
        const isBinary = meta.reason === "binary" || meta.kind === "binary";
        renderStatusCard({
          message: isBinary ? t("fv.error.binary") : t("fv.error.tooLarge"),
          path: meta.path,
          metaSummary: t("fv.metaSummary", { size: formatBytes(meta.size), mime: meta.mime }),
        });
        return;
      }

      if (meta.kind === "html") {
        // Always mint a fresh ticket (including on Refresh) so expired URLs are never reused.
        const preview = await createFilePreview(
          opts.getToken(),
          {
            rawPath: meta.path,
            baseCwd: entry.request.baseCwd ?? null,
            baseFile: entry.request.baseFile ?? null,
          },
          apiOpts,
        );
        if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) return;
        renderHtmlView(resolvePreviewUrl(opts.baseUrl, preview.entry_url), meta);
        return;
      }

      if (meta.kind === "image") {
        const res = await fetchFileContent(opts.getToken(), { rawPath: meta.path }, apiOpts);
        if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) return;
        const blob = new Blob([res.bytes], { type: res.mime || meta.mime });
        const blobUrl = createUrl(blob);
        if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) {
          revokeUrl(blobUrl);
          return;
        }
        activeBlobUrls.add(blobUrl);
        renderImageView(blobUrl, meta, epoch);
        return;
      }

      if (meta.kind === "markdown") {
        const res = await fetchFileContent(opts.getToken(), { rawPath: meta.path }, apiOpts);
        if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) return;
        const text = new TextDecoder("utf-8").decode(res.bytes);
        renderMarkdownView(text, meta, entry, epoch, abort.signal);
        return;
      }

      if (meta.kind === "text") {
        const res = await fetchFileContent(opts.getToken(), { rawPath: meta.path }, apiOpts);
        if (epoch !== loadEpoch || !dialog.open || abort.signal.aborted) return;
        const text = new TextDecoder("utf-8").decode(res.bytes);
        renderTextView(text, entry);
        return;
      }

      renderStatusCard({
        message: t("fv.error.binary"),
        path: meta.path,
        metaSummary: t("fv.metaSummary", { size: formatBytes(meta.size), mime: meta.mime }),
      });
    } catch (err) {
      if (abort.signal.aborted || epoch !== loadEpoch || !dialog.open) return;
      const apiErr =
        err instanceof FileApiError
          ? err
          : new FileApiError("network_error", 0, err instanceof Error ? err.message : String(err));
      renderStatusCard({
        message: errorMessageFor(apiErr),
        path: currentDisplayPath || entry.request.rawPath,
        showRetry: apiErr.code === "network_error" || apiErr.code === "server_error",
        isError: true,
      });
    }
  }

  function cleanupOnClose(): void {
    loadEpoch++;
    abortInFlight();
    clearNode(body);
    revokeActiveBlobUrls();
    clearTimeout(copyResetTimer);
    clearTimeout(pointerResetTimer);
    pointerStartedInShell = false;
    pathCopiedState = false;
    currentMeta = null;
    history.clear();

    const toRestore = previousFocus;
    previousFocus = null;
    if (toRestore && toRestore.isConnected !== false && typeof toRestore.focus === "function") {
      try {
        toRestore.focus({ preventScroll: true });
      } catch {
        // Ignore focus restoration errors on detached elements
      }
    }
    opts.onClose?.();
  }

  function open(req: FileViewerRequest): void {
    const wasOpen = dialog.open;
    if (!wasOpen) {
      previousFocus = (document.activeElement as HTMLElement | null) ?? null;
      history.clear();
      if (!dialog.parentNode && document.body) {
        document.body.appendChild(dialog);
      }
      dialog.showModal();
    }

    const entry = history.push(req, { inheritBase: wasOpen });
    void loadEntry(entry);
  }

  function close(): void {
    if (dialog.open) {
      dialog.close();
    } else {
      cleanupOnClose();
    }
  }

  function refresh(): void {
    const current = history.current();
    if (!dialog.open || !current) return;
    void loadEntry(current);
  }

  function goBack(): void {
    if (!dialog.open) return;
    const prev = history.pop();
    if (!prev) return;
    void loadEntry(prev);
  }

  backBtn.addEventListener("click", goBack);
  refreshBtn.addEventListener("click", refresh);
  closeBtn.addEventListener("click", close);

  pathBtn.addEventListener("click", () => {
    if (!currentDisplayPath) return;
    void Promise.resolve(copyPath(currentDisplayPath)).then((result) => {
      if (result === false) return;
      clearTimeout(copyResetTimer);
      pathCopiedState = true;
      pathBtn.classList.add("is-copied");
      pathText.textContent = `${t("fv.pathCopied")} · ${currentDisplayPath}`;
      syncStaticLabels();
      copyResetTimer = setTimeout(() => {
        pathCopiedState = false;
        pathBtn.classList.remove("is-copied");
        pathText.textContent = currentDisplayPath;
        syncStaticLabels();
      }, COPY_FEEDBACK_MS);
    });
  });

  // Ignore backdrop clicks when the pointer gesture started inside shell (e.g., dragging a
  // text selection or image pan past the modal edge) while still allowing direct backdrop clicks.
  shell.addEventListener("pointerdown", () => {
    clearTimeout(pointerResetTimer);
    pointerStartedInShell = true;
  });

  dialog.addEventListener("pointerdown", (ev) => {
    clearTimeout(pointerResetTimer);
    pointerStartedInShell = ev.target !== dialog;
  });

  dialog.addEventListener("pointerup", () => {
    if (!pointerStartedInShell) return;
    clearTimeout(pointerResetTimer);
    pointerResetTimer = setTimeout(() => {
      pointerStartedInShell = false;
    }, 0);
  });

  dialog.addEventListener("pointercancel", () => {
    clearTimeout(pointerResetTimer);
    pointerStartedInShell = false;
  });

  dialog.addEventListener("click", (ev) => {
    clearTimeout(pointerResetTimer);
    const startedInShell = pointerStartedInShell;
    pointerStartedInShell = false;
    if (startedInShell) return;
    if (ev.target === dialog) {
      dialog.close();
    }
  });

  dialog.addEventListener("close", () => {
    cleanupOnClose();
  });

  return {
    open,
    close,
    refresh,
    goBack,
    get isOpen() {
      return dialog.open;
    },
  };
}
