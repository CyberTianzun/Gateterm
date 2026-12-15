import { test } from "node:test";
import assert from "node:assert/strict";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const here = dirname(fileURLToPath(import.meta.url));
const srcDir = join(here, "../src");

async function loadModule(relPath) {
  const result = await build({
    entryPoints: [join(srcDir, relPath)],
    bundle: true,
    format: "esm",
    write: false,
  });
  return import(
    `data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString("base64")}`
  );
}

const filesMod = await loadModule("files.ts");
const viewerMod = await loadModule("file-viewer.ts");

const {
  classifyLink,
  classifyTerminalHyperlink,
  isSafeLocalFileUri,
  parseFileLinkTarget,
  joinSoftWrappedPathInput,
  normalizeManualFileInput,
  resolveManualFilePath,
  FileHistoryStack,
  FileApiError,
  parseFileApiError,
  fetchFileMeta,
  fetchFileContent,
  createFilePreview,
  LocalImageCache,
} = filesMod;
const { createFileViewer } = viewerMod;

function makeResponse({ status = 200, headers = {}, body = "" }) {
  const map = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
  const bytes = typeof body === "string" ? new TextEncoder().encode(body) : body;
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: {
      get(name) {
        return map.get(String(name).toLowerCase()) ?? null;
      },
    },
    async text() {
      return typeof body === "string" ? body : new TextDecoder().decode(bytes);
    },
    async json() {
      const txt = await this.text();
      return JSON.parse(txt);
    },
    async arrayBuffer() {
      return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
    },
  };
}

function makeViewerMockDom() {
  class MockNode {
    constructor(nodeType, tagName = "", ns = null) {
      this.nodeType = nodeType;
      this.tagName = tagName.toUpperCase();
      this.namespaceURI = ns;
      this.childNodes = [];
      this.parentNode = null;
      this.attributes = new Map();
      this.dataset = {};
      this.style = {};
      this.listeners = new Map();
      this._className = "";
      this._text = "";
      this.hidden = false;
      this.disabled = false;
      this.open = false;
      this.title = "";
      this.type = "";
      this.value = "";
      this.placeholder = "";
      this.selectionStart = null;
      this.selectionEnd = null;
      this.scrollIntoViewCalls = [];
      this.focused = false;
      this.isConnected = false;
    }
    set innerHTML(_v) {
      throw new Error("innerHTML must never be used");
    }
    get innerHTML() {
      throw new Error("innerHTML must never be used");
    }
    set className(v) {
      this._className = String(v);
      this.attributes.set("class", this._className);
    }
    get className() {
      return this._className;
    }
    get classList() {
      const self = this;
      const list = () => self._className.split(/\s+/).filter(Boolean);
      return {
        add(...cls) {
          const set = new Set(list());
          for (const c of cls) set.add(c);
          self.className = [...set].join(" ");
        },
        remove(...cls) {
          const set = new Set(list());
          for (const c of cls) set.delete(c);
          self.className = [...set].join(" ");
        },
        toggle(c, force) {
          const has = list().includes(c);
          const want = force === undefined ? !has : Boolean(force);
          if (want) this.add(c);
          else this.remove(c);
          return want;
        },
        contains(c) {
          return list().includes(c);
        },
      };
    }
    set textContent(v) {
      this._text = String(v);
      this.childNodes = [];
    }
    get textContent() {
      if (this.nodeType === 3) return this._text;
      return this._text + this.childNodes.map((c) => c.textContent).join("");
    }
    set src(v) {
      this.setAttribute("src", v);
    }
    get src() {
      return this.getAttribute("src") ?? "";
    }
    set alt(v) {
      this.setAttribute("alt", v);
    }
    get alt() {
      return this.getAttribute("alt") ?? "";
    }
    setAttribute(k, v) {
      this.attributes.set(k, String(v));
      if (k === "class") this._className = String(v);
      if (k.startsWith("data-")) {
        const camel = k.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
        this.dataset[camel] = String(v);
      }
    }
    getAttribute(k) {
      return this.attributes.get(k) ?? null;
    }
    removeAttribute(k) {
      this.attributes.delete(k);
    }
    appendChild(child) {
      if (child.nodeType === 11) {
        for (const c of child.childNodes) this.appendChild(c);
        child.childNodes = [];
        return child;
      }
      child.parentNode = this;
      child.isConnected = this.isConnected || this.tagName === "BODY";
      this.childNodes.push(child);
      return child;
    }
    append(...nodes) {
      for (const n of nodes) {
        this.appendChild(typeof n === "string" ? doc.createTextNode(n) : n);
      }
    }
    replaceChildren(...nodes) {
      this.childNodes = [];
      this._text = "";
      this.append(...nodes);
    }
    remove() {
      if (!this.parentNode) return;
      const idx = this.parentNode.childNodes.indexOf(this);
      if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
      this.parentNode = null;
      this.isConnected = false;
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    removeEventListener(type, fn) {
      const arr = this.listeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx >= 0) arr.splice(idx, 1);
    }
    dispatch(type, ev = {}) {
      const event = {
        target: this,
        currentTarget: this,
        defaultPrevented: false,
        preventDefault() {
          this.defaultPrevented = true;
        },
        stopPropagation() {},
        ...ev,
      };
      for (const fn of [...(this.listeners.get(type) ?? [])]) fn(event);
      return event;
    }
    click() {
      return this.dispatch("click");
    }
    showModal() {
      this.open = true;
    }
    close() {
      if (!this.open) return;
      this.open = false;
      this.dispatch("close");
    }
    focus() {
      this.focused = true;
      doc.activeElement = this;
    }
    select() {
      this.selectionStart = 0;
      this.selectionEnd = String(this.value).length;
    }
    setSelectionRange(start, end) {
      this.selectionStart = start;
      this.selectionEnd = end;
    }
    scrollIntoView(opts) {
      this.scrollIntoViewCalls.push(opts);
    }
    walk(out = []) {
      out.push(this);
      for (const c of this.childNodes) {
        if (typeof c.walk === "function") c.walk(out);
      }
      return out;
    }
    findAll(pred) {
      return this.walk().filter(pred);
    }
    find(pred) {
      return this.findAll(pred)[0] ?? null;
    }
  }

  const body = new MockNode(1, "body");
  body.isConnected = true;
  const doc = {
    body,
    activeElement: null,
    createElement(tag) {
      return new MockNode(1, tag, null);
    },
    createElementNS(ns, tag) {
      return new MockNode(1, tag, ns);
    },
    createTextNode(text) {
      const n = new MockNode(3);
      n._text = String(text);
      return n;
    },
    createDocumentFragment() {
      return new MockNode(11);
    },
  };
  return doc;
}

async function flushMicrotasks(rounds = 8) {
  for (let i = 0; i < rounds; i++) {
    await new Promise((r) => setTimeout(r, 0));
  }
}

/* ---------- 1. Link classification & line anchor parity with Rust Task 3 ---------- */

test("classifyLink matches Rust Task 3 for external, local-file, and rejected targets", () => {
  assert.deepEqual(classifyLink("https://example.com"), { kind: "external", url: "https://example.com" });
  assert.deepEqual(classifyLink("  HTTP://example.com/a "), { kind: "external", url: "HTTP://example.com/a" });
  assert.deepEqual(classifyLink("mailto:a@b.c"), { kind: "external", url: "mailto:a@b.c" });
  assert.equal(classifyLink("https://"), null);
  assert.equal(classifyLink("http://"), null);
  assert.equal(classifyLink("mailto:"), null);

  for (const validLocal of [
    "file:///repo/README.md#L1-L3",
    "file://localhost/tmp/a.png",
    "FILE://LOCALHOST/tmp/a.png",
    "/abs/path.md",
    "C:\\Users\\a\\doc.md",
    "C:\\repo\\src\\main.rs:10-20",
    "C:/Users/a/doc.md#L10",
    "./shot.png",
    "../parent/doc.md",
    "docs/spec.md#L10",
    "docs/设计 #1/截图 01.png",
    "src/main.rs:42:8",
    "screenshot.png",
    "~/.claude/plans/plan.md",
  ]) {
    assert.deepEqual(
      classifyLink(validLocal),
      { kind: "local-file", url: validLocal },
      `expected local-file for ${JSON.stringify(validLocal)}`,
    );
  }

  for (const rejected of [
    "//cdn.example.com/a.js",
    "\\\\evil.com\\share\\a",
    "\\Windows\\win.ini",
    "/\\evil.com/share",
    "file://evil.com/share/a",
    "file://127.0.0.1/etc/passwd",
    "file:////evil.com/share",
    "file://localhost//evil.com/share",
    "file:///%5C%5Cevil.com/share",
    "file:///%5c%5cevil.com/share",
    "file:///%2Fevil.com/share",
    "file:///\\evil.com/share",
    "file:///tmp/a%00b",
    "file:///",
    "file://localhost/",
    "file:/etc/passwd",
    "javascript:alert(1)",
    "JAVASCRIPT:alert(1)",
    "data:text/html,x",
    "vbscript:x",
    "blob:https://example.com/id",
    "about:blank",
    "tel:+123456",
    "ftp://example.com/a",
    "C:relative.txt",
    "#section",
    "?query=1",
    "",
    "   ",
    "docs/a.md\n",
    "docs/a\0b.md",
    "docs/a\x7fb.md",
    "docs/a\u009bb.md",
  ]) {
    assert.equal(classifyLink(rejected), null, `expected null for ${JSON.stringify(rejected)}`);
  }

  assert.equal(isSafeLocalFileUri("file:///repo/a.md"), true);
  assert.equal(isSafeLocalFileUri("file://evil.com/a.md"), false);
  assert.equal(isSafeLocalFileUri("file:///%5C%5Cevil.com/a"), false);
});

