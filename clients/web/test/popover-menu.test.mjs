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

async function loadCombinedBundle(code) {
  const result = await build({
    stdin: {
      contents: code,
      resolveDir: srcDir,
      loader: "ts",
    },
    bundle: true,
    format: "esm",
    write: false,
  });
  return import(
    `data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString("base64")}`
  );
}

function makePopoverDom(viewportHeight = 800, viewportWidth = 1024) {
  const docListeners = new Map();
  const winListeners = new Map();

  class FakeEl {
    constructor(tag, ns = null) {
      this.tagName = tag.toUpperCase();
      this.namespaceURI = ns;
      this.attributes = new Map();
      this.childNodes = [];
      this.parentNode = null;
      this.listeners = new Map();
      this._text = "";
      this.hidden = false;
      this.type = "";
      this.value = "";
      this.placeholder = "";
      this.style = {};
      this.focused = false;
      this._rect = { top: 20, bottom: 48, left: 12, right: 40, width: 28, height: 28 };
      this.classList = {
        toggle: (cls, force) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          const shouldAdd = force === undefined ? !set.has(cls) : Boolean(force);
          if (shouldAdd) set.add(cls);
          else set.delete(cls);
          this.className = [...set].join(" ");
        },
        contains: (cls) => this.className.split(/\s+/).filter(Boolean).includes(cls),
      };
    }
    set className(v) {
      this._className = String(v);
      this.attributes.set("class", this._className);
    }
    get className() {
      return this._className ?? "";
    }
    set textContent(v) {
      this._text = String(v);
      this.childNodes = [];
    }
    get textContent() {
      return this._text + this.childNodes.map((c) => c.textContent).join("");
    }
    setAttribute(k, v) {
      this.attributes.set(k, String(v));
    }
    getAttribute(k) {
      return this.attributes.get(k) ?? null;
    }
    appendChild(child) {
      if (child && typeof child === "object") child.parentNode = this;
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
      this.append(...nodes);
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    dispatch(type, ev = {}) {
      const event = {
        type,
        target: this,
        defaultPrevented: false,
        preventDefault() {
          this.defaultPrevented = true;
        },
        ...ev,
      };
      for (const fn of this.listeners.get(type) ?? []) fn(event);
      return event;
    }
    contains(node) {
      let cur = node;
      while (cur) {
        if (cur === this) return true;
        cur = cur.parentNode ?? null;
      }
      return false;
    }
    focus() {
      doc.activeElement = this;
      this.focused = true;
    }
    scrollIntoView() {}
    getBoundingClientRect() {
      return this._rect;
    }
    querySelectorAll(selector) {
      const out = [];
      const match = (el) => {
        if (!el || !el.tagName || el.tagName === "#TEXT") return false;
        if (selector.startsWith(".")) {
          return el.classList.contains(selector.slice(1));
        }
        return el.tagName === selector.toUpperCase();
      };
      const walk = (el) => {
        for (const c of el.childNodes ?? []) {
          if (match(c)) out.push(c);
          if (c.childNodes) walk(c);
        }
      };
      walk(this);
      return out;
    }
    querySelector(selector) {
      return this.querySelectorAll(selector)[0] ?? null;
    }
  }

  const body = new FakeEl("body");
  const doc = {
    body,
    activeElement: null,
    createElement: (tag) => new FakeEl(tag, null),
    createElementNS: (ns, tag) => new FakeEl(tag, ns),
    createTextNode: (text) => ({ tagName: "#TEXT", textContent: String(text), childNodes: [] }),
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    dispatch(type, ev = {}) {
      for (const fn of docListeners.get(type) ?? []) fn(ev);
    },
  };
  const win = {
    innerWidth: viewportWidth,
    innerHeight: viewportHeight,
    addEventListener(type, fn) {
      if (!winListeners.has(type)) winListeners.set(type, []);
      winListeners.get(type).push(fn);
    },
  };
  return { doc, win, FakeEl };
}

