/**
 * 界面多语言。
 *
 * 三条约束(和 config.ts 同源):
 *
 * 1. **纯模块,不碰 DOM**。语言探测要读 navigator,那是副作用,单独放在
 *    `detectLocale()` 里由调用方在边界上调;`resolveLocale()` 本身是纯函数,
 *    能被 node:test 直接跑。config.ts 的 warning 也走这里,所以这个模块必须
 *    能在 node 里 import。
 * 2. **两份词条都编进 bundle**。总共百来条,几 KB,不值得为它多一次网络往返
 *    ——首屏就要用文案,异步加载只会换来一次闪烁。
 * 3. **zh-CN 是词条的真相来源**:`MsgKey` 由它推导,别的语言少一条键就是类型
 *    错误(`tsc --noEmit` 拦得住),不会静默漏翻。
 */

export type Locale = "zh-CN" | "en";
/** 用户的语言偏好。"auto" = 跟随浏览器。 */
export type LocalePref = "auto" | Locale;

export const LOCALES = ["en", "zh-CN"] as const;
/** 语言自己的名字:选择器里永远用母语显示,英文界面下也要让中文用户认得出。 */
export const LOCALE_NAMES: Record<Locale, string> = {
  en: "English",
  "zh-CN": "简体中文",
};
/** `<html lang>` 和 `toLocaleString()` 用的 BCP 47 标签。 */
export const LOCALE_TAGS: Record<Locale, string> = {
  en: "en",
  "zh-CN": "zh-CN",
};