test("classifyTerminalHyperlink enforces OSC 8 scheme allowlist, local file:// rules, and 2048-char cap", () => {
  assert.deepEqual(classifyTerminalHyperlink("https://example.com"), {
    kind: "external",
    url: "https://example.com",
  });
  assert.deepEqual(classifyTerminalHyperlink("mailto:u@example.com"), {
    kind: "external",
    url: "mailto:u@example.com",
  });
  assert.deepEqual(classifyTerminalHyperlink("file:///repo/src/main.rs#L10"), {
    kind: "local-file",
    url: "file:///repo/src/main.rs#L10",
  });
  assert.deepEqual(classifyTerminalHyperlink("FILE://localhost/C:/repo/a.md"), {
    kind: "local-file",
    url: "FILE://localhost/C:/repo/a.md",
  });

  const maxOk = "file:///" + "a".repeat(2040);
  assert.equal(maxOk.length, 2048);
  assert.deepEqual(classifyTerminalHyperlink(maxOk), { kind: "local-file", url: maxOk });
  assert.equal(classifyTerminalHyperlink(maxOk + "a"), null);

  for (const blocked of [
    "",
    "docs/relative.md",
    "javascript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "file://evil.com/share/a",
    "file:////evil.com/share",
    "file:///%5C%5Cevil.com/share",
    "file:///tmp/a%00b",
    "https://",
  ]) {
    assert.equal(classifyTerminalHyperlink(blocked), null, `expected blocked OSC 8 URI: ${blocked}`);
  }
});

test("parseFileLinkTarget matches Rust Task 3 line anchor parsing and preserves Windows drives & # in names", () => {
  assert.deepEqual(parseFileLinkTarget("file:///repo/a.rs#L42"), {
    rawPath: "file:///repo/a.rs",
    lineStart: 42,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/a.md#L10-L25"), {
    rawPath: "docs/a.md",
    lineStart: 10,
    lineEnd: 25,
  });
  assert.deepEqual(parseFileLinkTarget("docs/a.md#L10-25"), {
    rawPath: "docs/a.md",
    lineStart: 10,
    lineEnd: 25,
  });
  assert.deepEqual(parseFileLinkTarget("docs/a.md#L10-L10"), {
    rawPath: "docs/a.md",
    lineStart: 10,
    lineEnd: 10,
  });
  assert.deepEqual(parseFileLinkTarget("src/main.rs:42"), {
    rawPath: "src/main.rs",
    lineStart: 42,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("src/main.rs:42:8"), {
    rawPath: "src/main.rs",
    lineStart: 42,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("C:\\repo\\src\\main.rs:10-20"), {
    rawPath: "C:\\repo\\src\\main.rs",
    lineStart: 10,
    lineEnd: 20,
  });
  assert.deepEqual(parseFileLinkTarget("C:\\repo\\src\\main.rs:42:8"), {
    rawPath: "C:\\repo\\src\\main.rs",
    lineStart: 42,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("C:\\repo\\src\\main.rs"), {
    rawPath: "C:\\repo\\src\\main.rs",
    lineStart: null,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/设计 #1/截图 01.png"), {
    rawPath: "docs/设计 #1/截图 01.png",
    lineStart: null,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/设计 #1/a.rs#L42"), {
    rawPath: "docs/设计 #1/a.rs",
    lineStart: 42,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/设计 #1/a.rs:12"), {
    rawPath: "docs/设计 #1/a.rs",
    lineStart: 12,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/a.md#section"), {
    rawPath: "docs/a.md#section",
    lineStart: null,
    lineEnd: null,
  });
  assert.deepEqual(parseFileLinkTarget("docs/a.md#sec:1"), {
    rawPath: "docs/a.md#sec:1",
    lineStart: null,
    lineEnd: null,
  });

  for (const unchanged of [
    "docs/a.md#L0",
    "docs/a.md#L0-L10",
    "docs/a.md#L25-L10",
    "src/main.rs:0",
    "src/main.rs:0:8",
    "src/main.rs:0-10",
    "src/main.rs:20-10",
    "docs/a.md#L99999999999999",
    "C:42",
    "#L42",
    ":42",
  ]) {
    assert.deepEqual(
      parseFileLinkTarget(unchanged),
      { rawPath: unchanged, lineStart: null, lineEnd: null },
      `expected unchanged target for ${JSON.stringify(unchanged)}`,
    );
  }
});

/* ---------- 2. FileHistoryStack ---------- */

test("FileHistoryStack records baseFile from canonicalA, restores prior doc + line anchor on pop, and clears on close", () => {
  const stack = new FileHistoryStack();
  assert.equal(stack.length, 0);
  assert.equal(stack.canGoBack, false);

  stack.push({
    rawPath: "docs/a.md",
    baseCwd: "/repo",
    lineStart: 10,
    lineEnd: 25,
  });
  assert.equal(stack.length, 1);
  assert.equal(stack.canGoBack, false);

  stack.updateCurrent({ canonicalPath: "/repo/docs/a.md", kind: "markdown", name: "a.md" });

  const bEntry = stack.push({ rawPath: "./sub/b.md" });
  assert.equal(stack.length, 2);
  assert.equal(stack.canGoBack, true);
  assert.equal(bEntry.request.baseFile, "/repo/docs/a.md");
  assert.equal(bEntry.request.baseCwd, "/repo");

  stack.updateCurrent({ canonicalPath: "/repo/docs/sub/b.md", kind: "markdown", name: "b.md" });

  const cEntry = stack.push({ rawPath: "../c.rs", lineStart: 42 });
  assert.equal(cEntry.request.baseFile, "/repo/docs/sub/b.md");
  assert.equal(stack.length, 3);

  const backToB = stack.pop();
  assert.equal(backToB?.canonicalPath, "/repo/docs/sub/b.md");
  assert.equal(backToB?.request.baseFile, "/repo/docs/a.md");

  const backToA = stack.pop();
  assert.equal(backToA?.request.rawPath, "docs/a.md");
  assert.equal(backToA?.request.lineStart, 10);
  assert.equal(backToA?.request.lineEnd, 25);
  assert.equal(backToA?.canonicalPath, "/repo/docs/a.md");
  assert.equal(stack.canGoBack, false);
  assert.equal(stack.pop(), null);

  stack.clear();
  assert.equal(stack.length, 0);
  assert.equal(stack.current(), null);
});

/* ---------- 3. parseFileApiError & HTTP helpers ---------- */

test("parseFileApiError distinguishes unsupported_server (non-JSON 404 / 200 text/html) from JSON not_found, 403 forbidden, and 413 too_large", async () => {
  const nonJson404 = await parseFileApiError(
    makeResponse({ status: 404, headers: { "content-type": "text/plain" }, body: "404 Not Found" }),
  );
  assert.ok(nonJson404 instanceof FileApiError);
  assert.equal(nonJson404.code, "unsupported_server");

  const htmlFallback200 = await parseFileApiError(
    makeResponse({
      status: 200,
      headers: { "content-type": "text/html; charset=utf-8" },
      body: "<!doctype html><html><body>SPA</body></html>",
    }),
  );
  assert.equal(htmlFallback200.code, "unsupported_server");

  const jsonNotFound = await parseFileApiError(
    makeResponse({
      status: 404,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "not_found", message: "no such file" }),
    }),
  );
  assert.equal(jsonNotFound.code, "not_found");

  const forbiddenDisabled = await parseFileApiError(
    makeResponse({
      status: 403,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "disabled", message: "files disabled" }),
    }),
  );
  assert.equal(forbiddenDisabled.code, "forbidden");
  assert.equal(forbiddenDisabled.serverCode, "disabled");

  const forbiddenOutside = await parseFileApiError(
    makeResponse({
      status: 403,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "outside_allowed_roots", message: "outside" }),
    }),
  );
  assert.equal(forbiddenOutside.code, "forbidden");
  assert.equal(forbiddenOutside.serverCode, "outside_allowed_roots");

  const forbiddenPerm = await parseFileApiError(
    makeResponse({
      status: 403,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "permission_denied", message: "EACCES" }),
    }),
  );
  assert.equal(forbiddenPerm.code, "forbidden");
  assert.equal(forbiddenPerm.serverCode, "permission_denied");

  const tooLarge = await parseFileApiError(
    makeResponse({
      status: 413,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "too_large", message: "too big", limit: 2097152 }),
    }),
  );
  assert.equal(tooLarge.code, "too_large");
  assert.equal(tooLarge.limit, 2097152);

  const binary415 = await parseFileApiError(
    makeResponse({
      status: 415,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "binary", message: "binary file" }),
    }),
  );
  assert.equal(binary415.code, "binary");
});

