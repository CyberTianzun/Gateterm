import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
// 版本被钉死(package.json 里没有 ^):addon 靠 `terminal._core` 上的私有字段干活,
// 跟 @xterm/xterm 是**同版本发布**的强耦合关系,但它没声明 peerDependencies,
// 装错了 npm 不会拦。0.18.0 配 xterm 5.5.0(同日发布);0.19.0 起对应 xterm 6。
// 错配的症状是 dispose 时抛 `Cannot read properties of undefined`。
// 升级 xterm 时这两个必须一起动。
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import { GateClient } from "./client";
import { createRefitScheduler, sanitizeDimensions } from "./terminal-size";
import { writeClipboard } from "./clipboard";
import { readInitialTitleFromUrl, readToken } from "./auth";
import { mountCloudStatus } from "./cloud";
import { mountUpdateStatus } from "./update";
import {
  DEFAULT_SIDEBAR_WIDTH,
  type GateConfig,
  loadConfig,
  MAX_SIDEBAR_WIDTH,
  MIN_SIDEBAR_WIDTH,
  saveConfig,
  type SidebarPosition,
  toTerminalOptions,
} from "./config";
import { ensureFontLoaded } from "./fonts";
import { resolveTheme } from "./theme-catalog";
import { swallowTerminalQueries, termColors } from "./queries";
import { applyUiColors } from "./appearance";
import { mountSettings } from "./settings";
import { installMouseEventPolicy, type MouseEventPolicy } from "./mouse";
import { type Launcher, fetchLaunchers } from "./launchers";
import { type MsgKey, localeTag, navigatorLanguages, resolveLocale, setLocale, subscribe, t } from "./i18n";
import { iconSvg, type UiIconName } from "./icons";
import { extractTitlePrefix } from "./mcp";
import { mountNewSessionMenu } from "./new-session";
import { mountPopoverMenu } from "./popover-menu";
import {
  browserShortcut,
  KeyboardAdapter,
  pasteRequiresConfirmation,
  sanitizePasteText,
  type ServerOs,
} from "./keys";
import {
  type ChatWindow,
  type Message as ChatMessage,
  fallbackText,
  fetchMessages,
  fetchMessagesWithRecovery,
  hasUserPrompt,
  loadOlderUntilUserPrompt,
  mergeWindow,
} from "./chat";
import { buildChatHistoryHeader, renderMessages } from "./chat-view";
import { createFileViewer } from "./file-viewer";
import { createOpenPathModal } from "./open-path-modal";
import {
  LocalImageCache,
  classifyTerminalHyperlink,
  parseFileLinkTarget,
  type FileLinkTarget,
} from "./files";
import { mountHistory } from "./history-view";
import {
  type AgentMap,
  type AgentSession,
  type PendingDetail,
  agentVisualTone,
  answerPending,
  type ChoiceQuestion,
  buildChoiceAnswer,
  describeToolInput,
  detailText,
  displayProgress,
  fetchPending,
  isUnreadDone,
  parseChoice,
  pillStateText,
  secondsLeft,
  applyEvent,
  fetchAgentSessions,
  chatAvailable,
  chatAgentFor,
  keyOf,
  forSession,
  replaceAll,
  sessionTooltip,
  stateText,
  waitingList,
  createAgentBrandIcon,
} from "./agents";

const $ = (id: string) => document.getElementById(id)!;
const client = new GateClient();
let termChannel = 0;

let sessions: any[] = [];
let attachedId: number | null = null;
let terminalSuspended = false;
/** hello-ok 报来的服务端系统,决定部分按键的编码(见 keys.ts)。 */
let serverOs: ServerOs = "";
let win32InputMode = false;
let keyboard: KeyboardAdapter | null = null;
let term: Terminal | null = null;
let finishTerminalWrite: (() => void) | null = null;
let fit: FitAddon | null = null;
let webgl: WebglAddon | null = null;
let mousePolicy: MouseEventPolicy | null = null;
/** key = `${agent_id} ${agent_session_id}`,见 agents.ts */
const agents: AgentMap = new Map();
let transcriptEnabled = false;
/** 挂起请求的详情,key = pending id。广播里没有命令原文,详情单独拉(见 agents.ts)。 */
const pendingDetails = new Map<string, PendingDetail>();
/** 倒计时的刷新句柄。重绘时先清掉,免得叠出多个。 */
let countdownTimer: ReturnType<typeof setInterval> | null = null;
/**
 * 在横幅上点了「忽略」的挂起请求 id。
 *
 * 只是本地不再提醒,**不回答服务端** —— 人多半已经在终端里直接答了,这时再替他
 * 回一个允许/拒绝反而会和终端里的操作打架。按 pending id 记而不是按会话记:同一个
 * 会话下一次再问,是新的 id,照样会弹出来。
 */
const dismissedPending = new Set<string>();
const BASE_TITLE = document.title;

/* ---------- 聊天视图 ---------- */

/** 当前会话用哪种方式看。**默认终端** —— C1 只读,把聊天设成默认会让人以为坏了。 */
let viewMode: "terminal" | "chat" = "terminal";
let chatMessages: ChatMessage[] = [];
let chatCursor: string | null = null;
let chatOlderCursor: string | null = null;
let chatOlderLoading = false;
let chatOlderFailed = false;
let chatHistorySupported = false;
let chatScope: string | null = null;
let chatEpoch = 0;
let chatTimeline = 0;
let chatBusy = false;
let chatAgain = false;
let chatUserOnly = false;
let chatJumpToId: string | null = null;
const chatImageCache = new LocalImageCache();

function resetChatPages() {
  chatEpoch++;
  chatTimeline++;
  chatMessages = [];
  chatCursor = null;
  chatOlderCursor = null;
  chatOlderLoading = false;
  chatOlderFailed = false;
  chatHistorySupported = false;
  chatScope = null;
  chatBusy = false;
  chatAgain = false;
  chatUserOnly = false;
  chatJumpToId = null;
  chatImageCache.clear();
}

function leaveChatView() {
  if (viewMode !== "chat") return;
  viewMode = "terminal";
  chatTimeline++;
  chatOlderLoading = false;
  chatUserOnly = false;
  chatJumpToId = null;
}
/** 读不到对话记录时的原因(已经翻成人话)。有值就说明这次该显示回落。 */
let chatFallback: string | null = null;

let config: GateConfig = loadConfig(resolveTheme);
let lastVisiblePosition: Exclude<SidebarPosition, "hidden"> =
  config.ui.sidebarPosition === "hidden" ? "left" : config.ui.sidebarPosition;
const narrowSidebar = window.matchMedia("(max-width: 768px)");
// 语言先于任何一次渲染定下来:下面 mountSettings / mountNewSessionMenu 在模块
// 求值时就会铺一批静态文案,那时 t() 必须已经指向对的词条表。
applyLocale();
// 在 readToken 剥离 URL hash 里的 title 参数前先提取一次,作为服务端未改写 HTML 时的回退
const initialUrlTitle = readInitialTitleFromUrl();
// Resolve once per page. WebSocket, background refreshes and user actions all
// share this value, including when the user cancels or browser storage is blocked.
const authToken = readToken(t("app.tokenPrompt"));
const machineName = extractTitlePrefix(BASE_TITLE) || initialUrlTitle;

function syncLogoName(): void {
  const logoEl = $("logo");
  const label = machineName || "gateterm";
  logoEl.textContent = label;
  if (machineName) logoEl.title = machineName;
  else logoEl.removeAttribute("title");
}
let serverConnected = false;
const fileViewer = createFileViewer({
  getToken: token,
  onCopyPath: writeClipboard,
  onClose: () => {
    if (viewMode === "terminal" && attachedId !== null && !terminalSuspended) {
      term?.focus();
    }
  },
});
const openPathModal = createOpenPathModal({
  getToken: token,
  getServerOs: () => serverOs,
  getBaseCwd: activeCwd,
  onResolved: (req) => fileViewer.open(req),
  onClose: () => {
    if (viewMode === "terminal" && attachedId !== null && !terminalSuspended && !fileViewer.isOpen) {
      term?.focus();
    }
  },
});

function isOpenPathShortcut(ev: {
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  key: string;
}): boolean {
  return (ev.ctrlKey || ev.metaKey) && ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === "o";
}

function syncOpenPathButton(): void {
  const btn = $("open-file-path") as HTMLButtonElement;
  const label = `${t("openPath.title")} (Ctrl+Shift+O)`;
  btn.title = label;
  btn.setAttribute("aria-label", label);
  btn.disabled = !serverConnected;
}

