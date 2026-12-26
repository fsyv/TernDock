import type { GroupConfig, Host, ProxyProfile, TerminalSession } from "./models";
import { applyGroupDefaults, resolveGroupDefaults } from "./groupConfig";
import { materializeHostProxyProfile } from "./proxyProfiles";
import { sanitizePluginConnection } from "./pluginConnection";
import { desktopPluginId, desktopPort, desktopPreferences, withNativeDesktop } from "./nativeDesktop";
import { surfaceLabel } from "./desktopSurfaces";
import { resolveHostDefaultLocalShell, type ResolveDefaultLocalShellContext } from "./localShellHost";
import { isRemoteDesktopProtocol, sanitizeRdpConfig, sanitizeVncConfig } from "./remoteDesktop";
import { isValidPort } from "./protocols/builtins";
import { canServeAsSshJumpHost } from "./terminalProtocol";

type LocalOs = Host["os"];

interface ResolveEffectiveHostOptions {
  host: Host;
  groupConfigs: GroupConfig[];
  proxyProfiles: ProxyProfile[];
  validProxyProfileIds?: ReadonlySet<string>;
  /** When provided, saved local hosts with no shell resolve the Settings shell. */
  defaultLocalShell?: ResolveDefaultLocalShellContext;
}

interface ResolveTerminalSessionHostOptions {
  validProxyProfileIds?: ReadonlySet<string>;
  session: TerminalSession;
  hosts: Host[];
  groupConfigs: GroupConfig[];
  proxyProfiles: ProxyProfile[];
  localOs: LocalOs;
  /** When provided, saved local hosts with no shell resolve the Settings shell. */
  defaultLocalShell?: ResolveDefaultLocalShellContext;
}

interface ResolveTerminalChainHostsOptions {
  host: Host | null | undefined;
  hosts: Host[];
  groupConfigs: GroupConfig[];
  proxyProfiles: ProxyProfile[];
  validProxyProfileIds?: ReadonlySet<string>;
}

const resolveSerialBackspaceBehavior = (
  serialConfig: Host["serialConfig"],
): Host["backspaceBehavior"] | null => {
  if (serialConfig?.backspaceBehavior === "ctrl-h") return "ctrl-h";
  if (serialConfig?.backspaceBehavior === "default") return undefined;
  return null;
};

export function resolveEffectiveTerminalHost({
  host,
  groupConfigs,
  proxyProfiles,
  validProxyProfileIds = new Set(proxyProfiles.map((profile) => profile.id)),
  defaultLocalShell,
}: ResolveEffectiveHostOptions): Host {
  const groupDefaults = host.group
    ? resolveGroupDefaults(host.group, groupConfigs, { validProxyProfileIds })
    : {};
  const effectiveHost = materializeHostProxyProfile(
    applyGroupDefaults(host, groupDefaults, { validProxyProfileIds }),
    proxyProfiles,
  );
  return defaultLocalShell
    ? resolveHostDefaultLocalShell(effectiveHost, defaultLocalShell)
    : effectiveHost;
}

const suppressDeviceTypeForShellTransport = (host: Host): Host => {
  if (!host.moshEnabled && !host.etEnabled) return host;
  if (host.deviceType === undefined) return host;
  return { ...host, deviceType: undefined };
};

function buildFallbackHostFromSession(
  session: TerminalSession,
  localOs: LocalOs,
): Host {
  const fallbackProtocol = session.protocol ?? "ssh";
  return {
    id: session.hostId,
    label: session.hostLabel || "Local Terminal",
    hostname: session.hostname || "localhost",
    username: session.username || (fallbackProtocol === "serial" ? "" : "local"),
    port: session.port ?? 22,
    os: fallbackProtocol === "local" ? localOs : "linux",
    group: "",
    tags: [],
    protocol: fallbackProtocol,
    pluginConnection: sanitizePluginConnection(session.pluginConnection, fallbackProtocol),
    moshEnabled: session.moshEnabled,
    etEnabled: session.etEnabled,
    charset: session.charset,
    serialConfig: session.serialConfig,
    backspaceBehavior: session.serialConfig?.backspaceBehavior === "ctrl-h" ? "ctrl-h" : undefined,
    localShell: session.localShell,
    localShellArgs: session.localShellArgs,
    localShellName: session.localShellName,
    localShellIcon: session.localShellIcon,
    localStartDir: session.localStartDir,
  };
}

