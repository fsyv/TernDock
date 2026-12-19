import { providerCatalog } from "../../packages/plugin-sdk/src/providers";
import { BUILT_IN_HOST_PROTOCOLS, type BuiltInHostProtocol, type Host } from '../models/connection';
import { getSunshinePort, hasSunshine } from '../sunshine';

// Host IDs are persisted in the vault and session snapshots. How a provider
// presents the session is independent of its serialized ID.
export const DEFAULT_RDP_PORT = 3389;
export const DEFAULT_VNC_PORT = 5900;

type ProtocolFlags = Pick<Host, 'protocol' | 'protocols' | 'telnetEnabled' | 'rdpConfig' | 'vncConfig' |
  'sunshineConfig' | 'moshEnabled' | 'etEnabled'>;

type HostChoice = {
  label: string;
  editable: boolean;
  order: number;
  enabled(host: ProtocolFlags): boolean;
  port(host: Host): number;
  viaSsh?(host: Host): boolean;
};

type Terminal = {
  kind: 'terminal';
  starter: 'startSSH' | 'startLocal' | 'startSerial' | 'startMosh' | 'startEt' | 'startTelnet';
  progress: string;
  choice?: HostChoice;
};

type Desktop = {
  kind: 'canvas' | 'stream';
  choice: HostChoice;
};

export const isValidPort = (value: unknown): value is number =>
  typeof value === 'number' && Number.isInteger(value) && value >= 1 && value <= 65535;

export function resolveTelnetPort(host: Pick<Host, 'protocol' | 'port' | 'telnetPort' | 'protocols'>): number {
  if (isValidPort(host.telnetPort)) return host.telnetPort;
  const listed = host.protocols?.find(p => p.protocol === 'telnet' && p.enabled)?.port;
  if (isValidPort(listed)) return listed;
  return host.protocol === 'telnet' && isValidPort(host.port) ? host.port : 23;
}

export function sshTransport(host: Pick<Host, 'protocol' | 'moshEnabled' | 'etEnabled'>) {
  if (host.protocol === 'mosh' || host.protocol === 'et') return host.protocol;
  if (host.moshEnabled) return 'mosh';
  if (host.etEnabled) return 'et';
  return 'ssh';
}

// This policy is shared by the picker, session snapshot and network transport.
// A companion has its own endpoint and must never inherit the SSH port.
function canvasChoice(id: 'rdp' | 'vnc', fallback: number, order: number) {
  const config = (host: ProtocolFlags) => id === 'rdp' ? host.rdpConfig : host.vncConfig;
  return {
    label: id.toUpperCase(), editable: true, order,
    enabled: h => h.protocol === id || config(h)?.enabled === true,
    port: h => {
      const port = config(h)?.port;
      if (isValidPort(port)) return port;
      return h.protocol === id && isValidPort(h.port) ? h.port : fallback;
    },
    viaSsh: h => h.protocol !== id && config(h)?.tunnelViaHostSsh !== false,
  } as const satisfies HostChoice;
}

