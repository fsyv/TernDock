import { useSyncExternalStore } from 'react';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { desktopPluginId, desktopPort } from '../../domain/nativeDesktop';
import type { Host } from '../../types';

let snapshot: NetcattyInstalledPlugin[] = [];
let generation = 0;
let unsubscribe: (() => void) | undefined;
const subscribers = new Set<() => void>();
function refresh() {
  const rev = ++generation;
  const bridge = netcattyBridge.get();
  if (!bridge?.nativeDesktop) return;
  void bridge.listPlugins?.().then(plugins => {
    if (generation !== rev) return;
    snapshot = plugins.filter(p => p.enabled && p.manifest?.main?.native?.kind === 'desktop');
    subscribers.forEach(notify => notify());
  }).catch(() => {
    if (generation !== rev) return;
    snapshot = [];
    subscribers.forEach(notify => notify());
  });
}
function subscribe(notify: () => void) {
  subscribers.add(notify);
  if (subscribers.size === 1) {
    unsubscribe = netcattyBridge.get()?.onPluginContributionsChanged?.(refresh);
    refresh();
  }
  return () => {
    subscribers.delete(notify);
    if (!subscribers.size) { ++generation; unsubscribe?.(); snapshot = []; }
  };
}
export const useNativeDesktops = () => useSyncExternalStore(subscribe, () => snapshot, () => snapshot);
// Keep contributions warm while the vault is open. In particular, don't insert
// an item under the pointer after a host context menu has already appeared.
export const watchNativeDesktops = () => subscribe(() => {});

export async function openNativeDesktop(host: Host) {
  const id = desktopPluginId(host);
  const bridge = netcattyBridge.get();
  if (!id || !bridge?.nativeDesktop) throw new Error('Desktop extension unavailable');
  // Intentionally do not send a host object, credentials or vault references.
  return bridge.nativeDesktop(id, 'connect', { address: host.hostname.trim(), port: desktopPort(host) });
}
