import type {
  Host,
  HostChainConfig,
  Identity,
  ProxyConfig,
  RdpColorDepth,
  RdpConfig,
  RdpMultiMonitorMode,
  RdpResolutionMode,
  RdpSecurityMode,
  VncConfig,
  VncScalingMode,
} from './models/connection';
import { isPluginHostProtocol } from './pluginConnection';
import { sunshineConnection } from './sunshine';

import { builtins, DEFAULT_RDP_PORT, DEFAULT_VNC_PORT, enabledChoices, enabledEditors, isValidPort, sshTransport, type CanvasProtocol, type EditableHostProtocol, type HostChoiceProtocol } from './protocols/builtins';

export type RemoteDesktopProtocol = CanvasProtocol;
export { DEFAULT_RDP_PORT, DEFAULT_VNC_PORT, type EditableHostProtocol };

export const DEFAULT_RDP_WIDTH = 1920;
export const DEFAULT_RDP_HEIGHT = 1080;
export const DEFAULT_RDP_COLOR_DEPTH: RdpColorDepth = 32;
export const DEFAULT_RDP_RESOLUTION_MODE: RdpResolutionMode = 'dynamic';
export const DEFAULT_RDP_HIGH_DPI = true;
export const DEFAULT_RDP_SECURITY_MODE: RdpSecurityMode = 'auto';

// Editor drafts stay separate from the sanitized config until they are valid.
export type RdpResolutionDraft = Partial<Record<'width' | 'height', string>>;

export const parseRdpDimensionDraft = (value: string): number | undefined => {
  if (!value.trim()) return undefined;
  const dimension = Number(value);
  return Number.isInteger(dimension) && dimension >= 200 && dimension <= 8192
    ? dimension
    : undefined;
};

export const hasValidRdpFixedResolution = (
  config: RdpConfig | undefined,
  draft: RdpResolutionDraft = {},
): boolean => config?.resolutionMode !== 'fixed' || (
  parseRdpDimensionDraft(draft.width ?? String(config.width ?? DEFAULT_RDP_WIDTH)) !== undefined
  && parseRdpDimensionDraft(draft.height ?? String(config.height ?? DEFAULT_RDP_HEIGHT)) !== undefined
);

export const DEFAULT_VNC_SCALING_MODE: VncScalingMode = 'fit';
export const DEFAULT_VNC_QUALITY = 6;
export const DEFAULT_VNC_COMPRESSION_LEVEL = 2;

export type NormalizedRdpConfig = RdpConfig & {
  port: number;
  resolutionMode: RdpResolutionMode;
  width: number;
  height: number;
  colorDepth: RdpColorDepth;
  audioEnabled: boolean;
  clipboardSync: boolean;
  clipboardFilesEnabled: boolean;
  securityMode: RdpSecurityMode;
  ignoreCertErrors: boolean;
};

export type NormalizedVncConfig = VncConfig & {
  port: number;
  scalingMode: VncScalingMode;
  quality: number;
  compressionLevel: number;
  viewOnly: boolean;
  sharedSession: boolean;
  clipboardSync: boolean;
  showRemoteCursor: boolean;
};

export const DEFAULT_RDP_CONFIG: Readonly<NormalizedRdpConfig> = {
  port: DEFAULT_RDP_PORT,
  resolutionMode: DEFAULT_RDP_RESOLUTION_MODE,
  width: DEFAULT_RDP_WIDTH,
  height: DEFAULT_RDP_HEIGHT,
  colorDepth: DEFAULT_RDP_COLOR_DEPTH,
  audioEnabled: true,
  clipboardSync: true,
  clipboardFilesEnabled: true,
  securityMode: DEFAULT_RDP_SECURITY_MODE,
  ignoreCertErrors: false,
};

export const DEFAULT_VNC_CONFIG: Readonly<NormalizedVncConfig> = {
  port: DEFAULT_VNC_PORT,
  scalingMode: DEFAULT_VNC_SCALING_MODE,
  quality: DEFAULT_VNC_QUALITY,
  compressionLevel: DEFAULT_VNC_COMPRESSION_LEVEL,
  viewOnly: false,
  sharedSession: true,
  clipboardSync: true,
  showRemoteCursor: true,
};

const isRecord = (value: unknown): value is Record<string, unknown> => (
  Boolean(value) && typeof value === 'object' && !Array.isArray(value)
);

const readTrimmedString = (value: unknown): string | undefined => {
  if (typeof value !== 'string') return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
};

const readBoolean = (value: unknown): boolean | undefined => (
  typeof value === 'boolean' ? value : undefined
);

const clampInt = (value: unknown, min: number, max: number): number | undefined => {
  if (typeof value !== 'number' || !Number.isFinite(value)) return undefined;
  return Math.min(max, Math.max(min, Math.round(value)));
};

const isRdpResolutionMode = (value: unknown): value is RdpResolutionMode => (
  value === 'dynamic' || value === 'fit' || value === 'fixed'
);

const isRdpMultiMonitorMode = (value: unknown): value is RdpMultiMonitorMode => (
  value === 'single' || value === 'dual' || value === 'all-local'
);

const isRdpColorDepth = (value: unknown): value is RdpColorDepth => (
  value === 16 || value === 24 || value === 32
);

const isRdpSecurityMode = (value: unknown): value is RdpSecurityMode => (
  value === 'auto' || value === 'nla' || value === 'tls' || value === 'rdp'
);

const isVncScalingMode = (value: unknown): value is VncScalingMode => (
  value === 'fit' || value === 'actual' || value === 'stretch' || value === 'dynamic'
);

export const isVncProtocol = (protocol?: string | null): protocol is 'vnc' => (
  typeof protocol === 'string' && protocol.toLowerCase() === 'vnc'
);

export const isRdpProtocol = (protocol?: string | null): protocol is 'rdp' => (
  typeof protocol === 'string' && protocol.toLowerCase() === 'rdp'
);

export const isRemoteDesktopProtocol = (
  protocol?: string | null,
): protocol is RemoteDesktopProtocol => (
  isVncProtocol(protocol) || isRdpProtocol(protocol)
);

const canHostHaveCompanionDesktop = (
  host?: Pick<Host, 'protocol'> | null,
): boolean => {
  if (!host) return false;
  if (host.protocol === 'local' || host.protocol === 'serial') return false;
  if (isPluginHostProtocol(host.protocol)) return false;
  return true;
};

export const hasCompanionVnc = (
  host?: Pick<Host, 'protocol' | 'vncConfig'> | null,
): boolean => (
  canHostHaveCompanionDesktop(host)
  && !isVncProtocol(host?.protocol)
  && host?.vncConfig?.enabled === true
);

export const hasCompanionRdp = (
  host?: Pick<Host, 'protocol' | 'rdpConfig'> | null,
): boolean => (
  canHostHaveCompanionDesktop(host)
  && !isRdpProtocol(host?.protocol)
  && host?.rdpConfig?.enabled === true
);

export const getAvailableRemoteDesktopProtocols = (
  host?: Pick<Host, 'protocol' | 'vncConfig' | 'rdpConfig'> | null,
): RemoteDesktopProtocol[] => {
  if (!host) return [];
  const result: RemoteDesktopProtocol[] = [];
  if (isRdpProtocol(host.protocol)) {
    result.push('rdp');
  } else if (isVncProtocol(host.protocol)) {
    result.push('vnc');
  }
  if (hasCompanionRdp(host) && !result.includes('rdp')) {
    result.push('rdp');
  }
  if (hasCompanionVnc(host) && !result.includes('vnc')) {
    result.push('vnc');
  }
  return result;
};

