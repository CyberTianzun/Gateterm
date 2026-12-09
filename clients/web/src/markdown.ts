import { Lexer, type Token, type Tokens } from "marked";
import { writeClipboard } from "./clipboard";
import { classifyLink, parseFileLinkTarget, type FileLinkTarget, type MdLinkKind } from "./files";

const MAX_DEPTH = 16;
const MAX_INLINE_DEPTH = 32;
const COPY_FEEDBACK_MS = 1500;

export type { MdLinkKind };
export type MdAlign = "none" | "left" | "center" | "right";

export interface MdRun {
  text: string;
  bold: boolean;
  italic: boolean;
  strikethrough: boolean;
  code: boolean;
  link: string | null;
  linkKind: MdLinkKind;
}

export interface MdListItem {
  checked: boolean | null;
  children: MdBlock[];
}

export interface MdTableCell {
  runs: MdRun[];
}

export type MdBlock =
  | { kind: "heading"; level: number; runs: MdRun[] }
  | { kind: "paragraph"; runs: MdRun[] }
  | { kind: "image"; alt: string; src: string }
  | { kind: "code"; lang: string | null; code: string }
  | { kind: "blockquote"; children: MdBlock[] }
  | { kind: "list"; ordered: boolean; start: number; items: MdListItem[] }
  | { kind: "table"; alignments: MdAlign[]; headers: MdTableCell[]; rows: MdTableCell[][] }
  | { kind: "hr" };

export interface RenderMarkdownOptions {
  copyLabel?: string;
  copiedLabel?: string;
  onCopy?: (code: string) => void | boolean | Promise<void | boolean>;
  onOpenFile?: (target: FileLinkTarget) => void;
  loadLocalImage?: (src: string) => Promise<string | null>;
}

interface ResolvedRenderOptions {
  copyLabel: string;
  copiedLabel: string;
  onCopy: (code: string) => void | boolean | Promise<void | boolean>;
  onOpenFile?: (target: FileLinkTarget) => void;
  loadLocalImage?: (src: string) => Promise<string | null>;
}

interface InlineStyle {
  bold: boolean;
  italic: boolean;
  strikethrough: boolean;
  link: string | null;
  linkKind: MdLinkKind;
  inLink: boolean;
}

const PLAIN_STYLE: InlineStyle = {
  bold: false,
  italic: false,
  strikethrough: false,
  link: null,
  linkKind: "none",
  inLink: false,
};

/** Allow only http:, https:, and mailto: URLs without control characters. */
export function sanitizeLinkUrl(raw: string | undefined): string | null {
  const classified = classifyLink(raw);
  return classified?.kind === "external" ? classified.url : null;
}

function pushRun(runs: MdRun[], next: MdRun): void {
  if (next.text.length === 0) return;
  const prev = runs[runs.length - 1];
  if (
    prev &&
    prev.bold === next.bold &&
    prev.italic === next.italic &&
    prev.strikethrough === next.strikethrough &&
    prev.code === next.code &&
    prev.link === next.link &&
    prev.linkKind === next.linkKind
  ) {
    prev.text += next.text;
  } else {
    runs.push(next);
  }
}

function extractPlainText(tokens: Token[] | undefined, fallback: string, depth = 0): string {
  if (!tokens || tokens.length === 0 || depth >= MAX_INLINE_DEPTH) return fallback;
  let out = "";
  for (const tok of tokens) {
    if (tok.type === "br") out += " ";
    else if (tok.type === "codespan" || tok.type === "escape" || tok.type === "html") out += tok.text;
    else if ("tokens" in tok && Array.isArray(tok.tokens) && tok.tokens.length > 0) {
      const innerFallback = "text" in tok && typeof tok.text === "string" ? tok.text : "";
      out += extractPlainText(tok.tokens, innerFallback, depth + 1);
    } else if ("text" in tok && typeof tok.text === "string") {
      out += tok.text;
    }
  }
  return out || fallback;
}

function makeRun(text: string, style: InlineStyle, code: boolean, link = style.link, linkKind = style.linkKind): MdRun {
  return {
    text,
    bold: style.bold,
    italic: style.italic,
    strikethrough: style.strikethrough,
    code,
    link,
    linkKind,
  };
}

