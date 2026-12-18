/**
 * 通用锚定弹出菜单组件:供「新建会话」与「侧边栏/标签栏位置」等弹出菜单共用。
 *
 * - 纯 DOM API 构建,绝不拼 innerHTML(防止配置项名称 XSS)。
 * - 支持可选搜索框(`searchable`),支持前置线性 SVG 图标与选中勾选态。
 * - 视口自适应定位:按钮贴近屏幕下沿(如 bottom 标签栏模式)时自动向上翻转展开。
 * - 全局互斥:打开任一弹出菜单时自动关闭其他已展开的菜单。
 */
import { createIcon, type UiIconName } from "./icons";
import { subscribe } from "./i18n";

export interface PopoverMenuItem<T> {
  value: T;
  label: string;
  detail?: string;
  group?: string;
  icon?: UiIconName;
  active?: boolean;
}

export interface PopoverMenuHost<T> {
  searchable?: boolean;
  align?: "start" | "end";
  maxWidth?: number;
  filterPlaceholder?: () => string;
  filterAriaLabel?: () => string;
  loadingText?: () => string;
  emptyText?: () => string;
  matches?: (item: PopoverMenuItem<T>, query: string) => boolean;
  load(): PopoverMenuItem<T>[] | Promise<PopoverMenuItem<T>[]>;
  pick(value: T): void;
}

const el = <K extends keyof HTMLElementTagNameMap>(
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
};

let activeMenuClose: (() => void) | null = null;