export const getHostEnabledProtocols = (
  host?: Pick<Host, 'protocol' | 'telnetEnabled' | 'rdpConfig' | 'vncConfig' | 'sunshineConfig' | 'protocols'> | null,
): EditableHostProtocol[] => {
  if (!host) return [];
  if (
    host.protocol === 'local' ||
    host.protocol === 'serial' ||
    (typeof host.protocol === 'string' && host.protocol.startsWith('plugin:'))
  ) {
    return [];
  }
  return enabledEditors(host);
};

/**
 * Resolve which protocol should launch when double-clicking / default-connecting a host.
 * Supports SSH hosts whose companion RDP/VNC is flagged `defaultConnect: true`
 * without breaking SSH port/keys or iOS SSH availability.
 */
export const resolveHostDefaultConnectProtocol = (
  host?: Pick<Host, 'protocol' | 'vncConfig' | 'rdpConfig' | 'sunshineConfig'> | null,
): EditableHostProtocol => {
  if (!host) return 'ssh';
  if (host.protocol === 'sunshine' || (host.sunshineConfig?.enabled && host.sunshineConfig.defaultConnect)) return 'sunshine';
  if (host.protocol === 'rdp') return 'rdp';
  if (host.protocol === 'vnc') return 'vnc';
  if (host.protocol === 'telnet') return 'telnet';
  if (!host.protocol || host.protocol === 'ssh' || host.protocol === 'mosh' || host.protocol === 'et') {
    if (host.rdpConfig?.enabled && host.rdpConfig?.defaultConnect) return 'rdp';
    if (host.vncConfig?.enabled && host.vncConfig?.defaultConnect) return 'vnc';
  }
  return 'ssh';
};

/**
 * Decide whether double-clicking / default-connecting a host should open ProtocolSelectDialog.
 * Preserves 100% legacy behavior when `connectProtocolBehavior` is undefined:
 * - Legacy SSH + Telnet (telnetEnabled) prompts unless a companion desktop is default.
 * - Legacy SSH + VNC/RDP connects directly to the default protocol unless `connectProtocolBehavior === 'ask'`.
 */
export const shouldPromptHostProtocolOnConnect = (
  host?: Pick<
    Host,
    'protocol' | 'telnetEnabled' | 'rdpConfig' | 'vncConfig' | 'sunshineConfig' | 'protocols' | 'moshEnabled' | 'etEnabled' | 'connectProtocolBehavior'
  > | null,
): boolean => {
  if (!host) return false;
  if (
    host.protocol === 'local' ||
    host.protocol === 'serial' ||
    (typeof host.protocol === 'string' && host.protocol.startsWith('plugin:'))
  ) {
    return false;
  }
  if (enabledChoices(host).length < 2) return false;
  if (host.connectProtocolBehavior === 'ask') return true;
  if (host.connectProtocolBehavior === 'default') return false;
  if (resolveHostDefaultConnectProtocol(host) === 'sunshine') return false;

  const effectiveProtocol = host.protocol ?? 'ssh';
  const hasCompanionDesktopDefault =
    effectiveProtocol === 'ssh' &&
    Boolean(
      (host.rdpConfig?.enabled && host.rdpConfig?.defaultConnect) ||
        (host.vncConfig?.enabled && host.vncConfig?.defaultConnect),
    );
  if (hasCompanionDesktopDefault) return false;
  return effectiveProtocol === 'ssh' && Boolean(host.telnetEnabled);
};

// A transport may share an editor (Mosh and ET use SSH) and still be a
// separate launch choice. Removing tabs must count only independent editors.
export function hostProtocolSettings(host: Host) {
  const ids = getHostEnabledProtocols(host);
  const enabled = {
    ssh: ids.includes("ssh"),
    rdp: ids.includes("rdp"),
    vnc: ids.includes("vnc"),
    telnet: ids.includes("telnet"),
    sunshine: ids.includes("sunshine"),
  } satisfies Record<EditableHostProtocol, boolean>;
  const editor = resolveHostDefaultConnectProtocol(host);
  const choices = enabledChoices(host);
  const behavior = shouldPromptHostProtocolOnConnect(host)
    ? "ask" : editor === "ssh" ? sshTransport(host) : editor;
  return { enabled, count: ids.length, choices, editor, behavior } as const;
}

/**
 * Update a host's default connect protocol while preserving all enabled protocols
 * (including SSH when switching an SSH + Telnet host's default to Telnet).
 */
export const applyHostDefaultConnectProtocol = (
  host: Host,
  protocol: HostChoiceProtocol,
): Host => {
  const enabled = enabledChoices(host);
  const hasSsh = enabled.includes('ssh');
  const nextBehavior = enabled.length >= 2 ? ('default' as const) : undefined;
  const clearDesktopDefaults = {
    ...(host.rdpConfig ? { rdpConfig: { ...host.rdpConfig, defaultConnect: undefined } } : {}),
    ...(host.vncConfig ? { vncConfig: { ...host.vncConfig, defaultConnect: undefined } } : {}),
  };

  if (protocol === 'sunshine') {
    return {
      ...host,
      ...clearDesktopDefaults,
      sunshineConfig: { ...host.sunshineConfig, enabled: true, defaultConnect: true },
      connectProtocolBehavior: nextBehavior,
    };
  }
  host = clearSunshineDefault(host);
  if (protocol === 'ssh' || protocol === 'mosh' || protocol === 'et') {
    // Mosh and ET share the SSH editor. Move a previously enabled transport
    // into the manual choices before changing the automatic launch flags.
    let protocols = host.protocols ?? [];
    for (const id of ['mosh', 'et'] as const) {
      const choice = builtins[id].choice;
      if (protocol === id || !choice.enabled(host) || protocols.some(p => p.protocol === id && p.enabled)) continue;
      const previous = protocols.find(p => p.protocol === id);
      const manual = { ...previous, protocol: id, enabled: true, port: choice.port(host) };
      protocols = previous
        ? protocols.map(p => p === previous ? manual : p)
        : [...protocols, manual];
    }
    return {
      ...host,
      ...clearDesktopDefaults,
      protocol: 'ssh',
      ...(protocols.length ? { protocols } : {}),
      ...(host.protocol === 'telnet' ? { port: builtins.ssh.choice.port(host) } : {}),
      moshEnabled: protocol === 'mosh',
      etEnabled: protocol === 'et',
      connectProtocolBehavior: nextBehavior,
    };
  }

  if (protocol === 'telnet') {
    const existingProtocols = host.protocols ?? [];
    const sshEntryExists = existingProtocols.some((p) => p.protocol === 'ssh');
    const nextProtocols = hasSsh
      ? sshEntryExists
        ? existingProtocols.map((p) =>
            p.protocol === 'ssh' ? { ...p, enabled: true, port: p.port || host.port || 22 } : p,
          )
        : [...existingProtocols, { protocol: 'ssh' as const, port: host.port || 22, enabled: true }]
      : host.protocols;
    return {
      ...host,
      ...clearDesktopDefaults,
      protocol: 'telnet',
      telnetEnabled: true,
      telnetPort: builtins.telnet.choice.port(host),
      ...(nextProtocols ? { protocols: nextProtocols } : {}),
      connectProtocolBehavior: nextBehavior,
    };
  }

  if (protocol === 'rdp') {
    if (hasSsh) {
      return {
        ...host,
        protocol: 'ssh',
        ...(host.vncConfig ? { vncConfig: { ...host.vncConfig, defaultConnect: undefined } } : {}),
        rdpConfig: {
          ...(host.rdpConfig ?? {}),
          enabled: true,
          defaultConnect: true,
        },
        connectProtocolBehavior: nextBehavior,
      };
    }
    return { ...host, ...clearDesktopDefaults, protocol: 'rdp', connectProtocolBehavior: nextBehavior };
  }

  if (protocol === 'vnc') {
    if (hasSsh) {
      return {
        ...host,
        protocol: 'ssh',
        ...(host.rdpConfig ? { rdpConfig: { ...host.rdpConfig, defaultConnect: undefined } } : {}),
        vncConfig: {
          ...(host.vncConfig ?? {}),
          enabled: true,
          defaultConnect: true,
        },
        connectProtocolBehavior: nextBehavior,
      };
    }
    return { ...host, ...clearDesktopDefaults, protocol: 'vnc', connectProtocolBehavior: nextBehavior };
  }

  return host;
};