function collectInlineRuns(tokens: Token[], style: InlineStyle, out: MdRun[], depth = 0): void {
  if (depth >= MAX_INLINE_DEPTH) {
    for (const tok of tokens) {
      const fallback = "text" in tok && typeof tok.text === "string" ? tok.text : tok.raw;
      pushRun(out, makeRun(fallback, style, false));
    }
    return;
  }

  for (const tok of tokens) {
    switch (tok.type) {
      case "text": {
        const t = tok as Tokens.Text;
        if (t.tokens && t.tokens.length > 0) {
          collectInlineRuns(t.tokens, style, out, depth + 1);
        } else {
          pushRun(out, makeRun(t.text, style, false));
        }
        break;
      }
      case "escape":
      case "html": {
        pushRun(out, makeRun((tok as Tokens.Escape | Tokens.HTML).text, style, false));
        break;
      }
      case "br": {
        pushRun(out, makeRun("\n", style, false));
        break;
      }
      case "codespan": {
        pushRun(out, makeRun((tok as Tokens.Codespan).text, style, true));
        break;
      }
      case "strong": {
        collectInlineRuns((tok as Tokens.Strong).tokens ?? [], { ...style, bold: true }, out, depth + 1);
        break;
      }
      case "em": {
        collectInlineRuns((tok as Tokens.Em).tokens ?? [], { ...style, italic: true }, out, depth + 1);
        break;
      }
      case "del": {
        collectInlineRuns((tok as Tokens.Del).tokens ?? [], { ...style, strikethrough: true }, out, depth + 1);
        break;
      }
      case "link": {
        const l = tok as Tokens.Link;
        const classified = classifyLink(l.href);
        const link = classified ? classified.url : null;
        const linkKind: MdLinkKind = classified ? classified.kind : "none";
        const nextStyle: InlineStyle = { ...style, link, linkKind, inLink: true };
        if (l.tokens && l.tokens.length > 0) {
          collectInlineRuns(l.tokens, nextStyle, out, depth + 1);
        } else {
          pushRun(out, makeRun(l.text, nextStyle, false));
        }
        break;
      }
      case "image": {
        const img = tok as Tokens.Image;
        const alt = extractPlainText(img.tokens, img.text);
        const classified = classifyLink(img.href);
        const label = alt || classified?.url || "image";
        const link = style.inLink ? style.link : (classified?.url ?? null);
        const linkKind: MdLinkKind = style.inLink ? style.linkKind : (classified?.kind ?? "none");
        pushRun(out, makeRun(`[${label}]`, style, false, link, linkKind));
        break;
      }
      case "space":
      case "checkbox":
        break;
      default: {
        if ("tokens" in tok && Array.isArray(tok.tokens) && tok.tokens.length > 0) {
          collectInlineRuns(tok.tokens, style, out, depth + 1);
        } else if ("text" in tok && typeof tok.text === "string") {
          pushRun(out, makeRun(tok.text, style, false));
        } else if (tok.raw) {
          pushRun(out, makeRun(tok.raw, style, false));
        }
      }
    }
  }
}

function flattenInline(tokens: Token[] | undefined): MdRun[] {
  if (!tokens || tokens.length === 0) return [];
  const runs: MdRun[] = [];
  collectInlineRuns(tokens, PLAIN_STYLE, runs);
  return runs;
}

/**
 * Promotes a paragraph containing solely a single local-file image (optionally
 * surrounded by whitespace) into an independent `MdBlock` of kind `"image"`,
 * matching `crates/client-core/src/markdown.rs`. External `http(s)://` images
 * are NEVER promoted so they are never auto-fetched.
 */
function findStandaloneLocalImage(tokens: Token[] | undefined): { alt: string; src: string } | null {
  if (!tokens || tokens.length === 0) return null;
  let found: { alt: string; src: string } | null = null;

  const visit = (list: Token[], depth: number): boolean => {
    if (depth >= MAX_INLINE_DEPTH) return false;
    for (const tok of list) {
      switch (tok.type) {
        case "space":
        case "checkbox":
          continue;
        case "text": {
          const t = tok as Tokens.Text;
          if (t.tokens && t.tokens.length > 0) {
            if (!visit(t.tokens, depth + 1)) return false;
          } else if (t.text.trim().length > 0) {
            return false;
          }
          break;
        }
        case "strong":
        case "em":
        case "del": {
          const inner = (tok as Tokens.Strong | Tokens.Em | Tokens.Del).tokens ?? [];
          if (!visit(inner, depth + 1)) return false;
          break;
        }
        case "image": {
          if (found !== null) return false;
          const img = tok as Tokens.Image;
          const classified = classifyLink(img.href);
          if (!classified || classified.kind !== "local-file") return false;
          found = {
            alt: extractPlainText(img.tokens, img.text),
            src: classified.url,
          };
          break;
        }
        default:
          return false;
      }
    }
    return true;
  };

  return visit(tokens, 0) ? found : null;
}