const zh = {
  "update.available": "发现新版本 v{version}，前往 GitHub",
  /* ---------- 主界面 ---------- */
  "app.settings": "设置",
  "app.newSession": "新建会话",
  "app.sessionList": "会话列表",
  "app.kernel": "本地会话内核",
  "app.empty": "还没有会话。点右上角 + 新建一个,或者在左侧选一个。",
  "app.backToList": "回到会话列表",
  "sidebar.positionMenu": "侧边栏与标签栏位置",
  "sidebar.pos.left": "停靠在左侧",
  "sidebar.pos.right": "停靠在右侧",
  "sidebar.pos.top": "标签栏显示在上方",
  "sidebar.pos.bottom": "标签栏显示在下方",
  "sidebar.pos.hidden": "隐藏侧边栏",
  "sidebar.show": "显示侧边栏",
  "sidebar.resizeHint": "拖拽调整侧边栏宽度（双击重置）",
  "session.listTitle": "会话",
  "session.open": "打开",
  "app.tokenPrompt": "gateterm token:",

  /* ---------- 连接状态 ---------- */
  "conn.connected": "已连接",
  "conn.reconnecting": "重连中",
  "conn.disconnected": "已断开",
  "cloud.connected": "{email} 已连接到 Gateterm Cloud",
  "cloud.disconnected": "没有连接到 Gateterm Cloud",
  "cloud.loading": "正在读取 Cloud 状态…",
  "cloud.unavailable": "暂时无法获取 Gateterm Cloud 状态",
  "conn.banner.reconnecting": "正在重连…",
  "conn.banner.fatal": "连接失败:{message} — 刷新页面重新输入 token",

  /* ---------- 会话 ---------- */
  "session.rename": "改名",
  "session.kill": "结束会话",
  "session.renamePrompt": "新名字:",

  /* ---------- agent 集成 ---------- */
  "agent.state.idle": "空闲",
  "agent.state.unreadDone": "已完成",
  "agent.state.thinking": "思考中",
  "agent.state.working": "执行中",
  "agent.state.waiting": "等你回答",
  "agent.state.waitingTerminal": "在终端里等你",
  "agent.notice.permission": "在等授权",
  "agent.notice.idle": "闲着等你说话",
  "agent.notice.input": "需要你的输入",
  "agent.notice.choice": "在等你选择",
  "agent.denyReason": "拒绝的理由(可留空)",
  "agent.expiresIn": "还有 {n} 秒",
  "agent.expired": "已过期",
  "agent.unknownTool": "未说明的操作",
  "agent.reviewHint": "看清楚下面这条再决定 —— 允许之后它会立刻执行",
  "agent.choiceTitle": "它在问你",
  "agent.choiceSubmit": "提交回答",
  "agent.choicePending": "还有问题没选",

  /* ---------- 聊天视图 ---------- */
  "chat.open": "聊天视图",
  "history.title": "Agent 会话历史",
  "history.close": "关闭",
  "history.back": "返回列表",
  "history.untitled": "{agent} 会话（未命名）",
  "history.unknownModel": "未记录模型",
  "history.workspace": "筛选工作目录",
  "history.allWorkspaces": "全部工作目录",
  "history.search": "搜索标题、描述、模型、目录或 ID",
  "history.agent": "筛选 Agent",
  "history.allAgents": "全部 Agent",
  "history.refresh": "刷新",
  "history.more": "加载更多",
  "history.loading": "正在读取历史…",
  "history.indexing": "服务端正在后台建立索引…",
  "history.limit": "最多保留最近 {count} 个会话",
  "history.recentMessages": "最近的对话记录",
  "history.noMessages": "这段记录没有可显示的消息",
  "history.unknownDirectory": "未记录工作目录",
  "history.preview": "查看对话",
  "history.openTerminal": "进入终端",
  "history.resume": "恢复会话",
  "history.opening": "正在打开会话…",
  "history.count": "找到 {count} 个会话",
  "history.empty": "未找到匹配的历史会话",
  "history.truncated": "扫描达到上限，结果可能不完整",
  "history.skipped": "跳过 {count} 个无法读取的记录",
  "history.disabled": "服务端已关闭对话记录读取",
  "history.missingDirectory": "原工作目录不存在或未记录，无法恢复",
  "history.missingCli": "服务端 PATH 上未找到这个 Agent 的启动程序",
  "history.notFound": "历史记录或终端已不存在，请刷新列表",
  "history.unsupported": "暂不支持恢复这个 Agent 的会话",
  "history.spawnFailed": "恢复程序启动失败，请检查服务端日志",
  "history.unreadable": "无法读取历史，请检查连接和服务端版本",
  "chat.backToTerminal": "终端视图",
  "chat.empty": "这个会话还没有消息",
  "chat.loadOlder": "加载更早消息",
  "chat.loadingOlder": "正在加载更早消息…",
  "chat.olderFailed": "加载失败，点击重试",
  "chat.beginning": "已到对话开头",
  "chat.thinking": "思考过程",
  "chat.toolResult": "工具结果",
  "chat.toolResultError": "失败",
  "chat.copyCode": "复制",
  "chat.copiedCode": "已复制",
  "chat.filterUser": "只看用户消息",
  "chat.filterBanner": "仅显示用户消息（{count}）· 点击任意消息定位",
  "chat.filterClear": "显示全部",
  "chat.filterEmpty": "当前已加载的对话中没有用户消息",
  "chat.openTerminalInstead": "用终端打开",
  "chat.fallback.noAgent": "这个会话里没有认出正在运行的 AI —— 聊天视图要靠 agent 自己写的对话记录,而它是通过 hook 报上来的。请在桌面托盘「设置 → AI 集成」或执行 gateterm-server agents setup 检查安装。",
  "chat.fallback.disabled": "服务端关闭了聊天视图。把 config.toml 里 [agents] 段下的 transcript_enabled 改成 true(或删掉这一行),然后重启服务端。",
  "chat.fallback.noPath": "还没拿到这个会话的对话记录位置 —— 它可能刚开始,或者 hook 没装",
  "chat.fallback.unsupported": "还读不了 {agent} 的对话记录 —— 它的记录格式还没接进来。终端视图不受影响。",
  "chat.fallback.unreadable": "读不到对话记录",
  "chat.fallback.parseFailed": "对话记录的格式看不懂",
  "agent.state.done": "已结束",
  "agent.state.error": "出错",
  "agent.waitingTitle": "有 AI 在等你回答",
  "agent.allow": "允许",
  "agent.deny": "拒绝",
  "agent.openSession": "去这个会话",
  "agent.skip": "忽略",
  "agent.skipHint": "只是不再提醒(比如已经在终端里答了),不会替你允许或拒绝",
  "agent.gone": "这个请求已经过期了",
  "agent.already": "别的设备已经答过了",
  "agent.failed": "回答没送到,请重试",
  "settings.tab.pairing": "扫码连接",
  "settings.tab.mcp": "MCP",
  "session.empty": "还没有会话,点右上角 + 新建",

  /* ---------- 新建会话菜单 ---------- */
  "ns.filter": "筛选…",
  "ns.filterAria": "筛选启动项",
  "ns.loading": "载入中…",
  "ns.noMatch": "没有匹配的启动项",

  /* ---------- 启动项 ---------- */
  "launcher.defaultName": "默认 shell",
  "launcher.defaultDetail": "由服务端决定",
  "launcher.provider.builtin": "内置",
  "launcher.provider.config": "自定义 (config.toml)",

  /* ---------- 设置面板 ---------- */
  "settings.close": "关闭 (Esc)",
  "settings.tab.theme": "主题",
  "settings.tab.font": "字体",
  "settings.tab.terminal": "终端",
  "settings.tab.ui": "界面",
  "settings.tab.io": "导入 / 导出",
  "settings.tab.about": "关于",

  "settings.theme.search": "搜索 {n} 个主题…",
  "settings.theme.searchLoading": "搜索主题(正在加载完整目录…)",
  "settings.theme.noMatch": "没有匹配的主题",
  "settings.theme.note":
    "主题数据来自 mbadolato/iTerm2-Color-Schemes(MIT)。想要目录里没有的配色,在「导入 / 导出」里直接改 theme.colors 即可。",

  "settings.font.preset": "内置字体",
  "settings.font.presetHint": "按需加载单个字体到内存,与移动端保持一致",
  "settings.font.presetCustom": "自定义字体栈",
  "settings.font.family": "字体栈",
  "settings.font.familyHint": "CSS font-family,逗号分隔",
  "settings.font.available": "首选族「{name}」可用",
  "settings.font.missing": "系统里找不到「{name}」,会回落到栈里的下一个",
  "settings.font.reset": "恢复默认字体栈",
  "settings.font.size": "字号",
  "settings.font.lineHeight": "行高",
  "settings.font.letterSpacing": "字距",
  "settings.font.weight": "常规字重",
  "settings.font.weightBold": "加粗字重",

  "settings.term.cursorStyle": "光标形状",
  "settings.term.cursorInactive": "失焦光标",
  "settings.term.cursorBlink": "光标闪烁",
  "settings.term.scrollback": "回滚行数",
  "settings.term.blockMouseEvents": "屏蔽鼠标事件",
  "settings.term.blockMouseEventsHint": "鼠标点击、移动和滚轮不发送给终端程序，保留本地文字选择、复制和滚动",
  "settings.term.customGlyphs": "内置字形绘制",
  "settings.term.customGlyphsHint": "自己画 box-drawing / powerline,不依赖 Nerd Font",
  "settings.term.contrast": "最小对比度",
  "settings.term.contrastHint": "1 = 不干预;提高可读性但会改写主题色",
  "settings.term.boldBright": "加粗用亮色",

  "settings.ui.language": "语言",
  "settings.ui.languageAuto": "跟随浏览器",
  "settings.ui.languageHint": "立即生效,不需要刷新页面",
  "settings.ui.webgl": "WebGL 渲染器",
  "settings.ui.webglHint": "关闭则回落到 DOM 渲染器",

  "settings.io.note":
    "配置就是下面这段 JSON,可以直接改。theme.colors 是 xterm.js 的 ITheme,所以任何 iTerm2 / Windows Terminal 配色都能手工贴进来。",
  "settings.io.apply": "应用上面的 JSON",
  "settings.io.download": "导出为文件",
  "settings.io.upload": "从文件导入",
  "settings.io.reset": "恢复全部默认",
  "settings.io.resetConfirm": "把主题、字体、终端设置全部恢复为默认?",
  "settings.io.resetDone": "已恢复默认(主题跟随系统:{name})",
  "settings.io.srcImport": "导入",
  "settings.io.srcFile": "从文件导入",
  "settings.io.parseFail": "{source}失败:不是合法的 JSON({error})",
  "settings.io.ok": "{source}成功",
  "settings.io.okWarn": "{source}成功,但有 {n} 处被修正:",

  "settings.about.tagline": "跨平台终端与 AI Agent 工作台：会话常驻、多端续接、原生感知 Coding Agent。",
  "settings.about.webVersion": "Web 客户端版本",
  "settings.about.serverVersion": "服务端版本",
  "settings.about.updateStatus": "更新状态",
  "settings.about.loading": "正在读取…",
  "settings.about.unknown": "未知",
  "settings.about.unavailable": "未连接或无法读取",
  "settings.about.upToDate": "已是最新版本",
  "settings.about.checkedAt": "上次检查：{time}",
  "settings.about.checkPending": "尚未完成检查",
  "settings.about.protocol": "协议版本",
  "settings.about.license": "开源协议",
  "settings.about.copyright": "版权信息",
  "settings.about.links": "相关链接",
  "settings.about.repo": "GitHub 仓库",
  "settings.about.releases": "版本发布 (Releases)",
  "settings.about.issues": "问题反馈 (Issues)",

  /* ---------- 扫码连接 ---------- */
  "pairing.title": "Android 扫码连接",
  "pairing.desc": "二维码直接复用当前浏览器访问地址（支持局域网、VPN 与反向代理路径）。",
  "pairing.qrAlt": "Gateterm 移动端扫码连接二维码",
  "pairing.addressLabel": "当前访问地址",
  "pairing.copyLink": "复制连接链接",
  "pairing.copied": "已复制",
  "pairing.copyFailed": "写入剪贴板失败，请检查浏览器剪贴板权限。",
  "pairing.step1": "在 Android 端选择「添加服务器 → 扫码」，自动填入地址与 token。",
  "pairing.step2": "若无法扫码，可点击「复制连接链接」并通过安全渠道发送到手机打开。",
  "pairing.securityHint":
    "安全提示：二维码与连接链接均包含访问 Token，切勿截图分享到公开场合；若服务端使用随机临时 Token，重启服务后会失效，届时请重新扫码。",
  "pairing.tooLong": "连接信息过长，无法生成二维码，请点击「复制连接链接」或手动添加。",
  "pairing.notice.title": "当前无法生成扫码连接二维码",
  "pairing.notice.loopback":
    "当前页面通过本机回环或通配地址（{host}）打开，手机无法扫描此地址连接。请使用局域网 / VPN 地址打开本页，或在桌面托盘「设置 → 常规」中将「打开 Web 客户端」切换为局域网地址。",
  "pairing.notice.missingToken": "当前会话缺少有效的访问 Token，请刷新页面并重新登录后再试。",
  "pairing.notice.unsupportedScheme": "仅支持通过 http:// 或 https:// 打开的页面生成扫码连接二维码。",
  "pairing.notice.userinfo":
    "当前页面 URL 包含用户名或密码信息，出于安全限制无法生成二维码，请改用不含凭据的标准地址访问。",
  "pairing.notice.invalidUrl": "当前页面地址格式无法解析，无法生成扫码连接二维码。",

  /* ---------- MCP 接入 ---------- */
  "mcp.status.loading": "正在检测 MCP 服务…",
  "mcp.status.enabled": "MCP 已启用",
  "mcp.status.enabledProtocols": "协议：{versions}",
  "mcp.status.disabled": "MCP 已关闭",
  "mcp.status.disabledBanner": "服务端在 config.toml 中将 [mcp].enabled 设为 false，/mcp 当前不可用。",
  "mcp.status.unsupported": "服务端版本不支持",
  "mcp.status.unsupportedBanner": "当前连接的 gateterm-server 版本暂不支持 MCP，请升级服务端。",
  "mcp.status.error": "状态探测失败",
  "mcp.status.errorBanner": "无法探测 /api/mcp/status（网络或鉴权错误），以下配置仍可查看与复制。",
  "mcp.token.reveal": "显示 Token",
  "mcp.token.hide": "隐藏 Token",
  "mcp.securityHint":
    "安全提示：切勿将包含 Bearer Token 的配置粘贴进公开仓库或不可信页面；若服务端未配置固定 token，服务重启后随机 token 会变化，届时需重新复制。",
  "mcp.copy": "复制",
  "mcp.copied": "已复制",
  "mcp.copyFailed": "写入剪贴板失败，请点击「显示 Token」后手动复制。",
  "mcp.serverName.label": "MCP 服务器名称",
  "mcp.serverName.hint": "用于区分多个并行的 Gateterm 节点，留空则使用默认建议名。",
  "mcp.card.endpoint.title": "Endpoint & Header",
  "mcp.card.endpoint.desc": "适合网页或桌面 AI 客户端的表单填入。",
  "mcp.field.url": "MCP URL",
  "mcp.field.authHeader": "Authorization Header",
  "mcp.card.json.title": "通用 Streamable HTTP MCP JSON",
  "mcp.card.json.desc": "适合 Cursor、Antigravity、OpenCode、Claude Desktop 等支持远程 MCP JSON 的客户端。",
  "mcp.card.agents.title": "主流 Coding Agent 快速接入",
  "mcp.card.agents.desc": "复制下方命令在终端执行，或写入对应配置文件。",
  "mcp.agent.claudeCode": "Claude Code（一键 CLI 命令）",
  "mcp.agent.codex": "Codex（~/.codex/config.toml）",
  "mcp.card.curl.title": "HTTP API / curl 速查",
  "mcp.card.curl.desc": "查看会话列表、读取屏幕、发送指令并等回显、查看与答复待审批请求。",

  /* ---------- 远程文件查看器 ---------- */
  "fv.title": "文件查看器",
  "fv.back": "返回",
  "fv.refresh": "刷新",
  "fv.close": "关闭 (Esc)",
  "fv.copyPath": "点击复制远程路径",
  "fv.pathCopied": "已复制路径",
  "fv.loading": "正在加载文件…",
  "fv.retry": "重试",
  "fv.kind.image": "图片",
  "fv.kind.markdown": "Markdown",
  "fv.kind.html": "HTML",
  "fv.kind.text": "文本",
  "fv.kind.binary": "二进制",
  "fv.zoomOut": "缩小",
  "fv.zoomIn": "放大",
  "fv.zoomFit": "适应",
  "fv.zoomActual": "1:1",
  "fv.metaSummary": "{size} · {mime}",
  "fv.error.unsupportedServer": "当前服务端版本暂不支持远程文件查看，请升级服务端。",
  "fv.error.notFound": "文件不存在或已被移除。",
  "fv.error.forbidden": "服务端已关闭远程文件查看，或该路径不在允许访问的目录内。",
  "fv.error.disabled": "服务端已在配置中关闭远程文件查看。",
  "fv.error.outsideRoots": "该路径不在服务端允许访问的目录白名单内。",
  "fv.error.permissionDenied": "服务端进程无权读取该文件，请检查文件权限。",
  "fv.error.tooLarge": "文件超过服务端允许的在线预览大小上限。",
  "fv.error.tooLargeLimit": "文件超过服务端上限（{limit}），无法在线预览。",
  "fv.error.binary": "暂不支持在线预览此二进制文件。",
  "fv.error.isDirectory": "目标是一个目录，当前仅支持预览单个文件。",
  "fv.error.notAFile": "目标不是普通文件，无法预览。",
  "fv.error.remoteHost": "出于安全限制，仅允许本地 file:// 路径，已拒绝远程主机。",
  "fv.error.missingBaseDir": "缺少当前工作目录，无法解析该相对路径。",
  "fv.error.invalidPath": "文件路径格式无效。",
  "fv.error.unauthorized": "鉴权失败，请检查访问 Token。",
  "fv.error.imageDecode": "浏览器无法解码此图片格式。",
  "fv.error.loadFailed": "无法读取远程文件，请检查连接后重试。",

  /* ---------- 手动打开文件路径小弹窗 ---------- */
  "openPath.title": "打开文件路径",
  "openPath.placeholderUnix": "/tmp/report.html 或 docs/spec.md#L10",
  "openPath.placeholderWin": "D:\\project\\out\\report.html:42",
  "openPath.paste": "粘贴",
  "openPath.clear": "清空",
  "openPath.open": "打开",
  "openPath.opening": "正在打开…",
  "openPath.cancel": "取消",
  "openPath.baseCwd": "相对路径基准：{cwd}",
  "openPath.clipboardDenied": "无法读取剪贴板，请直接按 Ctrl+V / Cmd+V 粘贴。",

  /* ---------- 枚举值 ---------- */
  "cursor.block": "方块",
  "cursor.underline": "下划线",
  "cursor.bar": "竖线",
  "cursor.outline": "空心框",
  "cursor.none": "无",

  /* ---------- 单位 ---------- */
  "unit.px": "px",
  "unit.times": "倍",
  "unit.lines": "行",

  /* ---------- 配置校验(config.ts) ---------- */
  "config.warn.notNumber": "{path}: 不是数字,用默认值 {fallback}",
  "config.warn.outOfRange": "{path}: {value} 超出 [{lo}, {hi}],已收敛到 {clamped}",
  "config.warn.notBool": "{path}: 不是布尔值,用默认值 {fallback}",
  "config.warn.notInSet": "{path}: 不是 {allowed} 之一,用默认值 {fallback}",
  "config.warn.badWeight": "{path}: 不是合法字重,用默认值 {fallback}",
  "config.warn.familyNotString": "font.family: 不是字符串,用默认字体栈",
  "config.warn.familyIllegal": "font.family: 含非法字符,已剔除",
  "config.warn.badColor": "{path}: 不是 #rgb/#rrggbb 形式的颜色,已忽略",
  "config.warn.notObject": "配置不是一个 JSON 对象,已全部使用默认值",
  "config.warn.newerVersion": "配置来自更新的版本(v{version} > v{current}),不认得的字段会被忽略",
  "config.warn.themeUnknown": "theme: 目录里没有「{name}」且未内联颜色,退回 {fallback}",
} as const;

