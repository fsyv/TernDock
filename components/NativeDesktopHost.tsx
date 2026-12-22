import type { Dispatch, SetStateAction } from 'react';
import type { Host } from '../types';
import { useI18n } from '../application/i18n/I18nProvider';
import { desktopPort, desktopPreferences, withNativeDesktop, type NativeDesktopChoice } from '../domain/nativeDesktop';
import { isValidPort } from '../domain/protocols/builtins';
import { NativeDesktopPreferences } from './host/NativeDesktopPreferences';
import { wakeMac } from '../application/state/nativeWake';
import { NativeDeviceChecks } from './host/NativeDeviceChecks';
import { NativeLanTools } from './host/NativeLanTools';
import { Input } from './ui/input';

export function NativeDesktopHost({ form, setForm, id, provider }: {
  form: Host; setForm: Dispatch<SetStateAction<Host>>; id: string; provider?: NativeDesktopChoice;
}) {
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale.startsWith('zh');
  const port = desktopPort(form);
  return <div className="space-y-2">
    <label className="flex items-center justify-between gap-3 text-sm">
      {zh ? '端口' : 'Port'}
      <Input type="number" className="w-32" min={1} max={65535} value={port || ''}
        placeholder={provider?.defaultPort.toString()} aria-invalid={!isValidPort(port)}
        onChange={e => setForm(withNativeDesktop(form, id, Number(e.target.value)))} />
    </label>
    {!isValidPort(port) && <p className="text-xs text-destructive" role="alert">
      {zh ? '请输入 1 到 65535 之间的整数。' : 'Enter an integer between 1 and 65535.'}
    </p>}
    {id === 'terndock.remote' && <p className="text-xs text-muted-foreground">
      {zh ? '连接时按提示输入访问密码，或由被控电脑允许连接。' : 'When connecting, enter the access password or wait for the host to approve.'}
    </p>}
    {/* A manual endpoint edit also invalidates any in-flight discovery or wake result. */}
    {provider?.enabled && provider.capabilities && <NativeLanTools key={JSON.stringify([id, form.hostname, port])} pluginId={id}
      capabilities={provider.capabilities} mac={form.desktopWakeMac} address={form.hostname}
      learned={wakeMac({ ...form, desktopWakeMac: undefined })} automatic={form.desktopAutoWake === true}
      onAutomatic={desktopAutoWake => setForm(old => ({ ...old, desktopAutoWake }))}
      onMac={desktopWakeMac => setForm(old => ({ ...old, desktopWakeMac: desktopWakeMac || undefined }))}
      onChoose={item => setForm(old => withNativeDesktop({ ...old, hostname: item.address,
        desktopAutoWake: old.hostname === item.address ? old.desktopAutoWake : undefined,
        desktopWakeMac: old.hostname === item.address ? old.desktopWakeMac : undefined }, id, item.port))} />}
    {provider?.enabled && <NativeDesktopPreferences preferences={desktopPreferences(form, id, port)} capabilities={provider.capabilities}
      onChange={patch => setForm(current => ({
        ...current,
        desktopPreferences: {
          ...current.desktopPreferences,
          [id]: { ...current.desktopPreferences?.[id], ...patch },
        },
      }))} />}
    {provider?.enabled && <NativeDeviceChecks capabilities={provider.capabilities} />}
    {!provider?.enabled && <p className="break-words text-xs text-muted-foreground" role="status">
      {provider
        ? (zh ? '此插件已停用。请在「设置 → 插件」中启用后再连接。' : 'This extension is disabled. Enable it in Settings → Plugins to connect.')
        : (zh ? '此设备上找不到该插件。请在「设置 → 插件」中安装后再连接。' : 'This extension is unavailable here. Install it in Settings → Plugins to connect.')}
    </p>}
  </div>;
}