function buildParagraphOrImageBlock(tokens: Token[] | undefined): MdBlock | null {
  const standalone = findStandaloneLocalImage(tokens);
  if (standalone) {
    return { kind: "image", alt: standalone.alt, src: standalone.src };
  }
  const runs = flattenInline(tokens);
  return runs.length > 0 ? { kind: "paragraph", runs } : null;
}

function mapAlign(align: "left" | "center" | "right" | null): MdAlign {
  return align === "left" || align === "center" || align === "right" ? align : "none";
}

function parseLeafBlock(tok: Token, out: MdBlock[]): boolean {
  switch (tok.type) {
    case "space":
    case "def":
    case "checkbox":
      return true;
    case "hr":
      out.push({ kind: "hr" });
      return true;
    case "heading": {
      const h = tok as Tokens.Heading;
      const level = Math.min(6, Math.max(1, h.depth));
      out.push({ kind: "heading", level, runs: flattenInline(h.tokens) });
      return true;
    }
    case "paragraph": {
      const p = tok as Tokens.Paragraph;
      const block = buildParagraphOrImageBlock(p.tokens);
      if (block) out.push(block);
      return true;
    }
    case "code": {
      const c = tok as Tokens.Code;
      const lang = c.lang?.trim().split(/\s+/)[0] || null;
      out.push({ kind: "code", lang, code: c.text });
      return true;
    }
    case "html": {
      const rawText = (tok as Tokens.HTML).text.replace(/\n+$/, "");
      if (rawText.length > 0) {
        out.push({ kind: "paragraph", runs: [makeRun(rawText, PLAIN_STYLE, false)] });
      }
      return true;
    }
    case "table": {
      const t = tok as Tokens.Table;
      out.push({
        kind: "table",
        alignments: t.align.map(mapAlign),
        headers: t.header.map((cell) => ({ runs: flattenInline(cell.tokens) })),
        rows: t.rows.map((row) => row.map((cell) => ({ runs: flattenInline(cell.tokens) }))),
      });
      return true;
    }
    default:
      return false;
  }
}

function isInlineToken(tok: Token): boolean {
  if (tok.type === "html") return !(tok as Tokens.HTML).block;
  return (
    tok.type === "text" ||
    tok.type === "escape" ||
    tok.type === "br" ||
    tok.type === "codespan" ||
    tok.type === "strong" ||
    tok.type === "em" ||
    tok.type === "del" ||
    tok.type === "link" ||
    tok.type === "image"
  );
}

/** Iteratively flatten containers past MAX_DEPTH so deep nesting never stack-overflows. */
function flattenDeepTokens(tokens: Token[], out: MdBlock[]): void {
  const stack: Token[] = [];
  for (let i = tokens.length - 1; i >= 0; i--) stack.push(tokens[i]);

  while (stack.length > 0) {
    const tok = stack.pop()!;
    if (tok.type === "blockquote") {
      const inner = (tok as Tokens.Blockquote).tokens ?? [];
      for (let i = inner.length - 1; i >= 0; i--) stack.push(inner[i]);
      continue;
    }
    if (tok.type === "list") {
      const items = (tok as Tokens.List).items;
      for (let i = items.length - 1; i >= 0; i--) {
        const inner = items[i].tokens;
        for (let j = inner.length - 1; j >= 0; j--) stack.push(inner[j]);
      }
      continue;
    }
    if (parseLeafBlock(tok, out)) continue;
    if (isInlineToken(tok)) {
      const block = buildParagraphOrImageBlock([tok]);
      if (block) out.push(block);
    }
  }
}