function openManualPathModal(): void {
  if (!serverConnected) return;
  let prefill: string | undefined;
  if (viewMode === "terminal" && attachedId !== null && term) {
    const sel = term.getSelection();
    if (sel.length >= 1 && sel.length <= 2048) {
      prefill = sel;
    }
  }
  openPathModal.open(prefill);
}

const historyImageCache = new LocalImageCache();
mountHistory(
  $("open-history"),
  token,
  (session) => {
    if (!sessions.some((s) => s.id === session.id)) sessions.push(session);
    openTerminal(session.id);
    client.send({ type: "list-sessions" });
  },
  {
    onOpenFile: (req) => fileViewer.open(req),
    imageCache: historyImageCache,
  },
);

function activeCwd(): string | null {
  const agent = attachedAgent();
  if (agent?.cwd) return agent.cwd;
  if (attachedId !== null) {
    const activeSession = sessions.find((s) => s.id === attachedId);
    if (typeof activeSession?.cwd === "string" && activeSession.cwd) return activeSession.cwd;
  }
  return null;
}

function token(): string {
  return authToken;
}

function wsUrl(): string {
  const proto = location.protocol === "https:" ? "wss" : "ws";
  return `${proto}://${location.host}/ws`;
}

function fmtTime(unixSecs: number): string {
  // 跟界面语言走,而不是跟浏览器区域走:界面切成 English 之后还蹦出中文日期很怪
  return new Date(unixSecs * 1000).toLocaleString(localeTag());
}

function shortCwd(cwd: string | null | undefined): string {
  if (!cwd) return "";
  const trimmed = cwd.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const parts = trimmed.split(/[\\/]+/).filter(Boolean);
  if (parts.length === 0) return trimmed;
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}

/* ---------- 多语言 ---------- */

/**
 * 把配置里的语言偏好落到 i18n 上。"auto" 时按浏览器语言挑,所以每次配置变更
 * 都要重算——用户可能刚把「跟随浏览器」改成了固定语言。
 */
function applyLocale() {
  setLocale(resolveLocale(config.ui.locale, navigatorLanguages()));
}

/** index.html 里带 data-i18n / data-i18n-title 的静态文案。 */
function applyStaticText() {
  document.documentElement.lang = localeTag();
  for (const node of Array.from(document.querySelectorAll<HTMLElement>("[data-i18n]"))) {
    node.textContent = t(node.dataset.i18n as MsgKey);
  }
  for (const node of Array.from(document.querySelectorAll<HTMLElement>("[data-i18n-title]"))) {
    const label = t(node.dataset.i18nTitle as MsgKey);
    node.title = label;
    if (
      (node.tagName === "BUTTON" && node.textContent?.trim() === "") ||
      node.getAttribute("role") === "separator"
    ) {
      node.setAttribute("aria-label", label);
    }
  }
}

/** 连接状态。存的是词条 key 而不是算好的字符串,这样切语言能原地重绘。 */
let connKey: MsgKey = "conn.connected";
const cloudStatus = mountCloudStatus($("cloud-state"), () => authToken);
const updateStatus = mountUpdateStatus($("update-status"), token);
function setConn(key: MsgKey) {
  connKey = key;
  $("conn-state").textContent = t(key);
}

/** 重连横幅。同上,存的是「怎么算出文案」——fatal 那条还带着服务端的原文参数。 */
let banner: (() => string) | null = null;
function setBanner(render: (() => string) | null) {
  banner = render;
  const el = $("reconnect-banner");
  el.hidden = render === null;
  if (render) el.textContent = render();
}

// 切语言:静态文案、侧边栏(会话时间也跟着换格式)、状态与横幅一起重绘。
// 设置面板和新建会话菜单各自订阅了自己的那部分。
subscribe(() => {
  applyStaticText();
  syncOpenPathButton();
  syncSidebarPosition();
  renderSidebar();
  setConn(connKey);
  setBanner(banner);
  if (viewMode === "chat") renderChat();
});

/* ---------- 外观配置 ---------- */

/** 主题/字体改动的唯一落点:界面变量、主终端、渲染器,一次全刷。 */
function syncFont(stack: string) {
  void ensureFontLoaded(stack).then((changed) => {
    if (changed && term) {
      term.clearTextureAtlas();
      term.options.fontFamily = config.font.family;
      scheduleRefit();
    }
  });
}

function applyConfig(next: GateConfig) {

  config = next;
  saveConfig(config);
  // 语言真变了才会通知订阅者(setLocale 对同值是空操作),所以不必自己比一遍
  applyLocale();
  applyUiColors(config);
syncFont(config.font.family);
  syncSidebarPosition();
  if (term) {
    term.options = toTerminalOptions(config);
    mousePolicy?.setBlocked(config.terminal.blockMouseEvents);
    applyRenderer(term);
    if (!terminalSuspended) client.setColors(termChannel, termColors(term.options.theme));
    // 字号/行高/字距一变,cell 尺寸就变了,能放下的 cols×rows 也跟着变。xterm
    // 要一帧才把新的 cell 尺寸量出来,这里等一帧再上报,否则量到的还是旧值。
    scheduleRefit();
  }
}

/** WebGL 渲染器。装载失败(没有 WebGL2 / 上下文丢失)静默回落到 DOM 渲染器 ——
 *  渲染器只影响性能,不该因为它连终端都开不出来。 */
function applyRenderer(terminal: Terminal) {
  if (!config.ui.webgl) {
    disposeWebgl();
    return;
  }
  if (webgl) return;
  try {
    const addon = new WebglAddon();
    addon.onContextLoss(() => {
      console.warn("gateterm: WebGL 上下文丢失,回落到 DOM 渲染器");
      if (webgl === addon) disposeWebgl();
      else addon.dispose();
      if (term === terminal) {
        terminal.refresh(0, terminal.rows - 1);
        scheduleRefit();
      }
    });
    terminal.loadAddon(addon);
    webgl = addon;
  } catch (err) {
    console.warn("gateterm: WebGL 渲染器不可用,使用 DOM 渲染器", err);
    webgl = null;
  }
}

const settings = mountSettings({
  get: () => config,
  set: (next) => applyConfig(next),
  token,
  serverOs: () => serverOs,
});

/* ---------- sidebar:选择/改名/结束都在这里 ---------- */
function renderSidebar() {
  const nav = $("session-nav");
  nav.innerHTML = "";
  if (sessions.length === 0) {
    nav.innerHTML = `<div class="empty">${t("session.empty")}</div>`;
    return;
  }
  for (const s of sessions) {
    const row = document.createElement("div");
    const showChat = s.id === attachedId && chatAvailable(agents, s.id, transcriptEnabled);
    row.className = "srow" + (s.id === attachedId ? " active" : "") + (showChat ? " has-chat" : "");
    row.innerHTML = `
      <div class="sname"></div>
      <div class="smeta"></div>
      <div class="sstatus" hidden></div>
      <div class="sacts">
        ${showChat ? '<button type="button" data-act="view-toggle" aria-controls="chat-view"></button>' : ""}
        <button type="button" data-act="rename" title="${t("session.rename")}" aria-label="${t("session.rename")}">${iconSvg("pencil")}</button>
        <button type="button" data-act="kill" title="${t("session.kill")}" aria-label="${t("session.kill")}">${iconSvg("close")}</button>
      </div>`;
    const snameEl = row.querySelector(".sname")!;
    const titleSpan = document.createElement("span");
    titleSpan.className = "sname-title";
    titleSpan.textContent = s.name;
    titleSpan.title = sessionTooltip(s.name, agents, s.id);
    snameEl.appendChild(titleSpan);
    const agent = forSession(agents, s.id);
    const sstatusEl = row.querySelector<HTMLElement>(".sstatus")!;
    if (agent) {
      snameEl.prepend(agentBrandIcon(agent));
      sstatusEl.hidden = false;
      appendAgentStatus(sstatusEl, row, agent);
    }
    const smeta = row.querySelector<HTMLElement>(".smeta")!;
    const cwdShort = shortCwd(s.cwd);
    smeta.textContent = cwdShort || fmtTime(s.created_at);
    if (s.cwd) smeta.title = s.cwd;
    row.addEventListener("click", (ev) => {
      const act = (ev.target as Element).closest<HTMLButtonElement>("button[data-act]")?.dataset.act;
      if (act === "view-toggle") {
        ev.stopPropagation();
        toggleView();
        return;
      }
      if (act === "kill") {
        ev.stopPropagation();
        client.send({ type: "kill-session", id: s.id });
        if (attachedId === s.id) closeTerminal();
        sessions = sessions.filter((x) => x.id !== s.id);
        renderSidebar();
        return;
      }
      if (act === "rename") {
        ev.stopPropagation();
        const name = prompt(t("session.renamePrompt"), s.name);
        if (name) client.send({ type: "rename-session", id: s.id, name });
        return;
      }
      openTerminal(s.id);
    });
    nav.appendChild(row);
  }
  syncViewToggle();
  if (config.ui.sidebarPosition === "top" || config.ui.sidebarPosition === "bottom") {
    nav.querySelector<HTMLElement>(".srow.active")?.scrollIntoView?.({
      block: "nearest",
      inline: "nearest",
    });
  }
}