test("fetchFileMeta, fetchFileContent, and createFilePreview send Bearer auth, handle older servers, and decode headers", async () => {
  const seen = [];
  const mockFetch = async (url, init) => {
    seen.push({ url, init });
    if (url.startsWith("/api/files/meta")) {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/srv/设计 #1/a.md",
          name: "a.md",
          kind: "markdown",
          mime: "text/markdown; charset=utf-8",
          size: 42,
          modified_at: 1765160000,
          previewable: true,
          reason: null,
        }),
      });
    }
    if (url.startsWith("/api/files/content")) {
      return makeResponse({
        status: 200,
        headers: {
          "content-type": "text/markdown; charset=utf-8",
          "x-gateterm-file-path": "/srv/%E8%AE%BE%E8%AE%A1%20%231/a.md",
          "x-gateterm-file-kind": "markdown",
        },
        body: "# Hello",
      });
    }
    if (url === "/api/files/preview") {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          ticket: "abc123",
          entry_url: "/preview/abc123/report.html",
          path: "/srv/report.html",
          name: "report.html",
          kind: "html",
          expires_in_secs: 600,
        }),
      });
    }
    throw new Error(`unexpected url: ${url}`);
  };

  const meta = await fetchFileMeta("tok-1", { rawPath: "a.md", baseCwd: "/srv", baseFile: "/srv/index.md" }, { fetch: mockFetch });
  assert.equal(meta.path, "/srv/设计 #1/a.md");
  assert.equal(seen[0].init.headers.Authorization, "Bearer tok-1");
  assert.ok(seen[0].url.includes("cwd=%2Fsrv"));
  assert.ok(seen[0].url.includes("base_file=%2Fsrv%2Findex.md"));

  const content = await fetchFileContent("tok-1", { rawPath: "/srv/设计 #1/a.md" }, { fetch: mockFetch });
  assert.equal(content.path, "/srv/设计 #1/a.md");
  assert.equal(content.kind, "markdown");
  assert.equal(new TextDecoder().decode(content.bytes), "# Hello");

  const preview = await createFilePreview("tok-1", { rawPath: "report.html", baseCwd: "/srv" }, { fetch: mockFetch });
  assert.equal(preview.ticket, "abc123");
  assert.equal(preview.entry_url, "/preview/abc123/report.html");
  assert.equal(seen[2].init.method, "POST");
  assert.equal(seen[2].init.headers.Authorization, "Bearer tok-1");

  // Old server returning SPA index.html (200 text/html) on /api/files/meta & /api/files/content -> unsupported_server
  const oldServerFetch = async () =>
    makeResponse({
      status: 200,
      headers: { "content-type": "text/html; charset=utf-8" },
      body: "<!doctype html><title>gateterm</title>",
    });
  await assert.rejects(
    () => fetchFileMeta("tok-1", { rawPath: "a.md" }, { fetch: oldServerFetch }),
    (err) => err instanceof FileApiError && err.code === "unsupported_server",
  );
  await assert.rejects(
    () => fetchFileContent("tok-1", { rawPath: "a.png" }, { fetch: oldServerFetch }),
    (err) => err instanceof FileApiError && err.code === "unsupported_server",
  );
  await assert.rejects(
    () => createFilePreview("tok-1", { rawPath: "a.html" }, { fetch: oldServerFetch }),
    (err) => err instanceof FileApiError && err.code === "unsupported_server",
  );

  // Reject preview response whose entry_url escapes /preview/
  await assert.rejects(
    () =>
      createFilePreview("tok-1", { rawPath: "a.html" }, {
        fetch: async () =>
          makeResponse({
            status: 200,
            headers: { "content-type": "application/json" },
            body: JSON.stringify({
              ticket: "abc",
              entry_url: "javascript:alert(1)",
              path: "/srv/a.html",
              name: "a.html",
              kind: "html",
              expires_in_secs: 600,
            }),
          }),
      }),
    (err) => err instanceof FileApiError && err.code === "unsupported_server",
  );
});

test("LocalImageCache caches Blob URLs, evicts LRU with revokeObjectURL, and revokes all on clear", async () => {
  let seq = 0;
  const revoked = [];
  let fetchCount = 0;
  const cache = new LocalImageCache({
    maxEntries: 2,
    createObjectURL: () => `blob:test/${++seq}`,
    revokeObjectURL: (u) => revoked.push(u),
    fetch: async () => {
      fetchCount++;
      return makeResponse({
        status: 200,
        headers: {
          "content-type": "image/png",
          "x-gateterm-file-kind": "image",
        },
        body: new Uint8Array([137, 80, 78, 71]),
      });
    },
  });

  const u1 = await cache.load("tok", { rawPath: "./1.png", baseCwd: "/repo" });
  const u1Again = await cache.load("tok", { rawPath: "./1.png", baseCwd: "/repo" });
  assert.equal(u1, "blob:test/1");
  assert.equal(u1Again, "blob:test/1");
  assert.equal(fetchCount, 1);

  const u2 = await cache.load("tok", { rawPath: "./2.png", baseCwd: "/repo" });
  assert.equal(u2, "blob:test/2");
  // Evicts oldest (u1) when loading 3rd image
  const u3 = await cache.load("tok", { rawPath: "./3.png", baseCwd: "/repo" });
  assert.equal(u3, "blob:test/3");
  assert.deepEqual(revoked, ["blob:test/1"]);

  cache.clear();
  assert.deepEqual(revoked, ["blob:test/1", "blob:test/2", "blob:test/3"]);
});

/* ---------- 4. Modal File Viewer: HTML refresh ticket, Blob URL cleanup, multi-hop Markdown, Text lines ---------- */

test("createFileViewer HTML preview uses strict sandbox (no allow-same-origin) and Refresh mints a fresh ticket", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  let previewCalls = 0;
  let closedCalled = 0;
  const mockFetch = async (url, init) => {
    if (url.startsWith("/api/files/meta")) {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/repo/docs/report.html",
          name: "report.html",
          kind: "html",
          mime: "text/html; charset=utf-8",
          size: 1024,
          modified_at: 1765160000,
          previewable: true,
          reason: null,
        }),
      });
    }
    if (url === "/api/files/preview") {
      assert.equal(init.method, "POST");
      const reqBody = JSON.parse(init.body);
      assert.equal(reqBody.cwd, "/repo");
      previewCalls++;
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          ticket: `ticket-${previewCalls}`,
          entry_url: `/preview/ticket-${previewCalls}/docs/report.html`,
          path: "/repo/docs/report.html",
          name: "report.html",
          kind: "html",
          expires_in_secs: 600,
        }),
      });
    }
    throw new Error(`unexpected fetch ${url}`);
  };

  const viewer = createFileViewer({
    getToken: () => "tok",
    fetch: mockFetch,
    onClose: () => closedCalled++,
  });

  viewer.open({ rawPath: "docs/report.html", baseCwd: "/repo" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  assert.ok(dialog && dialog.open);
  assert.ok(dialog.classList.contains("file-viewer-modal"));

  const iframe1 = dialog.find((n) => n.tagName === "IFRAME");
  assert.ok(iframe1, "HTML view must mount an iframe");
  assert.equal(iframe1.getAttribute("sandbox"), "allow-scripts allow-forms allow-popups");
  assert.equal(iframe1.getAttribute("sandbox").includes("allow-same-origin"), false);
  assert.equal(iframe1.getAttribute("referrerpolicy"), "no-referrer");
  assert.equal(iframe1.getAttribute("src"), "/preview/ticket-1/docs/report.html");
  assert.equal(previewCalls, 1);

  // Clicking Refresh MUST re-call POST /api/files/preview to mint a fresh ticket
  const refreshBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("fv-refresh"));
  assert.ok(refreshBtn, "Refresh button must exist");
  refreshBtn.click();
  await flushMicrotasks();

  const iframe2 = dialog.find((n) => n.tagName === "IFRAME");
  assert.ok(iframe2);
  assert.equal(previewCalls, 2);
  assert.equal(iframe2.getAttribute("src"), "/preview/ticket-2/docs/report.html");

  // Backdrop click closes modal and cleans up iframe
  dialog.dispatch("click", { target: dialog });
  assert.equal(dialog.open, false);
  assert.equal(closedCalled, 1);
  assert.equal(dialog.find((n) => n.tagName === "IFRAME"), null);
});