function parseListItem(item: Tokens.ListItem, depth: number): MdListItem {
  const children: MdBlock[] = [];
  let pendingInline: Token[] = [];

  const flushInline = () => {
    if (pendingInline.length === 0) return;
    const block = buildParagraphOrImageBlock(pendingInline);
    pendingInline = [];
    if (block) children.push(block);
  };

  for (const tok of item.tokens) {
    if (tok.type === "checkbox" || tok.type === "space") continue;
    if (isInlineToken(tok)) {
      if (tok.type === "text" && (tok as Tokens.Text).tokens?.length) {
        pendingInline.push(...(tok as Tokens.Text).tokens!);
      } else {
        pendingInline.push(tok);
      }
      continue;
    }
    flushInline();
    parseBlockTokens([tok], depth, children);
  }
  flushInline();

  return {
    checked: item.task ? Boolean(item.checked) : null,
    children,
  };
}

function parseBlockTokens(tokens: Token[], depth: number, out: MdBlock[]): void {
  if (depth >= MAX_DEPTH - 1) {
    flattenDeepTokens(tokens, out);
    return;
  }

  for (const tok of tokens) {
    if (parseLeafBlock(tok, out)) continue;

    if (tok.type === "blockquote") {
      const children: MdBlock[] = [];
      parseBlockTokens((tok as Tokens.Blockquote).tokens ?? [], depth + 1, children);
      out.push({ kind: "blockquote", children });
      continue;
    }

    if (tok.type === "list") {
      const list = tok as Tokens.List;
      out.push({
        kind: "list",
        ordered: list.ordered,
        start: typeof list.start === "number" ? list.start : 1,
        items: list.items.map((item) => parseListItem(item, depth + 1)),
      });
      continue;
    }

    if (isInlineToken(tok)) {
      const block = buildParagraphOrImageBlock([tok]);
      if (block) out.push(block);
    }
  }
}

/** Parse CommonMark + GFM text into a pure, DOM-free MdBlock tree. */
export function parseMarkdown(text: string): MdBlock[] {
  if (!text) return [];
  const tokens = Lexer.lex(text, { gfm: true, breaks: true });
  const out: MdBlock[] = [];
  parseBlockTokens(tokens, 0, out);
  return out;
}

function appendTextWithBreaks(parent: Node, text: string): void {
  if (!text.includes("\n")) {
    parent.appendChild(document.createTextNode(text));
    return;
  }
  const parts = text.split("\n");
  for (let i = 0; i < parts.length; i++) {
    if (i > 0) parent.appendChild(document.createElement("br"));
    if (parts[i].length > 0) parent.appendChild(document.createTextNode(parts[i]));
  }
}

function setSingleChild(container: HTMLElement, child: Node): void {
  if (typeof container.replaceChildren === "function") {
    container.replaceChildren(child);
  } else {
    container.textContent = "";
    container.appendChild(child);
  }
}

function appendRuns(parent: Node, runs: MdRun[], opts: ResolvedRenderOptions): void {
  let currentKey: string | null = null;
  let currentAnchor: HTMLAnchorElement | null = null;

  for (const run of runs) {
    const classified = run.link ? classifyLink(run.link) : null;
    const effectiveKind: MdLinkKind = classified ? classified.kind : "none";
    const effectiveHref = classified ? classified.url : null;
    const isClickableLocal = effectiveKind === "local-file" && Boolean(opts.onOpenFile);
    const nextKey =
      effectiveHref && (effectiveKind === "external" || isClickableLocal)
        ? `${effectiveKind}\0${effectiveHref}`
        : null;

    if (nextKey !== currentKey) {
      currentKey = nextKey;
      if (effectiveHref && effectiveKind === "external") {
        currentAnchor = document.createElement("a");
        currentAnchor.className = "md-link";
        currentAnchor.setAttribute("href", effectiveHref);
        currentAnchor.setAttribute("target", "_blank");
        currentAnchor.setAttribute("rel", "noopener noreferrer");
        parent.appendChild(currentAnchor);
      } else if (effectiveHref && isClickableLocal) {
        currentAnchor = document.createElement("a");
        currentAnchor.className = "md-link md-file-link";
        currentAnchor.setAttribute("href", "#");
        currentAnchor.setAttribute("data-file-target", effectiveHref);
        currentAnchor.title = effectiveHref;
        const targetHref = effectiveHref;
        currentAnchor.addEventListener("click", (ev) => {
          ev.preventDefault();
          opts.onOpenFile?.(parseFileLinkTarget(targetHref));
        });
        parent.appendChild(currentAnchor);
      } else {
        currentAnchor = null;
      }
    }

    let target: Node = currentAnchor ?? parent;
    if (run.bold) {
      const el = document.createElement("strong");
      target.appendChild(el);
      target = el;
    }
    if (run.italic) {
      const el = document.createElement("em");
      target.appendChild(el);
      target = el;
    }
    if (run.strikethrough) {
      const el = document.createElement("s");
      target.appendChild(el);
      target = el;
    }
    if (run.code) {
      const el = document.createElement("code");
      el.className = "md-code";
      target.appendChild(el);
      target = el;
    }
    appendTextWithBreaks(target, run.text);
  }
}

