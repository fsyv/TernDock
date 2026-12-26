import type { Host } from '../../domain/models';
import { getSunshinePort } from '../../domain/sunshine';
import {
  applicationHost,
  applicationKey,
  type RemoteApplication,
  type ApplicationInventory,
} from '../../domain/remoteApplications';
import { sunshineRequest } from './bridge';
import { localStorageAdapter } from '../persistence/localStorageAdapter';

export const SHOW_APPS = 'terndock:show-apps';
export function showApps(host?: Host) {
  window.dispatchEvent(new CustomEvent(SHOW_APPS, { detail: host?.id }));
}
function endpoint(host: Host) {
  return { hostId: host.id, address: host.hostname, port: getSunshinePort(host) };
}
interface Prefs {
  favorite?: boolean;
  windowToolbarPinned?: boolean;
  toolbarPinned?: boolean;
  recent?: number;
  scaling?: 'fit' | 'stretch' | 'original';
}
const prefix = 'terndock.apps.v1.';
function read<T>(key: string, fallback: T): T {
  try {
    return localStorageAdapter.read<T>(prefix + key) ?? fallback;
  } catch {
    return fallback;
  }
}
function save(key: string, value: unknown) {
  try {
    localStorageAdapter.write(prefix + key, value);
  } catch {
    /* storage unavailable */
  }
}
export const appPrefs = (key: string) => read<Prefs>(key, {});
export function patchPrefs(key: string, patch: Prefs) {
  save(key, { ...appPrefs(key), ...patch });
}
export function selectedHost(host: Host, app: NonNullable<Host['sunshineApp']>) {
  const prefs = appPrefs(applicationKey(host, app));
  const result = applicationHost(host, app, prefs.scaling);
  for (const key of ['windowToolbarPinned', 'toolbarPinned'] as const) {
    if (prefs[key] !== undefined) result.sunshineConfig![key] = prefs[key];
  }
  return result;
}
export async function clearApplicationCache(hostId: string) {
  const identity = JSON.stringify([hostId]).slice(0, -1) + ',';
  try {
    localStorageAdapter.removeByPrefix(prefix + identity);
  } catch {
    /* storage unavailable */
  }
  const cache = await globalThis.caches?.open('td-app-posters-v1').catch(() => undefined);
  if (!cache) return;
  const path = '/td-app-poster/' + encodeURIComponent(identity);
  for (const req of await cache.keys())
    if (new URL(req.url).pathname.startsWith(path)) await cache.delete(req);
}
export const cachedApps = (host: Host) => read<RemoteApplication[]>(applicationKey(host), []);
export async function inventory(host: Host) {
  const data = await sunshineRequest<ApplicationInventory>('applications', endpoint(host));
  save(applicationKey(host), data.apps);
  return data;
}
export function quitApp(host: Host, app: RemoteApplication) {
  return sunshineRequest('quitApplication', { ...endpoint(host), appId: app.id, appName: app.name });
}

// Fetch covers only for visible cards. A missing or stale cover never blocks a launch.
let active = 0;
const waiting: Array<() => void> = [];
function waitForCover(signal: AbortSignal) {
  return new Promise<boolean>(resolve => {
    const start = () => {
      signal.removeEventListener('abort', cancel);
      resolve(true);
    };
    const cancel = () => {
      const index = waiting.indexOf(start);
      if (index !== -1) waiting.splice(index, 1);
      resolve(false);
    };
    waiting.push(start);
    signal.addEventListener('abort', cancel, { once: true });
  });
}

export async function poster(host: Host, app: RemoteApplication, signal: AbortSignal) {
  if (signal.aborted) return;
  const url = new URL('/td-app-poster/' + encodeURIComponent(applicationKey(host, app)), location.href);
  const cache = await globalThis.caches?.open('td-app-posters-v1').catch(() => undefined);
  const current = await cache?.match(url).catch(() => undefined);
  if (signal.aborted) return;
  if (current && app.art_version && current.headers.get('version') === encodeURIComponent(app.art_version))
    return current.text();
  if (active < 3) active++;
  else if (!await waitForCover(signal)) return;
  try {
    if (signal.aborted) return;
    const data = await sunshineRequest<string>('appPoster', { ...endpoint(host), appId: app.id });
    await cache
      ?.put(url, new Response(data, { headers: { version: encodeURIComponent(app.art_version) } }))
      .catch(() => {});
    return data;
  } catch {
    return current?.text();
  } finally {
    // Hand the slot to the next visible cover without opening a fourth slot.
    const next = waiting.shift();
    if (next) next();
    else active--;
  }
}