test("createFileViewer renders SVG strictly inside <img src='blob:...'> and revokes Blob URLs on switch and close", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  let blobSeq = 0;
  const created = [];
  const revoked = [];
  const mockFetch = async (url) => {
    if (url.startsWith("/api/files/meta")) {
      const isSvg = url.includes("diagram.svg");
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: isSvg ? "/repo/diagram.svg" : "/repo/shot.png",
          name: isSvg ? "diagram.svg" : "shot.png",
          kind: "image",
          mime: isSvg ? "image/svg+xml" : "image/png",
          size: 128,
          modified_at: 1765160000,
          previewable: true,
          reason: null,
        }),
      });
    }
    if (url.startsWith("/api/files/content")) {
      const isSvg = url.includes("diagram.svg");
      return makeResponse({
        status: 200,
        headers: {
          "content-type": isSvg ? "image/svg+xml" : "image/png",
          "x-gateterm-file-kind": "image",
        },
        body: isSvg ? '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>' : new Uint8Array([1, 2, 3]),
      });
    }
    throw new Error(`unexpected fetch ${url}`);
  };

  const viewer = createFileViewer({
    getToken: () => "tok",
    fetch: mockFetch,
    createObjectURL: () => {
      const u = `blob:fv/${++blobSeq}`;
      created.push(u);
      return u;
    },
    revokeObjectURL: (u) => revoked.push(u),
  });

  viewer.open({ rawPath: "diagram.svg", baseCwd: "/repo" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  const body = dialog.find((n) => n.classList.contains("fv-body"));
  const img = body.find((n) => n.tagName === "IMG");
  assert.ok(img, "SVG must be rendered inside <img>");
  assert.equal(img.getAttribute("src"), "blob:fv/1");
  // No inline SVG from file bytes or script tags in body
  assert.equal(body.find((n) => n.tagName === "SCRIPT"), null);
  assert.equal(body.find((n) => n.classList.contains("fv-img-stage"))?.find((n) => n.tagName === "SVG"), null);

  // Switch to another image -> previous Blob URL MUST be revoked
  viewer.open({ rawPath: "shot.png", baseCwd: "/repo" });
  await flushMicrotasks();
  assert.deepEqual(revoked, ["blob:fv/1"]);
  assert.equal(body.find((n) => n.tagName === "IMG")?.getAttribute("src"), "blob:fv/2");

  // Close modal -> active Blob URL MUST be revoked
  viewer.close();
  assert.deepEqual(revoked, ["blob:fv/1", "blob:fv/2"]);
});

test("createFileViewer handles multi-hop Markdown links with baseFile, Back restoration, and text line highlights", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const metaRequests = [];
  const mockFetch = async (url) => {
    const parsedUrl = new URL(url, "http://localhost");
    const reqPath = parsedUrl.searchParams.get("path");
    const reqBaseFile = parsedUrl.searchParams.get("base_file");
    if (parsedUrl.pathname === "/api/files/meta") {
      metaRequests.push({ path: reqPath, baseFile: reqBaseFile });
      if (reqPath === "docs/a.md" || reqPath === "/repo/docs/a.md") {
        return makeResponse({
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            path: "/repo/docs/a.md",
            name: "a.md",
            kind: "markdown",
            mime: "text/markdown; charset=utf-8",
            size: 64,
            modified_at: 1,
            previewable: true,
            reason: null,
          }),
        });
      }
      if (reqPath === "./sub/code.rs" || reqPath === "/repo/docs/sub/code.rs") {
        return makeResponse({
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            path: "/repo/docs/sub/code.rs",
            name: "code.rs",
            kind: "text",
            mime: "text/plain; charset=utf-8",
            size: 64,
            modified_at: 1,
            previewable: true,
            reason: null,
          }),
        });
      }
    }
    if (parsedUrl.pathname === "/api/files/content") {
      if (reqPath === "/repo/docs/a.md") {
        return makeResponse({
          status: 200,
          headers: { "content-type": "text/markdown; charset=utf-8", "x-gateterm-file-kind": "markdown" },
          body: "See [code](./sub/code.rs#L2-L3)",
        });
      }
      if (reqPath === "/repo/docs/sub/code.rs") {
        return makeResponse({
          status: 200,
          headers: { "content-type": "text/plain; charset=utf-8", "x-gateterm-file-kind": "text" },
          body: "line 1\nline 2\nline 3\nline 4\n",
        });
      }
    }
    throw new Error(`unexpected fetch ${url}`);
  };

  const viewer = createFileViewer({ getToken: () => "tok", fetch: mockFetch });
  viewer.open({ rawPath: "docs/a.md", baseCwd: "/repo", lineStart: 5 });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  const backBtn = dialog.find((n) => n.classList.contains("fv-back"));
  assert.equal(backBtn.hidden, true);

  // Click local link inside Markdown modal
  const link = dialog.find((n) => n.tagName === "A" && n.classList.contains("md-file-link"));
  assert.ok(link);
  link.click();
  await flushMicrotasks();

  // Second request MUST pass base_file = canonical path of docs/a.md
  assert.equal(metaRequests[1].path, "./sub/code.rs");
  assert.equal(metaRequests[1].baseFile, "/repo/docs/a.md");
  assert.equal(backBtn.hidden, false);

  // Text view MUST highlight lines 2..=3 and scroll line 2 into center
  const rows = dialog.findAll((n) => n.tagName === "TR" && n.getAttribute("data-line"));
  assert.equal(rows.length, 4);
  assert.equal(rows[0].classList.contains("is-highlighted"), false);
  assert.equal(rows[1].classList.contains("is-highlighted"), true);
  assert.equal(rows[2].classList.contains("is-highlighted"), true);
  assert.equal(rows[3].classList.contains("is-highlighted"), false);
  assert.deepEqual(rows[1].scrollIntoViewCalls, [{ block: "center" }]);

  // Back button MUST restore docs/a.md and hide Back button again
  backBtn.click();
  await flushMicrotasks();
  assert.equal(backBtn.hidden, true);
  assert.equal(dialog.find((n) => n.classList.contains("fv-name"))?.textContent, "a.md");
  assert.equal(dialog.find((n) => n.classList.contains("fv-line-badge"))?.textContent, "L5");
});

test("createFileViewer ignores stale <img> error events after switching files and clears body before revoking Blob URLs", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  let blobSeq = 0;
  const revoked = [];
  const imgMountedAtRevoke = [];
  const mockFetch = async (url) => {
    const parsedUrl = new URL(url, "http://localhost");
    const reqPath = parsedUrl.searchParams.get("path");
    if (parsedUrl.pathname === "/api/files/meta") {
      const isSecond = reqPath.includes("second.png");
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: isSecond ? "/repo/second.png" : "/repo/first.png",
          name: isSecond ? "second.png" : "first.png",
          kind: "image",
          mime: "image/png",
          size: 64,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      });
    }
    if (parsedUrl.pathname === "/api/files/content") {
      return makeResponse({
        status: 200,
        headers: { "content-type": "image/png", "x-gateterm-file-kind": "image" },
        body: new Uint8Array([1, 2, 3]),
      });
    }
    throw new Error(`unexpected fetch ${url}`);
  };

  let bodyRef = null;
  const viewer = createFileViewer({
    getToken: () => "tok",
    fetch: mockFetch,
    createObjectURL: () => `blob:race/${++blobSeq}`,
    revokeObjectURL: (u) => {
      revoked.push(u);
      imgMountedAtRevoke.push(Boolean(bodyRef?.find((n) => n.tagName === "IMG")));
    },
  });

  viewer.open({ rawPath: "first.png", baseCwd: "/repo" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  bodyRef = dialog.find((n) => n.classList.contains("fv-body"));
  const staleImg = bodyRef.find((n) => n.tagName === "IMG");
  assert.ok(staleImg);
  assert.equal(staleImg.getAttribute("src"), "blob:race/1");

  // Navigate to second image: body must be cleared BEFORE blob:race/1 is revoked
  viewer.open({ rawPath: "second.png", baseCwd: "/repo" });
  await flushMicrotasks();
  assert.deepEqual(revoked, ["blob:race/1"]);
  assert.deepEqual(imgMountedAtRevoke, [false]);

  const activeImg = bodyRef.find((n) => n.tagName === "IMG");
  assert.ok(activeImg);
  assert.equal(activeImg.getAttribute("src"), "blob:race/2");

  // Fire a stale error event on the detached first <img>: must NOT revoke blob:race/2 or clobber body
  staleImg.dispatch("error");
  assert.deepEqual(revoked, ["blob:race/1"]);
  assert.equal(bodyRef.find((n) => n.tagName === "IMG")?.getAttribute("src"), "blob:race/2");
  assert.equal(bodyRef.find((n) => n.classList.contains("fv-card")), null);

  // Close modal: body must be cleared BEFORE blob:race/2 is revoked
  viewer.close();
  assert.deepEqual(revoked, ["blob:race/1", "blob:race/2"]);
  assert.deepEqual(imgMountedAtRevoke, [false, false]);
});

