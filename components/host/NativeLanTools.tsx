import { useState } from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { wakeAddress, type NearbyDesktop } from '../../domain/nativeLan';
import { isPrivateLanAddress } from '../../domain/nativeDesktop';
import { nativeLan } from '../../application/state/nativeDesktops';
import { wakeAdapterChanged } from '../../application/state/nativeWake';
import { Button } from '../ui/button';
import { Input } from '../ui/input';

export function NativeLanTools({ pluginId, capabilities, mac, learned, automatic, onAutomatic, address, onMac, onChoose }: {
  address: string;
  pluginId: string;
  capabilities: readonly string[];
  mac?: string;
  learned?: string;
  automatic?: boolean;
  onAutomatic?: (value: boolean) => void;
  onMac: (value: string) => void;
  onChoose: (value: NearbyDesktop) => void;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const target = wakeAddress(mac || learned);
  const [advanced, setAdvanced] = useState(() => !!mac && !target);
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
        await nativeLan.wake(pluginId, address, target, !mac);
        setMessage(t('已发送唤醒请求。', 'Wake request sent. Connect once the computer starts.'));
      }
    } catch (error) {
      setMessage(wakeAdapterChanged(error)
        ? t('此地址的网卡已变更。请核对主机地址并重新连接。', 'The adapter at this address changed. Check the address and reconnect.')
        : t('请检查网络类型和插件状态。', 'Check that the extension is enabled and the network is private.'));
    } finally {
      setPending(false);
    }
  }
  return <div className="space-y-2 text-xs text-muted-foreground">
    {capabilities.includes('discovery') && <>
      <Button type="button" className="w-full" size="sm" variant="outline" disabled={pending}
        onClick={() => void run(true)}>{t('发现局域网主机', 'Find nearby computers')}</Button>
      {nearby && <p role="status">{nearby.length
        ? t('选择要连接的电脑。', 'Select to fill in the address and port. Verify the device when connecting.')
        : t('未找到电脑。请开启被控端的局域网发现，或输入地址。', 'No computers found. Enable discovery on the host or enter its address manually.')}</p>}
      {nearby?.length ? <div className="max-h-36 overflow-y-auto">
        {nearby.map(item => <button key={item.address + ':' + item.port} type="button"
          className="flex w-full justify-between rounded-md px-2 py-1.5 font-mono text-foreground hover:bg-foreground/5"
          onClick={() => { onChoose(item); setNearby(undefined); }}>
          <span>{item.address}:{item.port}</span><span>{item.latencyMs} ms</span>
        </button>)}
      </div> : null}
    </>}
    {capabilities.includes('wake') && <div className="space-y-2 rounded-lg border p-3">
      <div className="flex items-center justify-between gap-2">
        <span className="font-medium text-foreground">{t('局域网唤醒', 'Wake on LAN')}</span>
        {target && <Button type="button" size="sm" variant="outline"
          disabled={pending || !isPrivateLanAddress(address)} onClick={() => void run(false)}>
          {t('唤醒电脑', 'Wake computer')}
        </Button>}
      </div>
      {!mac && <p>{learned ? t('已自动识别网卡。', 'Network adapter detected.')
        : t('在同一专用网络连接一次，TD 会尝试识别网卡。', 'Connect once on the same private network to detect the adapter.')}</p>}
      <label className="flex items-center gap-2 text-foreground">
        <input type="checkbox" className="size-4 accent-primary" checked={!!automatic}
          onChange={event => onAutomatic?.(event.target.checked)} />
        {t('连接超时时自动唤醒', 'Wake automatically if connection times out')}
      </label>
      <details open={advanced} onToggle={e => setAdvanced(e.currentTarget.open)}>
        <summary className="cursor-pointer py-1">{t('高级设置', 'Advanced')}</summary>
        <label>{t('网卡 MAC 地址', 'Adapter MAC address')}
          <Input className="mt-1 h-8 font-mono text-xs" value={mac ?? ''} maxLength={17}
            placeholder={learned?.match(/../g)?.join(':') || t('自动识别', 'Automatic')}
            aria-invalid={!!mac && !target} onChange={e => onMac(e.target.value.trim())} />
        </label>
        {mac && <button type="button" className="py-1 text-primary" onClick={() => onMac('')}>{t('恢复自动识别', 'Use automatic detection')}</button>}
        <p>{t('电脑需要支持并开启网络唤醒。', 'Enable Wake on LAN on the remote computer.')}</p>
      </details>
      {mac && !target && <p role="alert" className="text-destructive">
        {t('请在高级设置中清空或更正 MAC 地址，例如 00:11:22:33:44:55。', 'Clear or correct the MAC address under Advanced, e.g. 00:11:22:33:44:55.')}
      </p>}
    </div>}
    {message && <p role="status">{message}</p>}
  </div>;
}