const sameLocalShellArgs = (
  left: string[] | undefined,
  right: string[] | undefined,
): boolean => {
  const normalizedLeft = left?.length ? left : undefined;
  const normalizedRight = right?.length ? right : undefined;
  if (!normalizedLeft && !normalizedRight) return true;
  if (!normalizedLeft || !normalizedRight || normalizedLeft.length !== normalizedRight.length) {
    return false;
  }
  return normalizedLeft.every((arg, index) => arg === normalizedRight[index]);
};

const matchesSavedLocalLaunchTarget = (
  savedHost: Host,
  overlaid: Pick<Host, "localShell" | "localShellArgs" | "localStartDir">,
): boolean => (
  savedHost.protocol === "local"
  && (overlaid.localShell ?? "") === (savedHost.localShell ?? "")
  && sameLocalShellArgs(overlaid.localShellArgs, savedHost.localShellArgs)
  && (overlaid.localStartDir || "~") === (savedHost.localStartDir || "~")
);

// A local session carries a shell snapshot (shell path, args, name, icon,
// start dir) captured at launch time; the saved host may have been edited
// since. Popup/clone flows must relaunch the session's shell, not the host's
// current one, so overlay the snapshot onto the resolved host. When the saved
// host now targets a different protocol, shell, args, or start directory, drop
// its startup command so a command authored for the edited target cannot run
// inside the old session.
const overlaySessionLocalShell = (
  session: TerminalSession,
  host: Host,
  savedHost: Host,
): Host => {
  if (session.protocol !== "local") return host;
  const localShell = session.localShell ?? host.localShell;
  const localShellArgs = session.localShellArgs ?? host.localShellArgs;
  const localStartDir = session.localStartDir ?? host.localStartDir;
  const keepsSavedStartupCommand = matchesSavedLocalLaunchTarget(savedHost, {
    localShell,
    localShellArgs,
    localStartDir,
  });
  return {
    ...host,
    username: session.username,
    localShell,
    localShellArgs,
    localShellName: session.localShellName ?? host.localShellName,
    localShellIcon: session.localShellIcon ?? host.localShellIcon,
    localStartDir,
    ...(keepsSavedStartupCommand
      ? {}
      : { startupCommand: undefined, startupCommandRunMode: undefined }),
  };
};

// Vault hydration supplies credentials and live preferences. Only the initial
// launch uses the saved default protocol. Reconnects must keep the chosen
// service port, including when a transport reads its own nested config.
function sessionEndpoint(host: Host, session: TerminalSession): Host {
  const { protocol, port } = session;
  if (isRemoteDesktopProtocol(protocol)) {
    const companion = session.remoteDesktopCompanion === true;
    const config = protocol === "rdp" ? host.rdpConfig : host.vncConfig;
    if (!companion && host.protocol === protocol && host.port === port && config?.port === port) {
      return host;
    }
    const endpoint = isValidPort(port) ? { port } : {};
    const base = companion ? host : { ...host, protocol, ...endpoint };
    // Keep the SSH endpoint and credentials on a companion. Direct sessions
    // still pick up live display settings from the host editor.
    if (protocol === "rdp") {
      return { ...base, rdpConfig: sanitizeRdpConfig({
        ...(host.rdpConfig ?? session.rdpConfig),
        ...(companion ? session.rdpConfig : undefined),
        ...endpoint,
      }) };
    }
    return { ...base, vncConfig: sanitizeVncConfig({
      ...(host.vncConfig ?? session.vncConfig),
      ...(companion ? session.vncConfig : undefined),
      ...endpoint,
    }) };
  }
  if (protocol === "sunshine") {
    const config = host.sunshineConfig ?? session.sunshineConfig;
    if (isValidPort(port) && config?.port !== port) {
      return { ...host, sunshineConfig: { ...config, port } };
    }
    return config === host.sunshineConfig ? host : { ...host, sunshineConfig: config };
  }
  if (protocol === "telnet" && isValidPort(port) && host.telnetPort !== port) {
    host = { ...host, telnetPort: port };
  }
  return host.sunshineConfig?.defaultConnect
    ? { ...host, sunshineConfig: { ...host.sunshineConfig, defaultConnect: false } }
    : host;
}