test("createFileViewer zooms from actual fitted scale on oversized images and keeps Fit mode on plain clicks", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const mockFetch = async (url) => {
    if (url.startsWith("/api/files/meta")) {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/repo/large.png",
          name: "large.png",
          kind: "image",
          mime: "image/png",
          size: 4096,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      });
    }
    return makeResponse({
      status: 200,
      headers: { "content-type": "image/png", "x-gateterm-file-kind": "image" },
      body: new Uint8Array([1, 2, 3]),
    });
  };

  const viewer = createFileViewer({
    getToken: () => "tok",
    fetch: mockFetch,
    createObjectURL: () => "blob:zoom/1",
    revokeObjectURL: () => {},
  });

  viewer.open({ rawPath: "large.png", baseCwd: "/repo" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  const stage = dialog.find((n) => n.classList.contains("fv-img-stage"));
  const img = stage.find((n) => n.tagName === "IMG");
  const toolbar = dialog.find((n) => n.classList.contains("fv-img-toolbar"));
  const [zoomOutBtn, zoomLabel, zoomInBtn, fitBtn] = toolbar.childNodes;

  // Simulate an oversized 2000px image fitted down to 500px (25% effective scale)
  img.naturalWidth = 2000;
  img.clientWidth = 500;

  // Plain click (pointerdown + pointerup without movement) must keep Fit mode intact
  stage.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
  stage.dispatch("pointerup", { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
  assert.equal(fitBtn.classList.contains("is-active"), true);
  assert.equal(img.classList.contains("is-zoomed"), false);

  // Zoom Out from fitted 25% MUST zoom out to 20% (0.25 / 1.25), NOT jump up to 80%
  zoomOutBtn.click();
  assert.equal(img.classList.contains("is-zoomed"), true);
  assert.equal(zoomLabel.textContent, "20%");
  assert.equal(img.style.transform, "translate(0px, 0px) scale(0.2)");

  // Reset to Fit, then Zoom In from fitted 25% -> 31% (0.25 * 1.25)
  fitBtn.click();
  assert.equal(fitBtn.classList.contains("is-active"), true);
  zoomInBtn.click();
  assert.equal(zoomLabel.textContent, "31%");

  // Reset to Fit, then drag past threshold -> exits Fit at fitted 25% scale without jumping to 100%
  fitBtn.click();
  stage.dispatch("pointerdown", { button: 0, pointerId: 2, clientX: 100, clientY: 100 });
  stage.dispatch("pointermove", { button: 0, pointerId: 2, clientX: 112, clientY: 108 });
  stage.dispatch("pointerup", { button: 0, pointerId: 2, clientX: 112, clientY: 108 });
  assert.equal(img.classList.contains("is-zoomed"), true);
  assert.equal(zoomLabel.textContent, "25%");
  assert.equal(img.style.transform, "translate(12px, 8px) scale(0.25)");

  viewer.close();
});

test("createFileViewer ignores backdrop click when pointerdown originated in shell, while direct backdrop click closes", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const mockFetch = async (url) => {
    if (url.startsWith("/api/files/meta")) {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/repo/notes.txt",
          name: "notes.txt",
          kind: "text",
          mime: "text/plain; charset=utf-8",
          size: 16,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      });
    }
    return makeResponse({
      status: 200,
      headers: { "content-type": "text/plain; charset=utf-8", "x-gateterm-file-kind": "text" },
      body: "hello world\n",
    });
  };

  const viewer = createFileViewer({ getToken: () => "tok", fetch: mockFetch });
  viewer.open({ rawPath: "notes.txt", baseCwd: "/repo" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  const shell = dialog.find((n) => n.classList.contains("fv-shell"));
  assert.equal(dialog.open, true);

  // Dragging text selection from inside shell and releasing on backdrop must NOT close
  shell.dispatch("pointerdown", { target: shell });
  dialog.dispatch("pointerup", { target: dialog });
  dialog.dispatch("click", { target: dialog });
  assert.equal(dialog.open, true);

  // Direct backdrop click (pointerdown on dialog -> pointerup -> click on dialog) MUST close
  dialog.dispatch("pointerdown", { target: dialog });
  dialog.dispatch("pointerup", { target: dialog });
  dialog.dispatch("click", { target: dialog });
  assert.equal(dialog.open, false);
});

test("createFileViewer shows dedicated permissionDenied error message for 403 permission_denied", async (t) => {
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const viewer = createFileViewer({
    getToken: () => "tok",
    fetch: async () =>
      makeResponse({
        status: 403,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "permission_denied", message: "EACCES" }),
      }),
  });

  viewer.open({ rawPath: "/etc/shadow" });
  await flushMicrotasks();

  const dialog = doc.body.find((n) => n.tagName === "DIALOG");
  const title = dialog.find((n) => n.classList.contains("fv-card-title"));
  assert.ok(title);
  assert.match(title.textContent, /permission/i);
  assert.doesNotMatch(title.textContent, /disabled|allowed roots/i);
  viewer.close();
});

/* ---------- 5. Manual open-file-path normalization & pre-validation (Task 2 parity with Rust manual_path.rs) ---------- */

