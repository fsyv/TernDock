import type { SerialConfig, TerminalSession, WorkspaceNode } from "./models";
import { isBuiltInHostProtocol, isPluginHostProtocol, sanitizePluginConnection } from "./pluginConnection";
import { sanitizeRdpConfig, sanitizeVncConfig } from "./remoteDesktop";
import { normalizeSunshineConfig } from "./sunshine";

/** Only these settings may survive a restart or reopening a closed tab.
 * Session identity, working directories and UI state belong to the caller.
 * Never copy a live session wholesale: it can contain one-shot commands,
 * transport handles and credentials.
 */
export type SessionSnapshotSettings = Pick<TerminalSession,
  | "protocol" | "pluginConnection" | "port" | "moshEnabled" | "etEnabled"
  | "shellType" | "charset" | "serialConfig" | "vncConfig" | "rdpConfig"
  | "sunshineConfig" | "remoteDesktopCompanion" | "localShell" | "localShellArgs"
  | "localShellName" | "localShellIcon" | "localStartDir" | "fontSize"
  | "fontSizeOverride" | "customName" | "requireFreshConnection"
>;

const isRecord = (value: unknown): value is Record<string, unknown> => (
  value !== null && typeof value === "object" && !Array.isArray(value)
);

const isOneOf = <T extends string | number>(
  value: unknown,
  allowed: readonly T[],
): value is T => allowed.includes(value as T);

const sanitizeSerialConfig = (value: unknown): SerialConfig | undefined => {
  if (!isRecord(value)) return undefined;
  const { path, baudRate } = value;
  if (typeof path !== "string" || !path || typeof baudRate !== "number" || !Number.isFinite(baudRate)) return undefined;

  return {
    path,
    baudRate,
    ...(isOneOf(value.dataBits, [5, 6, 7, 8] as const) ? { dataBits: value.dataBits } : {}),
    ...(isOneOf(value.stopBits, [1, 1.5, 2] as const) ? { stopBits: value.stopBits } : {}),
    ...(isOneOf(value.parity, ["none", "even", "odd", "mark", "space"] as const) ? { parity: value.parity } : {}),
    ...(isOneOf(value.flowControl, ["none", "xon/xoff", "rts/cts"] as const) ? { flowControl: value.flowControl } : {}),
    ...(typeof value.localEcho === "boolean" ? { localEcho: value.localEcho } : {}),
    ...(typeof value.lineMode === "boolean" ? { lineMode: value.lineMode } : {}),
    // A missing value identifies a session saved before serial-specific
    // Backspace snapshots existed. Keep it missing so a saved-host session can
    // still pick up its legacy host or group Ctrl+H setting. New sessions
    // always persist an explicit "default" or "ctrl-h" value.
    ...(isOneOf(value.backspaceBehavior, ["default", "ctrl-h"] as const)
      ? { backspaceBehavior: value.backspaceBehavior }
      : {}),
    // Missing value = legacy session saved before byte-oriented backspace
    // existed; the runtime defaults to enabled (byte-oriented deletion).
    ...(typeof value.byteOrientedBackspace === "boolean"
      ? { byteOrientedBackspace: value.byteOrientedBackspace }
      : {}),
  };
};