export type MsgKey = keyof typeof zh;

const en: Record<MsgKey, string> = {
  "update.available": "New version v{version} on GitHub",
  "app.settings": "Settings",
  "app.newSession": "New session",
  "app.sessionList": "Sessions",
  "app.kernel": "Local session kernel",
  "app.empty": "No sessions yet. Hit + to start one.",
  "app.backToList": "Back to the session list",
  "sidebar.positionMenu": "Sidebar & tab position",
  "sidebar.pos.left": "Dock sidebar on left",
  "sidebar.pos.right": "Dock sidebar on right",
  "sidebar.pos.top": "Tabs on top",
  "sidebar.pos.bottom": "Tabs on bottom",
  "sidebar.pos.hidden": "Hide sidebar",
  "sidebar.show": "Show sidebar",
  "sidebar.resizeHint": "Drag to resize sidebar (double-click to reset)",
  "session.listTitle": "Sessions",
  "session.open": "Open",
  "app.tokenPrompt": "gateterm token:",

  "conn.connected": "Connected",
  "conn.reconnecting": "Reconnecting",
  "conn.disconnected": "Disconnected",
  "cloud.connected": "{email} connected to Gateterm Cloud",
  "cloud.disconnected": "Not connected to Gateterm Cloud",
  "cloud.loading": "Checking Cloud status…",
  "cloud.unavailable": "Gateterm Cloud status is unavailable",
  "conn.banner.reconnecting": "Reconnecting…",
  "conn.banner.fatal": "Connection failed: {message} — reload the page to enter a token again",

  "session.rename": "Rename",
  "session.kill": "Close session",
  "session.renamePrompt": "New name:",

  /* ---------- agent integration ---------- */
  "agent.state.idle": "Idle",
  "agent.state.unreadDone": "Done",
  "agent.state.thinking": "Thinking",
  "agent.state.working": "Working",
  "agent.state.waiting": "Waiting for you",
  "agent.state.waitingTerminal": "Waiting in the terminal",
  "agent.notice.permission": "wants approval",
  "agent.notice.idle": "idle, waiting on you",
  "agent.notice.input": "needs your input",
  "agent.notice.choice": "waiting for a choice",
  "agent.denyReason": "Reason for denying (optional)",
  "agent.expiresIn": "{n}s left",
  "agent.expired": "expired",
  "agent.unknownTool": "unspecified action",
  "agent.reviewHint": "Read this before deciding — allowing runs it immediately",
  "agent.choiceTitle": "It is asking you",
  "agent.choiceSubmit": "Send answer",
  "agent.choicePending": "Some questions are unanswered",

  /* ---------- chat view ---------- */
  "chat.open": "Chat view",
  "history.title": "Agent session history",
  "history.close": "Close",
  "history.back": "Back to list",
  "history.untitled": "Untitled {agent} session",
  "history.unknownModel": "Model not recorded",
  "history.workspace": "Filter workspace",
  "history.allWorkspaces": "All workspaces",
  "history.search": "Search title, description, model, directory or ID",
  "history.agent": "Filter agent",
  "history.allAgents": "All agents",
  "history.refresh": "Refresh",
  "history.more": "Load more",
  "history.loading": "Loading history…",
  "history.indexing": "The server is indexing sessions in the background…",
  "history.limit": "Session index limit: {count} most recent sessions",
  "history.recentMessages": "Recent conversation",
  "history.noMessages": "No displayable messages in this record",
  "history.unknownDirectory": "Working directory was not recorded",
  "history.preview": "View conversation",
  "history.openTerminal": "Open terminal",
  "history.resume": "Resume session",
  "history.opening": "Opening session…",
  "history.count": "Sessions: {count}",
  "history.empty": "No matching historical sessions",
  "history.truncated": "Scan limit reached; results may be incomplete",
  "history.skipped": "Unreadable records skipped: {count}",
  "history.disabled": "Transcript reading is disabled on the server",
  "history.missingDirectory": "The original directory is missing or was not recorded",
  "history.missingCli": "This agent executable was not found on the server PATH",
  "history.notFound": "The record or terminal no longer exists; refresh the list",
  "history.unsupported": "Resuming this agent is not supported yet",
  "history.spawnFailed": "The resume process could not start; check the server log",
  "history.unreadable": "Could not read history; check the connection and server version",
  "chat.backToTerminal": "Terminal view",
  "chat.empty": "No messages in this session yet",
  "chat.loadOlder": "Load earlier messages",
  "chat.loadingOlder": "Loading earlier messages…",
  "chat.olderFailed": "Could not load messages. Retry",
  "chat.beginning": "Beginning of conversation",
  "chat.thinking": "Thinking",
  "chat.toolResult": "Tool result",
  "chat.toolResultError": "failed",
  "chat.copyCode": "Copy",
  "chat.copiedCode": "Copied",
  "chat.filterUser": "User messages only",
  "chat.filterBanner": "Showing user messages only ({count}) · Click a message to jump",
  "chat.filterClear": "Show all",
  "chat.filterEmpty": "No user messages in loaded conversation",
  "chat.openTerminalInstead": "Open the terminal instead",
  "chat.fallback.noAgent": "No running agent was recognised in this session. The chat view reads the agent's own transcript, and hooks are what report it — check Desktop Tray Settings → Agents or run gateterm-server agents setup to verify installation.",
  "chat.fallback.disabled": "The chat view is turned off on the server. Set transcript_enabled = true under [agents] in config.toml (or remove the line), then restart it.",
  "chat.fallback.noPath": "No transcript location for this session yet — it may have just started, or hooks are not installed",
  "chat.fallback.unsupported": "{agent}\u2019s transcript format is not wired up yet. The terminal view still works.",
  "chat.fallback.unreadable": "Could not read the transcript",
  "chat.fallback.parseFailed": "The transcript format was not understood",
  "agent.state.done": "Finished",
  "agent.state.error": "Error",
  "agent.waitingTitle": "An agent is waiting for you",
  "agent.allow": "Allow",
  "agent.deny": "Deny",
  "agent.openSession": "Go to session",
  "agent.skip": "Skip",
  "agent.skipHint": "Stop reminding me (e.g. already answered in the terminal); does not allow or deny",
  "agent.gone": "That request has expired",
  "agent.already": "Another device answered it already",
  "agent.failed": "Could not send the answer, try again",
  "settings.tab.pairing": "Mobile QR",
  "settings.tab.mcp": "MCP",
  "session.empty": "No sessions yet — use + above to start one",

  "ns.filter": "Filter…",
  "ns.filterAria": "Filter launchers",
  "ns.loading": "Loading…",
  "ns.noMatch": "No matching launchers",

  "launcher.defaultName": "Default shell",
  "launcher.defaultDetail": "Chosen by the server",
  "launcher.provider.builtin": "Built-in",
  "launcher.provider.config": "Custom (config.toml)",

  "settings.close": "Close (Esc)",
  "settings.tab.theme": "Theme",
  "settings.tab.font": "Font",
  "settings.tab.terminal": "Terminal",
  "settings.tab.ui": "Interface",
  "settings.tab.io": "Import / Export",
  "settings.tab.about": "About",

  "settings.theme.search": "Search {n} themes…",
  "settings.theme.searchLoading": "Search themes (loading the full catalog…)",
  "settings.theme.noMatch": "No matching themes",
  "settings.theme.note":
    "Theme data comes from mbadolato/iTerm2-Color-Schemes (MIT). For a palette the catalog doesn't have, edit theme.colors directly under “Import / Export”.",

  "settings.font.preset": "Built-in font",
  "settings.font.presetHint": "Loads only the selected font into memory, matching mobile",
  "settings.font.presetCustom": "Custom font stack",
  "settings.font.family": "Font stack",
  "settings.font.familyHint": "CSS font-family, comma separated",
  "settings.font.available": "Preferred family “{name}” is available",
  "settings.font.missing": "“{name}” isn't installed; the next family in the stack will be used",
  "settings.font.reset": "Restore the default font stack",
  "settings.font.size": "Size",
  "settings.font.lineHeight": "Line height",
  "settings.font.letterSpacing": "Letter spacing",
  "settings.font.weight": "Weight",
  "settings.font.weightBold": "Bold weight",

  "settings.term.cursorStyle": "Cursor style",
  "settings.term.cursorInactive": "Cursor when unfocused",
  "settings.term.cursorBlink": "Cursor blink",
  "settings.term.scrollback": "Scrollback",
  "settings.term.blockMouseEvents": "Block mouse events",
  "settings.term.blockMouseEventsHint": "Keep clicks, movement and wheel input local for text selection, copying and scrolling",
  "settings.term.customGlyphs": "Built-in glyph drawing",
  "settings.term.customGlyphsHint": "Draws box-drawing / powerline itself, no Nerd Font required",
  "settings.term.contrast": "Minimum contrast",
  "settings.term.contrastHint": "1 = leave alone; higher improves readability but rewrites theme colors",
  "settings.term.boldBright": "Bold text in bright colors",

  "settings.ui.language": "Language",
  "settings.ui.languageAuto": "Follow browser",
  "settings.ui.languageHint": "Applies immediately, no reload needed",
  "settings.ui.webgl": "WebGL renderer",
  "settings.ui.webglHint": "Falls back to the DOM renderer when off",

  "settings.io.note":
    "The config is the JSON below and can be edited in place. theme.colors is an xterm.js ITheme, so any iTerm2 / Windows Terminal palette can be pasted straight in.",
  "settings.io.apply": "Apply the JSON above",
  "settings.io.download": "Export to a file",
  "settings.io.upload": "Import from a file",
  "settings.io.reset": "Reset everything",
  "settings.io.resetConfirm": "Reset theme, font and terminal settings to their defaults?",
  "settings.io.resetDone": "Reset to defaults (theme follows the system: {name})",
  "settings.io.srcImport": "Import",
  "settings.io.srcFile": "Import from file",
  "settings.io.parseFail": "{source} failed: not valid JSON ({error})",
  "settings.io.ok": "{source} succeeded",
  "settings.io.okWarn": "{source} succeeded, with {n} field(s) corrected:",

  "settings.about.tagline": "Cross-platform terminal & AI agent workbench with persistent sessions and native agent integration.",
  "settings.about.webVersion": "Web client version",
  "settings.about.serverVersion": "Server version",
  "settings.about.updateStatus": "Update status",
  "settings.about.loading": "Loading…",
  "settings.about.unknown": "Unknown",
  "settings.about.unavailable": "Disconnected or unavailable",
  "settings.about.upToDate": "Up to date",
  "settings.about.checkedAt": "Last checked: {time}",
  "settings.about.checkPending": "Not checked yet",
  "settings.about.protocol": "Protocol version",
  "settings.about.license": "License",
  "settings.about.copyright": "Copyright",
  "settings.about.links": "Links",
  "settings.about.repo": "GitHub Repository",
  "settings.about.releases": "Releases",
  "settings.about.issues": "Issues",

  /* ---------- Mobile QR pairing ---------- */
  "pairing.title": "Connect Android via QR",
  "pairing.desc": "The QR code reuses this page's current URL (including LAN, VPN, and reverse-proxy paths).",
  "pairing.qrAlt": "Gateterm mobile pairing QR code",
  "pairing.addressLabel": "Connection address",
  "pairing.copyLink": "Copy connection link",
  "pairing.copied": "Copied",
  "pairing.copyFailed": "Could not write to clipboard; check browser clipboard permissions.",
  "pairing.step1": "In the Android app, choose Add Server → Scan QR to fill the address and token automatically.",
  "pairing.step2": "If scanning is unavailable, click Copy connection link and send it to your phone over a trusted channel.",
  "pairing.securityHint":
    "Security notice: Both the QR code and connection link include your access token — never share screenshots publicly. Ephemeral tokens rotate on server restart.",
  "pairing.tooLong":
    "Connection details are too long to encode as a QR code. Use Copy connection link or add the server manually.",
  "pairing.notice.title": "Cannot generate pairing QR code from this URL",
  "pairing.notice.loopback":
    "This page is open on a loopback or wildcard address ({host}), which your phone cannot reach. Open this page via a LAN/VPN address, or change \"Open web client\" to a LAN address in Desktop Tray Settings → General.",
  "pairing.notice.missingToken":
    "No active access token is available in this session. Reload the page and sign in again.",
  "pairing.notice.unsupportedScheme":
    "Pairing QR codes are only supported when the Web client is opened over http:// or https://.",
  "pairing.notice.userinfo":
    "The current URL contains embedded credentials (userinfo), which is not allowed in pairing QR codes. Open the page without userinfo in the URL.",
  "pairing.notice.invalidUrl": "The current page URL could not be parsed for pairing.",

  /* ---------- MCP setup ---------- */
  "mcp.status.loading": "Checking MCP status…",
  "mcp.status.enabled": "MCP enabled",
  "mcp.status.enabledProtocols": "Protocols: {versions}",
  "mcp.status.disabled": "MCP disabled",
  "mcp.status.disabledBanner": "The server has [mcp].enabled = false in config.toml; /mcp is currently unavailable.",
  "mcp.status.unsupported": "Server unsupported",
  "mcp.status.unsupportedBanner": "This gateterm-server version does not support MCP yet; please upgrade the server.",
  "mcp.status.error": "Status check failed",
  "mcp.status.errorBanner": "Could not reach /api/mcp/status (network or auth error); presets below remain copyable.",
  "mcp.token.reveal": "Reveal token",
  "mcp.token.hide": "Hide token",
  "mcp.securityHint":
    "Security notice: Never paste configs containing your Bearer token into public repos or untrusted pages. If the server uses an ephemeral random token, it changes on server restart and you will need to copy it again.",
  "mcp.copy": "Copy",
  "mcp.copied": "Copied",
  "mcp.copyFailed": "Could not write to clipboard; reveal the token and copy manually.",
  "mcp.serverName.label": "MCP Server Name",
  "mcp.serverName.hint": "Distinguishes multiple parallel Gateterm peers; leave blank to use the suggested default.",
  "mcp.card.endpoint.title": "Endpoint & Header",
  "mcp.card.endpoint.desc": "For web or desktop AI clients that ask for an endpoint URL and header.",
  "mcp.field.url": "MCP URL",
  "mcp.field.authHeader": "Authorization Header",
  "mcp.card.json.title": "Generic Streamable HTTP MCP JSON",
  "mcp.card.json.desc": "For Cursor, Antigravity, OpenCode, Claude Desktop, and other clients using mcpServers JSON.",
  "mcp.card.agents.title": "Coding Agent Quick Setup",
  "mcp.card.agents.desc": "Run the CLI command in your terminal or add the snippet to the agent config file.",
  "mcp.agent.claudeCode": "Claude Code (CLI command)",
  "mcp.agent.codex": "Codex (~/.codex/config.toml)",
  "mcp.card.curl.title": "HTTP API / curl Quick Reference",
  "mcp.card.curl.desc": "List sessions, read screen output, send input with echo wait, and handle pending approvals.",

  /* ---------- Remote file viewer ---------- */
  "fv.title": "File viewer",
  "fv.back": "Back",
  "fv.refresh": "Refresh",
  "fv.close": "Close (Esc)",
  "fv.copyPath": "Click to copy remote path",
  "fv.pathCopied": "Path copied",
  "fv.loading": "Loading file…",
  "fv.retry": "Retry",
  "fv.kind.image": "Image",
  "fv.kind.markdown": "Markdown",
  "fv.kind.html": "HTML",
  "fv.kind.text": "Text",
  "fv.kind.binary": "Binary",
  "fv.zoomOut": "Zoom out",
  "fv.zoomIn": "Zoom in",
  "fv.zoomFit": "Fit",
  "fv.zoomActual": "1:1",
  "fv.metaSummary": "{size} · {mime}",
  "fv.error.unsupportedServer": "This server version does not support remote file viewing yet. Please upgrade the server.",
  "fv.error.notFound": "File not found or has been removed.",
  "fv.error.forbidden": "Remote file viewing is disabled on the server, or this path is outside allowed roots.",
  "fv.error.disabled": "Remote file viewing is disabled in the server configuration.",
  "fv.error.outsideRoots": "This path is outside the server's allowed roots.",
  "fv.error.permissionDenied": "Permission denied: the server process does not have permission to read this file.",
  "fv.error.tooLarge": "File exceeds the server's preview size limit.",
  "fv.error.tooLargeLimit": "File exceeds the server limit ({limit}) and cannot be previewed.",
  "fv.error.binary": "Inline preview is not supported for this binary file.",
  "fv.error.isDirectory": "Target is a directory; only single-file preview is currently supported.",
  "fv.error.notAFile": "Target is not a regular file and cannot be previewed.",
  "fv.error.remoteHost": "Remote file:// hosts are rejected for security; only local paths are allowed.",
  "fv.error.missingBaseDir": "No working directory is available to resolve this relative path.",
  "fv.error.invalidPath": "Invalid file path.",
  "fv.error.unauthorized": "Authentication failed; please check your access token.",
  "fv.error.imageDecode": "The browser could not decode this image format.",
  "fv.error.loadFailed": "Could not load the remote file. Check the connection and try again.",

  /* ---------- Manual open file path modal ---------- */
  "openPath.title": "Open File Path",
  "openPath.placeholderUnix": "/tmp/report.html or docs/spec.md#L10",
  "openPath.placeholderWin": "D:\\project\\out\\report.html:42",
  "openPath.paste": "Paste",
  "openPath.clear": "Clear",
  "openPath.open": "Open",
  "openPath.opening": "Opening…",
  "openPath.cancel": "Cancel",
  "openPath.baseCwd": "Relative to: {cwd}",
  "openPath.clipboardDenied": "Clipboard access denied. Press Ctrl+V or Cmd+V to paste.",

  "cursor.block": "Block",
  "cursor.underline": "Underline",
  "cursor.bar": "Bar",
  "cursor.outline": "Outline",
  "cursor.none": "None",

  "unit.px": "px",
  "unit.times": "×",
  "unit.lines": "lines",

  "config.warn.notNumber": "{path}: not a number, using the default {fallback}",
  "config.warn.outOfRange": "{path}: {value} is outside [{lo}, {hi}], clamped to {clamped}",
  "config.warn.notBool": "{path}: not a boolean, using the default {fallback}",
  "config.warn.notInSet": "{path}: not one of {allowed}, using the default {fallback}",
  "config.warn.badWeight": "{path}: not a valid font weight, using the default {fallback}",
  "config.warn.familyNotString": "font.family: not a string, using the default font stack",
  "config.warn.familyIllegal": "font.family: illegal characters removed",
  "config.warn.badColor": "{path}: not a #rgb/#rrggbb color, ignored",
  "config.warn.notObject": "Config is not a JSON object; every value fell back to its default",
  "config.warn.newerVersion":
    "Config comes from a newer version (v{version} > v{current}); unknown fields are ignored",
  "config.warn.themeUnknown":
    "theme: the catalog has no “{name}” and no colors were inlined, falling back to {fallback}",
};