test("normalizeManualFileInput handles POSIX prefix/suffix cleanup and balanced parentheses", () => {
  assert.equal(typeof normalizeManualFileInput, "function");
  assert.deepEqual(normalizeManualFileInput("文件已保存到：/tmp/out/report.html。", "linux"), [
    { rawPath: "/tmp/out/report.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("(见 /tmp/shot (1).png)", "macos"), [
    { rawPath: "/tmp/shot (1).png", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("查看 `/tmp/src/main.rs`:42:8。", "linux"), [
    { rawPath: "/tmp/src/main.rs", lineStart: 42, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("- ./docs/spec.md#L10-L20,", "linux"), [
    { rawPath: "./docs/spec.md", lineStart: 10, lineEnd: 20 },
  ]);
  assert.deepEqual(normalizeManualFileInput("路径: ~/notes/todo.md:", "macos"), [
    { rawPath: "~/notes/todo.md", lineStart: null, lineEnd: null },
  ]);
});

test("normalizeManualFileInput handles Windows drive anchor glued to CJK and double backslash normalization", () => {
  assert.equal(typeof normalizeManualFileInput, "function");
  assert.deepEqual(normalizeManualFileInput("文件保存在D:\\\\online\\\\Octoterm\\\\docs\\\\a.md", "windows"), [
    { rawPath: "D:\\online\\Octoterm\\docs\\a.md", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput('Saved `"C:/Users/admin/a.rs"`:10-20.', "windows"), [
    { rawPath: "C:/Users/admin/a.rs", lineStart: 10, lineEnd: 20 },
  ]);
});

test("joinSoftWrappedPathInput joins soft-wrapped box borders without merging distinct paths", () => {
  assert.equal(typeof joinSoftWrappedPathInput, "function");
  const wrapped = "│ /Users/hiro/very/long/re │\r\n│ port.html                │";
  assert.equal(joinSoftWrappedPathInput(wrapped), "/Users/hiro/very/long/report.html");
  const twoFiles = "/tmp/first.png\n/tmp/second.png";
  assert.equal(joinSoftWrappedPathInput(twoFiles), "/tmp/first.png");
  assert.equal(joinSoftWrappedPathInput("  /tmp/single.png  "), "/tmp/single.png");
  assert.equal(
    joinSoftWrappedPathInput("/Users/hiro/very/long/\n  path/to/report.html"),
    "/Users/hiro/very/long/path/to/report.html",
  );
  assert.deepEqual(
    normalizeManualFileInput("| D:\\online\\Octoterm\\\n| docs\\protocol.md |", "windows"),
    [{ rawPath: "D:\\online\\Octoterm\\docs\\protocol.md", lineStart: null, lineEnd: null }],
  );
  assert.equal(joinSoftWrappedPathInput("/tmp/report.html\nGenerated in 1.2s"), "/tmp/report.html");

  for (const second of [
    "file:///tmp/second.png",
    "~/second.png",
    "~\\second.png",
    "./second.png",
    "../second.png",
    "D:\\second.png",
    "C:/second.png",
  ]) {
    assert.equal(
      joinSoftWrappedPathInput(`/tmp/first.png\n${second}`),
      "/tmp/first.png",
      `should not merge fresh anchor ${JSON.stringify(second)}`,
    );
  }
});

test("normalizeManualFileInput generates at most one whitespace fallback while preserving Program Files", () => {
  assert.equal(typeof normalizeManualFileInput, "function");
  assert.deepEqual(normalizeManualFileInput("/tmp/report.html 已生成完毕", "linux"), [
    { rawPath: "/tmp/report.html 已生成完毕", lineStart: null, lineEnd: null },
    { rawPath: "/tmp/report.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("C:\\Program Files\\App\\out.png (240KB)", "windows"), [
    { rawPath: "C:\\Program Files\\App\\out.png (240KB)", lineStart: null, lineEnd: null },
    { rawPath: "C:\\Program Files\\App\\out.png", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("C:\\Program Files\\app\\out.png (240 KB)", "windows"), [
    { rawPath: "C:\\Program Files\\app\\out.png (240 KB)", lineStart: null, lineEnd: null },
    { rawPath: "C:\\Program Files\\app\\out.png", lineStart: null, lineEnd: null },
  ]);
});

test("normalizeManualFileInput rejects external URLs, remote file URIs, UNC paths, and control chars", () => {
  assert.equal(typeof normalizeManualFileInput, "function");
  for (const bad of [
    "",
    "   ",
    "https://evil.com/a.html",
    "See http://example.com/a.png",
    "mailto:D:/secret",
    "file://evil.com/share/a.txt",
    "file:////evil/share/a.txt",
    "\\\\evil\\share\\a.txt",
    "See \\\\evil\\share\\a.txt",
    "//evil/share/a.txt",
    "See //evil/share/a.txt",
    "https://example.com/?next=file:///etc/passwd",
    "javascript:alert(1)",
    "ftp://evil.com/a.txt",
    "file:///tmp/bad%00.txt",
    "/tmp/bad\0path.txt",
  ]) {
    assert.deepEqual(normalizeManualFileInput(bad, "windows"), [], `expected empty on windows for ${JSON.stringify(bad)}`);
    assert.deepEqual(normalizeManualFileInput(bad, "linux"), [], `expected empty on linux for ${JSON.stringify(bad)}`);
  }
});

test("normalizeManualFileInput handles CJK wrappers, balanced brackets, relative paths, file URIs, and empty serverOs", () => {
  assert.equal(typeof normalizeManualFileInput, "function");
  assert.deepEqual(normalizeManualFileInput("「/tmp/out/report.html」", "linux"), [
    { rawPath: "/tmp/out/report.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("『/tmp/a.md』:15", "linux"), [
    { rawPath: "/tmp/a.md", lineStart: 15, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("See [/app/routes/[id]/page.tsx]", "linux"), [
    { rawPath: "/app/routes/[id]/page.tsx", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("（见 /tmp/结果 (v1).html）", "linux"), [
    { rawPath: "/tmp/结果 (v1).html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("docs/protocol.md:20", "linux"), [
    { rawPath: "docs/protocol.md", lineStart: 20, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("crates\\server\\Cargo.toml", "windows"), [
    { rawPath: "crates\\server\\Cargo.toml", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("文档/方案.md", "linux"), [
    { rawPath: "文档/方案.md", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("结果: E:\\tmp\\report.html:25", ""), [
    { rawPath: "E:\\tmp\\report.html", lineStart: 25, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("Output -> /tmp/out/report.html.", ""), [
    { rawPath: "/tmp/out/report.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("See file:///tmp/report.html#L12.", "linux"), [
    { rawPath: "file:///tmp/report.html", lineStart: 12, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("file:///,", "linux"), []);
  assert.deepEqual(normalizeManualFileInput("..", "linux"), [
    { rawPath: "..", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("modified:\t/tmp/report.html", "linux"), [
    { rawPath: "/tmp/report.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("(见 /tmp/shot (1).png):42", "macos"), [
    { rawPath: "/tmp/shot (1).png", lineStart: 42, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("/Users/me/我的文档/方案 v2.md", "macos"), [
    { rawPath: "/Users/me/我的文档/方案 v2.md", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("C:\\Program Files\\app\\shot (1).png", "windows"), [
    { rawPath: "C:\\Program Files\\app\\shot (1).png", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("`/tmp/a.rs`:42-50。", "linux"), [
    { rawPath: "/tmp/a.rs", lineStart: 42, lineEnd: 50 },
  ]);
  assert.deepEqual(normalizeManualFileInput("/tmp/a.html.", "linux"), [
    { rawPath: "/tmp/a.html", lineStart: null, lineEnd: null },
  ]);
  assert.deepEqual(normalizeManualFileInput("/tmp/a.md，", "linux"), [
    { rawPath: "/tmp/a.md", lineStart: null, lineEnd: null },
  ]);
});

test("resolveManualFilePath rejects empty, external, and UNC inputs with invalid_path without calling fetch", async () => {
  assert.equal(typeof resolveManualFilePath, "function");
  let fetchCalls = 0;
  const neverFetch = async () => {
    fetchCalls++;
    throw new Error("fetch must not be called");
  };

  for (const invalid of ["", "   ", "https://evil.com/a.html", "\\\\evil\\share\\a.txt", "//evil/share/a.txt"]) {
    await assert.rejects(
      () => resolveManualFilePath(invalid, "tok", { serverOs: "windows", baseCwd: "D:\\repo", fetch: neverFetch }),
      (err) => err instanceof FileApiError && err.code === "invalid_path" && err.status === 400,
    );
  }
  assert.equal(fetchCalls, 0);
});

test("resolveManualFilePath resolves primary 200 (including non-previewable binary) in 1 fetch call", async () => {
  assert.equal(typeof resolveManualFilePath, "function");
  const seen = [];
  const mockFetch = async (url) => {
    seen.push(url);
    return makeResponse({
      status: 200,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        path: "/repo/archive.zip",
        name: "archive.zip",
        kind: "binary",
        mime: "application/zip",
        size: 8192,
        modified_at: 1,
        previewable: false,
        reason: "binary",
      }),
    });
  };

  const req = await resolveManualFilePath("Saved `./archive.zip#L3-L9`.", "tok", {
    serverOs: "linux",
    baseCwd: "/repo",
    fetch: mockFetch,
  });
  assert.equal(seen.length, 1);
  assert.deepEqual(req, {
    rawPath: "./archive.zip",
    baseCwd: "/repo",
    lineStart: 3,
    lineEnd: 9,
  });
});

test("resolveManualFilePath retries whitespace fallback once on JSON 404 not_found and resolves fallback on 200", async () => {
  assert.equal(typeof resolveManualFilePath, "function");
  const queriedPaths = [];
  const mockFetch = async (url) => {
    const u = new URL(url, "http://localhost");
    const p = u.searchParams.get("path");
    queriedPaths.push(p);
    if (p === "/tmp/report.html 已生成") {
      return makeResponse({
        status: 404,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "not_found", message: "missing" }),
      });
    }
    if (p === "/tmp/report.html") {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/tmp/report.html",
          name: "report.html",
          kind: "html",
          mime: "text/html; charset=utf-8",
          size: 512,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      });
    }
    throw new Error(`unexpected path: ${p}`);
  };

  const req = await resolveManualFilePath("/tmp/report.html 已生成", "tok", {
    serverOs: "linux",
    baseCwd: "/work",
    fetch: mockFetch,
  });
  assert.deepEqual(queriedPaths, ["/tmp/report.html 已生成", "/tmp/report.html"]);
  assert.deepEqual(req, {
    rawPath: "/tmp/report.html",
    baseCwd: "/work",
    lineStart: null,
    lineEnd: null,
  });

  // If fallback also fails with not_found, rethrow primary not_found; if fallback returns is_directory, throw is_directory
  await assert.rejects(
    () =>
      resolveManualFilePath("/tmp/missing.html 已生成", "tok", {
        serverOs: "linux",
        fetch: async (url) => {
          const p = new URL(url, "http://localhost").searchParams.get("path");
          return makeResponse({
            status: 404,
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ error: "not_found", message: `missing:${p}` }),
          });
        },
      }),
    (err) => err instanceof FileApiError && err.code === "not_found" && err.message === "missing:/tmp/missing.html 已生成",
  );

  await assert.rejects(
    () =>
      resolveManualFilePath("/tmp/dir.html 已生成", "tok", {
        serverOs: "linux",
        fetch: async (url) => {
          const p = new URL(url, "http://localhost").searchParams.get("path");
          if (p === "/tmp/dir.html 已生成") {
            return makeResponse({
              status: 404,
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ error: "not_found", message: "not found" }),
            });
          }
          return makeResponse({
            status: 400,
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ error: "is_directory", message: "target is directory" }),
          });
        },
      }),
    (err) => err instanceof FileApiError && err.code === "is_directory",
  );
});

test("resolveManualFilePath does NOT try fallback on unsupported_server 404, 403 outside_allowed_roots, or 400 is_directory", async () => {
  assert.equal(typeof resolveManualFilePath, "function");

  for (const [resp, expectedCode] of [
    [makeResponse({ status: 404, headers: { "content-type": "text/plain" }, body: "404 Not Found" }), "unsupported_server"],
    [
      makeResponse({
        status: 200,
        headers: { "content-type": "text/html; charset=utf-8" },
        body: "<!doctype html><html>SPA</html>",
      }),
      "unsupported_server",
    ],
    [
      makeResponse({
        status: 403,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "outside_allowed_roots", message: "outside roots" }),
      }),
      "forbidden",
    ],
    [
      makeResponse({
        status: 400,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "is_directory", message: "dir" }),
      }),
      "is_directory",
    ],
  ]) {
    let calls = 0;
    await assert.rejects(
      () =>
        resolveManualFilePath("/tmp/report.html 已生成", "tok", {
          serverOs: "linux",
          fetch: async () => {
            calls++;
            return resp;
          },
        }),
      (err) => err instanceof FileApiError && err.code === expectedCode,
    );
    assert.equal(calls, 1, `expected 1 fetch call for ${expectedCode}`);
  }
});

test("resolveManualFilePath aborts cleanly when opts.signal is aborted during in-flight fetch", async () => {
  assert.equal(typeof resolveManualFilePath, "function");
  const controller = new AbortController();
  let calls = 0;
  const hangingFetch = (_url, init) =>
    new Promise((_resolve, reject) => {
      calls++;
      init.signal.addEventListener("abort", () => {
        const abortErr = new Error("Aborted");
        abortErr.name = "AbortError";
        reject(abortErr);
      });
    });

  const pending = resolveManualFilePath("/tmp/report.html 已生成", "tok", {
    serverOs: "linux",
    signal: controller.signal,
    fetch: hangingFetch,
  });
  controller.abort();

  await assert.rejects(
    () => pending,
    (err) => err instanceof Error && err.name === "AbortError",
  );
  assert.equal(calls, 1);
});

/* ---------- 6. Open File Path Modal (open-path-modal.ts) ---------- */

test("createOpenPathModal pre-fills joined text, renders OS placeholder + baseCwd, and joins multi-line paste at selection range", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  let os = "windows";
  let cwd = "D:\\online\\Octoterm";
  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => os,
    getBaseCwd: () => cwd,
    onResolved: () => {},
  });

  const triggerBtn = doc.createElement("button");
  doc.body.appendChild(triggerBtn);
  triggerBtn.focus();

  modal.open("│ D:\\online\\Octoterm\\out\\ │\r\n│ report.html             │");
  assert.equal(modal.isOpen, true);

  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  assert.ok(dialog && dialog.open);
  const input = dialog.find((n) => n.tagName === "INPUT");
  assert.ok(input);
  assert.equal(input.getAttribute("spellcheck"), "false");
  assert.equal(input.getAttribute("autocomplete"), "off");
  assert.match(input.placeholder, /D:\\|C:\\/i);
  assert.equal(input.value, "D:\\online\\Octoterm\\out\\report.html");
  assert.equal(doc.activeElement, input);
  assert.equal(input.selectionStart, 0);
  assert.equal(input.selectionEnd, input.value.length);

  const cwdCaption = dialog.find((n) => n.classList.contains("open-path-cwd"));
  assert.ok(cwdCaption && !cwdCaption.hidden);
  assert.ok(cwdCaption.textContent.includes("D:\\online\\Octoterm"));

  // Multi-line paste replaces selectionStart..selectionEnd with soft-wrap joined text
  input.value = "See :42";
  input.setSelectionRange(4, 4);
  const pasteEv = input.dispatch("paste", {
    clipboardData: {
      getData(type) {
        return type === "text/plain" ? "/Users/hiro/very/long/\n  path/doc.md" : "";
      },
    },
  });
  assert.equal(pasteEv.defaultPrevented, true);
  assert.equal(input.value, "See /Users/hiro/very/long/path/doc.md:42");

  // Re-opening on POSIX without baseCwd hides caption and updates placeholder
  modal.close();
  assert.equal(modal.isOpen, false);
  assert.equal(doc.activeElement, triggerBtn);

  os = "linux";
  cwd = null;
  modal.open();
  assert.equal(input.value, "");
  assert.match(input.placeholder, /\/tmp\/|docs\//);
  assert.equal(cwdCaption.hidden, true);
  modal.close();
});

test("createOpenPathModal Paste button reads clipboard with graceful denial fallback and Clear button resets input", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  let clipMode = "ok";
  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => "linux",
    getBaseCwd: () => "/repo",
    readClipboardText: async () => {
      if (clipMode === "deny") throw new Error("NotAllowedError");
      return "│ /repo/docs/ │\n│ guide.md    │";
    },
    onResolved: () => {},
  });

  modal.open();
  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  const input = dialog.find((n) => n.tagName === "INPUT");
  const pasteBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-paste"));
  const clearBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-clear"));
  const alertEl = dialog.find((n) => n.getAttribute("role") === "alert");

  assert.ok(pasteBtn && clearBtn && alertEl);
  assert.equal(clearBtn.hidden, true);

  pasteBtn.click();
  await flushMicrotasks();
  assert.equal(input.value, "/repo/docs/guide.md");
  assert.equal(clearBtn.hidden, false);
  assert.equal(alertEl.hidden, true);
  assert.equal(doc.activeElement, input);

  clearBtn.click();
  assert.equal(input.value, "");
  assert.equal(clearBtn.hidden, true);

  // Permission rejection shows graceful inline notice and keeps input focused
  clipMode = "deny";
  pasteBtn.click();
  await flushMicrotasks();
  assert.equal(alertEl.hidden, false);
  assert.match(alertEl.textContent, /Ctrl\+V|剪贴板/);
  assert.equal(doc.activeElement, input);

  // Typing clears inline notice
  input.value = "/tmp/a.md";
  input.dispatch("input");
  assert.equal(alertEl.hidden, true);
  modal.close();
});

test("createOpenPathModal shows inline errors on invalid/failed paths and hands resolved request to onResolved after restoring focus", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const resolved = [];
  let focusAtResolve = null;
  let fetchCalls = 0;
  const mockFetch = async (url) => {
    fetchCalls++;
    const p = new URL(url, "http://localhost").searchParams.get("path");
    if (p === "/etc/shadow") {
      return makeResponse({
        status: 403,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "outside_allowed_roots", message: "outside" }),
      });
    }
    if (p === "/repo/out.html 已生成") {
      return makeResponse({
        status: 404,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ error: "not_found", message: "missing" }),
      });
    }
    if (p === "/repo/out.html") {
      return makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/repo/out.html",
          name: "out.html",
          kind: "html",
          mime: "text/html; charset=utf-8",
          size: 120,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      });
    }
    throw new Error(`unexpected path ${p}`);
  };

  const triggerBtn = doc.createElement("button");
  doc.body.appendChild(triggerBtn);
  triggerBtn.focus();

  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => "linux",
    getBaseCwd: () => "/repo",
    fetch: mockFetch,
    onResolved: (req) => {
      focusAtResolve = doc.activeElement;
      resolved.push(req);
    },
  });

  modal.open("https://evil.com/x.html");
  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  const input = dialog.find((n) => n.tagName === "INPUT");
  const openBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-submit"));
  const alertEl = dialog.find((n) => n.getAttribute("role") === "alert");

  // 1. Invalid URL -> inline error, 0 network calls, modal remains open
  openBtn.click();
  await flushMicrotasks();
  assert.equal(fetchCalls, 0);
  assert.equal(modal.isOpen, true);
  assert.equal(alertEl.hidden, false);
  assert.equal(resolved.length, 0);

  // 2. Editing clears error; 403 outside_allowed_roots shows localized outsideRoots error in modal
  input.value = "/etc/shadow";
  input.dispatch("input");
  assert.equal(alertEl.hidden, true);
  input.dispatch("keydown", { key: "Enter" });
  await flushMicrotasks();
  assert.equal(fetchCalls, 1);
  assert.equal(modal.isOpen, true);
  assert.equal(alertEl.hidden, false);
  assert.match(alertEl.textContent, /allowed roots|白名单/);
  assert.equal(resolved.length, 0);

  // 3. Valid path with trailing prose -> 404 primary + 200 fallback -> closes modal, restores trigger focus, calls onResolved
  input.value = "/repo/out.html 已生成";
  input.dispatch("input");
  openBtn.click();
  await flushMicrotasks();
  assert.equal(modal.isOpen, false);
  assert.equal(focusAtResolve, triggerBtn);
  assert.deepEqual(resolved, [
    {
      rawPath: "/repo/out.html",
      baseCwd: "/repo",
      lineStart: null,
      lineEnd: null,
    },
  ]);
});

test("createOpenPathModal aborts in-flight fetch on close or re-submit and guards stale completions with submitEpoch", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const pendingCalls = [];
  const resolved = [];
  const mockFetch = (url, init) =>
    new Promise((resolve) => {
      pendingCalls.push({ url, signal: init.signal, resolve });
    });

  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => "linux",
    getBaseCwd: () => "/repo",
    fetch: mockFetch,
    onResolved: (req) => resolved.push(req),
  });

  modal.open("/repo/first.md");
  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  const input = dialog.find((n) => n.tagName === "INPUT");
  const openBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-submit"));

  // Submit #1
  openBtn.click();
  assert.equal(openBtn.disabled, true);
  assert.equal(pendingCalls.length, 1);
  assert.equal(pendingCalls[0].signal.aborted, false);

  // Re-submit #2 via Enter on edited input -> aborts #1 immediately
  input.value = "/repo/second.md:12";
  input.dispatch("input");
  input.dispatch("keydown", { key: "Enter" });
  assert.equal(pendingCalls.length, 2);
  assert.equal(pendingCalls[0].signal.aborted, true);
  assert.equal(pendingCalls[1].signal.aborted, false);

  // Stale #1 resolving anyway must NEVER call onResolved or re-enable openBtn prematurely
  pendingCalls[0].resolve(
    makeResponse({
      status: 200,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        path: "/repo/first.md",
        name: "first.md",
        kind: "markdown",
        mime: "text/markdown",
        size: 10,
        modified_at: 1,
        previewable: true,
        reason: null,
      }),
    }),
  );
  await flushMicrotasks();
  assert.equal(resolved.length, 0);
  assert.equal(modal.isOpen, true);
  assert.equal(openBtn.disabled, true);

  // Closing modal aborts #2; stale #2 resolving after close must NEVER call onResolved
  modal.close();
  assert.equal(pendingCalls[1].signal.aborted, true);
  pendingCalls[1].resolve(
    makeResponse({
      status: 200,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        path: "/repo/second.md",
        name: "second.md",
        kind: "markdown",
        mime: "text/markdown",
        size: 10,
        modified_at: 1,
        previewable: true,
        reason: null,
      }),
    }),
  );
  await flushMicrotasks();
  assert.equal(resolved.length, 0);
});

