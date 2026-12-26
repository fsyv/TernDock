import { ChevronDown } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { HostGrant } from '../../domain/nativeHost';
import type { SunshineConfig } from '../../domain/sunshine';
import { Switch } from '../ui/switch';
import { clipboardSyncDirections, extraGrant, hasExtra, limitExtra, manifestExtra } from '../../domain/nativeGrants';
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
    { permission: 'gamepad', key: 'gamepad', label: zh ? '允许手柄转发' : 'Allow gamepad' },
  ] as const;
  const allowed = manifestExtra(capabilities ?? []);
  if (preferences.viewOnly) { allowed.power = false; allowed.curtain = false; }
  const extended = hasExtra(allowed);
  const selection = limitExtra(allowed, preferences.extra ?? extraGrant());
  const hasDirection = selection.clipboard.toHost || selection.clipboard.toViewer;
  const liveClipboard = clipboardSyncDirections(selection, grant?.extra);
  const controls = options.filter(({ permission }) => !grant?.[permission]
    && (!capabilities || capabilities.includes(permission === 'sound' ? 'audio' : permission))
  );
  if (!controls.length && !extended) return null;
  const title = grant ? (zh ? '下次连接' : 'Next connection') : (zh ? '连接偏好' : 'Connection preferences');
  return (
    <details className="group/requests text-xs">
      <summary className="flex min-h-8 cursor-pointer list-none items-center justify-between gap-2 rounded-md px-2 py-1.5 hover:bg-foreground/5 focus-visible:ring-2 focus-visible:ring-ring">
        <span>{title}{extended && !grant && <span className="ml-2 text-muted-foreground">
          {zh ? '设备与传输权限' : 'Device and transfer access'}
        </span>}</span>
        <ChevronDown aria-hidden size={14} className="group-open/requests:rotate-180" />
      </summary>
      <div className="space-y-2 px-2 pb-2">
        <p className="text-muted-foreground">
          {grant
            ? (zh ? '下次连接时启用所选功能，实际可用范围由被控电脑决定。' : 'These preferences apply next time, subject to the host’s permissions.')
            : (zh ? '选择连接时要使用的功能。可用权限由被控电脑决定。' : 'Choose what to use when connecting. The host controls access.')}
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
        {extended && <NativeGrantOptions zh={zh} allowed={allowed}
          value={selection}
          onChange={extra => {
            const previous = selection.clipboard;
            const changed = extra.clipboard.toHost !== previous.toHost || extra.clipboard.toViewer !== previous.toViewer;
            // Editing a saved direction must not resume a deliberately paused clipboard.
            const clipboard = (!hasDirection || preferences.clipboard) && (extra.clipboard.toHost || extra.clipboard.toViewer);
            onChange(changed ? { extra, clipboard } : { extra });
          }} />}
        {grant?.extra?.clipboard && (grant.extra.clipboard.toHost || grant.extra.clipboard.toViewer) &&
          <p className="text-muted-foreground">
            {zh ? '本次已授权的剪贴板方向，勾选或取消后立即生效。'
              : 'Changes to clipboard directions already allowed for this session take effect immediately.'}
          </p>}
        {hasDirection && !liveClipboard && <label className="flex min-h-7 items-center justify-between gap-2">
          {zh ? '连接时启用剪贴板同步' : 'Sync clipboard on connect'}
          <Switch aria-label={zh ? '连接时启用剪贴板同步' : 'Sync clipboard on connect'}
            checked={preferences.clipboard} onCheckedChange={clipboard => onChange({ clipboard })} />
        </label>}
        {liveClipboard && !preferences.clipboard && <p className="text-muted-foreground">
          {zh ? '同步已关闭。可在工具栏的「剪贴板」中开启。' : 'Sync is off. Turn it on in Clipboard on the toolbar.'}
        </p>}
        {preferences.viewOnly && controls.some(({ key }) => key === 'gamepad') && <p className="text-muted-foreground">
          {zh ? '转发手柄需要先允许键鼠控制。' : 'Gamepad forwarding requires keyboard and mouse control.'}
        </p>}
        <p className="text-muted-foreground">
          {zh ? '如需更多权限，请在被控电脑上打开「已配对设备」。' : 'Manage access under Paired devices on the host.'}
        </p>
      </div>
    </details>
  );
}
