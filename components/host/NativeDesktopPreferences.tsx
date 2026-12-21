import { ChevronDown } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { HostGrant } from '../../domain/nativeHost';
import type { SunshineConfig } from '../../domain/sunshine';
import { Switch } from '../ui/switch';
import { extraGrant, hasExtra, limitExtra, manifestExtra, supportsExtendedGrants } from '../../domain/nativeGrants';
import { NativeGrantOptions } from './NativeGrantOptions';

interface Props {
  preferences: Required<SunshineConfig>;
  grant?: HostGrant;
  capabilities?: readonly string[];
  onChange: (patch: SunshineConfig) => void;
}

// The viewer offers only capabilities enabled at connection time. If a saved
// switch suppressed a capability, its live toolbar control is absent too.
// Never derive the user's next request from the grant for this session.
export function NativeDesktopPreferences({ preferences, grant, onChange, capabilities }: Props) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const options = [
    { permission: 'input', key: 'viewOnly', label: zh ? '允许键鼠控制' : 'Allow keyboard and mouse' },
    { permission: 'sound', key: 'audio', label: zh ? '允许播放远端声音' : 'Allow remote audio' },
    { permission: 'clipboard', key: 'clipboard', label: zh ? '允许剪贴板同步' : 'Allow clipboard' },
    { permission: 'gamepad', key: 'gamepad', label: zh ? '允许手柄转发' : 'Allow gamepad' },
  ] as const;
  const allowed = manifestExtra(capabilities ?? []);
  const extended = supportsExtendedGrants(capabilities);
  const controls = options.filter(({ permission }) => !grant?.[permission]
    && (!capabilities || capabilities.includes(permission === 'sound' ? 'audio' : permission))
    && !(permission === 'clipboard' && (extended || grant?.extra)));
  if (!controls.length && !extended) return null;
  const title = grant ? (zh ? '下次连接' : 'Next connection') : (zh ? '连接偏好' : 'Connection preferences');
  return (
    <details className="group/requests text-xs">
      <summary className="flex min-h-8 cursor-pointer list-none items-center justify-between gap-2 rounded-md px-2 py-1.5 hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring">
        <span>{title}{extended && !grant && <span className="ml-2 text-muted-foreground">
          {zh ? '设备与传输权限' : 'Device and transfer access'}
        </span>}</span>
        <ChevronDown aria-hidden size={14} className="group-open/requests:rotate-180" />
      </summary>
      <div className="space-y-2 px-2 pb-2">
        <p className="text-muted-foreground">
          {grant
            ? (zh ? '选择下次连接时申请的权限。更改后需重新连接，当前权限不变。' : 'Choose what to request on the next connection. Current permissions stay unchanged.')
            : (zh ? '选择本机允许申请的功能。连接时仍需双方授权。' : 'Choose what this device can request. Both sides must grant access.')}
        </p>
        {controls.map(({ key, label }) => {
          const disabled = key === 'gamepad' && preferences.viewOnly;
          return <label key={key} className="flex min-h-7 items-center justify-between gap-2">
            {label}
            <Switch aria-label={label} disabled={disabled}
              checked={!disabled && (key === 'viewOnly' ? !preferences.viewOnly : preferences[key])}
              onCheckedChange={enabled => onChange({ [key]: key === 'viewOnly' ? !enabled : enabled })} />
          </label>;
        })}
        {extended && hasExtra(allowed) && <NativeGrantOptions zh={zh} allowed={allowed}
          value={limitExtra(allowed, extraGrant(preferences.extra, !preferences.extra && preferences.clipboard))}
          onChange={extra => onChange({ extra, clipboard: extra.clipboard.toHost || extra.clipboard.toViewer })} />}
        {preferences.viewOnly && !grant?.gamepad && <p className="text-muted-foreground">
          {zh ? '转发手柄需要先允许键鼠控制。' : 'Gamepad forwarding requires keyboard and mouse control.'}
        </p>}
        <p className="text-muted-foreground">
          {zh ? '已配对设备仍受原授权限制。无人值守连接可自动使用已授权的功能。' : 'Saved permissions still apply. Unattended connections can use previously granted features automatically.'}
        </p>
      </div>
    </details>
  );
}