export function mountPopoverMenu<T>(
  anchor: HTMLElement,
  host: PopoverMenuHost<T>,
): { open: () => void; close: () => void; invalidateCache: () => void } {
  const searchable = host.searchable === true;
  const align = host.align ?? (searchable ? "end" : "start");
  const maxWidth = host.maxWidth ?? (searchable ? 340 : 236);

  const menu = el("div", "ns-menu" + (searchable ? "" : " ns-menu-compact"));
  menu.hidden = true;
  menu.setAttribute("role", "menu");
  if (!searchable) {
    menu.tabIndex = -1;
  }

  const filter = searchable ? el("input", "ns-filter") : null;
  if (filter) {
    filter.type = "search";
    menu.appendChild(filter);
  }

  const list = el("div", "ns-list");
  menu.appendChild(list);
  document.body.appendChild(menu);

  let isOpen = false;
  let cached: PopoverMenuItem<T>[] | null = null;
  let generation = 0;
  let shown: PopoverMenuItem<T>[] = [];
  let selected = 0;

  function defaultMatches(item: PopoverMenuItem<T>, q: string): boolean {
    if (!q) return true;
    const hay = `${item.label}\n${item.detail ?? ""}\n${item.group ?? ""}`.toLowerCase();
    return hay.includes(q);
  }

  function render(all: PopoverMenuItem<T>[] | null, syncActiveSelection = false) {
    list.replaceChildren();
    if (all === null) {
      const loading = host.loadingText?.() ?? "";
      if (loading) list.appendChild(el("div", "ns-note", loading));
      shown = [];
      return;
    }
    const q = filter ? filter.value.trim().toLowerCase() : "";
    const matcher = host.matches ?? defaultMatches;
    shown = q ? all.filter((it) => matcher(it, q)) : [...all];
    if (shown.length === 0) {
      const empty = host.emptyText?.() ?? "";
      if (empty) list.appendChild(el("div", "ns-note", empty));
      return;
    }
    if (syncActiveSelection) {
      const activeIdx = shown.findIndex((it) => it.active);
      selected = activeIdx >= 0 ? activeIdx : 0;
    }
    if (selected >= shown.length) selected = shown.length - 1;
    if (selected < 0) selected = 0;

    let group: string | undefined;
    shown.forEach((entry, i) => {
      if (entry.group !== undefined && entry.group !== group) {
        group = entry.group;
        list.appendChild(el("div", "ns-group", group));
      }
      const hasCheck = entry.active !== undefined;
      const item = el(
        "button",
        "ns-item" +
          (i === selected ? " sel" : "") +
          (entry.icon || hasCheck ? " ns-item-row" : "") +
          (entry.active ? " is-active" : ""),
      );
      item.type = "button";
      item.setAttribute("role", hasCheck ? "menuitemradio" : "menuitem");
      if (hasCheck) {
        item.setAttribute("aria-checked", String(Boolean(entry.active)));
      }

      if (entry.icon) {
        const iconWrap = el("span", "ns-item-icon");
        iconWrap.appendChild(createIcon(entry.icon));
        item.appendChild(iconWrap);
      }

      const body = entry.icon || hasCheck ? el("span", "ns-item-body") : item;
      body.appendChild(el("span", "ns-name", entry.label));
      if (entry.detail) {
        body.appendChild(el("span", "ns-detail", entry.detail));
      }
      if (body !== item) {
        item.appendChild(body);
      }

      if (hasCheck) {
        const checkWrap = el("span", "ns-item-check");
        if (entry.active) {
          checkWrap.appendChild(createIcon("check"));
        }
        item.appendChild(checkWrap);
      }

      item.addEventListener("mousemove", () => setSelected(i));
      item.addEventListener("click", () => choose(entry));
      list.appendChild(item);
    });
    scrollSelectedIntoView();
  }

  function setSelected(i: number) {
    if (i === selected) return;
    selected = i;
    const items = list.querySelectorAll(".ns-item");
    items.forEach((n, idx) => n.classList.toggle("sel", idx === selected));
    scrollSelectedIntoView();
  }

  function scrollSelectedIntoView() {
    const node = list.querySelectorAll(".ns-item")[selected];
    node?.scrollIntoView({ block: "nearest" });
  }

  function move(delta: number) {
    if (shown.length === 0) return;
    setSelected((selected + delta + shown.length) % shown.length);
  }

  function choose(entry: PopoverMenuItem<T>) {
    close();
    host.pick(entry.value);
  }

  function place() {
    const rect = anchor.getBoundingClientRect();
    const width = Math.min(maxWidth, window.innerWidth - 16);
    menu.style.width = `${width}px`;

    const rawLeft = align === "end" ? rect.right - width : rect.left;
    menu.style.left = `${Math.max(8, Math.min(rawLeft, window.innerWidth - width - 8))}px`;

    const spaceBelow = window.innerHeight - rect.bottom;
    const spaceAbove = rect.top;
    if (spaceBelow < 220 && spaceAbove > spaceBelow) {
      menu.style.top = "auto";
      menu.style.bottom = `${window.innerHeight - rect.top + 6}px`;
      menu.style.maxHeight = `${Math.max(160, spaceAbove - 24)}px`;
    } else {
      menu.style.bottom = "auto";
      menu.style.top = `${rect.bottom + 6}px`;
      menu.style.maxHeight = `${Math.max(160, spaceBelow - 24)}px`;
    }
  }

  function openMenu() {
    if (isOpen) {
      close();
      return;
    }
    if (activeMenuClose && activeMenuClose !== close) {
      activeMenuClose();
    }
    isOpen = true;
    activeMenuClose = close;
    anchor.setAttribute("aria-expanded", "true");
    const gen = ++generation;
    if (filter) filter.value = "";
    selected = 0;
    menu.hidden = false;
    place();

    const loaded = host.load();
    if (Array.isArray(loaded)) {
      cached = loaded;
      render(loaded, true);
      (filter ?? menu).focus();
    } else {
      render(cached, true);
      (filter ?? menu).focus();
      void loaded.then((all) => {
        if (!isOpen || gen !== generation) return;
        cached = all;
        render(all, !filter || filter.value.trim() === "");
      });
    }
  }

  function close(restoreFocus = true) {
    if (!isOpen) return;
    isOpen = false;
    generation++;
    menu.hidden = true;
    anchor.setAttribute("aria-expanded", "false");
    if (activeMenuClose === close) {
      activeMenuClose = null;
    }
    if (restoreFocus) {
      anchor.focus();
    }
  }

  filter?.addEventListener("input", () => {
    selected = 0;
    render(cached, false);
  });

  menu.addEventListener("keydown", (ev) => {
    switch (ev.key) {
      case "Escape":
        ev.preventDefault();
        close(true);
        break;
      case "ArrowDown":
        ev.preventDefault();
        move(1);
        break;
      case "ArrowUp":
        ev.preventDefault();
        move(-1);
        break;
      case "Enter": {
        ev.preventDefault();
        const entry = shown[selected];
        if (entry) choose(entry);
        break;
      }
      case " ": {
        if (!searchable) {
          ev.preventDefault();
          const entry = shown[selected];
          if (entry) choose(entry);
        }
        break;
      }
    }
  });

  document.addEventListener("pointerdown", (ev) => {
    if (!isOpen) return;
    const target = ev.target as Node;
    if (!menu.contains(target) && !anchor.contains(target)) close(false);
  });

  window.addEventListener("resize", () => {
    if (isOpen) place();
  });

  function applyStaticText() {
    if (!filter) return;
    if (host.filterPlaceholder) filter.placeholder = host.filterPlaceholder();
    if (host.filterAriaLabel) filter.setAttribute("aria-label", host.filterAriaLabel());
  }
  applyStaticText();

  subscribe(() => {
    applyStaticText();
    if (isOpen) {
      const gen = ++generation;
      const refreshed = host.load();
      if (Array.isArray(refreshed)) {
        cached = refreshed;
        render(refreshed, false);
      } else {
        render(cached, false);
        void refreshed.then((all) => {
          if (!isOpen || gen !== generation) return;
          cached = all;
          render(all, false);
        });
      }
    }
  });

  anchor.addEventListener("click", openMenu);

  return {
    open: openMenu,
    close: () => close(true),
    invalidateCache: () => {
      cached = null;
    },
  };
}
