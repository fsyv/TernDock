import { nearbyDesktops, wakeAddress } from '../../domain/nativeLan';
import { isPrivateLanAddress } from '../../domain/nativeDesktop';

type LanCommand = { type: 'discover' } | { type: 'wake'; mac: string; address: string };
interface LanBridge {
  core: { invoke(name: 'native_lan', args: { pluginId: string; command: LanCommand }): Promise<unknown> };
}

function request(pluginId: string, command: LanCommand) {
  const api = (window as Window & { __TAURI__?: LanBridge }).__TAURI__;
  if (!api) throw new Error('LAN tools unavailable');
  return api.core.invoke('native_lan', { pluginId, command });
}

export const nativeLan = {
  async discover(pluginId: string) {
    return nearbyDesktops(await request(pluginId, { type: 'discover' }));
  },
  async wake(pluginId: string, address: string, raw?: string) {
    const mac = wakeAddress(raw);
    if (!mac || !isPrivateLanAddress(address)) throw new Error('Invalid wake address');
    await request(pluginId, { type: 'wake', mac, address: address.trim() });
  },
};
