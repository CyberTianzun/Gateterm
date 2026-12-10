import { type Message, hasUserPrompt, loadOlderUntilUserPrompt, mergeWindow } from "./chat";
import { buildChatHistoryHeader, renderMessages } from "./chat-view";
import { LocalImageCache, parseFileLinkTarget, type FileLinkTarget, type FileViewerRequest } from "./files";
import { createModal } from "./modal";
import { t, localeTag } from "./i18n";
import { createAgentBrandIcon } from "./agents";
import { fetchHistory, fetchHistoryMessages, historyError, historyTitle, HistoryError, openHistory, type HistoryEntry } from "./history";

export interface MountHistoryOptions {
  onOpenFile?: (req: FileViewerRequest) => void;
  imageCache?: LocalImageCache;
}

export function mountHistory(
  trigger: HTMLElement,
  token: () => string,
  onOpen: (session: { id: number; name: string }) => void,
  options: MountHistoryOptions = {},
): void {
  trigger.addEventListener("click", () => {
    const previewImageCache = options.imageCache ?? new LocalImageCache();
    const el = <K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, text?: string) => {
      const node = document.createElement(tag);
      node.className = cls;
      if (text !== undefined) node.textContent = text;
      return node;
    };
    const { dialog, header } = createModal("history-dialog", t("history.title"), t("history.close"));
    const back = el("button", "history-back", t("history.back"));
    back.hidden = true;
    header.prepend(back);

    const browser = el("section", "history-browser");
    const toolbar = el("form", "history-toolbar");
    const search = el("input", "");
    search.type = "search";
    search.placeholder = t("history.search");
    search.setAttribute("aria-label", t("history.search"));
    const filter = el("select", "");
    filter.setAttribute("aria-label", t("history.agent"));
    filter.append(new Option(t("history.allAgents"), ""));
    const workspace = el("select", "history-workspace");
    workspace.setAttribute("aria-label", t("history.workspace"));
    workspace.append(new Option(t("history.allWorkspaces"), ""));
    const refresh = el("button", "", t("history.refresh"));
    refresh.type = "button";
    toolbar.append(search, filter, workspace, refresh);
    const status = el("div", "history-status");
    status.setAttribute("role", "status");
    const scroll = el("div", "history-scroll");
    const list = el("div", "history-list");
    const more = el("button", "history-more", t("history.more"));
    more.hidden = true;
    const footer = el("div", "history-status");
    footer.hidden = true;
    scroll.append(list, more, footer);
    browser.append(toolbar, status, scroll);
    const preview = el("section", "history-preview");
    preview.hidden = true;
    dialog.append(browser, preview);
    document.body.appendChild(dialog);
    dialog.showModal();

    let revision = 0;
    let previewRevision = 0;
    let next: number | null = null;
    let opening = false;
    let indexing = false;
    let returnFocus: HTMLElement | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let pollTimer: ReturnType<typeof setTimeout> | undefined;
    const seen = new Set<string>();
    const failureText = (error: unknown) => historyError(error instanceof HistoryError ? error.reason : "unreadable");
    const schedulePoll = () => {
      clearTimeout(pollTimer);
      if (indexing && preview.hidden && dialog.open) pollTimer = setTimeout(() => void load(), 500);
    };

    function resumeButton(entry: HistoryEntry, feedback: HTMLElement): HTMLButtonElement {
      const button = el("button", "", t(entry.terminal_session !== null ? "history.openTerminal" : "history.resume"));
      const available = entry.terminal_session !== null || entry.can_resume;
      button.disabled = !available;
      button.title = entry.cwd ?? t("history.unknownDirectory");
      button.onclick = async () => {
        if (opening) return;
        opening = true;
        button.disabled = true;
        feedback.textContent = t("history.opening");
        try {
          const result = await openHistory(token(), entry);
          if (!dialog.open) return;
          dialog.close();
          onOpen(result.session);
        } catch (error) { if (dialog.open) feedback.textContent = failureText(error); }
        finally { opening = false; button.disabled = !available; }
      };
      return button;
    }

    function metadata(entry: HistoryEntry): HTMLElement {
      const meta = el("div", "history-meta history-badges");
      meta.append(el("span", "history-agent", entry.agent_name));
      const date = el("time", "", new Date(entry.updated_at * 1000).toLocaleString(localeTag()));
      date.dateTime = new Date(entry.updated_at * 1000).toISOString();
      meta.append(date, el("span", "", entry.model || t("history.unknownModel")));
      return meta;
    }

    async function showPreview(entry: HistoryEntry, origin: HTMLElement) {
      clearTimeout(timer);
      clearTimeout(pollTimer);
      previewImageCache.clear();
      const requestId = ++previewRevision;
      returnFocus = origin;
      browser.hidden = true;
      preview.hidden = false;
      back.hidden = false;
      const heading = el("h3", "history-row-title");
      heading.append(createAgentBrandIcon(entry.agent_id), el("span", "", historyTitle(entry)));
      const summary = el("div", "history-preview-head");
      const feedback = el("div", "history-meta");
      feedback.setAttribute("role", "status");
      const identity = el("div", "history-session-id", entry.agent_session_id);
      summary.append(heading, metadata(entry), el("div", "history-meta", entry.cwd ?? t("history.unknownDirectory")), identity);
      const actions = el("div", "history-actions");
      actions.append(resumeButton(entry, feedback), feedback);
      summary.append(actions, el("div", "history-meta", t("history.recentMessages")));
      const body = el("div", "history-transcript", t("history.loading"));
      preview.replaceChildren(summary, body);
      preview.scrollTop = 0;
      back.focus();
      let previewUserOnly = false;
      let previewJumpToId: string | null = null;
      let previewMessages: Message[] = [];
      let previewOlderCursor: string | null = null;
      let previewHistorySupported = false;
      let previewOlderLoading = false;
      let previewOlderFailed = false;
      const scope = `${entry.agent_id}:${entry.agent_session_id}`;
      const isCancelled = () => !dialog.open || requestId !== previewRevision;

      const paint = (prepend = false, keepBottomIfAtBottom = false) => {
        if (isCancelled()) return;
        if (previewMessages.length === 0 && !previewOlderCursor) {
          delete body.dataset.chatScope;
          delete body.dataset.chatUserOnly;
          body.textContent = t("history.noMessages");
          return;
        }
        const jumpToId = previewJumpToId;
        previewJumpToId = null;
        renderMessages(body, previewMessages, scope, preview, {
          prepend,
          keepBottomIfAtBottom,
          header: buildChatHistoryHeader({
            supported: previewHistorySupported,
            olderCursor: previewOlderCursor,
            loading: previewOlderLoading,
            failed: previewOlderFailed,
            onLoadOlder: () => {
              void loadOlderPreview("manual");
            },
          }),
          userOnly: previewUserOnly,
          jumpToId,
          onToggleUserOnly: () => {
            previewUserOnly = !previewUserOnly;
            previewJumpToId = null;
            paint();
          },
          onPickUserMessage: (id) => {
            previewUserOnly = false;
            previewJumpToId = id;
            paint();
          },
          onOpenFile: options.onOpenFile
            ? (target: FileLinkTarget) => {
                options.onOpenFile?.({
                  rawPath: target.rawPath,
                  lineStart: target.lineStart,
                  lineEnd: target.lineEnd,
                  baseCwd: entry.cwd ?? null,
                });
              }
            : undefined,
          loadLocalImage: (src: string) => {
            if (isCancelled()) return Promise.resolve(null);
            const parsed = parseFileLinkTarget(src);
            return previewImageCache
              .load(token(), {
                rawPath: parsed.rawPath,
                baseCwd: entry.cwd ?? null,
              })
              .then((url) => (isCancelled() ? null : url));
          },
        });
      };

      const loadOlderPreview = async (mode: "auto" | "manual") => {
        const before = previewOlderCursor;
        if (!before || previewOlderLoading || isCancelled()) return;
        const keepBottom = mode === "auto";
        let didReset = false;
        previewOlderLoading = true;
        previewOlderFailed = false;
        paint(true, keepBottom);
        try {
          const result = await loadOlderUntilUserPrompt({
            initialCursor: before,
            isHistoryPreview: true,
            isCancelled,
            fetchPage: async (cursor) => {
              try {
                return await fetchHistoryMessages(token(), entry, cursor);
              } catch {
                return null;
              }
            },
            getMessages: () => previewMessages,
            onPage: (win) => {
              previewMessages = mergeWindow(previewMessages, win, true);
              previewOlderCursor = win.older_cursor ?? null;
              previewHistorySupported = win.older_cursor !== undefined;
              paint(true, keepBottom);
            },
            onReset: (win) => {
              didReset = true;
              previewOlderLoading = false;
              previewMessages = mergeWindow([], win);
              previewOlderCursor = win.older_cursor ?? null;
              previewHistorySupported = win.older_cursor !== undefined;
              paint();
            },
          });
          if (isCancelled()) return;
          if (result.stop === "unsupported-old-server") {
            previewOlderCursor = null;
            previewHistorySupported = false;
            previewOlderFailed = false;
          } else if (result.stop === "failed") {
            previewOlderFailed = true;
          }
        } finally {
          if (!isCancelled()) {
            previewOlderLoading = false;
            if (!didReset) paint(true, keepBottom);
          }
        }
      };

      try {
        const window = await fetchHistoryMessages(token(), entry);
        if (isCancelled()) return;
        body.replaceChildren();
        if (window.source === "transcript") {
          previewMessages = mergeWindow([], window);
          previewOlderCursor = window.older_cursor ?? null;
          previewHistorySupported = window.older_cursor !== undefined;
          paint();
          if (!hasUserPrompt(previewMessages) && previewOlderCursor) {
            void loadOlderPreview("auto");
          }
        } else {
          body.textContent = t("history.noMessages");
        }
      } catch (error) {
        if (!isCancelled()) body.textContent = failureText(error);
      }
    }
    back.onclick = () => {
      ++previewRevision;
      previewImageCache.clear();
      preview.hidden = true;
      preview.replaceChildren();
      browser.hidden = false;
      back.hidden = true;
      returnFocus?.focus({ preventScroll: true });
      schedulePoll();
    };

    function row(entry: HistoryEntry): HTMLElement {
      const item = el("article", "history-row");
      const label = el("h3", "history-row-title");
      label.append(createAgentBrandIcon(entry.agent_id), el("span", "", historyTitle(entry)));
      const description = el("div", "history-description", entry.description || t("history.noMessages"));
      description.title = description.textContent!;
      const cwd = el("div", "history-meta history-cwd", entry.cwd ?? t("history.unknownDirectory"));
      const identity = el("div", "history-session-id", entry.agent_session_id);
      const actions = el("div", "history-actions");
      const view = el("button", "", t("history.preview"));
      view.onclick = () => void showPreview(entry, view);
      actions.append(view, resumeButton(entry, status));
      if (entry.terminal_session === null && entry.unavailable_reason) {
        actions.append(el("span", "history-meta", historyError(entry.unavailable_reason)));
      }
      item.append(label, description, metadata(entry), cwd, identity, actions);
      return item;
    }

    async function load(append = false, force = false) {
      clearTimeout(pollTimer);
      const requestId = ++revision;
      const offset = append ? next ?? 0 : 0;
      status.textContent = t("history.loading");
      more.disabled = true;
      try {
        const page = await fetchHistory(token(), search.value, filter.value, offset, force, workspace.value);
        if (!dialog.open || requestId !== revision) return;
        if (!append) { seen.clear(); list.replaceChildren(); scroll.scrollTop = 0; }
        const selectedAgent = filter.value;
        filter.replaceChildren(new Option(t("history.allAgents"), ""), ...page.agents.map(a => new Option(a.name, a.id)));
        filter.value = selectedAgent;
        const selectedWorkspace = workspace.value;
        const paths = page.workspaces ?? [];
        workspace.replaceChildren(new Option(t("history.allWorkspaces"), ""), ...paths.map(p => new Option(p, p)));
        if (selectedWorkspace && !paths.includes(selectedWorkspace)) workspace.add(new Option(selectedWorkspace, selectedWorkspace));
        workspace.value = selectedWorkspace;
        workspace.title = selectedWorkspace || t("history.allWorkspaces");
        for (const entry of page.sessions) {
          const identity = `${entry.agent_id}:${entry.agent_session_id}`;
          if (!seen.has(identity)) { seen.add(identity); list.appendChild(row(entry)); }
        }
        next = page.next_offset;
        more.hidden = next === null;
        indexing = page.indexing === true;
        status.textContent = indexing ? t("history.indexing") : t(page.total ? "history.count" : "history.empty", { count: page.total });
        if (page.truncated) status.textContent += ` · ${t("history.truncated")}`;
        if (page.skipped) status.textContent += ` · ${t("history.skipped", { count: page.skipped })}`;
        footer.textContent = t("history.limit", { count: page.max_sessions ?? 1000 });
        footer.hidden = !page.max_sessions || indexing || next !== null;
        schedulePoll();
      } catch (error) { if (dialog.open && requestId === revision) status.textContent = failureText(error); }
      finally { if (requestId === revision) more.disabled = false; }
    }
    const reload = () => { clearTimeout(timer); clearTimeout(pollTimer); void load(); };
    toolbar.onsubmit = (event) => { event.preventDefault(); reload(); };
    search.oninput = () => { ++revision; clearTimeout(timer); clearTimeout(pollTimer); timer = setTimeout(() => void load(), 250); };
    filter.onchange = reload;
    workspace.onchange = reload;
    refresh.onclick = () => { clearTimeout(timer); clearTimeout(pollTimer); void load(false, true); };
    more.onclick = () => void load(true);
    dialog.addEventListener("close", () => { clearTimeout(timer); clearTimeout(pollTimer); ++revision; ++previewRevision; previewImageCache.clear(); dialog.remove(); trigger.focus(); });
    void load();
  });
}
