import { desktopPluginId, desktopPort, isPrivateLanAddress } from '../../domain/nativeDesktop';
import type { Host } from '../../domain/models';
import { wakeAddress } from '../../domain/nativeLan';
import { isPluginHostProtocol } from '../../domain/pluginConnection';
import { isValidPort } from '../../domain/protocols/builtins';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { nativeLan } from '../../infrastructure/services/nativeLan';

// Never sync observed hardware addresses, or treat a LAN neighbour as identity.
// A manually configured address always wins, including an incomplete edit.
const prefix = 'terndock.wake.v1.';
const learning = new Set<string>();
// A companion launch uses the desktop adapter's port, never the underlying
// SSH/RDP credentials, port or any old wake override on the source record.
export function wakeEndpoint(host: Host, plugin = desktopPluginId(host), port = desktopPort(host)) {
  if (!plugin || !host.id || !isValidPort(port) || !isPrivateLanAddress(host.hostname)) return;
  const own = desktopPluginId(host);
  if (isPluginHostProtocol(host.protocol) && (own !== plugin || desktopPort(host) !== port)) return;
  const address = host.hostname.trim();
  const key = prefix + JSON.stringify([host.id, plugin, address, port]);
  return { plugin, address, key, manual: own ? host.desktopWakeMac : undefined };
}

type Endpoint = NonNullable<ReturnType<typeof wakeEndpoint>>;

export function readWake(target?: Endpoint): string | undefined {
  if (!target) return;
  if (target.manual) return wakeAddress(target.manual);
  try { return wakeAddress(localStorageAdapter.readString(target.key)); }
  catch { return; }
}

export function wakeMac(host: Host): string | undefined {
  return readWake(wakeEndpoint(host));
}

export function forgetWake(host: Host) {
  if (!host.id) return;
  // Include every companion projection without matching IDs with the same prefix.
  try { localStorageAdapter.removeByPrefix(prefix + '[' + JSON.stringify(host.id) + ','); }
  catch { /* The vault may be unavailable during teardown. */ }
}

export async function learnWake(target: Endpoint, sessionId: string, current: () => boolean) {
  const request = JSON.stringify([sessionId, target.key]);
  if (target.manual || learning.has(request)) return;
  learning.add(request);
  try {
    let mac = await nativeLan.learnWake(target.plugin, sessionId, target.address);
    if (!mac && current()) {
      // A recently active Windows neighbour can still be waiting for reachability
      // confirmation. Recheck once without ever accepting a stale ARP entry.
      await new Promise<void>(resolve => window.setTimeout(resolve, 6000));
      if (!current()) return;
      mac = await nativeLan.learnWake(target.plugin, sessionId, target.address);
    }
    if (current() && mac) localStorageAdapter.writeString(target.key, mac);
  } catch {
    // No unambiguous on-link neighbour, non-Windows client, or locked vault.
    // Never interrupt media playback or guess from a discovery response.
  } finally {
    learning.delete(request);
  }
}

export function wakeAdapterChanged(reason: unknown) {
  return (reason instanceof Error ? reason.message : reason) === 'WAKE_ADAPTER_CHANGED';
}