function isDrawerPosition(position: SidebarPosition): boolean {
  return (position === "left" || position === "right") && narrowSidebar.matches;
}

function clampSidebarWidth(raw: number): number {
  const maxAllowed = Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, window.innerWidth - 200));
  return Math.round(Math.min(maxAllowed, Math.max(MIN_SIDEBAR_WIDTH, raw)));
}

function syncSidebarWidth(): void {
  const position = config.ui.sidebarPosition;
  const sidebar = $("sidebar");
  const resizer = $("sidebar-resizer");
  const verticalDesktop = (position === "left" || position === "right") && !narrowSidebar.matches;
  resizer.hidden = !verticalDesktop;
  if (verticalDesktop) {
    const effective = clampSidebarWidth(config.ui.sidebarWidth);
    sidebar.style.width = `${effective}px`;
    resizer.setAttribute("aria-valuemin", String(MIN_SIDEBAR_WIDTH));
    resizer.setAttribute("aria-valuemax", String(MAX_SIDEBAR_WIDTH));
    resizer.setAttribute("aria-valuenow", String(effective));
  } else {
    sidebar.style.width = "";
  }
}

function sidebarButtonIcon(position: SidebarPosition): UiIconName {
  switch (position) {
    case "right":
      return "sidebar-pin-right";
    case "top":
      return "sidebar-pin-top";
    case "bottom":
      return "sidebar-pin-bottom";
    case "left":
    default:
      return "sidebar-pin-left";
  }
}

function setDrawer(open: boolean) {
  const position = config.ui.sidebarPosition;
  const drawer = isDrawerPosition(position);
  open = open && drawer;
  document.body.classList.toggle("sidebar-open", open);
  $("scrim").hidden = !open;
  $("sidebar").inert = position === "hidden" || (drawer && !open);
  $("menu").setAttribute("aria-expanded", String(open));
}

function syncSidebarPosition() {
  const position = config.ui.sidebarPosition;
  if (position !== "hidden") {
    lastVisiblePosition = position;
  }
  document.body.dataset.sidebarPosition = position;
  $("sidebar").hidden = position === "hidden";
  $("sidebar-show").hidden = position !== "hidden";
  const button = $("sidebar-position");
  const label = t("sidebar.positionMenu");
  button.title = label;
  button.setAttribute("aria-label", label);
  $("sidebar-show").title = t("sidebar.show");
  $("sidebar-show").setAttribute("aria-label", t("sidebar.show"));
  button.innerHTML = iconSvg(sidebarButtonIcon(position === "hidden" ? lastVisiblePosition : position));
  syncSidebarWidth();
  setDrawer(document.body.classList.contains("sidebar-open"));
  scheduleRefit();
}

function setSidebarPosition(position: SidebarPosition) {
  config = { ...config, ui: { ...config.ui, sidebarPosition: position } };
  saveConfig(config);
  syncSidebarPosition();
  // 窄屏恢复/换边到左右抽屉时立即展开对应抽屉,让用户看得见刚选的位置;top/bottom 直接常驻可见。
  setDrawer(isDrawerPosition(position));
  (position === "hidden" ? $("sidebar-show") : $("sidebar-position")).focus();
}

let errorTimer = 0;
function showError(message: string) {
  const el = $("error-banner");
  el.textContent = message;
  el.hidden = false;
  window.clearTimeout(errorTimer);
  errorTimer = window.setTimeout(() => {
    el.hidden = true;
  }, 8000);
}

/* ---------- 工作区:纯终端 ---------- */
function openTerminal(id: number) {
  setDrawer(false);
  if (attachedId === id) {
    if (terminalSuspended) resumeTerminal();
    leaveChatView();
    showView();
    term?.focus();
    return;
  }
  if (attachedId !== null) {
    if (!terminalSuspended) {
      releaseKeyboard();
      client.detach(termChannel);
    }
    terminalSuspended = false;
    disposeTerminal();
  }
  attachedId = id;
  terminalSuspended = false;
  // Never reuse a channel while frames from its previous session can be in flight.
  ++termChannel;
  // 换了会话,上一份对话记录与这一份无关
  resetChatPages();
  chatFallback = null;
  viewMode = "terminal";
  showView({ skipRefit: true });
  term = new Terminal({
    allowProposedApi: true,
    ...toTerminalOptions(config),
    linkHandler: {
      allowNonHttpProtocols: true,
      activate(_ev, uri) {
        const classified = classifyTerminalHyperlink(uri);
        if (!classified) return;
        if (classified.kind === "local-file") {
          const target = parseFileLinkTarget(classified.url);
          fileViewer.open({
            rawPath: target.rawPath,
            lineStart: target.lineStart,
            lineEnd: target.lineEnd,
            baseCwd: activeCwd(),
          });
        } else {
          window.open(classified.url, "_blank", "noopener,noreferrer");
        }
      },
    },
  });
  fit = new FitAddon();
  term.loadAddon(fit);
  term.open($("terminal"));
  mousePolicy = installMouseEventPolicy(term, config.terminal.blockMouseEvents);
  // WebGL addon 必须在 open() 之后装:它要拿 DOM 里的 canvas 上下文。
  applyRenderer(term);
  // onData 只该带用户输入;终端查询由服务端应答,见 queries.ts
  swallowTerminalQueries(term);
  const terminal = term;
  term.onData((d) => {
    if (term === terminal && !terminalSuspended) {
      client.sendInput(termChannel, new TextEncoder().encode(d));
    }
  });
  const adapter = keyboard = new KeyboardAdapter(
    /Mac/.test(navigator.platform) && !terminal.options.macOptionIsMeta,
  );
  // xterm.js 不支持 XTMODKEYS,自己跟踪(见 keys.ts)。返回 false 让 xterm 继续它的默认处理。
  terminal.parser.registerCsiHandler({ prefix: ">", final: "m" }, (params) => {
    if (params[0] === 4) {
      const level = params.length > 1 ? params[1] : 0;
      if (level === 0 || level === 1 || level === 2) adapter.setModifyOtherKeys(level);
    }
    return false;
  });
  terminal.parser.registerCsiHandler({ prefix: ">", final: "u" }, (params) => {
    const flags = typeof params[0] === "number" ? params[0] : 0;
    adapter.pushKittyFlags(flags);
    return false;
  });
  terminal.parser.registerCsiHandler({ prefix: "<", final: "u" }, (params) => {
    const count = typeof params[0] === "number" && params[0] > 0 ? params[0] : 1;
    adapter.popKittyFlags(count);
    return false;
  });
  terminal.parser.registerCsiHandler({ prefix: "=", final: "u" }, (params) => {
    const flags = typeof params[0] === "number" ? params[0] : 0;
    const mode = params.length > 1 && typeof params[1] === "number" && params[1] > 0 ? params[1] : 1;
    adapter.setKittyFlags(flags, mode);
    return false;
  });
  terminal.parser.registerCsiHandler({ prefix: "?", final: "h" }, (params) => {
    if (params.some((p) => p === 47 || p === 1047 || p === 1049)) adapter.setAltScreen(true);
    return false;
  });
  terminal.parser.registerCsiHandler({ prefix: "?", final: "l" }, (params) => {
    if (params.some((p) => p === 47 || p === 1047 || p === 1049)) adapter.setAltScreen(false);
    return false;
  });
  terminal.parser.registerEscHandler({ final: "c" }, () => {
    adapter.setModifyOtherKeys(0);
    adapter.resetKittyFlags();
    return false;
  });
  terminal.textarea!.addEventListener("compositionstart", () => adapter.setComposing(true));
  terminal.textarea!.addEventListener("compositionend", () => {
    // xterm 在下一轮事件循环才提交合成文字;在它之前不要截获结束合成的 Enter。
    window.setTimeout(() => adapter.setComposing(false), 0);
  });
  terminal.textarea!.addEventListener("blur", () => {
    if (term === terminal) releaseKeyboard();
  });
  terminal.attachCustomKeyEventHandler((ev) => {
    if (isOpenPathShortcut(ev)) return false;
    const selected = terminal.hasSelection();
    const seq = adapter.encode(ev, serverOs, selected, win32InputMode);
    if (seq === null) {
      // 复制/粘贴/浏览器命令要保留默认动作,也不能再让 xterm 发 Ctrl+V 等字节。
      return serverOs !== "windows" || !browserShortcut(ev, selected);
    }
    if (seq && term === terminal && !terminalSuspended) {
      client.sendInput(termChannel, new TextEncoder().encode(seq));
    }
    if (ev.type === "keydown" && !["Shift", "Control", "Alt", "CapsLock", "NumLock", "ScrollLock"].includes(ev.key)) {
      if (terminal.options.scrollOnUserInput) terminal.scrollToBottom();
      if (ev.key === "Enter" || (ev.ctrlKey && ev.key.toLowerCase() === "c")) terminal.textarea!.value = "";
    }
    ev.preventDefault();
    ev.stopPropagation();
    return false;
  });
  const want = proposeSize();
  client.attach(
    id,
    termChannel,
    want?.cols ?? term.cols,
    want?.rows ?? term.rows,
    termColors(term.options.theme),
  );
  term.focus();
  renderSidebar();
  syncViewToggle();
  scheduleRefit();
}