test("non-searchable popover menu omits filter input, renders icons/active state, and supports keyboard selection", async (t) => {
  const { mountPopoverMenu } = await loadModule("popover-menu.ts");
  const { doc, win } = makePopoverDom(800, 1024);
  const prevDoc = globalThis.document;
  const prevWin = globalThis.window;
  globalThis.document = doc;
  globalThis.window = win;
  t.after(() => {
    globalThis.document = prevDoc;
    globalThis.window = prevWin;
  });

  const anchor = doc.createElement("button");
  doc.body.appendChild(anchor);
  const picked = [];

  mountPopoverMenu(anchor, {
    searchable: false,
    load: () => [
      { value: "left", label: "Dock on left", icon: "sidebar-pin-left", active: true },
      { value: "top", label: "Tabs on top", icon: "sidebar-pin-top", active: false },
    ],
    pick: (val) => picked.push(val),
  });

  anchor.dispatch("click");
  const menu = doc.body.querySelector(".ns-menu");
  assert.ok(menu, "menu mounted into body");
  assert.equal(menu.hidden, false);
  assert.equal(menu.querySelector(".ns-filter"), null, "non-searchable menu has no filter input");

  const items = menu.querySelectorAll(".ns-item");
  assert.equal(items.length, 2);
  assert.equal(items[0].getAttribute("aria-checked"), "true");
  assert.equal(items[1].getAttribute("aria-checked"), "false");
  assert.ok(items[0].querySelector("svg"), "leading icon rendered as SVG");

  // ArrowDown moves selection from active item (0) to item 1, Enter picks it and closes
  menu.dispatch("keydown", { key: "ArrowDown" });
  assert.equal(items[1].classList.contains("sel"), true);
  menu.dispatch("keydown", { key: "Enter" });
  assert.deepEqual(picked, ["top"]);
  assert.equal(menu.hidden, true);
  assert.equal(doc.activeElement, anchor);
});

test("bottom-anchored popover menu flips upward instead of overflowing below viewport", async (t) => {
  const { mountPopoverMenu } = await loadModule("popover-menu.ts");
  const { doc, win } = makePopoverDom(600, 1024);
  const prevDoc = globalThis.document;
  const prevWin = globalThis.window;
  globalThis.document = doc;
  globalThis.window = win;
  t.after(() => {
    globalThis.document = prevDoc;
    globalThis.window = prevWin;
  });

  const anchor = doc.createElement("button");
  anchor._rect = { top: 560, bottom: 588, left: 10, right: 38, width: 28, height: 28 };
  doc.body.appendChild(anchor);

  mountPopoverMenu(anchor, {
    searchable: false,
    load: () => [{ value: "bottom", label: "Tabs on bottom", active: true }],
    pick: () => {},
  });

  anchor.dispatch("click");
  const menu = doc.body.querySelector(".ns-menu");
  assert.equal(menu.style.top, "auto");
  assert.equal(menu.style.bottom, "46px");
});

test("opening a second popover menu automatically closes the first open popover menu", async (t) => {
  const { mountPopoverMenu } = await loadModule("popover-menu.ts");
  const { doc, win } = makePopoverDom(800, 1024);
  const prevDoc = globalThis.document;
  const prevWin = globalThis.window;
  globalThis.document = doc;
  globalThis.window = win;
  t.after(() => {
    globalThis.document = prevDoc;
    globalThis.window = prevWin;
  });

  const btnA = doc.createElement("button");
  const btnB = doc.createElement("button");
  doc.body.append(btnA, btnB);

  mountPopoverMenu(btnA, {
    searchable: false,
    load: () => [{ value: "a", label: "A" }],
    pick: () => {},
  });
  mountPopoverMenu(btnB, {
    searchable: false,
    load: () => [{ value: "b", label: "B" }],
    pick: () => {},
  });

  btnA.dispatch("click");
  const menus = doc.body.querySelectorAll(".ns-menu");
  assert.equal(menus[0].hidden, false);
  assert.equal(menus[1].hidden, true);

  btnB.dispatch("click");
  assert.equal(menus[0].hidden, true);
  assert.equal(menus[1].hidden, false);
});

test("async popover menu refreshes translated items when locale changes while open", async (t) => {
  const { mountPopoverMenu, setLocale } = await loadCombinedBundle(
    'export { mountPopoverMenu } from "./popover-menu"; export { setLocale } from "./i18n";'
  );
  const { doc, win } = makePopoverDom(800, 1024);
  const prevDoc = globalThis.document;
  const prevWin = globalThis.window;
  globalThis.document = doc;
  globalThis.window = win;
  let ctrl = null;
  t.after(() => {
    ctrl?.close();
    setLocale("en");
    globalThis.document = prevDoc;
    globalThis.window = prevWin;
  });

  setLocale("en");
  let lang = "en";
  const btn = doc.createElement("button");
  doc.body.append(btn);

  ctrl = mountPopoverMenu(btn, {
    searchable: false,
    load: async () => [
      {
        value: "shell",
        label: "Shell",
        group: lang === "zh-CN" ? "系统默认" : "Built-in",
      },
    ],
    pick: () => {},
  });

  btn.dispatch("click");
  await new Promise((r) => setTimeout(r, 10));
  const menu = doc.body.querySelector(".ns-menu");
  assert.equal(menu.querySelector(".ns-group").textContent, "Built-in");

  lang = "zh-CN";
  setLocale("zh-CN");
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(menu.querySelector(".ns-group").textContent, "系统默认");
});
