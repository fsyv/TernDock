import { useMemo, useSyncExternalStore } from 'react';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { desktopPluginId, desktopPort, type NativeDesktopChoice } from '../../domain/nativeDesktop';
import type { Host } from '../../types';

// Desktop actions shared by the session, host list and settings.
export { nativeLan } from '../../infrastructure/services/nativeLan';
export { stageNativeDrop } from '../../infrastructure/services/nativeDrop';

let snapshot: NetcattyInstalledPlugin[] = [];
let generation = 0;
let unsubscribe: (() => void) | undefined;
const subscribers = new Set<() => void>();
function refresh() {
  const rev = ++generation;
  const bridge = netcattyBridge.get();
  if (!bridge?.nativeDesktop || !bridge.listPlugins) {
    if (snapshot.length) {
      snapshot = [];
      subscribers.forEach(notify => notify());
    }
    return;
  }
  void bridge.listPlugins().then(plugins => {
    if (generation !== rev) return;
    snapshot = plugins.filter(p => {
      const native = p.manifest?.main?.native;
      return native && (native.api === 1 || native.api === 2) && (native.kind === 'desktop' || native.kind === 'host');
    });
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
    if (typeof window !== 'undefined') window.addEventListener('netcatty:plugin-packages-changed', refresh);
    refresh();
  }
  return () => {
    subscribers.delete(notify);
    if (!subscribers.size) {
      ++generation;
      unsubscribe?.();
      if (typeof window !== 'undefined') window.removeEventListener('netcatty:plugin-packages-changed', refresh);
      snapshot = [];
    }
  };
}
export const useNativeExtensions = () => useSyncExternalStore(subscribe, () => snapshot, () => snapshot);

const inactive = () => () => {};
export function useNativeDesktopCapabilities(pluginId?: string) {
  const plugins = useSyncExternalStore(pluginId ? subscribe : inactive, () => snapshot, () => snapshot);
  const entry = plugins.find(plugin => plugin.id === pluginId && plugin.enabled)?.manifest?.main.native;
  return entry?.kind === 'desktop' && entry.api === 2 ? entry.capabilities : undefined;
}

// A Host accepts connections on this device and must never be offered as a client.
export function useNativeDesktops() {
  const plugins = useNativeExtensions();
  return useMemo(() => plugins.filter(p => p.enabled && p.manifest?.main.native?.kind === 'desktop'), [plugins]);
}

export function useNativeDesktopChoices(): NativeDesktopChoice[] {
  const plugins = useNativeExtensions();
  return useMemo(() => plugins.flatMap(({ id, manifest, enabled }) => {
    const entry = manifest?.main.native;
    if (!manifest || entry?.kind !== 'desktop') return [];
    return [{ id, name: manifest.name, defaultPort: entry.defaultPort, enabled,
      capabilities: entry.api === 2 ? entry.capabilities?.filter(capability =>
        entry.platform === 'windows-x86_64' || (capability !== 'discovery' && capability !== 'wake')) : undefined }];
  }), [plugins]);
}
// Keep contributions warm while the vault is open. In particular, don't insert
// an item under the pointer after a host context menu has already appeared.
export const watchNativeDesktops = () => subscribe(() => {});

// A v1 package still owns its own window. Never route an unknown package
// through the terminal provider or treat an inactive entry as enabled.
export function isIntegratedDesktop(host: Host) {
  const id = desktopPluginId(host);
  return !!id && snapshot.some(p => p.enabled && p.id === id && p.manifest?.main.native?.kind === 'desktop'
    && p.manifest.main.native.api === 2);
}

export async function openNativeDesktop(host: Host) {
  const id = desktopPluginId(host);
  const bridge = netcattyBridge.get();
  if (!id || !bridge?.nativeDesktop) throw new Error('Desktop extension unavailable');
  // Intentionally do not send a host object, credentials or vault references.
  return bridge.nativeDesktop(id, 'connect', { address: host.hostname.trim(), port: desktopPort(host) });
}