export function snapshotSessionSettings(
  value: Partial<Record<keyof SessionSnapshotSettings, unknown>>,
): SessionSnapshotSettings {
  const settings: SessionSnapshotSettings = {};
  const { protocol, port, shellType, fontSize } = value;
  if (typeof protocol === "string" && (isBuiltInHostProtocol(protocol) || isPluginHostProtocol(protocol))) {
    settings.protocol = protocol;
  }
  const plugin = sanitizePluginConnection(value.pluginConnection, settings.protocol);
  const serial = sanitizeSerialConfig(value.serialConfig);
  const vnc = sanitizeVncConfig(value.vncConfig);
  const rdp = sanitizeRdpConfig(value.rdpConfig);
  if (plugin) settings.pluginConnection = plugin;
  if (serial) settings.serialConfig = serial;
  if (vnc) settings.vncConfig = vnc;
  if (rdp) settings.rdpConfig = rdp;
  if (protocol === "sunshine" && isRecord(value.sunshineConfig)) {
    settings.sunshineConfig = normalizeSunshineConfig(value.sunshineConfig);
  }
  if (typeof port === "number" && Number.isFinite(port)) settings.port = port;
  if (typeof value.moshEnabled === "boolean") settings.moshEnabled = value.moshEnabled;
  if (typeof value.etEnabled === "boolean") settings.etEnabled = value.etEnabled;
  if (isOneOf(shellType, ["posix", "fish", "powershell", "cmd", "unknown"] as const)) {
    settings.shellType = shellType;
  }
  if (typeof value.charset === "string" && value.charset) settings.charset = value.charset;
  if (value.remoteDesktopCompanion === true) settings.remoteDesktopCompanion = true;
  if (value.requireFreshConnection === true) settings.requireFreshConnection = true;
  if (typeof value.localShell === "string") settings.localShell = value.localShell;
  if (typeof value.localShellName === "string") settings.localShellName = value.localShellName;
  if (typeof value.localShellIcon === "string") settings.localShellIcon = value.localShellIcon;
  if (Array.isArray(value.localShellArgs)) {
    settings.localShellArgs = value.localShellArgs.filter((arg): arg is string => typeof arg === "string");
  }
  if (typeof value.localStartDir === "string" && value.localStartDir) settings.localStartDir = value.localStartDir;
  if (typeof fontSize === "number" && Number.isFinite(fontSize)) settings.fontSize = fontSize;
  if (typeof value.fontSizeOverride === "boolean") settings.fontSizeOverride = value.fontSizeOverride;
  if (typeof value.customName === "string" && value.customName) settings.customName = value.customName;
  return settings;
}

export function uniqueSnapshotIds(values: unknown): string[] {
  if (!Array.isArray(values)) return [];
  return [...new Set(values.filter((id): id is string => typeof id === "string" && id.length > 0))];
}

/** Preserve surviving panes' relative sizes. Empty workspace policy differs by caller. */
export const pruneSnapshotRoot = (node: unknown, validSessionIds: ReadonlySet<string>): WorkspaceNode | null => {
  if (!isRecord(node)) return null;
  if (node.type === "pane") {
    if (typeof node.id !== "string" || typeof node.sessionId !== "string") return null;
    return validSessionIds.has(node.sessionId)
      ? { id: node.id, type: "pane", sessionId: node.sessionId }
      : null;
  }

  if (node.type !== "split" || typeof node.id !== "string" || (node.direction !== "horizontal" && node.direction !== "vertical") || !Array.isArray(node.children)) {
    return null;
  }

  const restoredChildren = node.children
    .map((child, originalIndex) => ({
      child: pruneSnapshotRoot(child, validSessionIds),
      originalIndex,
    }))
    .filter((entry): entry is { child: WorkspaceNode; originalIndex: number } => entry.child !== null);
  const children = restoredChildren.map((entry) => entry.child);

  if (children.length === 0) return null;
  if (children.length === 1) return children[0];

  const rawSizes = Array.isArray(node.sizes) ? node.sizes : undefined;
  const canReuseSizes = rawSizes?.length === node.children.length
    && rawSizes.every((size) => typeof size === "number" && Number.isFinite(size) && size > 0);
  const nextSizes = canReuseSizes
    ? restoredChildren.map(({ originalIndex }) => rawSizes[originalIndex])
    : children.map(() => 1 / children.length);
  const total = nextSizes.reduce((sum, size) => sum + size, 0);

  return {
    id: node.id,
    type: "split",
    direction: node.direction,
    children,
    sizes: Number.isFinite(total) && total > 0 ? nextSizes.map((size) => size / total) : children.map(() => 1 / children.length),
  };
};
