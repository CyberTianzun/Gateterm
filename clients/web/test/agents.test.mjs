import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { execSync } from "node:child_process";

// 同 launchers.test.mjs:node 跑不了 .ts,用 esbuild 即时转译。
const here = dirname(fileURLToPath(import.meta.url));
execSync("npx esbuild src/agents.ts --bundle --format=esm --outfile=test/.agents.build.mjs", {
  cwd: join(here, ".."),
});
const {
  applyEvent, replaceAll, forSession, waitingList, keyOf, answerPending, fetchAgentSessions,
  describeToolInput, secondsLeft, stateText, fetchPending,
  parseChoice, buildChoiceAnswer, chatAvailable, sessionTooltip,
  chatAgentFor, normalizeProgress, isUnreadDone, displayProgress,
  agentPriority, agentVisualTone, detailText, pillStateText,
} = await import("./.agents.build.mjs");

const ev = (over = {}) => ({
  agent_id: "claude-code",
  agent_session_id: "s1",
  session: 1,
  state: "working",
  detail: null,
  pending: null,
  ...over,
});

test("同一个 agent 会话的后续事件是覆盖而不是追加", () => {
  const m = new Map();
  applyEvent(m, ev({ state: "thinking" }));
  applyEvent(m, ev({ state: "working" }));
  assert.equal(m.size, 1);
  assert.equal(m.get(keyOf(ev())).state, "working");
});

test("done 的会话从表里移除,不留在列表上误导用户", () => {
  const m = new Map();
  applyEvent(m, ev());
  applyEvent(m, ev({ state: "done" }));
  assert.equal(m.size, 0);
});

test("全量替换时把 done 的滤掉", () => {
  const m = new Map();
  replaceAll(m, [ev(), ev({ agent_session_id: "s2", state: "done" })]);
  assert.equal(m.size, 1);
});

test("一个托管会话里有多个 agent 时,waiting 优先被显示", () => {
  const m = new Map();
  applyEvent(m, ev({ agent_session_id: "a", state: "working" }));
  applyEvent(m, ev({ agent_session_id: "b", state: "waiting", pending: "p1" }));
  assert.equal(forSession(m, 1).state, "waiting");
});

test("forSession 只看自己那个托管会话", () => {
  const m = new Map();
  applyEvent(m, ev({ session: 2, state: "waiting", pending: "p1" }));
  assert.equal(forSession(m, 1), null);
  assert.equal(forSession(m, 2).state, "waiting");
});

test("waitingList 只收有 pending 的,并按托管会话 id 排序", () => {
  const m = new Map();
  applyEvent(m, ev({ agent_session_id: "a", session: 3, state: "waiting", pending: "p3" }));
  applyEvent(m, ev({ agent_session_id: "b", session: 1, state: "waiting", pending: "p1" }));
  applyEvent(m, ev({ agent_session_id: "c", session: 2, state: "working" }));
  assert.deepEqual(waitingList(m).map((s) => s.pending), ["p1", "p3"]);
});

test("路由缺失或断网时关闭聊天入口(协议 T12)", async () => {
  globalThis.fetch = async () => ({ ok: false, status: 404 });
  assert.deepEqual(await fetchAgentSessions("tok"), { sessions: [], transcript_enabled: false });
  globalThis.fetch = async () => { throw new Error("offline"); };
  assert.deepEqual(await fetchAgentSessions("tok"), { sessions: [], transcript_enabled: false });
});

