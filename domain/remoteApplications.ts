import type { Host } from './models';
import { getSunshinePort, sunshineConnection } from './sunshine';

export interface RemoteApplication {
  id: number;
  name: string;
  kind: string;
  art_version: string;
}
export interface ApplicationInventory {
  apps: RemoteApplication[];
  current: number | null;
}
export type ApplicationTarget = Pick<RemoteApplication, 'id' | 'name'>;

export function applicationKey(host: Host, app?: ApplicationTarget) {
  return JSON.stringify([host.id, host.hostname, getSunshinePort(host), app?.id, app?.name]);
}

export function applicationHost(
  host: Host,
  app: ApplicationTarget,
  scaling?: 'fit' | 'original' | 'stretch',
): Host {
  const target = sunshineConnection(host);
  return {
    ...target,
    label: app.name + ' · ' + (host.label || host.hostname),
    sunshineApp: { id: app.id, name: app.name },
    sunshineConfig: {
      ...target.sunshineConfig,
      openMode: 'window',
      rememberWindow: true,
      scaling: scaling ?? target.sunshineConfig?.scaling,
    },
  };
}

export function applicationAction(inventory: ApplicationInventory, app: ApplicationTarget) {
  const candidates = inventory.apps.filter((entry) => entry.id === app.id);
  if (candidates.length !== 1 || candidates[0].name !== app.name) return 'stale';
  if (!inventory.current) return 'launch';
  if (inventory.current === app.id) return 'resume';
  return 'conflict';
}
