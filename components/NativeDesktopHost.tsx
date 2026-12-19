import type { Dispatch, SetStateAction } from 'react';
import { Monitor } from 'lucide-react';
import type { Host } from '../types';
import { useI18n } from '../application/i18n/I18nProvider';
import { useNativeDesktops } from '../application/state/nativeDesktops';
import { desktopPluginId, desktopPort, isLanAddress, withNativeDesktop } from '../domain/nativeDesktop';
import { Button } from './ui/button';
import { Input } from './ui/input';
import { HostDetailsSection } from './host-details';

export function NativeDesktopHost({ form, setForm, isNew }: {
  form: Host; setForm: Dispatch<SetStateAction<Host>>; isNew: boolean;
}) {
  const extensions = useNativeDesktops();
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale?.startsWith('zh');
  const active = desktopPluginId(form);
  if (!active && (!isNew || !extensions.length)) return null;
  const plugin = extensions.find(p => p.id === active);
  return <HostDetailsSection icon={<Monitor size={15} />} title={plugin?.manifest?.name ?? (zh ? '桌面扩展' : 'Desktop extensions')}>
    {!active && extensions.map(p => <Button key={p.id} type="button" variant="outline" onClick={() =>
      setForm(prev => withNativeDesktop(prev, p.id, p.manifest!.main.native!.defaultPort))}>{p.manifest!.name}</Button>)}
    {active && <div className="space-y-3">
      {!plugin && <p className="text-muted-foreground">{zh ? '请在插件设置中启用此扩展。' : 'Enable the extension in plugin settings.'}</p>}
      <label className="block space-y-1">{zh ? '局域网 IPv4 地址' : 'LAN IPv4 address'}
        <Input value={form.hostname} placeholder="192.168.1.10" onChange={e => setForm({ ...form, hostname: e.target.value })} />
      </label>
      {!!form.hostname && !isLanAddress(form.hostname) && <p className="text-destructive text-xs">{zh ? '请输入有效的局域网 IPv4 地址' : 'Enter a valid LAN IPv4 address'}</p>}
      <label className="block space-y-1">{zh ? '端口' : 'Port'}
        <Input type="number" min={1} max={65535} value={desktopPort(form) || ''} onChange={e => setForm(withNativeDesktop(form, active, Number(e.target.value)))} />
      </label>
      {isNew && <Button type="button" variant="ghost" onClick={() => setForm({ ...form, protocol: 'ssh', pluginConnection: undefined })}>{zh ? '返回其他连接方式' : 'Back to other protocols'}</Button>}
    </div>}
  </HostDetailsSection>;
}