test("聊天入口只对本会话中支持 transcript 的 agent 和明确的读取权限开放", () => {
  const m = new Map();
  assert.equal(chatAvailable(m, 1, true), false);
  applyEvent(m, ev({supports_transcript:true,session:2}));
  assert.equal(chatAvailable(m, 1, true), false);
  applyEvent(m, ev({supports_transcript:true,session:1}));
  assert.equal(chatAvailable(m, 1, false), false);
  assert.equal(chatAvailable(m, null, true), false);
  assert.equal(chatAvailable(m, 1, true), true);
  applyEvent(m, ev({state:"waiting"})); // 广播没有能力字段,HTTP 快照的能力不能丢。
  assert.equal(chatAvailable(m, 1, true), true);
  applyEvent(m, ev({state:"done"}));
  assert.equal(chatAvailable(m, 1, true), false);
  applyEvent(m, ev({agent_id:"other",supports_transcript:false}));
  assert.equal(chatAvailable(m, 1, true), false);
});

test("旧服务端和非布尔读取权限不会打开聊天入口", async () => {
  for (const flag of [undefined, false, "true", 1]) {
    globalThis.fetch = async () => ({ok:true,json:async()=>({sessions:[ev({supports_transcript:true})],transcript_enabled:flag})});
    assert.equal((await fetchAgentSessions("tok")).transcript_enabled, false);
  }
  globalThis.fetch = async () => ({ok:true,json:async()=>({sessions:[ev()],transcript_enabled:true})});
  const snapshot = await fetchAgentSessions("tok");
  assert.equal(snapshot.transcript_enabled, true);
  assert.equal(snapshot.sessions.length, 1);
});

test("回答的三种失败要能分开:过期 / 别人先答了 / 送不到", async () => {
  const codes = { 404: "gone", 409: "already", 500: "failed" };
  for (const [status, expected] of Object.entries(codes)) {
    globalThis.fetch = async () => ({ ok: false, status: Number(status) });
    assert.equal(await answerPending("tok", "p1", "allow"), expected);
  }
  globalThis.fetch = async () => ({ ok: true, status: 200 });
  assert.equal(await answerPending("tok", "p1", "allow"), "ok");
});

test("回答请求带上 bearer 与自然键", async () => {
  let seen;
  globalThis.fetch = async (url, init) => { seen = { url, init }; return { ok: true, status: 200 }; };
  await answerPending("tok", "p9", "deny", "算了");
  assert.equal(seen.url, "/api/agents/answer");
  assert.equal(seen.init.method, "POST");
  assert.equal(seen.init.headers.Authorization, "Bearer tok");
  assert.deepEqual(JSON.parse(seen.init.body), { pending_id: "p9", decision: "deny", message: "算了" });
});

test("命令原文要原样拿出来 —— 看不清就是盲签", () => {
  assert.equal(describeToolInput({ command: "rm -rf build/" }), "rm -rf build/");
  assert.equal(describeToolInput({ file_path: "/etc/hosts" }), "/etc/hosts");
  assert.equal(describeToolInput("plain string"), "plain string");
});

test("认不出的入参也要显示,而不是显示空白", () => {
  const out = describeToolInput({ weird: 1, nested: { a: 2 } });
  assert.match(out, /weird/);
  assert.match(out, /nested/);
  assert.equal(describeToolInput(null), "");
});

test("倒计时不会变成负数", () => {
  assert.equal(secondsLeft(100, 40), 60);
  assert.equal(secondsLeft(100, 100), 0);
  assert.equal(secondsLeft(100, 999), 0);
});

/// waiting 的两种来源必须说成不同的话:有 pending 的「这里能回答」,
/// 没有的是 Notification 报来的「它在终端那边等你」。
test("两种 waiting 的文案不同", () => {
  const withPending = ev({ state: "waiting", pending: "p1" });
  const noPending = ev({ state: "waiting", pending: null });
  assert.notEqual(stateText(withPending), stateText(noPending));
});

test("notification_type 这种机器串要翻译,工具名原样显示", () => {
  const notice = stateText(ev({ state: "waiting", pending: null, detail: "permission_prompt" }));
  assert.ok(!notice.includes("permission_prompt"), `机器串漏到界面上了: ${notice}`);
  const tool = stateText(ev({ state: "working", detail: "Bash" }));
  assert.ok(tool.includes("Bash"), "工具名应当原样显示");
});

