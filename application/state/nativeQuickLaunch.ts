import { useSyncExternalStore } from 'react';
import { parseDesktopSurface, parseSurfaceCatalog, parseSurfaceFeatures, type DesktopSurface } from '../../domain/desktopSurfaces';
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
  try {
    const list = JSON.parse(raw);
    return Array.isArray(list) ? [...new Set(list.filter(stable))].slice(0, 32) : [];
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

function shortcuts(raw: string): Shortcut[] {
  try {
    const data = JSON.parse(raw);
    if (!Array.isArray(data) || data.length > 32) return [];
    return data.flatMap(item => {
      const app = parseDesktopSurface({ kind: 'app', id: item?.id, title: item?.title });
      return app && stable(app.id) && fingerprint(item?.peerId)
        ? [{ id: app.id, title: app.title, peerId: item.peerId as string }] : [];
    });
  } catch { return []; }
}

export function useFavoriteApps(scope?: string, peerId?: string) {
  const key = 'terndock.favorite-apps.v1.' + scope;
  const pinned = 'terndock.favorite-launch.v1.' + scope;
  function read(name: string) {
    if (!scope) return '';
    try { return localStorageAdapter.readString(name) ?? ''; }
    catch { return ''; }
  }
  const raw = useSyncExternalStore(subscribeStorage, () => read(key), () => '');
  const saved = useSyncExternalStore(subscribeStorage, () => read(pinned), () => '');
  const ids = favorites(raw);
  return {
    ids,
    shortcuts: shortcuts(saved).filter(app => ids.includes(app.id) && (!peerId || app.peerId === peerId)),
    toggle(app: DesktopSurface) {
      if (!scope || app.kind !== 'app' || !stable(app.id)) return false;
      const current = favorites(read(key));
      const next = current.includes(app.id) ? current.filter(id => id !== app.id) : [app.id, ...current];
      if (next.length > 32) return false;
      const entries = shortcuts(read(pinned)).filter(item => item.id !== app.id && next.includes(item.id));
      if (next.includes(app.id) && fingerprint(peerId)) entries.unshift({ id: app.id, title: app.title, peerId });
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

// A favorite click belongs to exactly one new connection and is consumed
// before dispatch, even if ready/catalog notifications are later replayed.
export function launchWhenReady(sessionId: string, host: Host, plugin: string, app: Shortcut): Promise<void> {
  if (!sessionId || pending.has(sessionId) || !fingerprint(app.peerId) || !stable(app.id)) {
    return Promise.reject(new Error('Remote application unavailable'));
  }
  return new Promise<void>((resolve, reject) => {
    pending.set(sessionId, { hostId: host.id, plugin, address: host.hostname, port: desktopPort(host), app,
      resolve, reject, timer: setTimeout(() => cancel(sessionId), 120_000) });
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
  void sunshine.openNativeSurface(view.id, app.id, { expectedPeer: app.peerId, expectedTitle: app.title })
    .then(request.resolve, request.reject);
}
const views = new Map<string, Live>();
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

export function forgetQuickLaunch(id: string) {
  cancel(id);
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
      if (views.delete(session.id)) changed();
      if (pending.has(session.id) && event.peerId !== pending.get(session.id)?.app.peerId) cancel(session.id);
      return;
    case 'reconnecting':
    case 'error':
    case 'closed':
      return forgetQuickLaunch(session.id);
    case 'grant':
      next.peerId = fingerprint(event.peerId) ? event.peerId : undefined;
      next.granted = event.permissions?.input === true && event.permissions.extra?.applications === true;
      if (!next.granted || pending.has(next.id) && pending.get(next.id)?.app.peerId !== next.peerId) cancel(next.id);
      if (!next.granted) next.apps = [];
      break;
    case 'ready':
      next.ready = true;
      break;
    case 'pause':
      next.paused = event.paused !== false;
      if (next.paused) cancel(next.id);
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
      next.apps = parseSurfaceFeatures(event.capabilities).includes('window')
        ? (parseSurfaceCatalog(event.surfaces) ?? []).filter(app => app.kind === 'app' && stable(app.id))
        : [];
      if (previous?.catalog && previous.apps.length === next.apps.length && next.apps.every((a, i) =>
        a.id === previous.apps[i].id && a.title === previous.apps[i].title)) return;
      break;
    default: return;
  }
  views.set(session.id, next);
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

export function useQuickLaunch(host: Host, plugin: string, defaultPort?: number) {
  useSyncExternalStore(subscribe, () => revision, () => 0);
  const view = quickLaunchTarget(host, plugin);
  const port = view?.port ?? (desktopPluginId(host) ? desktopPort(host) : defaultPort);
  const favorite = useFavoriteApps(port ? desktopScope(plugin, host.id, port) : undefined, view?.peerId);
  if (!view && port && defaultPort && favorite.shortcuts.length) {
    return {
      offline: true,
      apps: favorite.shortcuts.map(app => ({ ...app, kind: 'app' as const })),
      favorites: favorite.ids,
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
        const session = runtime.connectToHost(target);
        await launchWhenReady(session || previous?.id || '', target, plugin, item);
      },
    };
  }
  if (!view) return;
  return {
    offline: false,
    apps: [...view.apps].sort((a, b) => Number(favorite.ids.includes(b.id)) - Number(favorite.ids.includes(a.id))),
    favorites: favorite.ids,
    async launch(app: DesktopSurface) {
      const live = quickLaunchTarget(host, plugin);
      if (!live || live.id !== view.id || live.peerId !== view.peerId || !live.apps.some(a => a.id === app.id && a.title === app.title)) {
        throw new Error('Remote application unavailable');
      }
      await sunshine.openNativeSurface(live.id, app.id, view.peerId
        ? { expectedPeer: view.peerId, expectedTitle: app.title } : undefined);
    },
  };
}