const CATALOGS: Record<Locale, Record<MsgKey, string>> = { "zh-CN": zh, en };

/**
 * 当前语言。默认 en 而不是 zh-CN:这是探测不出结果时的兜底,而项目对外的
 * 第一语言是英文(见 README.md / README-cnzh.md 的主次关系)。正常路径下
 * main.ts 在首帧渲染前就按浏览器偏好把它设好了。
 */
let current: Locale = "en";

type Listener = () => void;
const listeners = new Set<Listener>();

export function getLocale(): Locale {
  return current;
}

/** 当前语言的 BCP 47 标签,给 `<html lang>` 和 `toLocaleString()` 用。 */
export function localeTag(): string {
  return LOCALE_TAGS[current];
}

/** 切换语言并通知所有订阅者重绘。同一语言重复设置是空操作。 */
export function setLocale(locale: Locale): void {
  if (locale === current) return;
  current = locale;
  for (const fn of [...listeners]) fn();
}

/** 订阅语言变更。返回取消订阅的函数。 */
export function subscribe(fn: Listener): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/**
 * 把「偏好 + 浏览器语言列表」解析成一个受支持的语言。纯函数,便于测试。
 *
 * 只比主子标签:zh-TW / zh-Hant 都归到 zh-CN —— 给繁体用户一份简体界面,
 * 比甩一份英文界面更接近他们要的东西。等真加了 zh-TW 词条再细分。
 */
