/**
 * 「新建会话」菜单:一个锚在 + 按钮旁边的弹出菜单,基于通用 `mountPopoverMenu` 构建。
 */
import { type Launcher, providerLabel } from "./launchers";
import { subscribe, t } from "./i18n";
import { mountPopoverMenu, type PopoverMenuItem } from "./popover-menu";

export interface NewSessionHost {
  /** 拉取启动项。每次打开都会调 —— 用户可能刚在 iTerm2 里加了个 profile。 */
  load(): Promise<Launcher[]>;
  pick(launcher: Launcher): void;
}

function toMenuItem(l: Launcher): PopoverMenuItem<Launcher> {
  // 命令预览带上工作目录:两条只差目录的 profile 光看名字分不出来
  const detail = l.cwd ? `${l.detail}  ·  ${l.cwd}` : l.detail;
  return {
    value: l,
    label: l.name,
    detail: detail || undefined,
    group: providerLabel(l.provider),
  };
}

export function mountNewSessionMenu(
  anchor: HTMLElement,
  host: NewSessionHost,
): { open: () => void; close: () => void } {
  let lastLaunchers: Launcher[] | null = null;

  const ctrl = mountPopoverMenu<Launcher>(anchor, {
    searchable: true,
    align: "end",
    maxWidth: 340,
    filterPlaceholder: () => t("ns.filter"),
    filterAriaLabel: () => t("ns.filterAria"),
    loadingText: () => t("ns.loading"),
    emptyText: () => t("ns.noMatch"),
    load: async () => {
      const all = await host.load();
      lastLaunchers = all;
      return all.map(toMenuItem);
    },
    pick: (launcher) => host.pick(launcher),
  });

  // 切语言时连分组名(providerLabel)一起变,缓存里的兜底项文案也过期了,一并清掉
  subscribe(() => {
    if (lastLaunchers?.some((l) => l.id === "fallback:default")) {
      lastLaunchers = null;
      ctrl.invalidateCache();
    }
  });

  return { open: ctrl.open, close: ctrl.close };
}