// A companion desktop must never inherit the primary SSH port.
export function getHostProtocolPort(host: Host, protocol: HostChoiceProtocol): number {
  return builtins[protocol].choice.port(host);
}

/**
 * Build the connect dispatch payload for an explicit protocol pick (e.g. from ProtocolSelectDialog).
 * Keeps companion SSH host identity intact when launching RDP/VNC so SSH tunneling and
 * inherited host credentials keep working, and clears `defaultConnect` on transient SSH/Telnet
 * launches so session creation doesn't hijack back to a companion desktop.
 */
export const buildHostForProtocolOverride = (
  host: Host,
  protocol: Host['protocol'] & string,
  port: number,
):
  | { mode: 'remoteDesktop'; protocol: RemoteDesktopProtocol; host: Host }
  | { mode: 'connect'; host: Host } => {
  if (protocol === 'sunshine') {
    return { mode: 'connect', host: sunshineConnection(host, port) };
  }
  host = clearSunshineDefault(host);
  const enabled = getHostEnabledProtocols(host);
  const hasSsh = enabled.includes('ssh');

  if (protocol === 'rdp' || protocol === 'vnc') {
    if (hasSsh && host.protocol !== protocol) {
      const updatedHost: Host =
        protocol === 'rdp'
          ? {
              ...host,
              protocol: 'ssh',
              rdpConfig: {
                ...DEFAULT_RDP_CONFIG,
                ...(host.rdpConfig ?? {}),
                enabled: true,
                port,
              },
            }
          : {
              ...host,
              protocol: 'ssh',
              vncConfig: {
                ...DEFAULT_VNC_CONFIG,
                ...(host.vncConfig ?? {}),
                enabled: true,
                port,
              },
            };
      return { mode: 'remoteDesktop', protocol, host: updatedHost };
    }
    return {
      mode: 'connect',
      host: {
        ...host,
        protocol,
        port,
        ...(protocol === 'rdp'
          ? { rdpConfig: { ...DEFAULT_RDP_CONFIG, ...(host.rdpConfig ?? {}), port } }
          : { vncConfig: { ...DEFAULT_VNC_CONFIG, ...(host.vncConfig ?? {}), port } }),
      },
    };
  }

  const clearDesktopDefaults = {
    ...(host.rdpConfig ? { rdpConfig: { ...host.rdpConfig, defaultConnect: undefined } } : {}),
    ...(host.vncConfig ? { vncConfig: { ...host.vncConfig, defaultConnect: undefined } } : {}),
  };

  if (protocol === 'telnet') {
    return {
      mode: 'connect',
      host: {
        ...host,
        ...clearDesktopDefaults,
        protocol: 'telnet',
        port,
        telnetPort: port,
        moshEnabled: false,
        etEnabled: false,
      },
    };
  }

  return {
    mode: 'connect',
    host: {
      ...host,
      ...clearDesktopDefaults,
      protocol: protocol === 'mosh' || protocol === 'et' ? 'ssh' : protocol,
      ...((protocol === 'mosh' || protocol === 'et') && host.protocols ? {
        protocols: host.protocols.map(entry => entry.protocol === protocol ? { ...entry, port } : entry),
      } : {}),
      port,
      moshEnabled: protocol === 'mosh',
      etEnabled: protocol === 'et',
    },
  };
};

function clearSunshineDefault(host: Host): Host {
  return host.sunshineConfig?.defaultConnect
    ? { ...host, sunshineConfig: { ...host.sunshineConfig, defaultConnect: false } }
    : host;
}

/**
 * Parse a VNC TCP port or X11/VNC display number (`:0`..`:99` or `0`..`99` <-> `5900 + N`).
 * Returns `null` for invalid or out-of-range inputs.
 */
export const parseVncPortOrDisplay = (
  input: string | number | null | undefined,
): number | null => {
  if (typeof input === 'number') {
    if (!Number.isInteger(input) || input < 0 || input > 65535) return null;
    return input <= 99 ? DEFAULT_VNC_PORT + input : input;
  }
  if (typeof input !== 'string') return null;
  const trimmed = input.trim();
  if (!trimmed) return null;

  if (trimmed.startsWith(':')) {
    const displayStr = trimmed.slice(1);
    if (!/^\d{1,2}$/.test(displayStr)) return null;
    const display = Number(displayStr);
    if (!Number.isInteger(display) || display < 0 || display > 99) return null;
    return DEFAULT_VNC_PORT + display;
  }

  if (!/^\d{1,5}$/.test(trimmed)) return null;
  const parsed = Number(trimmed);
  if (!Number.isInteger(parsed) || parsed < 0 || parsed > 65535) return null;
  return parsed <= 99 ? DEFAULT_VNC_PORT + parsed : parsed;
};

/**
 * Format a VNC TCP port in `5900..5999` as its `:N` display number, or `null`
 * if outside the standard display range.
 */
export const formatVncDisplayNumber = (port: number): string | null => {
  if (!Number.isInteger(port) || port < DEFAULT_VNC_PORT || port > DEFAULT_VNC_PORT + 99) {
    return null;
  }
  return `:${port - DEFAULT_VNC_PORT}`;
};

/**
 * Split Windows `DOMAIN\username` into `{ domain, username }`.
 *
 * CRITICAL: Only splits on backslash (`\`). JumpServer Razor tokens use
 * `user|token_uuid` and UPNs use `user@corp.example` — both MUST be preserved
 * verbatim as `username`.
 */
export const splitWindowsUserDomain = (
  username?: string | null,
  explicitDomain?: string | null,
): { username: string; domain: string } => {
  const rawUser = typeof username === 'string' ? username.trim() : '';
  const cleanExplicitDomain = typeof explicitDomain === 'string' ? explicitDomain.trim() : '';

  const backslashIdx = rawUser.indexOf('\\');
  if (backslashIdx !== -1) {
    const parsedDomain = rawUser.slice(0, backslashIdx).trim();
    const parsedUser = rawUser.slice(backslashIdx + 1).trim();
    return {
      domain: cleanExplicitDomain || parsedDomain,
      username: parsedUser,
    };
  }

  return {
    domain: cleanExplicitDomain,
    username: rawUser,
  };
};

/**
 * Strictly allowlist non-sensitive `RdpConfig` fields.
 * Never retains plaintext `password` or unknown properties.
 */