export function resolveTerminalSessionHost({
  session,
  hosts,
  groupConfigs,
  proxyProfiles,
  validProxyProfileIds,
  localOs,
  defaultLocalShell,
}: ResolveTerminalSessionHostOptions): Host {
  const vaultHost = hosts.find((host) => host.id === session.hostId);
  const desktop = desktopPluginId(session);
  if (desktop) {
    // A companion launch from SSH or Sunshine keeps that host's identity,
    // but cannot inherit its credentials, app target, preferences or port.
    const source = vaultHost ?? buildFallbackHostFromSession(session, localOs);
    const port = desktopPort(session);
    return {
      ...withNativeDesktop(source, desktop, port), hostname: session.hostname, port,
      ...((source.hostname !== session.hostname || desktopPluginId(source) !== desktop || desktopPort(source) !== port)
        && { desktopWakeMac: undefined, desktopAutoWake: undefined }),
      ...(session.desktopView && { label: surfaceLabel(source.label || session.hostname, session.desktopView.title) }),
      sunshineConfig: session.desktopView ? session.sunshineConfig
        : desktopPreferences(source, desktop, port, session.sunshineConfig),
    };
  }
  if (!vaultHost) return sessionEndpoint(buildFallbackHostFromSession(session, localOs), session);

  const existingHost = sessionEndpoint(resolveEffectiveTerminalHost({
    host: vaultHost,
    groupConfigs,
    proxyProfiles,
    validProxyProfileIds,
    defaultLocalShell,
  }), session);
  if (isRemoteDesktopProtocol(session.protocol)) return existingHost;

  const protocol = session.protocol ?? existingHost.protocol;
  const pluginConnection = sanitizePluginConnection(session.pluginConnection, protocol)
    ?? sanitizePluginConnection(existingHost.pluginConnection, protocol);
  const port = session.port ?? existingHost.port;
  const moshEnabled = session.moshEnabled ?? existingHost.moshEnabled;
  const etEnabled = session.etEnabled ?? existingHost.etEnabled;
  const sessionSerialBackspace = resolveSerialBackspaceBehavior(session.serialConfig);
  const hostSerialBackspace = resolveSerialBackspaceBehavior(existingHost.serialConfig);
  const backspaceBehavior = protocol === "serial"
    ? sessionSerialBackspace !== null
      ? sessionSerialBackspace
      : hostSerialBackspace !== null
        ? hostSerialBackspace
        : existingHost.backspaceBehavior
    : existingHost.backspaceBehavior;

  if (
    protocol === existingHost.protocol &&
    port === existingHost.port &&
    moshEnabled === existingHost.moshEnabled &&
    etEnabled === existingHost.etEnabled &&
    JSON.stringify(pluginConnection) === JSON.stringify(existingHost.pluginConnection) &&
    backspaceBehavior === existingHost.backspaceBehavior
  ) {
    return suppressDeviceTypeForShellTransport(
      overlaySessionLocalShell(session, existingHost, existingHost),
    );
  }

  return suppressDeviceTypeForShellTransport(overlaySessionLocalShell(session, {
    ...existingHost,
    protocol,
    port,
    moshEnabled,
    etEnabled,
    pluginConnection,
    backspaceBehavior,
  }, existingHost));
}

export function resolveTerminalChainHosts({
  host,
  hosts,
  groupConfigs,
  proxyProfiles,
  validProxyProfileIds = new Set(proxyProfiles.map((profile) => profile.id)),
}: ResolveTerminalChainHostsOptions): Host[] {
  if (!host?.hostChain?.hostIds?.length) return [];
  const hostMap = new Map(hosts.map((candidate) => [candidate.id, candidate]));
  return host.hostChain.hostIds
    .map((hostId) => {
      const chainHost = hostMap.get(hostId);
      // Jump hops are dialed over SSH; skip local/serial/telnet/plugin entries
      // that can never serve as a ProxyJump hop (e.g. saved local shells).
      if (!chainHost || !canServeAsSshJumpHost(chainHost)) return undefined;
      return resolveEffectiveTerminalHost({
        host: chainHost,
        groupConfigs,
        proxyProfiles,
        validProxyProfileIds,
      });
    })
    .filter((value): value is Host => Boolean(value));
}