/**
 * 释放 WebGL addon。它的 dispose 会顺手把 DOM 渲染器装回去(addon 内部注册的
 * 恢复动作),所以关掉 WebGL 不需要我们自己重建渲染器。
 *
 * 包 try/catch 不是防御性洁癖:这条路径要动 WebGL 上下文和 xterm 的私有内部
 * (见文件顶部关于版本耦合的注释),失败是现实存在的。而它一旦抛出来,调用方的
 * `term.dispose()` 就再也执行不到,终端被吊在半空、attachedId 记账错位,会话
 * 切换会整个坏掉 —— 渲染器的清理失败不值得赔上这些。
 */
function disposeWebgl() {
  const addon = webgl;
  webgl = null; // 先清引用:即使 dispose 抛了,也不会留下一个已死的 addon
  try {
    addon?.dispose();
  } catch (err) {
    console.warn("gateterm: WebGL addon 释放失败,已忽略", err);
  }
}

function releaseKeyboard() {
  const seq = keyboard?.releaseAll();
  if (seq) client.sendInput(termChannel, new TextEncoder().encode(seq));
}

/** addon 必须先于 Terminal 释放:0.18.0 的恢复路径会去碰 `_core._renderService`,
 *  Terminal 先没了就是对着一个拆掉的 render service 操作。 */
function disposeTerminal() {
  refitScheduler.cancel();
  // Disposed xterm instances may never call their queued write callbacks.
  // Release receive dispatch so the replacement terminal can begin attaching.
  finishTerminalWrite?.();
  keyboard?.reset();
  keyboard = null;
  mousePolicy?.dispose();
  mousePolicy = null;
  disposeWebgl();
  term?.dispose();
  term = null;
  fit = null;
}

function closeTerminal() {
  if (attachedId !== null && !terminalSuspended) {
    releaseKeyboard();
    client.detach(termChannel);
  }
  terminalSuspended = false;
  attachedId = null;
  disposeTerminal();
  viewMode = "terminal";
  resetChatPages();
  chatFallback = null;
  renderSessionList();
  showView();
  client.send({ type: "list-sessions" });
}

/**
 * 页面切入后台时挂起终端通道,切回前台时以全新 channel 重新 attach。
 *
 * 浏览器在后台会把 xterm.js 内部驱动解析器的 `setTimeout` 节流到 1s 甚至 60s 一次:
 * 如果后台期间继续保持 attach,成千上万帧流式输出会堆积在客户端队列中,切回前台后
 * 被逐帧渲染出来,表现为用户肉眼看到漫长的「历史变化快进回放」。
 * 后台 detach + 前台重新 attach(last_seq=null)直接由服务端下发单次当前屏幕快照(resync),
 * 一步到位更新到最新画面(与 Android / iOS 的 suspendViewports / resumeViewports 一致)。
 */
function suspendTerminal() {
  if (terminalSuspended || attachedId === null) return;
  terminalSuspended = true;
  releaseKeyboard();
  finishTerminalWrite?.();
  client.detach(termChannel);
}

function resumeTerminal() {
  client.kick();
  if (!terminalSuspended) return;
  terminalSuspended = false;
  if (attachedId === null || !term) return;
  ++termChannel;
  const want = proposeSize();
  client.attach(
    attachedId,
    termChannel,
    want?.cols ?? term.cols,
    want?.rows ?? term.rows,
    termColors(term.options.theme),
  );
  scheduleRefit();
}

/** 量一下当前视口放得下多大。只作为"诉求"上报——多端 attach 同一个会话时 pty
 *  只有一个尺寸,权威值由服务端归并后经 resized 下发,所以这里不能直接 fit()。 */
function proposeSize(): { cols: number; rows: number } | null {
  if (!term || !fit) return null;
  const el = $("terminal");
  if (el.clientWidth <= 0 || el.clientHeight <= 0) return null;
  return sanitizeDimensions(fit.proposeDimensions());
}

function refit() {
  if (terminalSuspended || attachedId === null || viewMode !== "terminal") return;
  const want = proposeSize();
  if (want) client.resize(termChannel, want.cols, want.rows);
}

const refitScheduler = createRefitScheduler({
  scheduleFrame: (cb) => requestAnimationFrame(cb),
  cancelFrame: (id) => cancelAnimationFrame(id),
  run: refit,
});

function scheduleRefit() {
  refitScheduler.schedule();
}