function renderImageBlock(block: Extract<MdBlock, { kind: "image" }>, opts: ResolvedRenderOptions): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "md-img-wrap";
  const target = parseFileLinkTarget(block.src);
  const altLabel = block.alt || block.src;

  const showFallback = () => {
    if (opts.onOpenFile) {
      const link = document.createElement("a");
      link.className = "md-link md-file-link md-img-fallback";
      link.setAttribute("href", "#");
      link.setAttribute("data-file-target", block.src);
      link.title = block.src;
      link.textContent = `[${altLabel}]`;
      link.addEventListener("click", (ev) => {
        ev.preventDefault();
        opts.onOpenFile?.(target);
      });
      setSingleChild(wrap, link);
    } else {
      const span = document.createElement("span");
      span.className = "md-img-fallback";
      span.title = block.src;
      span.textContent = `[${altLabel}]`;
      setSingleChild(wrap, span);
    }
  };

  showFallback();

  if (opts.loadLocalImage) {
    wrap.classList.add("is-loading");
    void Promise.resolve(opts.loadLocalImage(block.src))
      .then((blobUrl) => {
        wrap.classList.remove("is-loading");
        // Strictly allow only blob: URLs produced by the authenticated local image loader.
        if (!blobUrl || !blobUrl.startsWith("blob:")) {
          return;
        }
        const img = document.createElement("img");
        img.className = "md-img";
        img.src = blobUrl;
        img.alt = altLabel;
        img.decoding = "async";
        img.addEventListener("error", () => {
          showFallback();
        });

        if (opts.onOpenFile) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "md-img-btn";
          btn.title = block.src;
          btn.setAttribute("aria-label", altLabel);
          btn.addEventListener("click", () => {
            opts.onOpenFile?.(target);
          });
          btn.appendChild(img);
          setSingleChild(wrap, btn);
        } else {
          setSingleChild(wrap, img);
        }
      })
      .catch(() => {
        wrap.classList.remove("is-loading");
        showFallback();
      });
  }

  return wrap;
}

function renderCodeBlock(block: Extract<MdBlock, { kind: "code" }>, opts: ResolvedRenderOptions): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "md-pre";

  const head = document.createElement("div");
  head.className = "md-pre-head";

  const lang = document.createElement("span");
  lang.className = "md-pre-lang";
  lang.textContent = block.lang ?? "";

  const copy = document.createElement("button");
  copy.type = "button";
  copy.className = "md-copy";
  copy.textContent = opts.copyLabel;

  let resetTimer: ReturnType<typeof setTimeout> | undefined;
  copy.addEventListener("click", () => {
    void Promise.resolve(opts.onCopy(block.code)).then((result) => {
      if (result === false) return;
      clearTimeout(resetTimer);
      copy.textContent = opts.copiedLabel;
      copy.classList.add("is-copied");
      resetTimer = setTimeout(() => {
        copy.textContent = opts.copyLabel;
        copy.classList.remove("is-copied");
      }, COPY_FEEDBACK_MS);
    });
  });

  head.append(lang, copy);

  const pre = document.createElement("pre");
  const code = document.createElement("code");
  code.textContent = block.code;
  pre.appendChild(code);

  wrap.append(head, pre);
  return wrap;
}