test("挂起详情拉不到时降级为空数组(协议 T12)", async () => {
  globalThis.fetch = async () => ({ ok: false, status: 404 });
  assert.deepEqual(await fetchPending("tok"), []);
});

const ask = (questions) => ({ questions });

test("只有 AskUserQuestion 才当选择题", () => {
  const input = ask([{ question: "选哪个?", options: [{ label: "A" }] }]);
  assert.equal(parseChoice("Bash", input), null);
  assert.equal(parseChoice("AskUserQuestion", input).length, 1);
});

test("形状不对或超限一律不渲染 —— 绝不半渲染", () => {
  const bad = [
    ask([]),
    ask([{ question: "q", options: [] }]),
    ask([{ question: "q" }]),
    ask([{ options: [{ label: "A" }] }]),
    ask([{ question: "q", options: [{ nolabel: 1 }] }]),
    ask(Array.from({ length: 6 }, (_, i) => ({ question: `q${i}`, options: [{ label: "A" }] }))),
    ask([{ question: "q", options: Array.from({ length: 9 }, (_, i) => ({ label: `o${i}` })) }]),
  ];
  for (const input of bad) {
    assert.equal(parseChoice("AskUserQuestion", input), null, `不该渲染: ${JSON.stringify(input)}`);
  }
});

/// 两道问题文本相同的话,以问题原文为键的 answers 会互相覆盖。
test("重复的问题文本不渲染", () => {
  const dup = ask([
    { question: "同一句", options: [{ label: "A" }] },
    { question: "同一句", options: [{ label: "B" }] },
  ]);
  assert.equal(parseChoice("AskUserQuestion", dup), null);
});

/// 键必须是问题原文。界面上截断显示是很自然的念头,但拿截断文本当键,
/// 答案会对不上任何一个问题、被 agent 静默丢掉。
test("答案以问题原文为键,并保留原入参的其它字段", () => {
  const input = { questions: [{ question: "很长很长的一句问题原文", options: [] }], extra: 1 };
  const out = buildChoiceAnswer(input, { "很长很长的一句问题原文": "SQLite" });
  assert.equal(out.answers["很长很长的一句问题原文"], "SQLite");
  assert.equal(out.extra, 1, "原入参的其它字段要原样带回去");
  assert.ok(Array.isArray(out.questions));
});


test("agentBrandLabel and agentBrandIconSvg return official brand icons and colors", async () => {
  const { agentBrandLabel, agentBrandIconSvg } = await import("./.agents.build.mjs");
  assert.equal(agentBrandLabel("codex"), "Codex");
  assert.equal(agentBrandLabel("opencode"), "OpenCode");
  assert.equal(agentBrandLabel("copilot"), "Copilot");
  assert.equal(agentBrandLabel("grok"), "Grok");
  assert.equal(agentBrandLabel("agy"), "AGY");
  assert.equal(agentBrandLabel("antigravity"), "AGY");
  assert.ok(agentBrandIconSvg("codex").includes("#7A9DFF"));
  assert.ok(agentBrandIconSvg("opencode").includes("M 16 6 L 8 6"));
  assert.ok(agentBrandIconSvg("copilot").includes("M 23.922 16.992"));
  assert.ok(agentBrandIconSvg("grok").includes("M 9.27 15.29"));
  const agySvg = agentBrandIconSvg("agy");
  assert.ok(agySvg.includes("M 21.751 22.607"));
  assert.ok(agySvg.includes("<mask"));
  assert.ok(agySvg.includes("#3186FF"));
  assert.ok(agySvg.includes("#00B95C"));
  assert.ok(agySvg.includes("#FBBC04"));
  assert.ok(agySvg.includes("#FC413D"));
  assert.ok(agySvg.includes("#749BFF"));
});