export const builtins = providerCatalog({
  ssh: {
    kind: 'terminal', starter: 'startSSH', progress: 'Initializing secure channel...',
    choice: {
      label: 'SSH', order: 10, editable: true,
      enabled: h => !h.protocol || h.protocol === 'ssh' || h.protocol === 'mosh' || h.protocol === 'et'
        || !!h.protocols?.some(p => p.protocol === 'ssh' && p.enabled),
      port: h => h.protocols?.find(p => p.protocol === 'ssh')?.port || (h.protocol !== 'telnet' && h.port) || 22,
    },
  },
  telnet: {
    kind: 'terminal', starter: 'startTelnet', progress: 'Initializing Telnet connection...',
    choice: {
      label: 'Telnet', order: 70, editable: true,
      enabled: h => h.protocol === 'telnet' || !!h.telnetEnabled
        || !!h.protocols?.some(p => p.protocol === 'telnet' && p.enabled),
      port: resolveTelnetPort,
    },
  },
  mosh: {
    kind: 'terminal', starter: 'startMosh', progress: 'Initializing Mosh connection...',
    choice: {
      label: 'Mosh', order: 20, editable: false,
      enabled: h => h.protocol === 'mosh' || !!h.moshEnabled || !!h.protocols?.some(p => p.protocol === 'mosh' && p.enabled),
      port: h => h.protocols?.find(p => p.protocol === 'mosh' && p.enabled)?.port || h.port || 22,
    },
  },
  et: {
    kind: 'terminal', starter: 'startEt', progress: 'Initializing EternalTerminal connection...',
    choice: {
      label: 'EternalTerminal', order: 30, editable: false,
      enabled: h => h.protocol === 'et' || !!h.etEnabled || !!h.protocols?.some(p => p.protocol === 'et' && p.enabled),
      port: h => h.protocols?.find(p => p.protocol === 'et' && p.enabled)?.port || h.port || 22,
    },
  },
  local: { kind: 'terminal', starter: 'startLocal', progress: 'Initializing local shell...' },
  serial: { kind: 'terminal', starter: 'startSerial', progress: 'Initializing serial connection...' },
  vnc: { kind: 'canvas', choice: canvasChoice('vnc', DEFAULT_VNC_PORT, 60) },
  rdp: { kind: 'canvas', choice: canvasChoice('rdp', DEFAULT_RDP_PORT, 50) },
  sunshine: {
    kind: 'stream',
    choice: { label: 'Sunshine', order: 40, editable: true, enabled: hasSunshine, port: getSunshinePort },
  },
} as const satisfies Record<BuiltInHostProtocol, Terminal | Desktop>);

// An alternate SSH transport can use a different bootstrap endpoint.
// Do not replace the vault's SSH port, also used by SFTP and tunnel hops.
export function terminalSessionPort(host: Host) {
  if (host.protocol === 'telnet') return resolveTelnetPort(host);
  if (!host.protocol || host.protocol === 'ssh' || host.protocol === 'mosh' || host.protocol === 'et') {
    const id = sshTransport(host);
    if (id !== 'ssh') return builtins[id].choice.port(host);
  }
  return host.port;
}

type IdWith<T> = { [P in BuiltInHostProtocol]: (typeof builtins)[P] extends T ? P : never }[BuiltInHostProtocol];
export type HostChoiceProtocol = IdWith<{choice: HostChoice}>;
export type EditableHostProtocol = IdWith<{choice: {editable: true}}>;
export type CanvasProtocol = IdWith<{kind: 'canvas'}>;
export type DesktopProtocol = IdWith<Desktop>;

export function isDesktopProtocol(id?: string | null): id is DesktopProtocol {
  return !!id && Object.hasOwn(builtins, id) && builtins[id as BuiltInHostProtocol].kind !== 'terminal';
}

// Preserve the order presented by the connection chooser independently of
// storage order. Local shells and serial ports have dedicated entry points.
const choices = BUILT_IN_HOST_PROTOCOLS
  .filter((id): id is HostChoiceProtocol => 'choice' in builtins[id])
  .sort((a, b) => builtins[a].choice.order - builtins[b].choice.order);

export function isHostChoice(id: string): id is HostChoiceProtocol {
  return choices.some(choice => choice === id);
}

export function enabledChoices(host: ProtocolFlags): HostChoiceProtocol[] {
  return choices.filter(id => builtins[id].choice.enabled(host));
}

export function enabledEditors(host: ProtocolFlags): EditableHostProtocol[] {
  return enabledChoices(host).filter((id): id is EditableHostProtocol => builtins[id].choice.editable);
}

export function hostChoices(host: Host) {
  return choices.flatMap(id => {
    const choice: HostChoice = builtins[id].choice;
    // Legacy hosts without a protocols list also offer SSH in the manual picker.
    const legacySsh = id === 'ssh' && !host.protocols && !hasSunshine(host);
    if (!choice.enabled(host) && !legacySsh) return [];
    const description = id === 'sunshine' ? host.hostname
      : id + ' ' + host.hostname + (choice.viaSsh?.(host) ? ' · via SSH' : '');
    return [{ protocol: id, label: choice.label, port: choice.port(host), description }];
  });
}
