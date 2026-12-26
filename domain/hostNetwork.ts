import { isPrivateLanAddress } from './nativeDesktop';
import { trustedProfile, type HostSnapshot } from './nativeHost';

export const LOOPBACK = '127.0.0.1';
type Networks = Pick<HostSnapshot, 'addresses' | 'interfaceNames' | 'networkCategories' | 'automaticAddresses'>;

// Adapter names only guide the UI. The Host still validates the selected address
// and the actual network profile before accepting a listen or restore request.
const physicalName = /^(?:ethernet|以太网|本地连接|wlan|wi-?fi|无线局域网|无线网络连接|无线局域网适配器|en\d+|eth\d+|wlan\d+)(?:[ -]?\d+)?$/i;
const virtualName = /virtual|vethernet|hyper-v|wsl|docker|vpn|vmware|virtualbox|tailscale|wireguard|zerotier|easytier|^et_|^tun|^tap|loopback|虚拟|回环/i;

export function hostNetworks(snapshot: Networks | undefined, localTest: boolean) {
  const lan = [...new Set(snapshot?.addresses.filter(isPrivateLanAddress))];
  if (localTest) return { addresses: [LOOPBACK], initial: LOOPBACK };
  const addresses = lan;
  if (snapshot?.automaticAddresses) {
    const eligible = snapshot.automaticAddresses.filter(ip => lan.includes(ip));
    return { addresses: eligible, initial: eligible[0] ?? '' };
  }
  const name = (ip: string) => snapshot?.interfaceNames?.[ip]?.trim() ?? '';
  const ordinary = lan.filter(ip => !virtualName.test(name(ip)));
  const physical = ordinary.filter(ip => physicalName.test(name(ip)));
  const candidates = physical.length ? physical : ordinary;
  const trusted = candidates.filter(ip => trustedProfile(snapshot?.networkCategories?.[ip]));
  // Never choose by address ordering when two plausible networks are present.
  const initial = candidates.length === 1 ? candidates[0] : trusted.length === 1 ? trusted[0] : '';
  return { addresses, initial };
}