export const sanitizeRdpConfig = (value: unknown): RdpConfig | undefined => {
  if (!isRecord(value)) return undefined;

  const out: RdpConfig = {};
  const enabled = readBoolean(value.enabled);
  if (enabled !== undefined) out.enabled = enabled;
  const defaultConnect = readBoolean(value.defaultConnect);
  if (defaultConnect !== undefined) out.defaultConnect = defaultConnect;
  if (isValidPort(value.port)) out.port = value.port;
  const domain = readTrimmedString(value.domain);
  if (domain !== undefined) out.domain = domain;
  if (value.identityId === '') {
    out.identityId = '';
  } else {
    const identityId = readTrimmedString(value.identityId);
    if (identityId !== undefined) out.identityId = identityId;
  }
  const username = readTrimmedString(value.username);
  if (username !== undefined) out.username = username;
  const useHostCredentials = readBoolean(value.useHostCredentials);
  if (useHostCredentials !== undefined) out.useHostCredentials = useHostCredentials;
  const tunnelViaHostSsh = readBoolean(value.tunnelViaHostSsh);
  if (tunnelViaHostSsh !== undefined) out.tunnelViaHostSsh = tunnelViaHostSsh;
  const tunnelTargetHost = readTrimmedString(value.tunnelTargetHost);
  if (tunnelTargetHost !== undefined) out.tunnelTargetHost = tunnelTargetHost;
  if (isRdpResolutionMode(value.resolutionMode)) out.resolutionMode = value.resolutionMode;
  if (isRdpMultiMonitorMode(value.multiMonitorMode)) out.multiMonitorMode = value.multiMonitorMode;
  const width = clampInt(value.width, 200, 8192);
  if (width !== undefined) out.width = width;
  const height = clampInt(value.height, 200, 8192);
  if (height !== undefined) out.height = height;
  if (isRdpColorDepth(value.colorDepth)) out.colorDepth = value.colorDepth;
  const audioEnabled = readBoolean(value.audioEnabled);
  if (audioEnabled !== undefined) out.audioEnabled = audioEnabled;
  const clipboardSync = readBoolean(value.clipboardSync);
  if (clipboardSync !== undefined) out.clipboardSync = clipboardSync;
  const clipboardFilesEnabled = readBoolean(value.clipboardFilesEnabled);
  if (clipboardFilesEnabled !== undefined) out.clipboardFilesEnabled = clipboardFilesEnabled;
  if (isRdpSecurityMode(value.securityMode)) out.securityMode = value.securityMode;
  const ignoreCertErrors = readBoolean(value.ignoreCertErrors);
  if (ignoreCertErrors !== undefined) out.ignoreCertErrors = ignoreCertErrors;
  const loadBalanceInfo = readTrimmedString(value.loadBalanceInfo);
  if (loadBalanceInfo !== undefined) out.loadBalanceInfo = loadBalanceInfo;
  const alternateShell = readTrimmedString(value.alternateShell);
  if (alternateShell !== undefined) out.alternateShell = alternateShell;
  const shellWorkingDir = readTrimmedString(value.shellWorkingDir);
  if (shellWorkingDir !== undefined) out.shellWorkingDir = shellWorkingDir;
  const remoteApplicationMode = readBoolean(value.remoteApplicationMode);
  if (remoteApplicationMode !== undefined) out.remoteApplicationMode = remoteApplicationMode;
  const remoteApplicationProgram = readTrimmedString(value.remoteApplicationProgram);
  if (remoteApplicationProgram !== undefined) out.remoteApplicationProgram = remoteApplicationProgram;

  return Object.keys(out).length > 0 ? out : undefined;
};

/**
 * Strictly allowlist non-sensitive `VncConfig` fields.
 * Never retains plaintext `password` or unknown properties.
 */
export const sanitizeVncConfig = (value: unknown): VncConfig | undefined => {
  if (!isRecord(value)) return undefined;

  const out: VncConfig = {};
  const enabled = readBoolean(value.enabled);
  if (enabled !== undefined) out.enabled = enabled;
  const defaultConnect = readBoolean(value.defaultConnect);
  if (defaultConnect !== undefined) out.defaultConnect = defaultConnect;
  if (isValidPort(value.port)) out.port = value.port;
  if (value.identityId === '') {
    out.identityId = '';
  } else {
    const identityId = readTrimmedString(value.identityId);
    if (identityId !== undefined) out.identityId = identityId;
  }
  const username = readTrimmedString(value.username);
  if (username !== undefined) out.username = username;
  const useHostCredentials = readBoolean(value.useHostCredentials);
  if (useHostCredentials !== undefined) out.useHostCredentials = useHostCredentials;
  const tunnelViaHostSsh = readBoolean(value.tunnelViaHostSsh);
  if (tunnelViaHostSsh !== undefined) out.tunnelViaHostSsh = tunnelViaHostSsh;
  const tunnelTargetHost = readTrimmedString(value.tunnelTargetHost);
  if (tunnelTargetHost !== undefined) out.tunnelTargetHost = tunnelTargetHost;
  if (isVncScalingMode(value.scalingMode)) out.scalingMode = value.scalingMode;
  const quality = clampInt(value.quality, 0, 9);
  if (quality !== undefined) out.quality = quality;
  const compressionLevel = clampInt(value.compressionLevel, 0, 9);
  if (compressionLevel !== undefined) out.compressionLevel = compressionLevel;
  const viewOnly = readBoolean(value.viewOnly);
  if (viewOnly !== undefined) out.viewOnly = viewOnly;
  const sharedSession = readBoolean(value.sharedSession);
  if (sharedSession !== undefined) out.sharedSession = sharedSession;
  const clipboardSync = readBoolean(value.clipboardSync);
  if (clipboardSync !== undefined) out.clipboardSync = clipboardSync;
  const showRemoteCursor = readBoolean(value.showRemoteCursor);
  if (showRemoteCursor !== undefined) out.showRemoteCursor = showRemoteCursor;

  return Object.keys(out).length > 0 ? out : undefined;
};

export const normalizeRdpConfig = (
  config?: Partial<RdpConfig> | null,
): NormalizedRdpConfig => ({
  ...DEFAULT_RDP_CONFIG,
  ...(sanitizeRdpConfig(config) ?? {}),
});

export const normalizeVncConfig = (
  config?: Partial<VncConfig> | null,
): NormalizedVncConfig => ({
  ...DEFAULT_VNC_CONFIG,
  ...(sanitizeVncConfig(config) ?? {}),
});

export interface StandaloneRemoteDesktopHostInput {
  id?: string;
  label?: string;
  hostname: string;
  port?: number;
  username?: string;
  password?: string;
  savePassword?: boolean;
  identityId?: string;
  group?: string;
  tags?: string[];
  os?: Host['os'];
  notes?: string;
  ephemeral?: boolean;
  createdAt?: number;
  hostChain?: HostChainConfig;
  proxyProfileId?: string;
  proxyConfig?: ProxyConfig;
  directProxy?: boolean;
  rdpConfig?: RdpConfig;
  vncConfig?: VncConfig;
}

/**
 * Build a standalone RDP or VNC Host record with iOS sync invariants guaranteed:
 * - `username` is always a string (`""` when omitted, never `undefined`)
 * - `os` defaults to `'windows'` for RDP and `'linux'` for VNC
 * - `port` defaults to `3389` (RDP) / `5900` (VNC)
 * - `tags` is always an array (`[]` by default)
 * - `authMethod: 'password'` + `authPolicyVersion: 1` when inline password is set
 * - `rdpConfig` / `vncConfig` never contain passwords
 */
