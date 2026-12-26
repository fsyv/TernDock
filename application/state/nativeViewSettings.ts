import { windowOwnerId, type DesktopSurface } from '../../domain/desktopSurfaces';
import type { TerminalSession } from '../../domain/models';
import { desktopPluginId, desktopPort } from '../../domain/nativeDesktop';
import { normalizeStreamPreferences, type SunshineConfig } from '../../domain/sunshine';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';

// Restore only presentation preferences. A child cannot restore input,
// clipboard, automation or microphone privileges from an earlier connection.
const fields = [
  'width', 'height', 'resolution', 'fps', 'followRefresh', 'bitrate', 'quality', 'codec',
  'hardware', 'hdr', 'chroma444', 'audio', 'volume', 'channels', 'statistics', 'scaling',
  'rememberWindow', 'toolbarPinned', 'windowToolbarPinned',
] as const;

export function presentationSettings(value: SunshineConfig | null): SunshineConfig {
  const clean = normalizeStreamPreferences(value, true);
  return Object.fromEntries(fields.filter(key => value?.[key] !== undefined).map(key => [key, clean[key]]));
}

export function viewPreferenceKey(parent: TerminalSession, surface: DesktopSurface, peerId?: string) {
  const plugin = desktopPluginId(parent);
  if (!plugin || !peerId || !/^[a-f0-9]{64}$/.test(peerId)) return;
  const id = surface.kind === 'window' ? windowOwnerId(surface) : surface.id;
  if (!id || !/^(?:display|app):[\w.-]{1,96}$/.test(id)) return;
  return 'terndock.view-settings.v1.' + JSON.stringify([plugin, parent.hostId, desktopPort(parent), peerId, id]);
}

export function readViewSettings(key?: string): SunshineConfig {
  if (!key) return {};
  try { return presentationSettings(localStorageAdapter.read<SunshineConfig>(key)); }
  catch { return {}; }
}

export function rememberViewSettings(session: TerminalSession, patch: SunshineConfig) {
  const key = session.desktopView?.preferenceKey;
  if (!key) return;
  const changes = presentationSettings(patch);
  if (!Object.keys(changes).length) return;
  try { localStorageAdapter.write(key, { ...readViewSettings(key), ...changes }); }
  catch { /* A full local settings store must not cancel an accepted stream edit. */ }
}