test("sessionTooltip returns full agent title when session name is derived or truncated from it", () => {
  const m = new Map();
  const full = "Implement multi-source session auto-naming across all seven adapters";
  applyEvent(m, ev({ session: 1, title: full }));
  assert.equal(sessionTooltip("Implement multi-source session…", m, 1), full);
  assert.equal(sessionTooltip(full, m, 1), full);
  // agent-event without title preserves previous title from HTTP snapshot
  applyEvent(m, ev({ session: 1, state: "idle" }));
  assert.equal(sessionTooltip("Implement multi-source session…", m, 1), full);
});

test("sessionTooltip falls back to sessionName when manually renamed or no agent title exists", () => {
  const m = new Map();
  applyEvent(m, ev({ session: 1, title: "Fix WebSocket reconnect sizing bug across tabs" }));
  assert.equal(sessionTooltip("My Deploy Tab", m, 1), "My Deploy Tab");
  assert.equal(sessionTooltip("PowerShell", new Map(), 1), "PowerShell");
});

test("sessionTooltip resolves matching full title on multi-agent terminals even when another agent wins forSession", () => {
  const m = new Map();
  applyEvent(m, ev({ agent_id: "antigravity", agent_session_id: "old", session: 1, state: "error", title: "Old failed investigation" }));
  applyEvent(m, ev({ agent_id: "claude-code", agent_session_id: "new", session: 1, state: "working", title: "Fix WebSocket reconnect sizing bug across tabs" }));
  assert.equal(forSession(m, 1).agent_id, "antigravity");
  assert.equal(sessionTooltip("Fix WebSocket reconnect sizing…", m, 1), "Fix WebSocket reconnect sizing bug across tabs");
});

test("applyEvent clears omitted unread_done and progress while preserving supports_transcript, cwd, and title", () => {
  const m = new Map();
  applyEvent(
    m,
    ev({
      state: "working",
      unread_done: true,
      progress: 65,
      supports_transcript: true,
      cwd: "/repo/octoterm",
      title: "Implement Phase 2",
    }),
  );
  const first = m.get(keyOf(ev()));
  assert.equal(first.unread_done, true);
  assert.equal(first.progress, 65);
  assert.equal(first.supports_transcript, true);
  assert.equal(first.cwd, "/repo/octoterm");
  assert.equal(first.title, "Implement Phase 2");

  // Subsequent WS agent-event omits detail, pending, unread_done, progress, supports_transcript, cwd, title
  applyEvent(m, ev({ state: "waiting", detail: "Bash", pending: "p-1" }));
  assert.equal(m.get(keyOf(ev())).detail, "Bash");
  assert.equal(m.get(keyOf(ev())).pending, "p-1");

  applyEvent(m, {
    agent_id: "claude-code",
    agent_session_id: "s1",
    session: 1,
    state: "working",
  });
  const afterOmitted = m.get(keyOf(ev()));
  assert.equal(afterOmitted.detail, null);
  assert.equal(afterOmitted.pending, null);
  assert.equal(afterOmitted.unread_done, false);
  assert.equal(afterOmitted.progress, null);
  assert.equal(afterOmitted.supports_transcript, true);
  assert.equal(afterOmitted.cwd, "/repo/octoterm");
  assert.equal(afterOmitted.title, "Implement Phase 2");

  // Subsequent WS agent-event with explicit detail clears unread_done and progress
  applyEvent(m, ev({ state: "working", detail: "Linking" }));
  const afterWorking = m.get(keyOf(ev()));
  assert.equal(afterWorking.detail, "Linking");
  assert.equal(afterWorking.pending, null);
  assert.equal(afterWorking.unread_done, false);
  assert.equal(afterWorking.progress, null);
  assert.equal(afterWorking.supports_transcript, true);
  assert.equal(afterWorking.cwd, "/repo/octoterm");
  assert.equal(afterWorking.title, "Implement Phase 2");

  // Transitioning idle(unread_done) -> idle(omitted unread_done) clears unread_done, and idle suppresses progress
  applyEvent(m, ev({ state: "idle", unread_done: true, progress: 50 }));
  const unreadIdle = m.get(keyOf(ev()));
  assert.equal(unreadIdle.unread_done, true);
  assert.equal(unreadIdle.progress, null);
  assert.equal(unreadIdle.supports_transcript, true);
  assert.equal(unreadIdle.cwd, "/repo/octoterm");
  assert.equal(unreadIdle.title, "Implement Phase 2");

  applyEvent(m, ev({ state: "idle" }));
  const readIdle = m.get(keyOf(ev()));
  assert.equal(readIdle.unread_done, false);
  assert.equal(readIdle.progress, null);
  assert.equal(readIdle.supports_transcript, true);
  assert.equal(readIdle.cwd, "/repo/octoterm");
  assert.equal(readIdle.title, "Implement Phase 2");

  // replaceAll also normalizes unread_done and progress
  replaceAll(m, [
    ev({ agent_session_id: "r1", state: "working", progress: 42.6 }),
    ev({ agent_session_id: "r2", state: "idle", unread_done: true, progress: 80 }),
    ev({ agent_session_id: "r3", state: "working", progress: "50", unread_done: "true" }),
  ]);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r1" }))).progress, 43);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r1" }))).unread_done, false);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r2" }))).progress, null);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r2" }))).unread_done, true);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r3" }))).progress, null);
  assert.equal(m.get(keyOf(ev({ agent_session_id: "r3" }))).unread_done, false);
});

