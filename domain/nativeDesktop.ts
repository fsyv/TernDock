import type { Host } from '../types';
import { normalizeStreamPreferences, type SunshineConfig } from './sunshine';
import { NATIVE_DESKTOP_SUFFIX as suffix, isNativeDesktopProtocol, pluginProtocolForProvider,
  sanitizePluginConnection, stripBuiltInConnectionFieldsForPluginHost, type NativeDesktopProtocol } from './pluginConnection';

type DesktopReference = Pick<Host, 'protocol' | 'pluginConnection'>;

export interface NativeDesktopChoice {
  id: string;
  name: string;
  defaultPort: number;
  enabled: boolean;
  capabilities?: readonly string[];
}

export function desktopProtocol(id: string): NativeDesktopProtocol {
  return pluginProtocolForProvider(id + suffix) as NativeDesktopProtocol;
}

export function desktopPluginId(host: DesktopReference) {
  const id = host.pluginConnection?.providerId;
  return id && isNativeDesktopProtocol(host.protocol) && host.protocol === pluginProtocolForProvider(id)
    ? id.slice(0, -suffix.length) : undefined;
}

/** Keep connection endpoints in the editor, not in everyday TD Remote labels. */
export function desktopDisplayName(host: DesktopReference & Pick<Host, 'label' | 'hostname'>, plugin = desktopPluginId(host)) {
  // The chosen protocol can differ from the default on a saved SSH or RDP host.
  if (plugin !== 'terndock.remote') return host.label || host.hostname;
  const name = host.label?.trim();
  return name && !/^\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?$/.test(name) ? name : 'TD Remote';
}

// Keep this in sync with native_bridge::desktop_address. Local adapters may
// be tested over loopback, but discovery and wake only work on private LANs.
export function isLanAddress(address: string) {
  const parts = address.trim().split('.');
  if (parts.length !== 4 || parts.some(v => !/^(0|[1-9]\d{0,2})$/.test(v) || Number(v) > 255)) return false;
  const [a, b] = parts.map(Number);
  return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31);
}

export function isPrivateLanAddress(address: string) {
  return isLanAddress(address) && !address.trim().startsWith('127.');
}

export function desktopPort(host: DesktopReference): number {
  const cfg = sanitizePluginConnection(host.pluginConnection, host.protocol)?.configuration;
  if (cfg && typeof cfg === 'object' && 'port' in cfg && typeof cfg.port === 'number') return cfg.port;
  return 0;
}

export function withNativeDesktop(host: Host, id: string, port: number): Host {
  const providerId = id + suffix;
  // The context menu can launch directly from a saved SSH/RDP host, before
  // the editor's save-time cleanup. Keep its identity but never its secrets.
  const clean = stripBuiltInConnectionFieldsForPluginHost({
    ...host, username: '', protocol: desktopProtocol(id), pluginConnection: { providerId, configuration: { port } },
  });
  if (desktopPluginId(host) && (desktopPluginId(host) !== id || desktopPort(host) !== port)) {
    delete clean.desktopWakeMac;
    delete clean.desktopAutoWake;
  }
  delete clean.sunshineApp;
  return clean;
}

export function desktopPreferences(host: Host, id: string, port: number, fallback?: SunshineConfig) {
  const saved = host.desktopPreferences?.[id];
  return normalizeStreamPreferences({
    ...(saved ?? fallback), port, enabled: false, defaultConnect: false,
  }, true);
}
