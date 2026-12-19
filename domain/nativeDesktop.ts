import type { Host } from '../types';
import { pluginProtocolForProvider, sanitizePluginConnection } from './pluginConnection';

const suffix = '.nativeDesktop';
type DesktopReference = Pick<Host, 'protocol' | 'pluginConnection'>;

export function desktopPluginId(host: DesktopReference) {
  const id = host.pluginConnection?.providerId;
  return id?.endsWith(suffix) && host.protocol === pluginProtocolForProvider(id)
    ? id.slice(0, -suffix.length) : undefined;
}

export function isLanAddress(address: string) {
  const parts = address.trim().split('.');
  if (parts.length !== 4 || parts.some(v => !/^(0|[1-9]\d{0,2})$/.test(v) || Number(v) > 255)) return false;
  const [a, b] = parts.map(Number);
  return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31) || (a === 169 && b === 254);
}

export function desktopPort(host: DesktopReference): number {
  const cfg = sanitizePluginConnection(host.pluginConnection, host.protocol)?.configuration;
  if (cfg && typeof cfg === 'object' && 'port' in cfg && typeof cfg.port === 'number') return cfg.port;
  return 0;
}

export function withNativeDesktop(host: Host, id: string, port: number): Host {
  const providerId = id + suffix;
  return { ...host, protocol: pluginProtocolForProvider(providerId), pluginConnection: { providerId, configuration: { port } } };
}