test("normalizeProgress and displayProgress handle 0, 100, malformed values, and idle suppression", () => {
  assert.equal(normalizeProgress(0), 0);
  assert.equal(normalizeProgress(100), 100);
  assert.equal(normalizeProgress(42.6), 43);
  assert.equal(Object.is(normalizeProgress(-0), 0), true);

  for (const bad of [-1, 101, NaN, Infinity, -Infinity, true, false, "50", null, undefined, {}]) {
    assert.equal(normalizeProgress(bad), null, `expected null for ${String(bad)}`);
  }

  assert.equal(displayProgress(ev({ state: "working", progress: 0 })), 0);
  assert.equal(displayProgress(ev({ state: "working", progress: 100 })), 100);
  assert.equal(displayProgress(ev({ state: "thinking", progress: 25 })), 25);
  assert.equal(displayProgress(ev({ state: "waiting", pending: "p1", progress: 75 })), 75);
  assert.equal(displayProgress(ev({ state: "error", progress: 40 })), 40);
  assert.equal(displayProgress(ev({ state: "idle", progress: 50 })), null);
  assert.equal(displayProgress(ev({ state: "idle", unread_done: true, progress: 50 })), null);
  assert.equal(displayProgress(ev({ state: "done", progress: 50 })), null);
});

test("forSession and chatAgentFor rank idle+unread_done above plain idle and below active states", () => {
  assert.equal(agentPriority(ev({ state: "waiting" })), 6);
  assert.equal(agentPriority(ev({ state: "error" })), 5);
  assert.equal(agentPriority(ev({ state: "working" })), 4);
  assert.equal(agentPriority(ev({ state: "thinking" })), 3);
  assert.equal(agentPriority(ev({ state: "idle", unread_done: true })), 2);
  assert.equal(agentPriority(ev({ state: "idle", unread_done: false })), 1);
  assert.equal(agentPriority(ev({ state: "done" })), 0);

  // idle+unread_done beats plain idle in both insertion orders
  for (const order of [
    [
      ev({ agent_session_id: "plain", state: "idle", unread_done: false }),
      ev({ agent_session_id: "unread", state: "idle", unread_done: true }),
    ],
    [
      ev({ agent_session_id: "unread", state: "idle", unread_done: true }),
      ev({ agent_session_id: "plain", state: "idle", unread_done: false }),
    ],
  ]) {
    const m = new Map();
    for (const item of order) applyEvent(m, item);
    assert.equal(forSession(m, 1).agent_session_id, "unread");
  }

  // active states beat idle+unread_done
  for (const activeState of ["thinking", "working", "error", "waiting"]) {
    const m = new Map();
    applyEvent(m, ev({ agent_session_id: "unread", state: "idle", unread_done: true }));
    applyEvent(m, ev({ agent_session_id: "active", state: activeState }));
    assert.equal(forSession(m, 1).agent_session_id, "active");
  }

  // chatAgentFor ranks readable idle+unread_done above readable plain idle and below readable active
  const cm1 = new Map();
  applyEvent(cm1, ev({ agent_session_id: "plain", state: "idle", supports_transcript: true }));
  applyEvent(cm1, ev({ agent_session_id: "unread", state: "idle", unread_done: true, supports_transcript: true }));
  assert.equal(chatAgentFor(cm1, 1).agent_session_id, "unread");

  const cm2 = new Map();
  applyEvent(cm2, ev({ agent_session_id: "unread", state: "idle", unread_done: true, supports_transcript: true }));
  applyEvent(cm2, ev({ agent_session_id: "think", state: "thinking", supports_transcript: true }));
  assert.equal(chatAgentFor(cm2, 1).agent_session_id, "think");

  // readable agent still outranks unreadable active agent
  const cm3 = new Map();
  applyEvent(cm3, ev({ agent_session_id: "osc", state: "working", supports_transcript: false }));
  applyEvent(cm3, ev({ agent_session_id: "claude", state: "idle", unread_done: true, supports_transcript: true }));
  assert.equal(chatAgentFor(cm3, 1).agent_session_id, "claude");
});