if (typeof ResizeObserver !== "undefined") {
  new ResizeObserver(scheduleRefit).observe($("terminal"));
}
window.addEventListener("resize", () => {
  syncSidebarWidth();
  scheduleRefit();
});
window.visualViewport?.addEventListener("resize", scheduleRefit);
void document.fonts?.ready?.then(() => {
  if (term) {
    term.clearTextureAtlas();
    scheduleRefit();
  }
});
window.addEventListener("online", () => client.kick());
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") {
    suspendTerminal();
  } else {
    resumeTerminal();
    if (viewMode === "chat") void refreshChat(true);
  }
});
$("terminal-wrap").addEventListener(
  "paste",
  (ev: ClipboardEvent) => {
    if (attachedId === null || !term || !ev.clipboardData) return;
    const text = ev.clipboardData.getData("text/plain");
    if (text) {
      ev.preventDefault();
      ev.stopPropagation();
      if (pasteRequiresConfirmation(text, term.modes.bracketedPasteMode)) {
        const msg = localeTag().startsWith("zh")
          ? "当前程序未开启括号粘贴模式（Bracketed Paste），粘贴包含换行符的文本可能会立即执行其中的命令。确定要继续粘贴吗？"
          : "The running program has not enabled Bracketed Paste mode. Pasting text with newlines may execute commands immediately. Paste anyway?";
        if (!window.confirm(msg)) return;
      }
      const clean = sanitizePasteText(text);
      if (clean) term.paste(clean);
      return;
    }
    const imgItem = Array.from(ev.clipboardData.items).find(
      (item) => item.kind === "file" && item.type.startsWith("image/"),
    );
    const file = imgItem?.getAsFile();
    if (!file) return;
    ev.preventDefault();
    ev.stopPropagation();
    void (async () => {
      try {
        const buf = await file.arrayBuffer();
        const resp = await fetch("/api/paste-image", {
          method: "POST",
          headers: { Authorization: `Bearer ${token()}` },
          body: buf,
        });
        if (!resp.ok) return;
        const data = (await resp.json()) as { path?: string };
        if (!data.path) return;
        const quoted = /[\s"'&()[\]$;]/.test(data.path)
          ? `"${data.path.replace(/"/g, '\\"')}" `
          : `${data.path} `;
        client.sendInput(termChannel, new TextEncoder().encode(quoted));
      } catch (err) {
        console.warn("gateterm: image paste upload failed", err);
      }
    })();
  },
  true,
);
$("menu").addEventListener("click", () => setDrawer(true));
mountPopoverMenu<SidebarPosition>($("sidebar-position"), {
  searchable: false,
  align: "start",
  maxWidth: 236,
  load: () => [
    {
      value: "left",
      label: t("sidebar.pos.left"),
      icon: "sidebar-pin-left",
      active: config.ui.sidebarPosition === "left",
    },
    {
      value: "right",
      label: t("sidebar.pos.right"),
      icon: "sidebar-pin-right",
      active: config.ui.sidebarPosition === "right",
    },
    {
      value: "top",
      label: t("sidebar.pos.top"),
      icon: "sidebar-pin-top",
      active: config.ui.sidebarPosition === "top",
    },
    {
      value: "bottom",
      label: t("sidebar.pos.bottom"),
      icon: "sidebar-pin-bottom",
      active: config.ui.sidebarPosition === "bottom",
    },
    {
      value: "hidden",
      label: t("sidebar.pos.hidden"),
      icon: "sidebar-hide",
      active: config.ui.sidebarPosition === "hidden",
    },
  ],
  pick: (pos) => setSidebarPosition(pos),
});
$("sidebar-show").addEventListener("click", () => setSidebarPosition(lastVisiblePosition));
narrowSidebar.addEventListener("change", () => {
  setDrawer(false);
  syncSidebarPosition();
});

{
  const resizer = $("sidebar-resizer");
  let activePointerId: number | null = null;

  const updateSidebarWidth = (nextWidth: number, persist: boolean) => {
    const clamped = clampSidebarWidth(nextWidth);
    config = { ...config, ui: { ...config.ui, sidebarWidth: clamped } };
    syncSidebarWidth();
    if (persist) saveConfig(config);
    scheduleRefit();
  };

  resizer.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0) return;
    const pos = config.ui.sidebarPosition;
    if ((pos !== "left" && pos !== "right") || narrowSidebar.matches) return;
    ev.preventDefault();
    activePointerId = ev.pointerId;
    resizer.setPointerCapture(ev.pointerId);
    resizer.classList.add("is-dragging");
    document.body.classList.add("is-resizing-sidebar");
  });

  resizer.addEventListener("pointermove", (ev) => {
    if (activePointerId !== ev.pointerId) return;
    const raw =
      config.ui.sidebarPosition === "right" ? window.innerWidth - ev.clientX : ev.clientX;
    updateSidebarWidth(raw, false);
  });

  const endDrag = (ev: PointerEvent) => {
    if (activePointerId !== ev.pointerId) return;
    activePointerId = null;
    resizer.classList.remove("is-dragging");
    document.body.classList.remove("is-resizing-sidebar");
    saveConfig(config);
    scheduleRefit();
  };
  resizer.addEventListener("pointerup", endDrag);
  resizer.addEventListener("pointercancel", endDrag);
  resizer.addEventListener("lostpointercapture", endDrag);

  resizer.addEventListener("dblclick", () => {
    updateSidebarWidth(DEFAULT_SIDEBAR_WIDTH, true);
  });

  resizer.addEventListener("keydown", (ev) => {
    const pos = config.ui.sidebarPosition;
    if ((pos !== "left" && pos !== "right") || narrowSidebar.matches) return;
    if (ev.key === "Home") {
      ev.preventDefault();
      updateSidebarWidth(DEFAULT_SIDEBAR_WIDTH, true);
    } else if (ev.key === "ArrowLeft" || ev.key === "ArrowRight") {
      ev.preventDefault();
      const dir = ev.key === "ArrowRight" ? 1 : -1;
      const delta = (pos === "right" ? -dir : dir) * 16;
      updateSidebarWidth(config.ui.sidebarWidth + delta, true);
    }
  });
}
// 回列表 = detach 并回到主视图。会话本身不受影响(协议 CH6:detach 从不结束会话),
// 再点进来是一次 resync —— 用一次重绘换「随时能纵览全局」,值。
//
// 顺手关掉抽屉:窄屏上侧边栏是盖在工作区上的浮层,不关掉的话点完这个按钮,
// 身后那张列表页恰好被挡住,看起来像什么都没发生。
function toggleView() {
  if (viewMode === "terminal" && !chatAvailable(agents, attachedId, transcriptEnabled)) return;
  if (viewMode === "chat") leaveChatView();
  else viewMode = "chat";
  setDrawer(false);
  showView();
  // 进聊天视图才去拉 —— 不看的时候不该白读别人的文件
  if (viewMode === "chat") void refreshChat(false);
  else term?.focus();
}
$("back-to-list").addEventListener("click", () => {
  setDrawer(false);
  closeTerminal();
});
$("scrim").addEventListener("click", () => setDrawer(false));
$("open-file-path").addEventListener("click", () => openManualPathModal());
$("open-settings").addEventListener("click", () => settings.open());
window.addEventListener("keydown", (ev) => {
  if (ev.isComposing || ev.keyCode === 229 || ev.repeat) return;
  if (!isOpenPathShortcut(ev)) return;
  if (!serverConnected) return;
  if (document.querySelector("dialog[open]")) return;
  ev.preventDefault();
  openManualPathModal();
});

/**
 * 新建会话:选一个启动项就建,关掉菜单就是取消。
 *
 * 名字直接用启动项的名字(「zsh」「Prod SSH」),不再问一遍 —— 建完在侧边栏点 ✎
 * 就能改,为了改名先挡一个弹窗不划算。
 */
mountNewSessionMenu($("new-session"), {
  load: () => fetchLaunchers(authToken),
  pick: (l: Launcher) =>
    client.send({
      type: "new-session",
      name: l.name,
      // 空 argv 是兜底项的约定:让服务端用它自己的默认 shell
      command: l.command.length > 0 ? l.command : null,
      cwd: l.cwd,
    }),
});

client.onOpen = () => {
  serverConnected = true;
  syncOpenPathButton();
  cloudStatus.setOnline(true);
  updateStatus.setOnline(true);
  agentRevision++;
  // 断线期间漏掉的 agent-event 靠这次全量拉取补齐,不做增量对账
  void refreshAgents();
  setBanner(null);
  setConn("conn.connected");
  client.send({ type: "list-sessions" });
  if (attachedId !== null && !terminalSuspended && viewMode === "terminal") {
    scheduleRefit();
  }
  if (viewMode === "chat") renderChat();
};
client.onReconnecting = () => {
  serverConnected = false;
  syncOpenPathButton();
  cloudStatus.setOnline(false);
  updateStatus.setOnline(false);
  agentRevision++;
  keyboard?.reset();
  transcriptEnabled = false;
  renderSidebar();
  showView();
  setBanner(() => t("conn.banner.reconnecting"));
  setConn("conn.reconnecting");
};
client.onFatal = (message) => {
  serverConnected = false;
  syncOpenPathButton();
  cloudStatus.setOnline(false);
  updateStatus.setOnline(false);
  agentRevision++;
  keyboard?.reset();
  transcriptEnabled = false;
  renderSidebar();
  showView();
  setBanner(() => t("conn.banner.fatal", { message }));
  setConn("conn.disconnected");
};
/** 聊天视图该看当前会话里的哪个 agent。挑「读得了记录的那个」,见 chatAgentFor。 */
function attachedAgent(): AgentSession | null {
  return attachedId === null ? null : chatAgentFor(agents, attachedId);
}

function syncViewToggle() {
  const btn = document.querySelector<HTMLButtonElement>("#session-nav .srow.active [data-act='view-toggle']");
  if (!btn) return;
  // renderSidebar 只为支持 transcript 且读取权限已开启的当前会话建立入口。
  const chatting = viewMode === "chat";
  const label = chatting ? t("chat.backToTerminal") : t("chat.open");
  btn.title = label;
  btn.setAttribute("aria-label", label);
  btn.setAttribute("aria-pressed", String(chatting));
  btn.innerHTML = iconSvg(chatting ? "terminal" : "chat");
}

/**
 * **工作区里显示什么,只由这一个函数说了算。**
 *
 * 原先 `openTerminal` / `closeTerminal` 各自直接戳 DOM,这里又从 `viewMode` 推一遍,
 * 于是有了两个真相来源 —— 它们漂移了:`openTerminal` 重置了 `viewMode`、显示了终端,
 * 却没隐藏聊天面板。结果是切到另一个会话后,上一个会话那块聊天面板还盖在终端上,
 * 终端打不进字,而按钮文案已经变回「聊天视图」,点它反而切进聊天,看起来无解。
 *
 * 所以现在:别处只改状态,改完调这里。
 */
function showView(opts?: { skipRefit?: boolean }) {
  if (viewMode === "chat" && !chatAvailable(agents, attachedId, transcriptEnabled)) {
    leaveChatView();
    term?.focus();
  }
  const chatting = viewMode === "chat" && attachedId !== null;
  $("session-list").hidden = attachedId !== null;
  $("chat-view").hidden = !chatting;
  $("terminal-wrap").hidden = chatting || attachedId === null;
  $("back-to-list").hidden = attachedId === null;
  syncViewToggle();
  // 从聊天切回终端时终端刚从 hidden 变回可见,尺寸要重新量一次并上报
  if (!opts?.skipRefit && !chatting && attachedId !== null) {
    refit();
    scheduleRefit();
  }
}