test("createOpenPathModal restores focus synchronously before onResolved and does not steal focus on async dialog close event", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const triggerBtn = doc.createElement("button");
  const viewerFocusTarget = doc.createElement("button");
  doc.body.append(triggerBtn, viewerFocusTarget);
  triggerBtn.focus();

  let focusSeenByViewer = null;
  let onCloseCalls = 0;
  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => "linux",
    fetch: async () =>
      makeResponse({
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          path: "/tmp/a.md",
          name: "a.md",
          kind: "markdown",
          mime: "text/markdown",
          size: 5,
          modified_at: 1,
          previewable: true,
          reason: null,
        }),
      }),
    onClose: () => {
      onCloseCalls++;
    },
    onResolved: () => {
      focusSeenByViewer = doc.activeElement;
      viewerFocusTarget.focus();
    },
  });

  modal.open("/tmp/a.md");
  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  // Simulate HTML Standard HTMLDialogElement.close(): sets open=false synchronously, queues "close" event asynchronously
  dialog.close = function () {
    if (!this.open) return;
    this.open = false;
    setTimeout(() => this.dispatch("close"), 0);
  };

  const openBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-submit"));
  openBtn.click();
  await flushMicrotasks();

  assert.equal(focusSeenByViewer, triggerBtn);
  assert.equal(doc.activeElement, viewerFocusTarget);
  assert.equal(onCloseCalls, 0);
});

