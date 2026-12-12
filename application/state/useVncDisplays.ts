import { useCallback, useMemo, useState } from 'react';
import type { Host } from '../../domain/models';
import {
  resolveVncDisplays, vncDisplayPreference, type VncDisplayPreference, type VncDisplaySelection,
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
    label => typeof label === 'string' && /mac[\s._-]?(?:mini|studio|book|pro|os)|imac/i.test(label),
  );
  const layout = useMemo(() => resolveVncDisplays(enabled ? size : null, reported, pref, mac),
    [enabled, size, reported, pref, mac]);

  const save = useCallback((value: VncDisplayPreference) => {
    setStored({ key, value });
    if (key) {
      try { localStorageAdapter.write(key, value); } catch { /* Keep the selection for this session. */ }
    }
  }, [key]);

  const select = useCallback((selected: VncDisplaySelection) => {
    if (selected !== 'all' && !layout.screens[selected]) return;
    const screenId = selected !== 'all' && layout.source === 'host' ? layout.screens[selected].id : undefined;
    save({ ...pref, selected, screenId });
  }, [pref, layout, save]);

  const changeMode = useCallback((mode: VncLayoutMode) => {
    if (mode !== pref.mode) save({ mode });
  }, [pref.mode, save]);

  const setDivider = useCallback((position: number) => {
    if (!size || (pref.mode !== 'horizontal' && pref.mode !== 'vertical')) return;
    const extent = pref.mode === 'vertical' ? size.height : size.width;
    if (!Number.isInteger(position) || position <= 0 || position >= extent) return;
    save({ ...pref, divider: { extent, position } });
  }, [pref, size, save]);

  return { ...layout, mode: pref.mode, reportedCount: reported.length, select, changeMode, setDivider, setReported };
}

export type VncDisplayControls = ReturnType<typeof useVncDisplays>;