/**
 * 拉一次消息。`incremental` 为真时带上游标。
 *
 * 服务端说 `more` 就立刻再拉一次 —— 那表示这次是被字节上限截断的,不是没有了。
 */
async function refreshChat(incremental: boolean) {
  if (!chatAvailable(agents, attachedId, transcriptEnabled)) { showView(); return; }
  const initial = attachedAgent();
  if (!initial) {
    chatTimeline++;
    chatOlderLoading = false;
    chatFallback = t("chat.fallback.noAgent");
    renderChat();
    return;
  }
  let activeAgent = initial;
  const sessionId = attachedId;
  const scope = JSON.stringify([sessionId, keyOf(activeAgent)]);
  if (chatScope !== scope) { resetChatPages(); chatScope = scope; incremental = false; }
  if (chatBusy) { chatAgain = true; return; }
  let epoch = chatEpoch;
  chatBusy = true;
  let needsAutoOlder = false;
  try {
    do {
      chatAgain = false;
      const attemptAgent = activeAgent;
      const recovered = await fetchMessagesWithRecovery({
        initialAgent: attemptAgent,
        fetchWindow: (target) =>
          fetchMessages(
            token(),
            target.agent_id,
            target.agent_session_id,
            incremental && keyOf(target) === keyOf(attemptAgent) ? (chatCursor ?? undefined) : undefined,
          ),
        refreshAgents,
        currentAgent: () =>
          epoch === chatEpoch && attachedId === sessionId && chatAvailable(agents, attachedId, transcriptEnabled)
            ? attachedAgent()
            : null,
      });
      if (epoch !== chatEpoch || attachedId !== sessionId) return;
      if (!recovered.agent || !chatAvailable(agents, attachedId, transcriptEnabled)) {
        showView();
        return;
      }
      const currentAgent = attachedAgent();
      if (!currentAgent || keyOf(currentAgent) !== keyOf(recovered.agent)) return;
      if (keyOf(recovered.agent) !== keyOf(attemptAgent)) {
        resetChatPages();
        epoch = chatEpoch;
        chatScope = JSON.stringify([sessionId, keyOf(recovered.agent)]);
        chatBusy = true;
        activeAgent = recovered.agent;
        incremental = false;
      }
      const win = recovered.window;
      if (win.source !== "transcript") {
        chatTimeline++;
        chatOlderLoading = false;
        chatFallback = fallbackText(win.reason, activeAgent.agent_id); renderChat(); return;
      }
      chatFallback = null;
      if (win.reset || !incremental) {
        chatTimeline++;
        chatOlderCursor = win.older_cursor ?? null;
        chatHistorySupported = win.older_cursor !== undefined;
        chatOlderLoading = false;
        chatOlderFailed = false;
        needsAutoOlder = true;
      }
      chatMessages = mergeWindow(incremental ? chatMessages : [], win);
      const advanced = win.cursor !== chatCursor;
      chatCursor = win.cursor;
      renderChat();
      if (win.more && advanced) chatAgain = true;
      incremental = true;
    } while (chatAgain);
    if (needsAutoOlder && !hasUserPrompt(chatMessages) && chatOlderCursor && viewMode === "chat") {
      void loadOlderChat("auto");
    }
  } finally { if (epoch === chatEpoch) chatBusy = false; }
}

async function loadOlderChat(mode: "auto" | "manual" = "manual") {
  const agent = attachedAgent();
  const before = chatOlderCursor;
  if (!agent || !before || chatOlderLoading || viewMode !== "chat") return;
  const epoch = chatEpoch;
  const timeline = chatTimeline;
  const scope = chatScope;
  const keepBottom = mode === "auto";
  const isCancelled = () =>
    epoch !== chatEpoch || timeline !== chatTimeline || scope !== chatScope || viewMode !== "chat";
  chatOlderLoading = true;
  chatOlderFailed = false;
  renderChat(true, keepBottom);
  try {
    const result = await loadOlderUntilUserPrompt({
      initialCursor: before,
      isCancelled,
      fetchPage: (cursor) => fetchMessages(token(), agent.agent_id, agent.agent_session_id, undefined, cursor),
      getMessages: () => chatMessages,
      onPage: (win) => {
        chatMessages = mergeWindow(chatMessages, win, true);
        chatOlderCursor = win.older_cursor ?? null;
        chatHistorySupported = win.older_cursor !== undefined;
        renderChat(true, keepBottom);
      },
      onReset: (win) => {
        resetChatPages();
        chatScope = scope;
        chatMessages = mergeWindow([], win);
        chatCursor = win.cursor;
        chatOlderCursor = win.older_cursor ?? null;
        chatHistorySupported = win.older_cursor !== undefined;
        renderChat();
      },
    });
    if (result.stop === "failed" && !isCancelled()) {
      chatOlderFailed = true;
    }
  } finally {
    if (epoch === chatEpoch && timeline === chatTimeline) {
      chatOlderLoading = false;
      if (viewMode === "chat") renderChat(true, keepBottom);
    }
  }
}

function renderChat(prepend = false, keepBottomIfAtBottom = false) {
  const box = $("chat-view");
  if (chatFallback) {
    delete box.dataset.chatScope;
    delete box.dataset.chatUserOnly;
    const wrap = document.createElement("div");
    wrap.className = "chat-fallback";
    const why = document.createElement("div");
    why.textContent = chatFallback;
    const go = document.createElement("button");
    go.textContent = t("chat.openTerminalInstead");
    go.addEventListener("click", () => { leaveChatView(); showView(); });
    wrap.append(why, go);
    box.replaceChildren(wrap);
    return;
  }
  const header = buildChatHistoryHeader({
    supported: chatHistorySupported,
    olderCursor: chatOlderCursor,
    loading: chatOlderLoading,
    failed: chatOlderFailed,
    onLoadOlder: () => { void loadOlderChat("manual"); },
  });
  if (chatMessages.length === 0 && !chatOlderCursor) {
    delete box.dataset.chatScope;
    delete box.dataset.chatUserOnly;
    box.innerHTML = `<div class="empty">${t("chat.empty")}</div>`;
    return;
  }
  const jumpToId = chatJumpToId;
  chatJumpToId = null;
  renderMessages(box, chatMessages, JSON.stringify([chatScope, chatEpoch]), box, {
    prepend,
    keepBottomIfAtBottom,
    header,
    userOnly: chatUserOnly,
    jumpToId,
    onToggleUserOnly: () => {
      chatUserOnly = !chatUserOnly;
      chatJumpToId = null;
      renderChat();
    },
    onPickUserMessage: (id) => {
      chatUserOnly = false;
      chatJumpToId = id;
      renderChat();
    },
    onOpenFile: (target: FileLinkTarget) => {
      fileViewer.open({
        rawPath: target.rawPath,
        lineStart: target.lineStart,
        lineEnd: target.lineEnd,
        baseCwd: activeCwd(),
      });
    },
    loadLocalImage: (src: string) => {
      const parsed = parseFileLinkTarget(src);
      return chatImageCache.load(token(), {
        rawPath: parsed.rawPath,
        baseCwd: activeCwd(),
      });
    },
    onOpenPathModal: serverConnected ? () => openManualPathModal() : undefined,
  });
}

/** 状态图标徽章。列表页和侧边栏共用同一个,排在会话标题左边,悬停提示完整状态。 */
function agentBrandIcon(a: AgentSession): HTMLElement {
  return createAgentBrandIcon(a.agent_id);
}

function agentStatusTag(a: AgentSession): HTMLElement {
  const tag = document.createElement("span");
  tag.className = `atag a-${agentVisualTone(a)}`;
  if (isUnreadDone(a)) {
    const dot = document.createElement("span");
    dot.className = "atag-dot";
    dot.setAttribute("aria-hidden", "true");
    tag.appendChild(dot);
  }
  tag.append(document.createTextNode(pillStateText(a)));
  const full = stateText(a);
  tag.title = full;
  tag.setAttribute("aria-label", full);
  return tag;
}

function appendAgentStatus(container: HTMLElement, host: HTMLElement, a: AgentSession): void {
  const full = stateText(a);
  container.appendChild(agentStatusTag(a));
  const detail = detailText(a.detail);
  if (detail) {
    const detailEl = document.createElement("span");
    detailEl.className = "sdetail";
    detailEl.textContent = detail;
    detailEl.title = full;
    container.appendChild(detailEl);
  }
  const progress = displayProgress(a);
  if (progress !== null) {
    const prog = document.createElement("div");
    prog.className = "sprog";
    prog.setAttribute("aria-hidden", "true");
    const fill = document.createElement("div");
    fill.className = `sprog-fill a-${agentVisualTone(a)}`;
    fill.style.width = `${progress}%`;
    prog.appendChild(fill);
    host.appendChild(prog);
  }
}