export const buildStandaloneRemoteDesktopHost = (
  protocol: RemoteDesktopProtocol,
  input: StandaloneRemoteDesktopHostInput,
): Host => {
  const defaultPort = protocol === 'rdp' ? DEFAULT_RDP_PORT : DEFAULT_VNC_PORT;
  const sanitizedRdp = protocol === 'rdp' ? sanitizeRdpConfig(input.rdpConfig) : undefined;
  const sanitizedVnc = protocol === 'vnc' ? sanitizeVncConfig(input.vncConfig) : undefined;
  const resolvedPort =
    (isValidPort(input.port) ? input.port : undefined)
    ?? (protocol === 'rdp' ? sanitizedRdp?.port : sanitizedVnc?.port)
    ?? defaultPort;
  const hostname = input.hostname.trim();
  const label = input.label?.trim() || hostname;
  const username = typeof input.username === 'string' ? input.username.trim() : '';
  const identityId = input.identityId?.trim() || undefined;
  const hasInlinePassword = !identityId && typeof input.password === 'string' && input.password.length > 0;
  const effectivePassword = hasInlinePassword && (input.savePassword !== false || input.ephemeral === true)
    ? input.password
    : undefined;
  const os: Host['os'] = input.os ?? (protocol === 'rdp' ? 'windows' : 'linux');

  return {
    id: input.id ?? crypto.randomUUID(),
    label,
    hostname,
    port: resolvedPort,
    username,
    ...(identityId ? { identityId } : {}),
    ...(effectivePassword !== undefined ? { password: effectivePassword } : {}),
    ...(input.savePassword !== undefined ? { savePassword: input.savePassword } : {}),
    ...(effectivePassword !== undefined || identityId
      ? { authMethod: 'password' as const, authPolicyVersion: 1 as const }
      : {}),
    group: input.group?.trim() ?? '',
    tags: Array.isArray(input.tags) ? [...input.tags] : [],
    os,
    osOverride: input.os ?? (protocol === 'rdp' ? 'windows' : 'auto'),
    protocol,
    sshInputCompatibility: false,
    moshEnabled: false,
    etEnabled: false,
    createdAt: input.createdAt ?? Date.now(),
    ...(input.ephemeral !== undefined ? { ephemeral: input.ephemeral } : {}),
    ...(input.notes?.trim() ? { notes: input.notes.trim() } : {}),
    ...(input.hostChain ? { hostChain: input.hostChain } : {}),
    ...(input.proxyProfileId ? { proxyProfileId: input.proxyProfileId } : {}),
    ...(input.proxyConfig ? { proxyConfig: input.proxyConfig } : {}),
    ...(input.directProxy !== undefined ? { directProxy: input.directProxy } : {}),
    ...(protocol === 'rdp'
      ? { rdpConfig: { ...(sanitizedRdp ?? {}), port: resolvedPort } }
      : { vncConfig: { ...(sanitizedVnc ?? {}), port: resolvedPort } }),
  };
};

export const buildStandaloneRdpHost = (
  input: Omit<StandaloneRemoteDesktopHostInput, 'vncConfig'>,
): Host => buildStandaloneRemoteDesktopHost('rdp', input);

export const buildStandaloneVncHost = (
  input: Omit<StandaloneRemoteDesktopHostInput, 'rdpConfig'>,
): Host => buildStandaloneRemoteDesktopHost('vnc', input);

export interface RemoteDesktopConnectionSpec {
  protocol: RemoteDesktopProtocol;
  isCompanion: boolean;
  label: string;
  /** Target host to connect to (127.0.0.1 or tunnelTargetHost when tunneled via companion SSH). */
  hostname: string;
  /** Original vault host hostname (used for SSH tunnel outer leg and display). */
  hostHostname: string;
  port: number;
  username: string;
  domain: string;
  password?: string;
  identityId?: string;
  credentialSource: 'identity' | 'host' | 'prompt';
  needsPasswordPrompt: boolean;
  tunnelViaHostSsh: boolean;
  tunnelTargetHost: string;
  hostChain?: HostChainConfig;
  proxyProfileId?: string;
  proxyConfig?: ProxyConfig;
  directProxy?: boolean;
  rdpConfig?: NormalizedRdpConfig;
  vncConfig?: NormalizedVncConfig;
}

/** Explicit, session-only interactive sign-in. Never retry saved credentials or
 * override a host that requires NLA, a broker, or a published application. */
export function windowsSignInSpec(spec: RemoteDesktopConnectionSpec): RemoteDesktopConnectionSpec | null {
  const config = spec.rdpConfig;
  if (spec.protocol !== 'rdp' || !config || !['auto', 'tls'].includes(config.securityMode)
    || config.loadBalanceInfo || config.remoteApplicationMode || config.alternateShell) return null;
  return {
    ...spec,
    username: '', domain: '', password: '', identityId: undefined, credentialSource: 'prompt',
    rdpConfig: { ...config, securityMode: 'tls', ignoreCertErrors: false },
  };
}

export function isInteractiveRdpQuickConnect(host: Pick<Host, 'ephemeral'>, spec: RemoteDesktopConnectionSpec): boolean {
  return host.ephemeral === true && spec.rdpConfig?.securityMode === 'tls'
    && !spec.username && !spec.password && !spec.identityId && !!windowsSignInSpec(spec);
}

export function initialRemoteDesktopAction(
  spec: Pick<RemoteDesktopConnectionSpec, 'protocol' | 'needsPasswordPrompt' | 'username'>,
  restoredDisconnected: boolean,
  interactive = false,
): 'connect' | 'prompt' | 'wait' {
  // Any RDP client can displace a Windows console or another RDP user.
  // Restoring the layout alone must never start that login.
  if (spec.protocol !== 'rdp') return 'connect';
  if (restoredDisconnected) return 'wait';
  if (interactive) return 'connect';
  return spec.needsPasswordPrompt || !spec.username ? 'prompt' : 'connect';
}

const findIdentity = (
  identities: readonly Identity[] | undefined,
  id: string | undefined,
): Identity | undefined => {
  if (!id || !identities?.length) return undefined;
  return identities.find((item) => item.id === id);
};

