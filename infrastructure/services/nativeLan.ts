import { nearbyDesktops, wakeAddress } from '../../domain/nativeLan';
import { isPrivateLanAddress } from '../../domain/nativeDesktop';

type LanCommand = { type: 'learnWake'; sessionId: string } | { type: 'discover' }
  | { type: 'wake'; mac: string; address: string; learned: boolean };
interface LanBridge {
  core: { invoke(name: 'native_lan', args: { pluginId: string; command: LanCommand }): Promise<unknown> };
}

function request(pluginId: string, command: LanCommand) {
  const api = (window as Window & { __TAURI__?: LanBridge }).__TAURI__;
  if (!api) throw new Error('LAN tools unavailable');
  return api.core.invoke('native_lan', { pluginId, command });
}

export const nativeLan = {
  async learnWake(pluginId: string, sessionId: string, address: string) {
    const data = await request(pluginId, { type: 'learnWake', sessionId });
    if (data && typeof data === 'object' && 'address' in data && data.address === address && 'mac' in data) {
      return wakeAddress(data.mac);
    }
  },
  async discover(pluginId: string) {
    return nearbyDesktops(await request(pluginId, { type: 'discover' }));
  },
  async wake(pluginId: string, address: string, raw: string | undefined, learned: boolean) {
    const mac = wakeAddress(raw);
    if (!mac || !isPrivateLanAddress(address)) throw new Error('Invalid wake address');
    await request(pluginId, { type: 'wake', mac, address: address.trim(), learned });
  },
};
