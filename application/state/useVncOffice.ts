import { useMemo, useState } from 'react';
import { isOfficeSshTarget } from '../../domain/vncOffice';
import type { Host } from '../../domain/models';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { STORAGE_KEY_VNC_SSH_PREFIX } from '../../infrastructure/config/storageKeys';

export function useVncOffice(source: Host | undefined, vault: ReadonlyMap<string, Host>) {
  const key = source && !source.ephemeral ? STORAGE_KEY_VNC_SSH_PREFIX + source.id : '';
  const [chosen, setChosen] = useState<{ key: string; id: string }>();
  const options = useMemo(() => {
    if (!key || !source || !vault.has(source.id)) return [];
    return [...vault.values()].filter(h => h.id !== source.id && isOfficeSshTarget(source.hostname, h));
  }, [source, key, vault]);
  const selected = useMemo(() => {
    if (!options.length) return;
    let id: unknown;
    try { id = chosen?.key === key ? chosen.id : localStorageAdapter.read(key); } catch { /* local only */ }
    if (id) return options.find(h => h.id === id);
    if (options.length === 1) return options[0];
  }, [chosen, key, options]);
  const picker = useMemo(() => options.length ? {
    selected: selected?.id,
    options: options.map(({ id, label, hostname, port, username }) => ({
      id, label: label || hostname, endpoint: (username ? username + '@' : '') + hostname + ':' + (port ?? 22),
    })),
    choose(id: string) {
      if (!options.some(h => h.id === id)) return;
      setChosen({ key, id });
      try { localStorageAdapter.write(key, id); } catch { /* Keep the selection in memory. */ }
    },
  } : undefined, [options, selected, key]);
  return { selected, picker };
}

export type VncOfficePicker = ReturnType<typeof useVncOffice>['picker'];