export const resolveRemoteDesktopConnectionSpec = (
  host: Host,
  protocol: RemoteDesktopProtocol,
  identities: readonly Identity[] = [],
): RemoteDesktopConnectionSpec => {
  const isCompanion = host.protocol !== protocol;
  const rdpConfig = protocol === 'rdp' ? normalizeRdpConfig(host.rdpConfig) : undefined;
  const vncConfig = protocol === 'vnc' ? normalizeVncConfig(host.vncConfig) : undefined;
  const activeConfig = protocol === 'rdp' ? rdpConfig! : vncConfig!;

  const { choice } = builtins[protocol];
  const port = choice.port(host);
  const tunnelViaHostSsh = choice.viaSsh(host);
  const tunnelTargetHost = activeConfig.tunnelTargetHost?.trim() || '127.0.0.1';
  const hostHostname = host.hostname.trim();
  const targetHostname = tunnelViaHostSsh ? tunnelTargetHost : hostHostname;

  let rawUsername = '';
  let explicitDomain = protocol === 'rdp' ? (rdpConfig?.domain ?? '') : '';
  let password: string | undefined;
  let resolvedIdentityId: string | undefined;
  let credentialSource: 'identity' | 'host' | 'prompt' = 'prompt';

  if (!isCompanion) {
    // Standalone VNC/RDP host: prefer identity (host.identityId or config.identityId),
    // otherwise use top-level host.username + host.password.
    const identityRef = host.identityId || activeConfig.identityId;
    const identity = findIdentity(identities, identityRef);
    if (identity) {
      resolvedIdentityId = identity.id;
      rawUsername = identity.username ?? '';
      if (protocol === 'rdp' && !explicitDomain && identity.domain) {
        explicitDomain = identity.domain;
      }
      password = identity.authMethod === 'password' ? identity.password : undefined;
      credentialSource = 'identity';
    } else {
      rawUsername = host.username || activeConfig.username || '';
      password = host.password;
      credentialSource = password ? 'host' : 'prompt';
    }
  } else {
    // Companion VNC/RDP on an SSH/other host: NEVER reads a password from rdpConfig/vncConfig.
    const companionIdentity = findIdentity(identities, activeConfig.identityId);
    if (companionIdentity) {
      resolvedIdentityId = companionIdentity.id;
      rawUsername = companionIdentity.username ?? '';
      if (protocol === 'rdp' && !explicitDomain && companionIdentity.domain) {
        explicitDomain = companionIdentity.domain;
      }
      password = companionIdentity.authMethod === 'password' ? companionIdentity.password : undefined;
      credentialSource = 'identity';
    } else if (activeConfig.useHostCredentials === true) {
      const hostIdentity = findIdentity(identities, host.identityId);
      if (hostIdentity) {
        resolvedIdentityId = hostIdentity.id;
        rawUsername = activeConfig.username || hostIdentity.username || '';
        if (protocol === 'rdp' && !explicitDomain && hostIdentity.domain) {
          explicitDomain = hostIdentity.domain;
        }
        password = hostIdentity.authMethod === 'password' ? hostIdentity.password : undefined;
        credentialSource = 'identity';
      } else {
        rawUsername = activeConfig.username || host.username || '';
        password = host.password;
        credentialSource = password ? 'host' : 'prompt';
      }
    } else {
      rawUsername = activeConfig.username ?? '';
      password = undefined;
      credentialSource = 'prompt';
    }
  }

  const { username, domain } = protocol === 'rdp'
    ? splitWindowsUserDomain(rawUsername, explicitDomain)
    : { username: rawUsername.trim(), domain: '' };

  const needsPasswordPrompt = !(typeof password === 'string' && password.length > 0);

  return {
    protocol,
    isCompanion,
    label: host.label?.trim() || hostHostname,
    hostname: targetHostname,
    hostHostname,
    port,
    username,
    domain,
    password,
    ...(resolvedIdentityId ? { identityId: resolvedIdentityId } : {}),
    credentialSource,
    needsPasswordPrompt,
    tunnelViaHostSsh,
    tunnelTargetHost,
    ...(host.hostChain ? { hostChain: host.hostChain } : {}),
    ...(host.proxyProfileId ? { proxyProfileId: host.proxyProfileId } : {}),
    ...(host.proxyConfig ? { proxyConfig: host.proxyConfig } : {}),
    ...(host.directProxy !== undefined ? { directProxy: host.directProxy } : {}),
    ...(protocol === 'rdp'
      ? { rdpConfig: { ...rdpConfig!, port, ...(domain ? { domain } : {}) } }
      : { vncConfig: { ...vncConfig!, port } }),
  };
};

// ============================================================================
// Display Presets, Multi-Monitor Layouts, Telemetry & Viewport Coordinate Math
// ============================================================================

export interface RdpResolutionPreset {
  label: string;
  width: number;
  height: number;
}

export const RDP_RESOLUTION_PRESETS: readonly RdpResolutionPreset[] = [
  { label: '2560×1440', width: 2560, height: 1440 },
  { label: '1920×1080', width: 1920, height: 1080 },
  { label: '1600×900', width: 1600, height: 900 },
  { label: '1440×900', width: 1440, height: 900 },
  { label: '1366×768', width: 1366, height: 768 },
  { label: '1280×800', width: 1280, height: 800 },
  { label: '1280×720', width: 1280, height: 720 },
];

export interface MonitorLayoutSpec {
  left: number;
  top: number;
  width: number;
  height: number;
  isPrimary: boolean;
  scaleFactor: number;
}

export interface LocalDisplayGeometry {
  pixelBounds?: MonitorVirtualRect;
  left: number;
  top: number;
  width: number;
  height: number;
  scaleFactor?: number;
  isPrimary?: boolean;
}

export interface RdpDisplayControlCaps {
  maxNumMonitors: number;
  maxMonitorAreaFactorA: number;
  maxMonitorAreaFactorB: number;
  maxMonitorArea: number;
}

export interface ComputeMonitorLayoutOptions {
  paneWidth: number;
  paneHeight: number;
  dpr?: number;
  highDpi?: boolean;
  localDisplays?: readonly LocalDisplayGeometry[];
  maxMonitors?: number;
}

const RDP_MIN_MONITOR_DIM = 200;
const RDP_MAX_MONITOR_DIM = 8192;

function alignEvenDimension(raw: number, min = RDP_MIN_MONITOR_DIM, max = RDP_MAX_MONITOR_DIM): number {
  const safeMin = min % 2 === 0 ? min : min + 1;
  const safeMax = max % 2 === 0 ? max : max - 1;
  if (!Number.isFinite(raw)) return safeMin;
  const clamped = Math.min(safeMax, Math.max(safeMin, Math.floor(raw)));
  return Math.max(safeMin, clamped - (clamped % 2));
}

function normalizeScaleFactorPercent(dpr: number | undefined, highDpi: boolean): number {
  if (!highDpi) return 100;
  const raw = typeof dpr === 'number' && Number.isFinite(dpr) && dpr > 0 ? dpr : 1;
  return Math.min(500, Math.max(100, Math.round(raw * 100)));
}

// Anchor each neighbouring panel to a shared edge, including panels above
// and to the left. Logical panel sizes can differ after downscaling, so two
// monitors which touched in Windows must still touch in the RDP desktop.
function placeMonitorNeighbours(source: MonitorVirtualRect[], layout: MonitorLayoutSpec[]): boolean {
  const placed = new Set([layout.findIndex(item => item.isPrimary)]);
  const overlap = (a: number, w: number, b: number, v: number) => a < b + v && b < a + w;
  while (placed.size < source.length) {
    const start = placed.size;
    source.forEach((s, i) => {
      if (placed.has(i)) return;
      const next = layout[i];
      for (const index of placed) {
        const p = source[index];
        const anchor = layout[index];
        if (overlap(s.top, s.height, p.top, p.height)
          && (s.left === p.left + p.width || p.left === s.left + s.width)) {
          next.left = anchor.left + (s.left > p.left ? anchor.width : -next.width);
          const offset = (s.top - p.top) * (s.top >= p.top ? anchor.height / p.height : next.height / s.height);
          next.top = anchor.top + Math.trunc(offset);
        } else if (overlap(s.left, s.width, p.left, p.width)
          && (s.top === p.top + p.height || p.top === s.top + s.height)) {
          next.top = anchor.top + (s.top > p.top ? anchor.height : -next.height);
          const offset = (s.left - p.left) * (s.left >= p.left ? anchor.width / p.width : next.width / s.width);
          next.left = anchor.left + Math.trunc(offset);
        } else continue;
        const conflicts = Array.from(placed).some(j => {
          const other = layout[j];
          return overlap(next.left, next.width, other.left, other.width)
            && overlap(next.top, next.height, other.top, other.height);
        });
        if (!conflicts) {
          placed.add(i);
          break;
        }
      }
    });
    if (placed.size === start) return false;
  }
  return true;
}

/**
 * Compute normalized MS-RDPEDISP monitor layout entries with even widths,
 * non-overlapping adjacent placement, and primary origin at `(0, 0)`.
 */