test("createOpenPathModal cancels in-flight meta check on edit, clear, paste event, or Paste button and blocks duplicate Enter submits", async (t) => {
  const { createOpenPathModal } = await loadModule("open-path-modal.ts");
  const prevDoc = globalThis.document;
  const doc = makeViewerMockDom();
  globalThis.document = doc;
  t.after(() => {
    globalThis.document = prevDoc;
  });

  const pendingCalls = [];
  const resolved = [];
  let clipboardText = "/repo/from-paste-btn.md:7";
  const mockFetch = (url, init) =>
    new Promise((resolve, reject) => {
      pendingCalls.push({ url, signal: init.signal, resolve, reject });
    });

  const modal = createOpenPathModal({
    getToken: () => "tok",
    getServerOs: () => "linux",
    getBaseCwd: () => "/repo",
    fetch: mockFetch,
    readClipboardText: async () => clipboardText,
    onResolved: (req) => resolved.push(req),
  });

  modal.open("/repo/slow-1.md");
  const dialog = doc.body.find((n) => n.tagName === "DIALOG" && n.classList.contains("open-path-modal"));
  const input = dialog.find((n) => n.tagName === "INPUT");
  const openBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-submit"));
  const clearBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-clear"));
  const pasteBtn = dialog.find((n) => n.tagName === "BUTTON" && n.classList.contains("open-path-paste"));
  const alertEl = dialog.find((n) => n.getAttribute("role") === "alert");

  // 1. Pressing Enter while already submitting must NOT abort or fire a duplicate meta request
  input.dispatch("keydown", { key: "Enter" });
  assert.equal(openBtn.disabled, true);
  assert.equal(pendingCalls.length, 1);
  assert.equal(pendingCalls[0].signal.aborted, false);

  const dupEnter = input.dispatch("keydown", { key: "Enter" });
  assert.equal(dupEnter.defaultPrevented, true);
  openBtn.click();
  assert.equal(pendingCalls.length, 1);
  assert.equal(pendingCalls[0].signal.aborted, false);
  assert.equal(openBtn.disabled, true);

  // 2. Typing (input event) while in-flight immediately aborts #1, re-enables openBtn, and ignores stale 200
  input.value = "/repo/edited.md";
  input.dispatch("input");
  assert.equal(pendingCalls[0].signal.aborted, true);
  assert.equal(openBtn.disabled, false);

  pendingCalls[0].resolve(
    makeResponse({
      status: 200,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        path: "/repo/slow-1.md",
        name: "slow-1.md",
        kind: "markdown",
        mime: "text/markdown",
        size: 10,
        modified_at: 1,
        previewable: true,
        reason: null,
      }),
    }),
  );
  await flushMicrotasks();
  assert.equal(modal.isOpen, true);
  assert.equal(resolved.length, 0);
  assert.equal(alertEl.hidden, true);
  assert.equal(openBtn.disabled, false);

  // Updated path can be submitted immediately; then Clear button while in-flight aborts #2 and ignores stale error
  openBtn.click();
  assert.equal(pendingCalls.length, 2);
  assert.ok(pendingCalls[1].url.includes("path=%2Frepo%2Fedited.md"));
  assert.equal(openBtn.disabled, true);

  clearBtn.click();
  assert.equal(input.value, "");
  assert.equal(pendingCalls[1].signal.aborted, true);
  assert.equal(openBtn.disabled, false);

  pendingCalls[1].resolve(
    makeResponse({
      status: 404,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "not_found", message: "stale missing" }),
    }),
  );
  await flushMicrotasks();
  assert.equal(modal.isOpen, true);
  assert.equal(alertEl.hidden, true);
  assert.equal(resolved.length, 0);

  // 3. Direct paste event while #3 is in-flight aborts #3, re-enables openBtn, and ignores stale network rejection
  input.value = "/repo/slow-3.md";
  input.dispatch("input");
  input.dispatch("keydown", { key: "Enter" });
  assert.equal(pendingCalls.length, 3);
  assert.equal(openBtn.disabled, true);

  input.setSelectionRange(0, input.value.length);
  input.dispatch("paste", {
    clipboardData: {
      getData(type) {
        return type === "text/plain" ? "/repo/pasted/\n  direct.md" : "";
      },
    },
  });
  assert.equal(input.value, "/repo/pasted/direct.md");
  assert.equal(pendingCalls[2].signal.aborted, true);
  assert.equal(openBtn.disabled, false);

  pendingCalls[2].reject(new Error("stale network failure"));
  await flushMicrotasks();
  assert.equal(modal.isOpen, true);
  assert.equal(alertEl.hidden, true);
  assert.equal(resolved.length, 0);

  // 4. Paste button while #4 is in-flight aborts #4, re-enables openBtn, and allows immediate submit of #5
  openBtn.click();
  assert.equal(pendingCalls.length, 4);
  assert.ok(pendingCalls[3].url.includes("path=%2Frepo%2Fpasted%2Fdirect.md"));
  assert.equal(openBtn.disabled, true);

  pasteBtn.click();
  await flushMicrotasks();
  assert.equal(input.value, "/repo/from-paste-btn.md:7");
  assert.equal(pendingCalls[3].signal.aborted, true);
  assert.equal(openBtn.disabled, false);

  pendingCalls[3].resolve(
    makeResponse({
      status: 403,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "outside_allowed_roots", message: "stale forbidden" }),
    }),
  );
  await flushMicrotasks();
  assert.equal(alertEl.hidden, true);
  assert.equal(modal.isOpen, true);

  // Submit #5 succeeds cleanly with the Paste-button path
  input.dispatch("keydown", { key: "Enter" });
  assert.equal(pendingCalls.length, 5);
  assert.ok(pendingCalls[4].url.includes("path=%2Frepo%2Ffrom-paste-btn.md"));
  pendingCalls[4].resolve(
    makeResponse({
      status: 200,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        path: "/repo/from-paste-btn.md",
        name: "from-paste-btn.md",
        kind: "markdown",
        mime: "text/markdown",
        size: 32,
        modified_at: 1,
        previewable: true,
        reason: null,
      }),
    }),
  );
  await flushMicrotasks();
  assert.equal(modal.isOpen, false);
  assert.deepEqual(resolved, [
    {
      rawPath: "/repo/from-paste-btn.md",
      baseCwd: "/repo",
      lineStart: 7,
      lineEnd: null,
    },
  ]);
});