export function resolveLocale(pref: LocalePref, navLangs: readonly string[]): Locale {
  if (pref !== "auto" && (LOCALES as readonly string[]).includes(pref)) return pref;
  for (const raw of navLangs) {
    const primary = String(raw).toLowerCase().split("-")[0];
    const hit = LOCALES.find((l) => l.toLowerCase().split("-")[0] === primary);
    if (hit) return hit;
  }
  return "en";
}

/** 读浏览器语言偏好。这是这个模块里唯一碰宿主环境的地方。 */
export function navigatorLanguages(): readonly string[] {
  try {
    const nav = globalThis.navigator;
    if (!nav) return [];
    return nav.languages?.length ? nav.languages : nav.language ? [nav.language] : [];
  } catch {
    return [];
  }
}

/** `{name}` 占位符替换。没给到的占位符原样留下,便于一眼看出漏传了什么。 */
export function t(key: MsgKey, params?: Record<string, string | number>): string {
  const raw = CATALOGS[current][key] ?? zh[key] ?? key;
  if (!params) return raw;
  return raw.replace(/\{(\w+)\}/g, (m, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : m,
  );
}

/** 测试用:拿到某个语言的完整词条表,用来做键位对齐检查。 */
export function catalog(locale: Locale): Record<string, string> {
  return CATALOGS[locale];
}