test("visual tone, pillStateText, detailText, and stateText format unread_done, 0% progress, and padded details", () => {
  const unread = ev({ state: "idle", unread_done: true });
  const plainIdle = ev({ state: "idle", unread_done: false });
  const workingZero = ev({ state: "working", progress: 0 });
  const workingFull = ev({ state: "working", progress: 100 });

  assert.equal(isUnreadDone(unread), true);
  assert.equal(isUnreadDone(plainIdle), false);
  assert.equal(isUnreadDone(ev({ state: "working", unread_done: true })), false);
  assert.equal(isUnreadDone(ev({ state: "done", unread_done: true })), false);

  assert.equal(agentVisualTone(unread), "unread-done");
  assert.equal(agentVisualTone(plainIdle), "idle");
  assert.equal(agentVisualTone(ev({ state: "working", unread_done: true })), "working");

  assert.notEqual(pillStateText(unread), pillStateText(plainIdle));
  assert.match(pillStateText(workingZero), / 0%$/);
  assert.match(pillStateText(workingFull), / 100%$/);
  assert.equal(pillStateText(ev({ state: "idle", progress: 50 })).includes("50%"), false);

  assert.equal(detailText("  Compiling crates...  "), "Compiling crates...");
  assert.equal(detailText("   "), null);
  assert.equal(detailText(""), null);
  assert.equal(detailText(null), null);
  assert.equal(detailText(undefined), null);

  const paddedPerm = detailText(" permission_prompt ");
  assert.ok(paddedPerm && !paddedPerm.includes("permission_prompt"));

  assert.equal(detailText("toString"), "toString");
  assert.equal(detailText("constructor"), "constructor");
  assert.equal(detailText("valueOf"), "valueOf");
  assert.equal(detailText("__proto__"), "__proto__");

  assert.equal(
    stateText(ev({ state: "working", progress: 0, detail: "  Compiling crates...  " })),
    `${pillStateText(workingZero)} · Compiling crates...`,
  );
  assert.equal(
    stateText(ev({ state: "idle", unread_done: true, detail: "Build succeeded" })),
    `${pillStateText(unread)} · Build succeeded`,
  );
  assert.equal(
    stateText(ev({ state: "idle", unread_done: true, detail: "   " })),
    pillStateText(unread),
  );
});
