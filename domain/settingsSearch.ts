import { matchesSearchQuery } from "./searchMatcher";
import {
  SETTINGS_SEARCH_CATALOG,
  isSettingsEntryAvailableOn,
  resolveSettingsPlatform,
  type SettingsPlatform,
  type SettingsSearchEntry,
  type SettingsTabId,
} from "./settingsSearchCatalog";

export type SettingsSearchTranslator = (key: string) => string;

export type SettingsSearchHit = {
  entry: Omit<SettingsSearchEntry, "tab"> & { tab: SettingsTabId | `host:${string}` };
  label: string;
  description?: string;
  section?: string;
  tabLabel: string;
};

const TAB_LABEL_KEYS: Record<SettingsTabId, string> = {
  application: "settings.tab.application",
  appearance: "settings.tab.appearance",
  terminal: "settings.tab.terminal",
  shortcuts: "settings.tab.shortcuts",
  "file-associations": "settings.tab.sftpFileAssociations",
  ai: "settings.tab.ai",
  sync: "settings.tab.syncCloud",
  system: "settings.tab.system",
  plugins: "settings.tab.plugins",
};

function resolveField(t: SettingsSearchTranslator, key: string | undefined): string | undefined {
  if (!key) return undefined;
  const value = t(key);
  if (!value || value === key) return undefined;
  return value;
}

function resolveLabel(t: SettingsSearchTranslator, entry: SettingsSearchEntry): string {
  const value = t(entry.labelKey);
  return value && value !== entry.labelKey ? value : entry.labelKey;
}

export function buildSettingsSearchHit(
  entry: SettingsSearchEntry,
  t: SettingsSearchTranslator,
): SettingsSearchHit {
  const tabLabelKey = TAB_LABEL_KEYS[entry.tab];
  const tabLabelRaw = t(tabLabelKey);
  return {
    entry,
    label: resolveLabel(t, entry),
    description: resolveField(t, entry.descriptionKey),
    section: resolveField(t, entry.sectionKey),
    tabLabel: tabLabelRaw && tabLabelRaw !== tabLabelKey ? tabLabelRaw : entry.tab,
  };
}

const TD_HOST_NAMES = ["TD Host", "TernDock Host", "terndock.host"];

function hostSearchHits(plugins: readonly NetcattyInstalledPlugin[], zh: boolean): SettingsSearchHit[] {
  const hits: SettingsSearchHit[] = [];
  for (const { id, enabled, manifest } of plugins) {
    const entry = manifest?.main.native;
    if (!manifest || !enabled || entry?.kind !== "host" || entry.api !== 2) continue;
    const tab = ("host:" + id) as SettingsSearchHit["entry"]["tab"];
    const root = tab + "-root";
    const name = manifest.name || id;
    const add = (anchor: string, label: string, keywords: string[], tabLabel = name) => {
      hits.push({ entry: { id: anchor, fallbackAnchorId: anchor === root ? undefined : root, tab, labelKey: label, keywords },
        label, tabLabel });
    };
    const mac = entry.platform?.startsWith("macos-");
    const macShare = ["虚拟屏", "虚拟显示器", "virtual display", "无人值守", "可信设备", "trusted devices",
      "屏幕录制", "辅助功能", "screen recording", "accessibility",
      ...(entry.capabilities.includes("discovery") ? ["局域网发现", "LAN discovery"] : []),
      ...(entry.capabilities.includes("applications") ? ["应用窗口", "远程应用", "app windows", "remote apps"] : [])];
    add(root, name, ["被控端", "Host", name, id, ...(mac ? macShare : []),
      ...(id === "terndock.host" ? TD_HOST_NAMES : []), "共享", "共享屏幕", "屏幕共享", "Sharing", "Screen sharing"], zh ? "被控端" : "Host");
    if (!mac && entry.capabilities.includes("applications")) {
      add(tab + "-applications", zh ? "允许启动的应用" : "Allowed applications",
        ["允许启动的应用", "应用窗口", "远程应用", "allowed applications", "app windows", "application windows", "remote apps"]);
    }
    const drivers = [
      ...(entry.capabilities.includes("virtualDisplays") ? ["虚拟显示器", "虚拟屏", "扩展屏", "virtual display", "IDD"] : []),
      ...(entry.capabilities.includes("gamepad") ? ["手柄", "虚拟手柄", "gamepad", "ViGEmBus"] : []),
      ...(entry.capabilities.includes("microphone") ? ["麦克风", "虚拟音频线", "microphone", "VB-CABLE"] : []),
    ];
    if (drivers.length) add(tab + "-drivers", zh ? "设备与驱动" : "Devices and drivers",
      ["设备与驱动", "驱动", "devices and drivers", ...drivers]);
    if (entry.capabilities.includes("standby")) {
      add(tab + "-standby", zh ? "无人值守" : "Unattended access",
        ["无人值守", "开机待命", "自动待命", "待命服务", "standby service", "unattended access"]);
    }
    add(tab + "-devices", zh ? "已配对设备" : "Paired devices",
      ["已配对设备", "撤销授权", "paired devices", "revoke access"]);
  }
  return hits;
}

