/**
 * Lightweight modal dialog for manually pasting or confirming a remote file path,
 * normalizing terminal soft-wraps / surrounding prose, and pre-validating via
 * `GET /api/files/meta` before handing off to the existing `FileViewer`.
 *
 * Security invariant: zero `innerHTML` usage (DOM APIs + `textContent` only).
 */

import {
  FileApiError,
  formatBytes,
  joinSoftWrappedPathInput,
  resolveManualFilePath,
  type FileViewerRequest,
  type ResponseLike,
} from "./files";
import { subscribe, t } from "./i18n";
import { createModal } from "./modal";

export interface CreateOpenPathModalOptions {
  getToken: () => string;
  getServerOs?: () => string;
  getBaseCwd?: () => string | null | undefined;
  onResolved: (req: FileViewerRequest) => void;
  onClose?: () => void;
  fetch?: (input: string, init?: RequestInit) => Promise<ResponseLike>;
  baseUrl?: string;
  readClipboardText?: () => Promise<string>;
}

export interface OpenPathModalController {
  open(initialText?: string): void;
  close(): void;
  readonly isOpen: boolean;
}

type InlineNotice =
  | { kind: "api"; error: FileApiError }
  | { kind: "clipboard" }
  | null;

function formatFileApiError(err: FileApiError): string {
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

function defaultReadClipboardText(): Promise<string> {
  const clip = globalThis.navigator?.clipboard;
  if (!clip || typeof clip.readText !== "function") {
    return Promise.reject(new Error("Clipboard read unavailable"));
  }
  return clip.readText();
}

export function createOpenPathModal(opts: CreateOpenPathModalOptions): OpenPathModalController {
  const readClipboard = opts.readClipboardText ?? defaultReadClipboardText;
  const { dialog, setLabels } = createModal("open-path-modal", t("openPath.title"), t("fv.close"));

  const body = document.createElement("div");
  body.className = "open-path-body";

  const inputRow = document.createElement("div");
  inputRow.className = "open-path-input-row";

  const input = document.createElement("input");
  input.type = "text";
  input.className = "open-path-input";
  input.setAttribute("spellcheck", "false");
  input.setAttribute("autocomplete", "off");

  const clearBtn = document.createElement("button");
  clearBtn.type = "button";
  clearBtn.className = "open-path-clear";
  clearBtn.hidden = true;

  const pasteBtn = document.createElement("button");
  pasteBtn.type = "button";
  pasteBtn.className = "open-path-paste";

  inputRow.append(input, clearBtn, pasteBtn);

  const cwdEl = document.createElement("div");
  cwdEl.className = "open-path-cwd";
  cwdEl.hidden = true;

  const errorEl = document.createElement("div");
  errorEl.className = "open-path-error";
  errorEl.setAttribute("role", "alert");
  errorEl.hidden = true;

  const actions = document.createElement("div");
  actions.className = "open-path-actions";

  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "open-path-cancel";

  const openBtn = document.createElement("button");
  openBtn.type = "button";
  openBtn.className = "open-path-submit";

  actions.append(cancelBtn, openBtn);
  body.append(inputRow, cwdEl, errorEl, actions);
  dialog.appendChild(body);

  let activeAbort: AbortController | null = null;
  let submitEpoch = 0;
  let submitting = false;
  let lastInputValue = "";
  let currentServerOs = "";
  let currentBaseCwd: string | null = null;
  let activeNotice: InlineNotice = null;
  let previousFocus: HTMLElement | null = null;
  let closingForResolve = false;
  let needsCleanup = false;

  function abortInFlight(): void {
    if (activeAbort) {
      activeAbort.abort();
      activeAbort = null;
    }
  }

  function cancelInFlightOnEdit(): void {
    if (submitting || activeAbort) {
      submitEpoch++;
      abortInFlight();
      setSubmitting(false);
    }
  }

  function syncClearButton(): void {
    clearBtn.hidden = input.value.length === 0;
  }

  function syncNotice(): void {
    if (!activeNotice) {
      errorEl.hidden = true;
      errorEl.textContent = "";
      return;
    }
    errorEl.hidden = false;
    errorEl.textContent =
      activeNotice.kind === "clipboard"
        ? t("openPath.clipboardDenied")
        : formatFileApiError(activeNotice.error);
  }

  function syncLabels(): void {
    setLabels(t("openPath.title"), t("fv.close"));
    const isWin = currentServerOs.trim().toLowerCase() === "windows";
    input.placeholder = t(isWin ? "openPath.placeholderWin" : "openPath.placeholderUnix");
    input.setAttribute("aria-label", t("openPath.title"));
    pasteBtn.textContent = t("openPath.paste");
    clearBtn.textContent = t("openPath.clear");
    cancelBtn.textContent = t("openPath.cancel");
    openBtn.textContent = t(submitting ? "openPath.opening" : "openPath.open");
    openBtn.disabled = submitting;
    if (currentBaseCwd) {
      cwdEl.hidden = false;
      cwdEl.textContent = t("openPath.baseCwd", { cwd: currentBaseCwd });
    } else {
      cwdEl.hidden = true;
      cwdEl.textContent = "";
    }
    syncNotice();
  }

  function setSubmitting(next: boolean): void {
    submitting = next;
    openBtn.disabled = next;
    openBtn.textContent = t(next ? "openPath.opening" : "openPath.open");
  }

  function setNotice(notice: InlineNotice): void {
    activeNotice = notice;
    syncNotice();
  }

  syncLabels();
  subscribe(() => {
    syncLabels();
  });

  input.addEventListener("input", () => {
    if (input.value !== lastInputValue) {
      lastInputValue = input.value;
      cancelInFlightOnEdit();
    }
    if (activeNotice) setNotice(null);
    syncClearButton();
  });

  input.addEventListener("paste", (ev: ClipboardEvent) => {
    if (!ev.clipboardData) return;
    const raw = ev.clipboardData.getData("text/plain");
    if (!raw) return;
    ev.preventDefault();
    const joined = joinSoftWrappedPathInput(raw);
    const cur = input.value;
    const start = typeof input.selectionStart === "number" ? input.selectionStart : cur.length;
    const end = typeof input.selectionEnd === "number" ? input.selectionEnd : start;
    const nextValue = cur.slice(0, start) + joined + cur.slice(end);
    if (nextValue !== cur) {
      cancelInFlightOnEdit();
      input.value = nextValue;
      lastInputValue = nextValue;
    }
    const caret = start + joined.length;
    try {
      input.setSelectionRange?.(caret, caret);
    } catch {
      // Ignore in minimal mock DOMs
    }
    if (activeNotice) setNotice(null);
    syncClearButton();
  });

  input.addEventListener("keydown", (ev: KeyboardEvent) => {
    if (ev.isComposing || ev.keyCode === 229) return;
    if (ev.key === "Enter") {
      ev.preventDefault();
      void submit();
    }
  });

  pasteBtn.addEventListener("click", () => {
    const openEpoch = submitEpoch;
    void Promise.resolve()
      .then(() => readClipboard())
      .then(
        (text) => {
          if (!dialog.open || openEpoch !== submitEpoch) return;
          if (text.length > 0) {
            const joined = joinSoftWrappedPathInput(text);
            if (joined !== input.value) {
              cancelInFlightOnEdit();
              input.value = joined;
              lastInputValue = joined;
            }
            setNotice(null);
            syncClearButton();
            try {
              input.setSelectionRange?.(input.value.length, input.value.length);
            } catch {
              // Ignore in minimal mock DOMs
            }
          } else if (activeNotice?.kind === "clipboard") {
            setNotice(null);
          }
          input.focus();
        },
        () => {
          if (!dialog.open || openEpoch !== submitEpoch) return;
          setNotice({ kind: "clipboard" });
          input.focus();
        },
      );
  });

  clearBtn.addEventListener("click", () => {
    if (input.value.length > 0) {
      cancelInFlightOnEdit();
      input.value = "";
      lastInputValue = "";
    }
    setNotice(null);
    syncClearButton();
    input.focus();
  });

  cancelBtn.addEventListener("click", () => {
    close();
  });

  openBtn.addEventListener("click", () => {
    if (submitting) return;
    void submit();
  });

  async function submit(): Promise<void> {
    if (submitting) return;
    const epoch = ++submitEpoch;
    abortInFlight();
    const abort = new AbortController();
    activeAbort = abort;
    setNotice(null);
    setSubmitting(true);

    try {
      const resolved = await resolveManualFilePath(input.value, opts.getToken(), {
        serverOs: currentServerOs,
        baseCwd: currentBaseCwd,
        fetch: opts.fetch,
        baseUrl: opts.baseUrl,
        signal: abort.signal,
      });
      if (epoch !== submitEpoch || !dialog.open || abort.signal.aborted) return;

      closingForResolve = true;
      try {
        close();
      } finally {
        closingForResolve = false;
      }
      opts.onResolved(resolved);
    } catch (err) {
      if (epoch !== submitEpoch || !dialog.open || abort.signal.aborted) return;
      const apiErr =
        err instanceof FileApiError
          ? err
          : new FileApiError("network_error", 0, err instanceof Error ? err.message : String(err));
      setNotice({ kind: "api", error: apiErr });
      input.focus();
    } finally {
      if (epoch === submitEpoch) {
        activeAbort = null;
        setSubmitting(false);
      }
    }
  }

  function cleanupOnClose(): void {
    if (!needsCleanup) return;
    needsCleanup = false;
    submitEpoch++;
    abortInFlight();
    setSubmitting(false);
    setNotice(null);

    const toRestore = previousFocus;
    previousFocus = null;
    if (toRestore && toRestore.isConnected !== false && typeof toRestore.focus === "function") {
      try {
        toRestore.focus({ preventScroll: true });
      } catch {
        // Ignore focus restoration errors on detached elements
      }
    }
    if (!closingForResolve) {
      opts.onClose?.();
    }
  }

  function open(initialText?: string): void {
    const wasOpen = dialog.open;
    submitEpoch++;
    abortInFlight();
    setSubmitting(false);
    setNotice(null);

    currentServerOs = opts.getServerOs?.() ?? "";
    currentBaseCwd = opts.getBaseCwd?.() || null;
    input.value = initialText ? joinSoftWrappedPathInput(initialText) : "";
    lastInputValue = input.value;
    syncClearButton();
    syncLabels();

    if (!wasOpen) {
      previousFocus = (document.activeElement as HTMLElement | null) ?? null;
      if (!dialog.parentNode && document.body) {
        document.body.appendChild(dialog);
      }
      dialog.showModal();
    }
    needsCleanup = true;

    input.focus();
    if (input.value.length > 0) {
      input.select?.();
      try {
        input.setSelectionRange?.(0, input.value.length);
      } catch {
        // Ignore in minimal mock DOMs
      }
    }
  }

  function close(): void {
    if (dialog.open) {
      dialog.close();
    }
    cleanupOnClose();
  }

  dialog.addEventListener("close", () => {
    cleanupOnClose();
  });

  return {
    open,
    close,
    get isOpen() {
      return dialog.open;
    },
  };
}
