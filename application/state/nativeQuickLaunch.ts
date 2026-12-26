import { NATIVE_APP_FAVORITES, NATIVE_APP_LINK, NATIVE_APP_OWNER, NATIVE_APP_PINNED, NATIVE_APP_RECENT } from '../../infrastructure/config/storageKeys';
import { useSyncExternalStore } from 'react';
import { parseDesktopSurface, parseSurfaceCatalog, parseSurfaceFeatures, windowOwnerId, type DesktopSurface } from '../../domain/desktopSurfaces';
import { desktopPluginId, desktopPort, withNativeDesktop } from '../../domain/nativeDesktop';
import type { Host, TerminalSession } from '../../domain/models';
import { LOCAL_STORAGE_ADAPTER_CHANGED_EVENT, localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';

export function desktopScope(plugin: string | undefined, hostId: string, port: number) {
  return JSON.stringify([plugin, hostId, port]);
}

// A host chooses its own opaque stable app IDs. Favorites can include the
// app's display name, never window titles, command lines or live handles.
const stable = (id: unknown): id is string => typeof id === 'string' && /^app:[a-zA-Z0-9_-]{1,96}$/.test(id);
const fingerprint = (id: unknown): id is string => typeof id === 'string' && /^[a-f0-9]{64}$/.test(id);
function favorites(raw: string): string[] {
  if (!raw) return [];
  try {
    const list = JSON.parse(raw);
    return Array.isArray(list) ? [...new Set(list.filter(stable))] : [];
  } catch { return []; }
}

function subscribeStorage(notify: () => void) {
  window.addEventListener('storage', notify);
  window.addEventListener(LOCAL_STORAGE_ADAPTER_CHANGED_EVENT, notify);
  return () => {
    window.removeEventListener('storage', notify);
    window.removeEventListener(LOCAL_STORAGE_ADAPTER_CHANGED_EVENT, notify);
  };
}

type Shortcut = { id: string; title: string; peerId: string };

export class SharingPausedError extends Error {}

function parseShortcuts(data: unknown): Shortcut[] {
  if (!Array.isArray(data)) return [];
  return data.flatMap(item => {
    const app = parseDesktopSurface({ kind: 'app', id: item?.id, title: item?.title });
    return app && stable(app.id) && fingerprint(item?.peerId)
      ? [{ id: app.id, title: app.title, peerId: item.peerId as string }] : [];
  });
}

function shortcuts(raw: string): Shortcut[] {
  if (!raw) return [];
  try { return parseShortcuts(JSON.parse(raw)); }
  catch { return []; }
}

function recentApps(raw: string, peerId?: string, address?: string): Shortcut[] {
  if (!raw) return [];
  try {
    const data = JSON.parse(raw);
    if (!fingerprint(data?.peerId) || (!address && !peerId) ||
        (address && data.address !== address) || (peerId && data.peerId !== peerId)) return [];
    return parseShortcuts(data.apps).filter(app => app.peerId === data.peerId).slice(0, 8);
  } catch { return []; }
}

export function forgetApplicationEndpoint(host: Host) {
  // A host saved as SSH or RDP may have opened apps on a plugin's default port.
  // Do not infer that port from the primary protocol.
  try {
    for (const prefix of [NATIVE_APP_OWNER, NATIVE_APP_RECENT]) {
      for (const key of localStorageAdapter.keysByPrefix(prefix)) {
        try {
          const scope = JSON.parse(key.slice(prefix.length));
          if (Array.isArray(scope) && scope[1] === host.id) localStorageAdapter.remove(key);
        } catch { /* Leave unrelated or malformed keys alone. */ }
      }
    }
  } catch { /* A host edit should not depend on storage availability. */ }
}

function savedOwner(raw: string, address?: string): string | undefined {
  if (!raw || !address) return;
  try {
    const data = JSON.parse(raw);
    if (data?.address === address && fingerprint(data.peerId)) return data.peerId;
  } catch { /* Do not offer offline shortcuts until the device is verified. */ }
}

export function useFavoriteApps(scope?: string, peerId?: string, address?: string) {
  const key = NATIVE_APP_FAVORITES + scope;
  const pinned = NATIVE_APP_PINNED + scope;
  const recentKey = NATIVE_APP_RECENT + scope;
  function read(name: string) {
    if (!scope) return '';
    try { return localStorageAdapter.readString(name) ?? ''; }
    catch { return ''; }
  }
  const raw = useSyncExternalStore(subscribeStorage, () => read(key), () => '');
  const saved = useSyncExternalStore(subscribeStorage, () => read(pinned), () => '');
  const recentRaw = useSyncExternalStore(subscribeStorage, () => read(recentKey), () => '');
  const ownerRaw = useSyncExternalStore(subscribeStorage, () => read(NATIVE_APP_OWNER + scope), () => '');
  const owner = peerId ?? savedOwner(ownerRaw, address);
  const history = owner ? recentApps(recentRaw, owner, address) : [];
  const bindings = shortcuts(saved);
  const otherPeer = (item: Shortcut) => !!owner && item.peerId !== owner;
  const foreign = new Set(bindings.filter(otherPeer).map(item => item.id));
  const ids = favorites(raw).filter(id => !foreign.has(id));
  const pinnedIds = new Set(ids);
  const savedApps = bindings.filter(app => pinnedIds.has(app.id) && app.peerId === owner);
  return {
    ids, recent: history.map(item => item.id),
    shortcuts: [...savedApps, ...history.filter(item => !savedApps.some(app => app.id === item.id))],
    forgetRecent(id?: string) {
      if (!scope || !address || !owner) return false;
      try {
        const current = recentApps(read(recentKey), owner, address);
        if (!current.length) return false;
        const apps = id ? current.filter(item => item.id !== id) : [];
        if (apps.length) return localStorageAdapter.write(recentKey, { peerId: owner, address, apps });
        localStorageAdapter.remove(recentKey);
        return true;
      } catch { return false; }
    },
    toggle(app: DesktopSurface) {
      if (!scope || app.kind !== 'app' || !stable(app.id)) return false;
      const current = favorites(read(key));
      const stored = shortcuts(read(pinned));
      const starred = current.includes(app.id) && !stored.some(item => item.id === app.id && otherPeer(item));
      const next = current.filter(id => id !== app.id);
      if (!starred) next.unshift(app.id);
      const keep = new Set(next);
      const entries = stored.filter(item => item.id !== app.id && keep.has(item.id));
      if (!starred && fingerprint(peerId)) entries.unshift({ id: app.id, title: app.title, peerId });
      try {
        if ((entries.length || read(pinned)) && !localStorageAdapter.write(pinned, entries)) return false;
        return localStorageAdapter.write(key, next);
      }
      catch { return false; }
    },
  };
}

type Live = {
  id: string; hostId: string; address: string; plugin: string; port: number; root: boolean;
  granted: boolean; ready: boolean; paused: boolean; readOnly: boolean;
  peerId?: string;
  catalog?: boolean;
  surfaces?: readonly DesktopSurface[];
  features?: readonly string[];
  canView?: boolean;
  boundWindow?: string;
  recentRecorded?: boolean;
  apps: readonly DesktopSurface[];
};
type Intent = {
  hostId: string; plugin: string; address: string; port: number; app: Shortcut;
  resolve: () => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout>;
};
const pending = new Map<string, Intent>();
function take(id: string) {
  const request = pending.get(id);
  if (request) {
    clearTimeout(request.timer);
    pending.delete(id);
  }
  return request;
}
function cancel(id: string) {
  take(id)?.reject(new Error('Remote application authorization changed'));
}

// A favorite click belongs to exactly one connection and is consumed
// before dispatch, even if ready/catalog notifications are later replayed.
export function launchWhenReady(sessionId: string, host: Host, plugin: string, app: Shortcut): Promise<void> {
  if (!sessionId || pending.has(sessionId) || !fingerprint(app.peerId) || !stable(app.id)) {
    return Promise.reject(new Error('Remote application unavailable'));
  }
  const current = views.get(sessionId);
  if (current?.paused) return Promise.reject(new SharingPausedError());
  if (current?.ready && (current.readOnly || current.canView === false)) {
    return Promise.reject(new Error('Remote application unavailable'));
  }
  return new Promise<void>((resolve, reject) => {
    pending.set(sessionId, { hostId: host.id, plugin, address: host.hostname, port: desktopPort(host), app,
      resolve, reject, timer: setTimeout(() => cancel(sessionId), 120_000) });
    // The catalog can arrive before connectToHost returns an existing session.
    if (current) checkIntent(current);
  });
}
function checkIntent(view: Live) {
  const request = pending.get(view.id);
  if (!request || !view.ready || !view.catalog) return;
  const { app } = request;
  if (!view.root || view.paused || !view.granted || view.readOnly || view.hostId !== request.hostId
    || view.address !== request.address || view.port !== request.port || view.plugin !== request.plugin
    || view.peerId !== app.peerId || !view.apps.some(a => a.id === app.id && a.title === app.title)) {
    cancel(view.id);
    return;
  }
  take(view.id);
  void openApplication(view, app)
    .then(request.resolve, request.reject);
}
const views = new Map<string, Live>();
let picker: { id: string; appId?: string } | undefined;

function recordRecentApp(view: Live, surface: TerminalSession['desktopView']) {
  if (!surface || !view.ready || view.recentRecorded || !view.peerId || !view.canView || view.paused) return;
  const id = surface.kind === 'app' ? surface.nativeSurfaceId : surface.kind === 'window' ? surface.parentId : undefined;
  if (!stable(id)) return;
  // Only a catalog can supply a name. A window title may contain a private document path.
  const source = [view, views.get(surface.nativeParentSessionId), views.get(surface.groupId)].find(candidate => candidate?.canView && !candidate.paused &&
    candidate.peerId === view.peerId && candidate.hostId === view.hostId && candidate.address === view.address &&
    candidate.plugin === view.plugin && candidate.port === view.port && candidate.apps.some(app => app.id === id));
  const app = source?.apps.find(item => item.id === id);
  if (!app) return;
  view.recentRecorded = true;
  const key = NATIVE_APP_RECENT + desktopScope(view.plugin, view.hostId, view.port);
  const { peerId, address } = view;
  try {
    const prior = recentApps(localStorageAdapter.readString(key) ?? '', peerId, address);
    const apps = [{ id, title: app.title, peerId }, ...prior.filter(item => item.id !== id)].slice(0, 8);
    localStorageAdapter.write(key, { peerId, address, apps });
  } catch { /* Storage is optional. Never interrupt an active window. */ }
}

function applicationWindows(view: Live, appId: string) {
  return view.surfaces?.filter(item => item.kind === 'window' && windowOwnerId(item) === appId) ?? [];
}

function openApplication(view: Live, app: DesktopSurface | Shortcut) {
  const windows = applicationWindows(view, app.id);
  if (windows.length > 1) {
    // A catalog tab may be in the background when a shortcut is clicked.
    showApplicationPicker(view.id, app.id);
    return Promise.resolve();
  }
  // If the window disappeared, the choice expires. Never relaunch it.
  if (windows.length) return openCatalogItem(view, windows[0].id);
  return sunshine.openNativeSurface(view.id, app.id, view.peerId
    ? { expectedPeer: view.peerId, expectedTitle: app.title } : undefined);
}
export function openCatalogItem(view: Live, id: string, newInstance = false) {
  if (views.get(view.id) !== view || view.paused || !view.ready ||
      !view.surfaces?.some(item => item.id === id)) return Promise.reject(new Error('View expired'));
  return sunshine.openNativeSurface(view.id, id, { newInstance, catalogPeer: view.peerId });
}
// Only an explicit desktop request can add a display to an app-only connection.
export function openDesktopAlongside(id: string) {
  const view = views.get(id);
  if (!view?.ready || view.paused || !view.peerId) return false;
  const screens = view.surfaces?.filter(item => item.kind === 'display');
  if (screens?.length !== 1) {
    showApplicationPicker(id);
    return true;
  }
  void openCatalogItem(view, screens[0].id).catch(() => {
    const current = views.get(id);
    if (current?.ready && !current.paused && current.peerId === view.peerId) showApplicationPicker(id);
  });
  return true;
}
export function showApplicationPicker(id?: string, appId?: string) {
  picker = id ? { id, appId } : undefined;
  changed();
}
export function useApplicationPicker() {
  useSyncExternalStore(subscribe, () => revision, () => 0);
  const view = picker && views.get(picker.id);
  if (!view?.ready || view.paused) return;
  const appId = picker?.appId;
  const app = appId && view.canView ? view.apps.find(item => item.id === appId) : undefined;
  const windows = app && applicationWindows(view, app.id);
  // Keep the parent for icons and favorites, but never offer to launch it
  // if all of the windows disappeared while the user was choosing.
  const surfaces = appId
    ? app && windows?.length ? [app, ...windows] : []
    : view.surfaces ?? [];
  return { view, appId, title: app?.title, surfaces };
}
// A paused session or one without app access must not offer offline
// shortcuts. Its catalog may have been cleared when access changed.
function existingCatalog(host: Host, plugin: string, port: number) {
  const matches = Array.from(views.values()).filter(v => v.hostId === host.id && v.address === host.hostname
    && v.port === port && v.plugin === plugin && (v.paused || (v.ready && (v.catalog || v.canView === false))));
  return matches.find(v => !v.paused && v.catalog) ?? matches[0];
}
export async function browseApplications(host: Host, plugin: string, defaultPort: number) {
  const port = desktopPluginId(host) ? desktopPort(host) : defaultPort;
  const live = existingCatalog(host, plugin, port);
  if (live && !live.paused) {
    showApplicationPicker(live.id);
    return;
  }
  const runtime = (await import('./appRuntimeBridge')).getAppSessionRuntime();
  if (!runtime) throw new Error('Session unavailable');
  runtime.connectToHost(withNativeDesktop(host, plugin, port), { catalog: true });
}
const listeners = new Set<() => void>();
let revision = 0;
const changed = () => {
  revision++;
  for (const notify of listeners) notify();
};
const subscribe = (notify: () => void) => {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
};

export function boundWindow(sessionId: string) {
  return views.get(sessionId)?.boundWindow;
}

export function forgetQuickLaunch(id: string) {
  cancel(id);
  if (id === picker?.id) picker = undefined;
  if (views.delete(id)) changed();
}

/** The shell continues to receive events from detached windows. */
export function updateQuickLaunch(session: TerminalSession, event: SunshineEvent) {
  const plugin = desktopPluginId(session);
  if (!plugin || session.id !== event.sessionId || session.hostId !== event.hostId) return;
  const previous = views.get(session.id);
  const next: Live = previous ? { ...previous } : {
    id: session.id, hostId: session.hostId, address: session.hostname, plugin, port: desktopPort(session),
    root: !session.desktopView, granted: false, ready: false, paused: false,
    readOnly: !!session.sunshineConfig?.viewOnly, apps: [],
  };
  switch (event.type) {
    case 'approval':
      if (session.id === picker?.id) picker = undefined;
      if (next.root && event.identityChanged) {
        const scope = desktopScope(plugin, next.hostId, next.port);
        try {
          localStorageAdapter.remove(NATIVE_APP_OWNER + scope);
          localStorageAdapter.remove(NATIVE_APP_RECENT + scope);
        } catch { /* A blocked local store must not block approval. */ }
      }
      if (views.delete(session.id)) changed();
      if (pending.has(session.id) && event.peerId !== pending.get(session.id)?.app.peerId) cancel(session.id);
      return;
    case 'reconnecting':
    case 'error':
    case 'closed':
      return forgetQuickLaunch(session.id);
    case 'grant':
      next.peerId = fingerprint(event.peerId) ? event.peerId : undefined;
      next.canView = event.permissions?.extra?.applications === true;
      next.granted = event.permissions?.input === true && event.permissions.extra?.applications === true;
      if (next.root) {
        const scope = desktopScope(plugin, next.hostId, next.port);
        const key = NATIVE_APP_RECENT + scope;
        try {
          const ownerKey = NATIVE_APP_OWNER + scope;
          if (!next.canView || !next.peerId) localStorageAdapter.remove(ownerKey);
          else if (!localStorageAdapter.write(ownerKey, { address: next.address, peerId: next.peerId })) {
            localStorageAdapter.remove(ownerKey);
          }
          const raw = localStorageAdapter.readString(key);
          if (raw && (!next.peerId || !next.canView || !recentApps(raw, next.peerId, next.address).length)) localStorageAdapter.remove(key);
        } catch { /* A blocked local store must not block a connection. */ }
      }
      if (!next.granted || pending.has(next.id) && pending.get(next.id)?.app.peerId !== next.peerId) cancel(next.id);
      if (previous && (previous.peerId !== next.peerId || previous.canView && !next.canView)) {
        if (next.id === picker?.id) picker = undefined;
        next.surfaces = [];
        next.catalog = false;
        next.apps = [];
        next.boundWindow = undefined;
      }
      break;
    case 'video':
      if (!session.desktopView || session.desktopView.kind !== 'app' || !event.boundWindow?.startsWith('window:')) return;
      next.boundWindow = event.boundWindow;
      break;
    case 'ready':
      next.ready = true;
      break;
    case 'pause':
      next.paused = event.paused !== false;
      if (next.paused) {
        if (next.id === picker?.id) picker = undefined;
        cancel(next.id);
      }
      break;
    case 'patch':
    case 'config': {
      const viewOnly = event.patch?.viewOnly ?? event.config?.viewOnly;
      if (typeof viewOnly !== 'boolean') return;
      next.readOnly = viewOnly;
      if (viewOnly) cancel(next.id);
      break;
    }
    case 'surfaces':
      next.catalog = true;
      next.features = parseSurfaceFeatures(event.capabilities);
      next.surfaces = parseSurfaceCatalog(event.surfaces) ?? [];
      if (session.nativeCatalog && next.peerId) next.ready = true;
      next.apps = next.features.includes('window')
        ? next.surfaces.filter(app => app.kind === 'app' && stable(app.id))
        : [];
      if (previous?.catalog && previous.ready === next.ready && JSON.stringify(previous.surfaces) === JSON.stringify(next.surfaces)
        && JSON.stringify(previous.features) === JSON.stringify(next.features)) return;
      break;
    default: return;
  }
  views.set(session.id, next);
  // A detached view may replay ready before its catalog or grant arrives.
  if (session.desktopView) recordRecentApp(next, session.desktopView);
  checkIntent(next);
  changed();
}

export function quickLaunchTarget(host: Pick<Host, 'id' | 'hostname' | 'protocol' | 'pluginConnection'>, plugin: string) {
  const adapter = desktopPluginId(host);
  if (adapter && adapter !== plugin) return;
  const candidates = Array.from(views.values()).filter(view => view.granted && view.ready &&
    !view.paused && !view.readOnly && view.apps.length > 0 && view.plugin === plugin &&
    view.hostId === host.id && view.address === host.hostname && (!adapter || desktopPort(host) === view.port));
  return candidates.find(view => view.root) ?? candidates[0];
}

type AppLink = Shortcut & { hostId: string; port: number; address: string };

export function canCreateApplicationLink(scope?: string, peerId?: string) {
  if (!scope || !fingerprint(peerId) || !sunshine.supportsAppLinks()) return false;
  try { return JSON.parse(scope)?.[0] === 'terndock.remote'; }
  catch { return false; }
}

export async function createApplicationLink(sessionId: string, nativeScope: string, address: string, peerId: string, app: DesktopSurface) {
  const [plugin, hostId, port] = JSON.parse(nativeScope);
  if (plugin !== 'terndock.remote' || !stable(app.id) || !fingerprint(peerId)) throw new Error('Invalid app');
  const item: AppLink = { id: app.id, title: app.title, peerId, hostId, port, address };
  const create = async () => {
    // Never repoint an existing shortcut after a device, host or application change.
    const saved = localStorageAdapter.keysByPrefix(NATIVE_APP_LINK).find(name => {
      if (!/^[0-9a-f]{32}$/.test(name.slice(NATIVE_APP_LINK.length))) return false;
      const entry = localStorageAdapter.read<AppLink>(name);
      return entry?.peerId === peerId && entry.hostId === hostId && entry.address === address &&
        entry.port === port && entry.id === app.id && entry.title === app.title;
    });
    const key = saved?.slice(NATIVE_APP_LINK.length) ?? crypto.randomUUID().replaceAll('-', '');
    if (!saved && !localStorageAdapter.write(NATIVE_APP_LINK + key, item)) throw new Error('Unavailable storage');
    try { return await sunshine.createAppLink(sessionId, app.id, app.title, peerId, key); }
    catch (error) {
      if (!saved) localStorageAdapter.remove(NATIVE_APP_LINK + key);
      throw error;
    }
  };
  return typeof navigator !== 'undefined' && navigator.locks
    ? navigator.locks.request('terndock-create-app-link', create) : create();
}

export async function launchAppLink(key: string, hosts: readonly Host[]) {
  const item = localStorageAdapter.read<AppLink>(NATIVE_APP_LINK + key);
  const plugin = 'terndock.remote';
  if (!item || !stable(item.id) || !fingerprint(item.peerId) || !Number.isInteger(item.port) || item.port < 1 || item.port > 65535) {
    throw new Error('Invalid app');
  }
  const host = hosts.find(h => h.id === item.hostId && h.hostname === item.address);
  if (!host || (desktopPluginId(host) && (desktopPluginId(host) !== plugin || desktopPort(host) !== item.port))) throw new Error('Host changed');
  const target = withNativeDesktop(host, plugin, item.port);
  const live = quickLaunchTarget(target, plugin);
  if (live) {
    if (live.peerId !== item.peerId || !live.apps.some(a => a.id === item.id && a.title === item.title)) throw new Error('App changed');
    return openApplication(live, item);
  }
  const catalog = existingCatalog(target, plugin, item.port);
  if (catalog) {
    if (catalog.peerId !== item.peerId) throw new Error('Host changed');
    if (catalog.paused) throw new SharingPausedError();
    showApplicationPicker(catalog.id);
    return;
  }
  const runtime = (await import('./appRuntimeBridge')).getAppSessionRuntime();
  const id = runtime?.connectToHost(target, { catalog: true });
  if (!id) throw new Error('Session not ready');
  await launchWhenReady(id, target, plugin, item);
}

export function useQuickLaunch(host: Host, plugin: string, defaultPort?: number) {
  useSyncExternalStore(subscribe, () => revision, () => 0);
  const view = quickLaunchTarget(host, plugin);
  const port = view?.port ?? (desktopPluginId(host) ? desktopPort(host) : defaultPort);
  const favorite = useFavoriteApps(port ? desktopScope(plugin, host.id, port) : undefined, view?.peerId, host.hostname);
  if (!view && port && defaultPort && favorite.shortcuts.length && !existingCatalog(host, plugin, port)) {
    return {
      offline: true,
      apps: favorite.shortcuts.map(app => ({ ...app, kind: 'app' as const })),
      favorites: favorite.ids,
      recent: favorite.recent,
      forgetRecent: favorite.forgetRecent,
      async launch(app: DesktopSurface) {
        const item = favorite.shortcuts.find(s => s.id === app.id && s.title === app.title);
        if (!item || quickLaunchTarget(host, plugin)) throw new Error('Reopen the host menu');
        const runtime = (await import('./appRuntimeBridge')).getAppSessionRuntime();
        if (!runtime) throw new Error('Session unavailable');
        const target = withNativeDesktop(host, plugin, port);
        const previous = runtime.sessions.find(s => !s.desktopView && s.hostId === host.id && desktopPluginId(s) === plugin);
        if (previous && (previous.status !== 'disconnected' || previous.poppedOut || previous.hostname !== host.hostname
          || desktopPort(previous) !== port)) {
          throw new Error('Reopen the host menu');
        }
        const session = runtime.connectToHost(target, { catalog: plugin === 'terndock.remote' });
        await launchWhenReady(session || (previous?.nativeCatalog ? previous.id : ''), target, plugin, item);
      },
    };
  }
  if (!view) return;
  return {
    offline: false,
    apps: [...view.apps].sort((a, b) => Number(favorite.ids.includes(b.id)) - Number(favorite.ids.includes(a.id))),
    favorites: favorite.ids,
    recent: favorite.recent,
    forgetRecent: favorite.forgetRecent,
    async launch(app: DesktopSurface) {
      const live = quickLaunchTarget(host, plugin);
      if (!live || live.id !== view.id || live.peerId !== view.peerId || !live.apps.some(a => a.id === app.id && a.title === app.title)) {
        throw new Error('Remote application unavailable');
      }
      await openApplication(live, app);
    },
  };
}