/**
 * 会话列表页。
 *
 * 侧边栏那份是「随时能切」的窄条,这一份是「站在这里挑」的主视图 —— 卡片更大、
 * 状态更显眼、还带预览。没有会话时它就是空状态提示,不再单独留一个 empty 元素。
 */
function renderSessionList() {
  const box = $("session-list");
  box.innerHTML = "";
  if (attachedId !== null) return; // 正在看终端时不渲染,省得白算
  if (sessions.length === 0) {
    box.innerHTML = `<div class="empty">${t("app.empty")}</div>`;
    return;
  }
  const title = document.createElement("h2");
  title.className = "slist-title";
  title.textContent = t("session.listTitle");
  box.appendChild(title);

  const grid = document.createElement("div");
  grid.className = "slist-grid";
  for (const s of sessions) {
    const card = document.createElement("div");
    card.className = "scard";
    const head = document.createElement("div");
    head.className = "scard-head";
    const agent = forSession(agents, s.id);
    if (agent) head.appendChild(agentBrandIcon(agent));
    const name = document.createElement("span");
    name.className = "scard-name";
    name.textContent = s.name;
    name.title = sessionTooltip(s.name, agents, s.id);
    head.appendChild(name);
    const meta = document.createElement("div");
    meta.className = "scard-meta";
    const cwdShort = shortCwd(s.cwd);
    meta.textContent = cwdShort
      ? `${cwdShort} · ${fmtTime(s.created_at)}`
      : fmtTime(s.created_at);
    if (s.cwd) meta.title = s.cwd;
    const open = document.createElement("button");
    open.className = "scard-open";
    open.textContent = t("session.open");
    open.addEventListener("click", () => openTerminal(s.id));
    if (agent) {
      const statusRow = document.createElement("div");
      statusRow.className = "scard-status";
      card.append(head, meta, statusRow, open);
      appendAgentStatus(statusRow, card, agent);
    } else {
      card.append(head, meta, open);
    }
    // 整张卡都可点,按钮只是给「这里可以点」一个明确的落点
    card.addEventListener("click", (ev) => {
      if ((ev.target as HTMLElement).tagName !== "BUTTON") openTerminal(s.id);
    });
    grid.appendChild(card);
  }
  box.appendChild(grid);
}

/**
 * 标签页标题上的待办数。
 *
 * 这是最便宜的跨设备注意力机制:这功能的卖点就是「在手机上接管」,而手机浏览器
 * 十有八九把它压在后台 —— 页面里做得再显眼也看不见,标题栏能。
 */
function updateTitleBadge() {
  const n = visibleWaiting().length;
  document.title = n > 0 ? `(${n}) ${BASE_TITLE}` : BASE_TITLE;
}

/** 横幅要提醒的那些:等着的,减去本地忽略掉的。顺手清掉已经不再挂起的忽略记录。 */
function visibleWaiting() {
  const waiting = waitingList(agents);
  const live = new Set(waiting.map((a) => a.pending!));
  for (const id of dismissedPending) if (!live.has(id)) dismissedPending.delete(id);
  return waiting.filter((a) => !dismissedPending.has(a.pending!));
}

/** 「忽略」按钮:只在本地收起这一条,见 `dismissedPending`。 */
function skipButton(a: AgentSession): HTMLButtonElement {
  const b = document.createElement("button");
  b.className = "abanner-skip";
  b.textContent = t("agent.skip");
  b.title = t("agent.skipHint");
  b.addEventListener("click", () => {
    dismissedPending.add(a.pending!);
    renderAgentBanner();
  });
  return b;
}

/**
 * 「有 AI 在等你」横幅。
 *
 * 设计上只有一条铁律:**不让人盲签**。第一版只显示「会话名 · 等你回答」,等于让
 * 用户一键批准一条看不见的命令 —— 那比没有这个功能更危险,它会训练人闭眼点允许。
 * 所以命令原文必须在按钮**上方**、完整、不截断。
 *
 * 这里只放结构化的允许/拒绝。自由文本回答不在这儿 —— gateterm 托管着那个 pty,
 * 「去这个会话」一键过去在终端里打字就是了,再造一个输入框既多余又处理不了
 * agent 自己画的 TUI 交互。
 */