export function filterSettingsSearchCatalog(
  query: string,
  t: SettingsSearchTranslator,
  options?: {
    catalog?: readonly SettingsSearchEntry[];
    includePlugins?: boolean;
    hosts?: readonly NetcattyInstalledPlugin[];
    zh?: boolean;
    limit?: number;
    /** Platform whose settings UI will receive the jump; defaults to the host. */
    platform?: SettingsPlatform;
  },
): SettingsSearchHit[] {
  const catalog = options?.catalog ?? SETTINGS_SEARCH_CATALOG;
  const includePlugins = options?.includePlugins ?? true;
  const limit = options?.limit ?? 40;
  const platform = options?.platform ?? resolveSettingsPlatform();
  const trimmed = query.trim();
  const normalized = trimmed.toLowerCase().replace(/\s+/g, " ");

  // An exact product name should never send Enter to a fuzzy proxy-host match.
  if (options?.hosts && TD_HOST_NAMES.some(name => name.toLowerCase() === normalized)) {
    if (!includePlugins || limit <= 0) return [];
    const host = options.hosts.find(plugin => plugin.id === "terndock.host");
    const root = host && hostSearchHits([host], !!options.zh)[0];
    if (root) return [root];
    const manager = catalog.find(entry => entry.id === "plugins-root");
    if (!manager) return [];
    const status = host
      ? (options.zh ? "已停用" : "Disabled")
      : (options.zh ? "未安装" : "Not installed");
    return [{ ...buildSettingsSearchHit(manager, t), label: "TD Host · " + status }];
  }

  const hits: SettingsSearchHit[] = [];
  for (const entry of catalog) {
    if (!includePlugins && entry.tab === "plugins") continue;
    // Platform-gated settings are hidden from search where their anchor is not
    // rendered, so a hit always has a real control to focus.
    if (!isSettingsEntryAvailableOn(entry, platform)) continue;
    const hit = buildSettingsSearchHit(entry, t);
    if (!trimmed) {
      hits.push(hit);
      continue;
    }
    const matched = matchesSearchQuery(
      trimmed,
      hit.label,
      hit.description,
      hit.section,
      hit.tabLabel,
      entry.labelKey,
      ...(entry.keywords ?? []),
    );
    if (matched) hits.push(hit);
  }

  if (includePlugins && options?.hosts?.length && trimmed) {
    for (const hit of hostSearchHits(options.hosts, !!options.zh)) {
      if (matchesSearchQuery(trimmed, hit.label, hit.tabLabel, ...(hit.entry.keywords ?? []))) hits.push(hit);
    }
  }

  if (!trimmed) {
    return hits.slice(0, limit);
  }

  // Prefer label prefix / starts-with style matches first for autocomplete feel.
  const exact = (hit: SettingsSearchHit) => hit.entry.tab.startsWith("host:")
    && [hit.label, ...(hit.entry.keywords ?? [])].some(s => s.toLowerCase() === normalized);
  hits.sort((left, right) => {
    if (exact(left) !== exact(right)) return exact(left) ? -1 : 1;
    const leftLabel = left.label.toLowerCase();
    const rightLabel = right.label.toLowerCase();
    const leftStarts = leftLabel.startsWith(normalized) ? 0 : 1;
    const rightStarts = rightLabel.startsWith(normalized) ? 0 : 1;
    if (leftStarts !== rightStarts) return leftStarts - rightStarts;
    const leftIncludes = leftLabel.includes(normalized) ? 0 : 1;
    const rightIncludes = rightLabel.includes(normalized) ? 0 : 1;
    if (leftIncludes !== rightIncludes) return leftIncludes - rightIncludes;
    return leftLabel.localeCompare(rightLabel);
  });

  return hits.slice(0, limit);
}
