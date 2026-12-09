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