function renderTable(block: Extract<MdBlock, { kind: "table" }>, opts: ResolvedRenderOptions): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "md-table-wrap";
  const table = document.createElement("table");
  table.className = "md-table";

  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  block.headers.forEach((cell, idx) => {
    const th = document.createElement("th");
    th.className = "md-th";
    const align = block.alignments[idx];
    if (align && align !== "none") th.style.textAlign = align;
    appendRuns(th, cell.runs, opts);
    headRow.appendChild(th);
  });
  thead.appendChild(headRow);
  table.appendChild(thead);

  if (block.rows.length > 0) {
    const tbody = document.createElement("tbody");
    for (const row of block.rows) {
      const tr = document.createElement("tr");
      row.forEach((cell, idx) => {
        const td = document.createElement("td");
        td.className = "md-td";
        const align = block.alignments[idx];
        if (align && align !== "none") td.style.textAlign = align;
        appendRuns(td, cell.runs, opts);
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
  }

  wrap.appendChild(table);
  return wrap;
}

function renderTaskMarker(checked: boolean): HTMLSpanElement {
  const box = document.createElement("span");
  box.className = "md-task-box";
  box.textContent = checked ? "[x]" : "[ ]";
  box.setAttribute("aria-hidden", "true");
  return box;
}

function renderBlocks(blocks: MdBlock[], parent: Node, opts: ResolvedRenderOptions, depth = 0): void {
  for (const block of blocks) {
    switch (block.kind) {
      case "heading": {
        const level = Math.min(6, Math.max(1, block.level));
        const h = document.createElement(`h${level}` as "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        h.className = `md-h md-h${level}`;
        const mark = document.createElement("span");
        mark.className = "md-h-mark";
        mark.textContent = "#".repeat(level);
        mark.setAttribute("aria-hidden", "true");
        h.appendChild(mark);
        appendRuns(h, block.runs, opts);
        parent.appendChild(h);
        break;
      }
      case "paragraph": {
        const p = document.createElement("p");
        p.className = "md-p";
        appendRuns(p, block.runs, opts);
        parent.appendChild(p);
        break;
      }
      case "image": {
        parent.appendChild(renderImageBlock(block, opts));
        break;
      }
      case "code": {
        parent.appendChild(renderCodeBlock(block, opts));
        break;
      }
      case "blockquote": {
        if (depth >= MAX_DEPTH - 1) {
          renderBlocks(block.children, parent, opts, depth);
        } else {
          const bq = document.createElement("blockquote");
          bq.className = "md-quote";
          renderBlocks(block.children, bq, opts, depth + 1);
          parent.appendChild(bq);
        }
        break;
      }
      case "list": {
        if (depth >= MAX_DEPTH - 1) {
          for (const item of block.items) renderBlocks(item.children, parent, opts, depth);
          break;
        }
        let list: HTMLOListElement | HTMLUListElement;
        if (block.ordered) {
          const ol = document.createElement("ol");
          if (block.start !== 1) ol.start = block.start;
          list = ol;
        } else {
          list = document.createElement("ul");
        }
        list.className = "md-list";
        for (const item of block.items) {
          const li = document.createElement("li");
          li.className = "md-li";
          if (item.checked !== null) {
            li.classList.add("md-task");
            if (item.checked) li.classList.add("is-done");
            const marker = renderTaskMarker(item.checked);
            const [first, ...rest] = item.children;
            if (first && first.kind === "paragraph") {
              const p = document.createElement("p");
              p.className = "md-p";
              p.appendChild(marker);
              appendRuns(p, first.runs, opts);
              li.appendChild(p);
              renderBlocks(rest, li, opts, depth + 1);
            } else {
              li.appendChild(marker);
              renderBlocks(item.children, li, opts, depth + 1);
            }
          } else {
            renderBlocks(item.children, li, opts, depth + 1);
          }
          list.appendChild(li);
        }
        parent.appendChild(list);
        break;
      }
      case "table": {
        parent.appendChild(renderTable(block, opts));
        break;
      }
      case "hr": {
        const hr = document.createElement("hr");
        hr.className = "md-hr";
        parent.appendChild(hr);
        break;
      }
    }
  }
}

/** Render Markdown text into a DocumentFragment using safe DOM APIs only (no innerHTML). */
export function renderMarkdown(text: string, options?: RenderMarkdownOptions): DocumentFragment {
  const frag = document.createDocumentFragment();
  const blocks = parseMarkdown(text);
  if (blocks.length === 0) return frag;
  const opts: ResolvedRenderOptions = {
    copyLabel: options?.copyLabel ?? "Copy",
    copiedLabel: options?.copiedLabel ?? "Copied",
    onCopy: options?.onCopy ?? writeClipboard,
    onOpenFile: options?.onOpenFile,
    loadLocalImage: options?.loadLocalImage,
  };
  renderBlocks(blocks, frag, opts);
  return frag;
}
