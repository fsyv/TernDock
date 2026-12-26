import { maxLayoutScreens, validScreen, type Screen } from '../../domain/nativeWorkspace';
import { NATIVE_DISPLAY_PRESETS } from '../../infrastructure/config/storageKeys';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';

export type DisplayPreset = { name: string; screens: Screen[] };
export const maxDisplayPresets = 12;
export const maxDisplayPresetName = 48;

// The caller scopes physical display IDs to the paired host. These layouts stay on this client.
export function readDisplayPresets(scope: string): DisplayPreset[] {
  try {
    const items = localStorageAdapter.read<unknown>(NATIVE_DISPLAY_PRESETS + scope);
    return Array.isArray(items) ? items.slice(0, maxDisplayPresets).filter(item =>
      item && typeof item.name === 'string' && item.name.length <= maxDisplayPresetName &&
      Array.isArray(item.screens) && item.screens.length <= maxLayoutScreens && item.screens.every(validScreen)) : [];
  } catch {
    return [];
  }
}

export function writeDisplayPresets(scope: string, presets: DisplayPreset[]): boolean {
  try {
    return localStorageAdapter.write(NATIVE_DISPLAY_PRESETS + scope, presets);
  } catch {
    return false;
  }
}
