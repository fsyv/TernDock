import { isPrivateLanAddress } from './nativeDesktop';
import { isValidPort } from './protocols/builtins';

export interface NearbyDesktop {
  address: string;
  port: number;
  latencyMs: number;
  discoveryId?: string;
  deviceName?: string;
}

export function nearbyDesktops(raw: unknown): NearbyDesktop[] {
  if (!Array.isArray(raw) || raw.length > 256) return [];
  const unique = new Map<string, NearbyDesktop>();
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const { address, port, latencyMs } = item;
    if (typeof address !== 'string' || address !== address.trim() || !isPrivateLanAddress(address) || !isValidPort(port)
      || typeof latencyMs !== 'number' || !Number.isFinite(latencyMs) || latencyMs < 0 || latencyMs > 60000) continue;
    // A per-listener hint only. Never identify a paired peer by its display code.
    const id = typeof item.discoveryId === 'string' && /^[A-F0-9]{12}$/.test(item.discoveryId) ? item.discoveryId : undefined;
    const deviceName = id && typeof item.deviceName === 'string' && /^[\p{L}\p{N}_-]{1,60}$/u.test(item.deviceName)
      ? item.deviceName : undefined;
    const key = id ?? address + ':' + port;
    const elapsed = Math.round(latencyMs);
    if ((unique.get(key)?.latencyMs ?? Infinity) > elapsed) {
      unique.set(key, { address, port, latencyMs: elapsed, ...(id && { discoveryId: id }), ...(deviceName && { deviceName }) });
    }
  }
  return [...unique.values()].sort((a, b) => a.latencyMs - b.latencyMs);
}

export function wakeAddress(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || !/^(?:[0-9a-f]{12}|[0-9a-f]{2}([:-])[0-9a-f]{2}(?:\1[0-9a-f]{2}){4})$/i.test(raw)) return;
  const mac = raw.replace(/[:-]/g, '').toUpperCase();
  if (mac === '000000000000' || (Number.parseInt(mac.slice(0, 2), 16) & 1) !== 0) return;
  return mac;
}