export function computeMonitorLayoutEntries(
  mode: RdpMultiMonitorMode,
  options: ComputeMonitorLayoutOptions,
): MonitorLayoutSpec[] {
  const highDpi = options.highDpi ?? DEFAULT_RDP_HIGH_DPI;
  const scaleFactor = normalizeScaleFactorPercent(options.dpr, highDpi);
  const effectiveDpr = scaleFactor / 100;
  const maxMonitors = Math.max(
    1,
    Math.min(16, Number.isFinite(options.maxMonitors) ? Math.floor(options.maxMonitors!) : 16),
  );

  const paneW = Number.isFinite(options.paneWidth) && options.paneWidth > 0 ? options.paneWidth : 1280;
  const paneH = Number.isFinite(options.paneHeight) && options.paneHeight > 0 ? options.paneHeight : 800;

  const panel = (maxSide: number): MonitorLayoutSpec => {
    const ratio = Math.min(effectiveDpr, maxSide / Math.max(paneW, paneH), 2160 / Math.min(paneW, paneH));
    return {
      left: 0, top: 0,
      width: alignEvenDimension(Math.round(paneW * ratio), 640),
      height: alignEvenDimension(Math.round(paneH * ratio), 480),
      isPrimary: true, scaleFactor: Math.max(100, Math.round(ratio * 100)),
    };
  };

  if (mode === 'single' || maxMonitors <= 1) {
    return [panel(3840)];
  }

  if (mode === 'dual') {
    const first = panel(2560);
    return [first, { ...first, left: first.width, isPrimary: false }];
  }

  // 'all-local': mirror local display count & proportions with guaranteed
  // non-overlapping adjacent placement and primary at (0, 0).
  const validDisplays = (options.localDisplays ?? []).filter(
    (d) => Number.isFinite(d.width) && d.width > 0 && Number.isFinite(d.height) && d.height > 0,
  );
  if (validDisplays.length === 0) {
    return [panel(3840)];
  }

  let primaryIdx = validDisplays.findIndex((d) => d.isPrimary === true);
  if (primaryIdx === -1) primaryIdx = 0;

  const indexed = validDisplays.map((d, idx) => ({
    ...d,
    bounds: d.pixelBounds ?? d,
    _isPrimary: idx === primaryIdx,
  }));

  // Keep primary first when truncating to maxMonitors, then sort visually left-to-right.
  const limited = indexed.length > maxMonitors
    ? [
        indexed[primaryIdx],
        ...indexed.filter((_, idx) => idx !== primaryIdx).slice(0, maxMonitors - 1),
      ]
    : indexed;

  limited.sort((a, b) => (a.bounds.left - b.bounds.left) || (a.bounds.top - b.bounds.top));
  const source = limited.map(d => d.bounds);
  const entries = limited.map((d) => {
    const sf = normalizeScaleFactorPercent(d.scaleFactor, highDpi);
    const w = highDpi && d.pixelBounds ? d.pixelBounds.width : Math.round(d.width * sf / 100);
    const h = highDpi && d.pixelBounds ? d.pixelBounds.height : Math.round(d.height * sf / 100);
    // Apply the same 4K budget to landscape and portrait displays.
    const ratio = Math.min(1, 3840 / Math.max(w, h), 2160 / Math.min(w, h));
    return {
      left: 0,
      top: 0,
      width: alignEvenDimension(w * ratio),
      height: alignEvenDimension(h * ratio),
      isPrimary: d._isPrimary,
      scaleFactor: Math.max(100, Math.round(sf * ratio)),
    };
  });

  if (placeMonitorNeighbours(source, entries)) {
    const bounds = computeMonitorVirtualBounds(entries)!;
    const ratio = RDP_MAX_MONITOR_DIM / Math.max(bounds.width, bounds.height);
    if (ratio >= 1) return entries;
    const scaled = entries.map(item => ({
      ...item, left: 0, top: 0,
      width: alignEvenDimension(item.width * ratio),
      height: alignEvenDimension(item.height * ratio),
      scaleFactor: Math.max(100, Math.round(item.scaleFactor * ratio)),
    }));
    if (placeMonitorNeighbours(source, scaled)) {
      const extent = computeMonitorVirtualBounds(scaled)!;
      if (Math.max(extent.width, extent.height) <= RDP_MAX_MONITOR_DIM) return scaled;
    }
  }

  // A truncated topology may be missing its middle display. Fall back to a
  // bounded row instead of submitting overlaps, gaps or oversized coordinates.
  const budget = RDP_MAX_MONITOR_DIM - entries.length * RDP_MIN_MONITOR_DIM;
  const extra = entries.reduce((n, item) => n + item.width - RDP_MIN_MONITOR_DIM, 0);
  const ratio = extra > budget ? budget / extra : 1;
  let cursor = 0;
  for (const item of entries) {
    const width = alignEvenDimension(RDP_MIN_MONITOR_DIM + (item.width - RDP_MIN_MONITOR_DIM) * ratio);
    item.height = alignEvenDimension(item.height * width / item.width);
    item.scaleFactor = Math.max(100, Math.round(item.scaleFactor * width / item.width));
    item.width = width;
    item.left = cursor;
    item.top = 0;
    cursor += width;
  }
  const origin = entries.find(m => m.isPrimary)!.left;
  return entries.map(m => ({ ...m, left: m.left - origin }));
}

export interface MonitorVirtualRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface MonitorVirtualBounds {
  minLeft: number;
  minTop: number;
  width: number;
  height: number;
  monitorRects: MonitorVirtualRect[];
}

/**
 * Translate `MonitorLayoutSpec[]` (which may have negative `left`/`top` for
 * monitors left/above the primary) into framebuffer-space rectangles starting at `(0, 0)`.
 */
export function computeMonitorVirtualBounds(
  monitors: readonly MonitorLayoutSpec[],
): MonitorVirtualBounds | null {
  if (!monitors || monitors.length === 0) return null;
  let minLeft = Infinity;
  let minTop = Infinity;
  let maxRight = -Infinity;
  let maxBottom = -Infinity;
  for (const mon of monitors) {
    if (mon.left < minLeft) minLeft = mon.left;
    if (mon.top < minTop) minTop = mon.top;
    if (mon.left + mon.width > maxRight) maxRight = mon.left + mon.width;
    if (mon.top + mon.height > maxBottom) maxBottom = mon.top + mon.height;
  }
  const width = Math.max(1, maxRight - minLeft);
  const height = Math.max(1, maxBottom - minTop);
  const monitorRects = monitors.map((mon) => ({
    left: mon.left - minLeft,
    top: mon.top - minTop,
    width: mon.width,
    height: mon.height,
  }));
  return { minLeft, minTop, width, height, monitorRects };
}

/** Convert one selected RDP display to integer pixels on the negotiated framebuffer.
 * Only an explicit overview may expose the entire desktop. A stale index is
 * unavailable until the caller supplies a matching layout or selects overview.
 */
export function resolveRdpViewport(
  framebuffer: { width: number; height: number },
  monitors: readonly MonitorLayoutSpec[],
  selected: 'all' | number,
): MonitorVirtualRect | null {
  const { width, height } = framebuffer;
  if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width < 1 || height < 1) return null;
  if (selected === 'all') return { left: 0, top: 0, width, height };
  if (monitors.length < 2 || !monitors[selected]) return null;
  const bounds = computeMonitorVirtualBounds(monitors);
  if (!bounds) return null;
  const rect = bounds.monitorRects[selected];
  // Round adjacent edges once, rather than rounding widths independently.
  const x = (value: number) => Math.round(value * width / bounds.width);
  const y = (value: number) => Math.round(value * height / bounds.height);
  const left = x(rect.left);
  const top = y(rect.top);
  const right = x(rect.left + rect.width);
  const bottom = y(rect.top + rect.height);
  if (!(left >= 0 && top >= 0 && right <= width && bottom <= height && right > left && bottom > top)) return null;
  return { left, top, width: right - left, height: bottom - top };
}

export type NetworkQualityTier = 'excellent' | 'good' | 'fair' | 'poor' | 'unknown';

/**
 * Classify RTT latency into a 4-tier visual network quality grade.
 */
