import { useCallback, useMemo, useState } from 'react';
import type { Host } from '../../domain/models';
import {
  OFFICE_KEYS, type VncQuality, resolveVncDisplays, vncDisplayPreference, type VncDisplayPreference, type VncDisplaySelection,
  type VncLayoutMode, type VncScreen, type VncSize,
} from '../../domain/vncDisplays';
import { STORAGE_KEY_VNC_VIEW_PREFIX } from '../../infrastructure/config/storageKeys';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';

function readPreference(key: string) {
  try {
    return vncDisplayPreference(key ? localStorageAdapter.read(key) : null);
  } catch {
    return vncDisplayPreference(null);
  }
}

export function useVncDisplays(host: Host, enabled: boolean, size: VncSize | null, name: string | null) {
  const key = enabled && host.id && !host.ephemeral ? STORAGE_KEY_VNC_VIEW_PREFIX + host.id : '';
  const [stored, setStored] = useState(() => ({ key, value: readPreference(key) }));
  const pref = useMemo(() => stored.key === key ? stored.value : readPreference(key), [key, stored]);
  const [reported, setReported] = useState<VncScreen[]>([]);
  const mac = host.os === 'macos' || [host.label, host.hostname, name].some(
    value => typeof value === 'string' && /mac[\s._-]?(?:mini|studio|book|pro|os)|imac/i.test(value));
  const officeKeys = pref.officeKeys ?? (mac && typeof navigator !== 'undefined' && /Win/.test(navigator.platform) ? OFFICE_KEYS : '');
  const layout = useMemo(() => resolveVncDisplays(enabled ? size : null, reported, pref),
    [enabled, size, reported, pref]);

  const save = useCallback((value: VncDisplayPreference) => {
    value = { officeKeys: pref.officeKeys, quality: pref.quality, ...value };
    setStored({ key, value });
    if (key) {
      try { localStorageAdapter.write(key, value); } catch { /* Keep the selection for this session. */ }
    }
  }, [key, pref.officeKeys, pref.quality]);

  const select = useCallback((selected: VncDisplaySelection) => {
    if (selected !== 'all' && !layout.screens[selected]) return;
    const screenId = selected !== 'all' && layout.source === 'host' ? layout.screens[selected].id : undefined;
    save({ ...pref, selected, screenId });
  }, [pref, layout, save]);

  const changeMode = useCallback((mode: VncLayoutMode) => {
    if (mode !== pref.mode || (pref.extent && (pref.extent.width !== size?.width || pref.extent.height !== size?.height))) {
      save({ mode, extent: mode === 'auto' || mode === 'single' ? undefined : size ?? undefined });
    }
  }, [pref.mode, pref.extent, save, size]);

  const setCount = useCallback((count: number) => {
    if (!size || !Number.isInteger(count) || count < 2 || count > 16) return;
    save({ mode: pref.mode, extent: size, count });
  }, [pref.mode, size, save]);

  const setRegions = useCallback((regions: VncScreen[]) => {
    if (!size) return;
    save(vncDisplayPreference({ mode: 'custom', extent: size, regions, selected: regions.length - 1 }));
  }, [size, save]);

  const setDivider = useCallback((position: number) => {
    if (!size || (pref.mode !== 'horizontal' && pref.mode !== 'vertical')) return;
    const extent = pref.mode === 'vertical' ? size.height : size.width;
    if (!Number.isInteger(position) || position <= 0 || position >= extent) return;
    save({ ...pref, divider: { extent, position } });
  }, [pref, size, save]);

  const setQuality = useCallback((quality: VncQuality) => save({ ...pref, quality }), [pref, save]);
  const setOfficeKeys = useCallback((keys: string) => save({ ...pref, officeKeys: keys }), [pref, save]);

  return { ...layout, officeKeys, setOfficeKeys, quality: pref.quality ?? (mac ? 'high' : 'auto'), setQuality, mode: pref.mode, reportedCount: reported.length, select, changeMode, setDivider, setCount, setRegions, count: pref.count ?? 2, setReported };
}

export type VncDisplayControls = ReturnType<typeof useVncDisplays>;