function renderAgentBanner() {
  const box = $("agent-banner");
  if (countdownTimer) {
    clearInterval(countdownTimer);
    countdownTimer = null;
  }
  updateTitleBadge();

  const waiting = visibleWaiting();
  if (waiting.length === 0) {
    box.hidden = true;
    box.innerHTML = "";
    return;
  }
  box.hidden = false;
  box.innerHTML = "";
  const title = document.createElement("div");
  title.className = "abanner-title";
  title.textContent = t("agent.waitingTitle");
  box.appendChild(title);

  const ticks: { el: HTMLElement; expiresAt: number }[] = [];

  for (const a of waiting) {
    const detail = pendingDetails.get(a.pending!);
    const row = document.createElement("div");
    row.className = "abanner-row";

    // 第一行:哪个会话、什么工具、还剩多久
    const head = document.createElement("div");
    head.className = "abanner-head";
    const host = sessions.find((x) => x.id === a.session);
    const who = document.createElement("span");
    who.className = "abanner-who";
    who.textContent = `${host ? host.name : `#${a.session}`} · ${
      detail?.tool_name ?? a.detail ?? t("agent.unknownTool")
    }`;
    head.appendChild(who);
    if (detail) {
      const left = document.createElement("span");
      left.className = "abanner-left";
      ticks.push({ el: left, expiresAt: detail.expires_at });
      head.appendChild(left);
    }
    row.appendChild(head);

    // 选择题走另一套:它要的不是「准不准」,而是「选哪个」
    const choice = detail ? parseChoice(detail.tool_name, detail.tool_input) : null;
    if (choice) {
      row.appendChild(renderChoice(choice, a, detail!));
      box.appendChild(row);
      continue;
    }

    // 第二行:提醒 + 命令原文。**这两行是这个横幅存在的理由**
    if (detail) {
      const hint = document.createElement("div");
      hint.className = "abanner-hint";
      hint.textContent = t("agent.reviewHint");
      const cmd = document.createElement("pre");
      cmd.className = "abanner-cmd";
      cmd.textContent = describeToolInput(detail.tool_input);
      row.append(hint, cmd);
    }

    // 第三行:拒绝理由 + 按钮
    const acts = document.createElement("div");
    acts.className = "abanner-acts";
    const reason = document.createElement("input");
    reason.className = "abanner-reason";
    reason.type = "text";
    reason.placeholder = t("agent.denyReason");
    const status = document.createElement("span");
    status.className = "abanner-status";

    const submit = async (decision: "allow" | "deny", btns: HTMLButtonElement[]) => {
      btns.forEach((b) => (b.disabled = true));
      const msg = reason.value.trim() || undefined;
      const outcome = await answerPending(token(), a.pending!, decision, msg);
      if (outcome !== "ok") {
        status.textContent =
          outcome === "gone" ? t("agent.gone")
          : outcome === "already" ? t("agent.already")
          : t("agent.failed");
      }
      pendingDetails.delete(a.pending!);
      // 不管结果如何都先摘掉本地这条;服务端会用 agent-event 把真相推回来
      a.pending = null;
      renderAgentBanner();
      renderSidebar();
    };

    // 拒绝排在前面、样式朴素;允许在后面、带强调色。
    // 一个可能执行 rm -rf 的动作不该和「算了」视觉等重,更不该是顺手就点到的那个。
    const deny = document.createElement("button");
    deny.textContent = t("agent.deny");
    const allow = document.createElement("button");
    allow.className = "abanner-allow";
    allow.textContent = t("agent.allow");
    deny.addEventListener("click", () => submit("deny", [deny, allow]));
    allow.addEventListener("click", () => submit("allow", [deny, allow]));

    const go = document.createElement("button");
    go.textContent = t("agent.openSession");
    go.addEventListener("click", () => {
      if (a.session != null) openTerminal(a.session);
    });

    acts.append(reason, deny, allow, go, skipButton(a), status);
    row.appendChild(acts);
    box.appendChild(row);
  }

  // 倒计时只改那一个 span,不整体重绘 —— 重绘会把用户正在写的拒绝理由清掉
  if (ticks.length > 0) {
    const paint = () => {
      const now = Math.floor(Date.now() / 1000);
      for (const { el, expiresAt } of ticks) {
        const left = secondsLeft(expiresAt, now);
        el.textContent = left > 0 ? t("agent.expiresIn", { n: left }) : t("agent.expired");
        el.classList.toggle("is-expired", left === 0);
      }
    };
    paint();
    countdownTimer = setInterval(paint, 1000);
  }
}

/**
 * 选择题的界面。
 *
 * 和授权那套的区别是它没有「准/不准」—— 只有「选哪个」。所以按钮是选项本身,
 * 全部问题都选完才允许提交(半份答案回传过去,agent 拿到的是一份残缺的入参)。
 *
 * 问题原文**不做 JS 截断**:回传的 `answers` 以问题原文为键,一旦拿截断后的文本
 * 当键,答案会对不上任何一个问题而被静默丢掉。要省略号让 CSS 去画。
 */
function renderChoice(
  questions: ChoiceQuestion[],
  a: AgentSession,
  detail: PendingDetail,
): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "achoice";
  // 横幅的大标题是通用的「有 AI 在等你回答」;这里要说清楚这一条**不是授权**,
  // 是在问你 —— 两者的按钮语义完全不同,混起来会让人以为点了就等于放行。
  const kind = document.createElement("div");
  kind.className = "achoice-kind";
  kind.textContent = t("agent.choiceTitle");
  wrap.appendChild(kind);
  const picked: Record<string, string> = {};

  const submit = document.createElement("button");
  submit.className = "abanner-allow";
  submit.textContent = t("agent.choiceSubmit");
  submit.disabled = true;
  const status = document.createElement("span");
  status.className = "abanner-status";
  status.textContent = t("agent.choicePending");

  const syncSubmit = () => {
    const done = questions.every((q) => picked[q.question]);
    submit.disabled = !done;
    status.textContent = done ? "" : t("agent.choicePending");
  };

  for (const q of questions) {
    const block = document.createElement("div");
    block.className = "achoice-q";
    const label = document.createElement("div");
    label.className = "achoice-question";
    label.textContent = q.header ? `${q.header} — ${q.question}` : q.question;
    label.title = q.question;
    block.appendChild(label);

    const opts = document.createElement("div");
    opts.className = "achoice-opts";
    for (const o of q.options) {
      const b = document.createElement("button");
      b.className = "achoice-opt";
      b.textContent = o.label;
      if (o.description) b.title = o.description;
      b.addEventListener("click", () => {
        picked[q.question] = o.label;
        opts.querySelectorAll(".achoice-opt").forEach((x) => x.classList.remove("is-picked"));
        b.classList.add("is-picked");
        syncSubmit();
      });
      opts.appendChild(b);
    }
    block.appendChild(opts);
    wrap.appendChild(block);
  }

  submit.addEventListener("click", async () => {
    submit.disabled = true;
    const outcome = await answerPending(
      token(),
      a.pending!,
      "allow",
      undefined,
      buildChoiceAnswer(detail.tool_input, picked),
    );
    if (outcome !== "ok") {
      status.textContent =
        outcome === "gone" ? t("agent.gone")
        : outcome === "already" ? t("agent.already")
        : t("agent.failed");
    }
    pendingDetails.delete(a.pending!);
    a.pending = null;
    renderAgentBanner();
    renderSidebar();
  });

  const acts = document.createElement("div");
  acts.className = "abanner-acts";
  const go = document.createElement("button");
  go.textContent = t("agent.openSession");
  go.addEventListener("click", () => {
    if (a.session != null) openTerminal(a.session);
  });
  acts.append(submit, go, skipButton(a), status);
  wrap.appendChild(acts);
  return wrap;
}

/**
 * 补齐挂起详情。广播只说「有事了」,命令原文得单独拉一次(协议 R4:控制通道不走
 * 大块数据)。拉完重绘一次。
 */
async function refreshPendingDetails() {
  const want = waitingList(agents).map((a) => a.pending!);
  if (want.length === 0) {
    pendingDetails.clear();
    return;
  }
  if (want.every((id) => pendingDetails.has(id))) return; // 已经齐了,别白跑
  for (const p of await fetchPending(token())) pendingDetails.set(p.id, p);
  renderAgentBanner();
}

let agentRefresh: Promise<void> | null = null;
let agentRefreshAgain = false;
let agentRevision = 0;

/** 初次连接、重连和新 agent 首次出现时补齐能力与读取权限;合并并发刷新。 */
async function refreshAgents() {
  if (agentRefresh) {
    agentRefreshAgain = true;
    return agentRefresh;
  }
  agentRefresh = (async () => {
    do {
      agentRefreshAgain = false;
      const revision = agentRevision;
      const snapshot = await fetchAgentSessions(token());
      // 拉取期间到达的 start/done 事件不能被较旧的 HTTP 快照覆盖。
      if (revision !== agentRevision) {
        agentRefreshAgain = true;
        continue;
      }
      transcriptEnabled = snapshot.transcript_enabled;
      replaceAll(agents, snapshot.sessions);
      renderSidebar();
      renderSessionList();
      renderAgentBanner();
      showView();
      void refreshPendingDetails();
    } while (agentRefreshAgain);
  })();
  try { await agentRefresh; }
  finally { agentRefresh = null; }
}

client.onChannelData = (channel, payload) => {
  if (channel === termChannel && term) {
    const terminal = term;
    return new Promise<void>(resolve => {
      const finish = () => {
        if (finishTerminalWrite === finish) finishTerminalWrite = null;
        resolve();
      };
      finishTerminalWrite = finish;
      terminal.write(payload, finish);
    });
  }
};
client.onControl = (msg) => {
  switch (msg.type) {
    case "hello-ok":
      keyboard?.reset();
      serverOs = typeof msg.os === "string" ? msg.os : "";
      win32InputMode = typeof msg.win32_input_mode === "boolean" ? msg.win32_input_mode : serverOs.toLowerCase() === "windows";
      break;
    case "sessions":
      sessions = msg.sessions;
      renderSidebar();
      renderSessionList();
      break;
    case "session-event":
      if (msg.event === "closed" && attachedId === msg.session?.id) {
        closeTerminal();
      }
      if (msg.event === "renamed" && msg.session?.id != null && forSession(agents, msg.session.id) !== null) {
        void refreshAgents();
      }
      client.send({ type: "list-sessions" });
      break;
    case "agent-event":
      agentRevision++;
      applyEvent(agents, msg as AgentSession);
      renderSidebar();
      renderSessionList();
      renderAgentBanner();
      showView();
      if (msg.state !== "done" && agents.get(keyOf(msg))?.supports_transcript === undefined) {
        void refreshAgents();
      }
      // 有事件才可能有新消息 —— 所以不做轮询
      if (viewMode === "chat" && (msg as AgentSession).session === attachedId) {
        void refreshChat(true);
      }
      void refreshPendingDetails();
      break;
    case "resized":
      // 服务端说了算:字节流是按这个尺寸换行的,自作主张按视口大小渲染会错位。
      // 视口比它大的部分留白(见 style.css 的居中),小则出现滚动条。
      if (msg.channel === termChannel) term?.resize(msg.cols, msg.rows);
      break;
    case "resync-begin":
      if (msg.channel !== termChannel) break;
      term?.reset();
      // term.reset() 不经过解析器;重绘会把 modifyOtherKeys 再发回来
      keyboard?.setModifyOtherKeys(0);
      keyboard?.resetKittyFlags();
      break;
    case "session-exited":
      if (msg.channel === termChannel) closeTerminal();
      break;
    case "clipboard":
      // 只发给最近输入的那一端;channel 对不上说明是已经关掉的旧终端,忽略
      if (msg.channel === termChannel && typeof msg.text === "string") void writeClipboard(msg.text);
      break;
    case "error":
      console.warn("gateterm error:", msg.message);
      showError(msg.message);
      // 重连打到一个已经不存在的会话上(channel 对应的 attach 失败):
      // 该终端已没有意义,退回空态,而不是停留在一个死连接上。
      if (msg.channel === termChannel && attachedId !== null) closeTerminal();
      break;
  }
};

// 界面配色和文案先于连接落地:否则首帧会闪一下 style.css 里那套写死的默认色,
// 以及 index.html 里那些还空着的 data-i18n 节点
applyUiColors(config);
syncFont(config.font.family);
applyStaticText();
syncLogoName();
syncOpenPathButton();
syncSidebarPosition();
setConn(connKey);
client.connect(wsUrl(), authToken);