export function classifyNetworkQualityTier(rttMs: number | null | undefined): NetworkQualityTier {
  if (typeof rttMs !== 'number' || !Number.isFinite(rttMs) || rttMs < 0) {
    return 'unknown';
  }
  if (rttMs < 40) return 'excellent';
  if (rttMs < 100) return 'good';
  if (rttMs < 200) return 'fair';
  return 'poor';
}

/**
 * Format throughput in bytes/sec as compact `0 B/s`, `12.4 KB/s`, `3.2 MB/s`.
 */
export function formatBandwidthBps(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '0 B/s';
  if (bytesPerSec < 1024) return `${Math.round(bytesPerSec)} B/s`;
  const kb = bytesPerSec / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB/s`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB/s`;
  const gb = mb / 1024;
  return `${gb.toFixed(1)} GB/s`;
}

function mapMonitorPixel(position: number, start: number, length: number, desktopLength: number): number {
  // A captured pointer can leave the viewport. Round the shared monitor boundary
  // once and keep the last pixel strictly before the next monitor.
  const last = Math.round(start + length) - 1;
  const pixel = Math.max(Math.round(start), Math.min(last, Math.round(start + position * length)));
  return Math.max(0, Math.min(Math.round(desktopLength) - 1, pixel));
}

/**
 * Map a DOM pointer position inside a rendered viewport rectangle into virtual
 * desktop framebuffer pixel coordinates, supporting both full-desktop view and
 * single-monitor cropped view (`activeMonitorRect` in framebuffer space).
 */
export function mapViewportToVirtualDesktopCoords(
  clientX: number,
  clientY: number,
  rect: { left: number; top: number; width: number; height: number },
  virtualSize: { width: number; height: number },
  activeMonitorRect?: { left: number; top: number; width: number; height: number } | null,
): { x: number; y: number } {
  if (
    !rect
    || !virtualSize
    || rect.width <= 0
    || rect.height <= 0
    || virtualSize.width <= 0
    || virtualSize.height <= 0
  ) {
    return { x: 0, y: 0 };
  }

  const nx = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
  const ny = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));

  const slice = activeMonitorRect && activeMonitorRect.width > 0 && activeMonitorRect.height > 0
    ? activeMonitorRect : null;
  return {
    x: mapMonitorPixel(nx, slice?.left ?? 0, slice?.width ?? virtualSize.width, virtualSize.width),
    y: mapMonitorPixel(ny, slice?.top ?? 0, slice?.height ?? virtualSize.height, virtualSize.height),
  };
}

export type RdpAutoFallbackStage = 'none' | 'tls' | 'rdp';

// These hints are for the disconnect dialog only. Code 103 describes a
// failed dial, and cannot tell whether macOS denied local network access.
export function resolveRemoteDesktopDisconnectHint(
  protocol: RemoteDesktopProtocol,
  message: string | null,
  isMac: boolean,
): 'macLocalNetwork' | 'otherUser' | 'transportClosed' | null {
  if (protocol !== 'rdp' || !message) return null;
  if (isMac && /\bRDCleanPath error:\s*target unreachable \(code 103\)/i.test(message)) {
    return 'macLocalNetwork';
  }
  if (/\bAnother user connected to the server, forcing the disconnection of the current connection\b/i.test(message)) {
    return 'otherUser';
  }
  // An empty close reason does not distinguish a network change from a
  // server-side disconnect. Keep explicit reasons and auth errors intact.
  if (/^(?:read frame(?: by hint)?:\s*|\[read frame(?: by hint)?\]\s*custom error:\s*)?WebSocket Closed:\s*code:\s*100[56],\s*reason:\s*$/i.test(message.trim())) {
    return 'transportClosed';
  }
  return null;
}

export interface RdpNegotiatedSecurityInfo {
  standardRdp: boolean;
  encrypted: boolean;
  method: 'tls' | 'rc4-128' | 'rc4-56' | 'rc4-40' | 'fips' | 'none';
  level: 'enhanced' | 'low' | 'client-compatible' | 'high' | 'fips' | 'none';
}

const STANDARD_RDP_ONLY_ERROR_RE =
  /server only supports standard rdp security|ssl_not_allowed_by_server|standard rdp security is not supported|server selected standard_rdp_security/i;

// IronRDP's ConnectionInitiationWaitConfirm returns ConnectorErrorKind::Reason
// (mapped to IronErrorKind::General, not NegotiationFailure) when a server
// responds with X.224 Connection Confirm selecting PROTOCOL_RDP
// (STANDARD_RDP_SECURITY) while the client advertised Enhanced RDP Security
// (SSL / HYBRID / HYBRID_EX).
const STANDARD_RDP_PROTOCOL_MISMATCH_RE =
  /client advertised [^\n]*,\s*but server selected standard_rdp_security/i;

/**
 * Resolve the effective RDP security mode for a connection attempt given the
 * user's configured mode and any active `auto`-mode negotiation fallback stage.
 */
export function resolveEffectiveRdpSecurityMode(
  configuredMode: RdpSecurityMode | undefined,
  autoFallbackStage: RdpAutoFallbackStage,
): RdpSecurityMode {
  const mode = configuredMode ?? DEFAULT_RDP_SECURITY_MODE;
  if (mode !== 'auto') return mode;
  if (autoFallbackStage === 'tls') return 'tls';
  if (autoFallbackStage === 'rdp') return 'rdp';
  return 'auto';
}

/**
 * Decide the next `auto`-mode negotiation fallback stage after a pre-auth
 * negotiation failure or X.224 initiation mismatch where the server selected
 * `STANDARD_RDP_SECURITY`. Explicit security modes (`nla`, `tls`, `rdp`) never
 * auto-downgrade, and auth or non-negotiation errors never retry.
 */
export function resolveNextRdpAutoFallback(options: {
  configuredMode: RdpSecurityMode | undefined;
  currentStage: RdpAutoFallbackStage;
  isNegotiationFailure: boolean;
  isAuthError?: boolean;
  errorMessage?: string;
}): Exclude<RdpAutoFallbackStage, 'none'> | null {
  const mode = options.configuredMode ?? DEFAULT_RDP_SECURITY_MODE;
  if (mode !== 'auto' || options.isAuthError) {
    return null;
  }
  if (options.currentStage === 'rdp') {
    return null;
  }
  const errorMessage = options.errorMessage ?? '';
  // An empty relay close can happen after CredSSP has already sent credentials.
  // Never replay them using a different security mode on that signal.
  if (resolveRemoteDesktopDisconnectHint('rdp', errorMessage.split('\n', 1)[0], false) === 'transportClosed') {
    return null;
  }
  if (!options.isNegotiationFailure) {
    if (STANDARD_RDP_PROTOCOL_MISMATCH_RE.test(errorMessage)) {
      return 'rdp';
    }
    return null;
  }
  if (STANDARD_RDP_ONLY_ERROR_RE.test(errorMessage)) {
    return 'rdp';
  }
  if (options.currentStage === 'none') {
    return 'tls';
  }
  if (options.currentStage === 'tls') {
    return 'rdp';
  }
  return null;
}

/**
 * Format a compact badge label for Standard RDP Security (RC4 / FIPS / None).
 * Returns `null` for Enhanced RDP Security (TLS / NLA).
 */
export function formatStandardRdpSecurityBadge(
  info: RdpNegotiatedSecurityInfo | null | undefined,
): string | null {
  if (!info?.standardRdp) return null;
  switch (info.method) {
    case 'rc4-128':
      return 'RC4-128';
    case 'rc4-56':
      return 'RC4-56';
    case 'rc4-40':
      return 'RC4-40';
    case 'fips':
      return 'FIPS';
    case 'none':
      return 'Unencrypted';
    default:
      return null;
  }
}
