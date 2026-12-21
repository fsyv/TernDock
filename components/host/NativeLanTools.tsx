import { useState } from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { wakeAddress, type NearbyDesktop } from '../../domain/nativeLan';
import { isPrivateLanAddress } from '../../domain/nativeDesktop';
import { nativeLan } from '../../application/state/nativeDesktops';
import { Button } from '../ui/button';
import { Input } from '../ui/input';

export function NativeLanTools({ pluginId, capabilities, mac, address, onMac, onChoose }: {
  address: string;
  pluginId: string;
  capabilities: readonly string[];
  mac?: string;
  onMac: (value: string) => void;
  onChoose: (value: NearbyDesktop) => void;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const [pending, setPending] = useState(false);
  const [nearby, setNearby] = useState<NearbyDesktop[]>();
  const [message, setMessage] = useState('');
  async function run(discover: boolean) {
    if (pending) return;
    setPending(true);
    setNearby(undefined);
    setMessage('');
    try {
      if (discover) setNearby(await nativeLan.discover(pluginId));
      else {
        await nativeLan.wake(pluginId, address, mac);
        setMessage(t('唤醒请求已发送，主机启动后再连接。', 'Wake request sent. Connect once the computer starts.'));
      }
    } catch {
      setMessage(t('操作失败，请确认当前网络为可信专用网络且插件已启用。', 'Check that the extension is enabled and the network is private.'));
    } finally {
      setPending(false);
    }
  }
  return <div className="space-y-2 text-xs text-muted-foreground">
    {capabilities.includes('discovery') && <>
      <Button type="button" className="w-full" size="sm" variant="outline" disabled={pending}
        onClick={() => void run(true)}>{t('发现局域网主机', 'Find nearby computers')}</Button>
      {nearby && <p role="status">{nearby.length
        ? t('选择后将填入地址与端口。连接时仍需核对设备。', 'Select to fill in the address and port. Verify the device when connecting.')
        : t('未发现主机。请确认对方已开启局域网发现，或手动填写地址。', 'No computers found. Enable discovery on the host or enter its address manually.')}</p>}
      {nearby?.length ? <div className="max-h-36 overflow-y-auto">
        {nearby.map(item => <button key={item.address + ':' + item.port} type="button"
          className="flex w-full justify-between rounded-md px-2 py-1.5 font-mono text-foreground hover:bg-accent"
          onClick={() => { onChoose(item); setNearby(undefined); }}>
          <span>{item.address}:{item.port}</span><span>{item.latencyMs} ms</span>
        </button>)}
      </div> : null}
    </>}
    {capabilities.includes('wake') && <details>
      <summary className="cursor-pointer py-1">{t('局域网唤醒', 'Wake on LAN')}</summary>
      <p className="mb-2">{t('填写被控电脑的网卡 MAC 地址，需已启用网络唤醒。', 'Enter the host adapter MAC address. Wake on LAN must be enabled on that computer.')}</p>
      <div className="flex gap-2">
        <Input className="h-8 font-mono text-xs" value={mac ?? ''} placeholder="00:11:22:33:44:55" maxLength={17}
          aria-label={t('网卡 MAC 地址', 'Adapter MAC address')} aria-invalid={!!mac && !wakeAddress(mac)}
          onChange={e => onMac(e.target.value.trim())} />
        <Button type="button" size="sm" variant="outline" disabled={pending || !isPrivateLanAddress(address) || !wakeAddress(mac)}
          onClick={() => void run(false)}>{t('唤醒', 'Wake')}</Button>
      </div>
      {mac && !wakeAddress(mac) && <p className="mt-1 text-destructive">{t('请检查 MAC 地址。', 'Check the MAC address.')}</p>}
    </details>}
    {message && <p role="status">{message}</p>}
  </div>;
}
