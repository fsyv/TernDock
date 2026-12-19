import type { Host, HostProtocol } from './models';
import { isPluginHostProtocol, isBuiltInHostProtocol } from './pluginConnection';
import { builtins, isHostChoice, sshTransport } from './protocols/builtins';

// Initial boot, authentication retry and reconnect must use the same transport.
// Never turn an unsupported desktop or unavailable protocol into an SSH attempt.
export function terminalLaunch(protocol: HostProtocol) {
  if (isPluginHostProtocol(protocol)) {
    return { starter: 'startPluginConnection', progress: 'Initializing plugin connection...' } as const;
  }
  if (isBuiltInHostProtocol(protocol)) {
    const plugin = builtins[protocol];
    if (plugin.kind === 'terminal') return plugin;
  }
  throw new Error('Unsupported terminal protocol: ' + protocol);
}

type TerminalTransportHost = Pick<Host, 'protocol' | 'moshEnabled' | 'etEnabled' | 'sunshineConfig'>
  & Partial<Pick<Host, 'hostname'>>;

/** Resolve the transport actually selected by the first-party session launcher. */
export function resolveEffectiveTerminalProtocol(host: TerminalTransportHost): HostProtocol {
  if (host.sunshineConfig?.enabled && host.sunshineConfig.defaultConnect &&
    (!host.protocol || isHostChoice(host.protocol))) return 'sunshine';
  if (host.protocol && host.protocol !== 'ssh') return host.protocol;
  const transport = sshTransport(host);
  return transport === 'ssh' && host.hostname === 'localhost' ? 'local' : transport;
}

/**
 * Whether a vault host can serve as an SSH jump (ProxyJump) hop.
 *
 * Chain hops are dialed over SSH, so ssh-family transports (including mosh/et
 * hosts, which bootstrap over SSH) qualify, while local shells, serial links,
 * telnet and plugin transports must never be materialized as jump hosts.
 * Hosts without an explicit protocol are legacy SSH entries.
 */
export function canServeAsSshJumpHost(
  host: Pick<Host, 'protocol'>,
): boolean {
  const protocol = host.protocol;
  return protocol === undefined || protocol === 'ssh' || protocol === 'mosh' || protocol === 'et';
}
