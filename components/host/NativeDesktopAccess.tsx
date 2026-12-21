import { useId } from 'react';
import { Clipboard, Gamepad2, Keyboard, Sparkles, Volume2 } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { permissionKeys, type AccessMode, type HostGrant } from '../../domain/nativeHost';
import { extraGrant, hasExtra } from '../../domain/nativeGrants';
import { extraLabels, NativeGrantOptions } from './NativeGrantOptions';

const icons = { input: Keyboard, sound: Volume2, clipboard: Clipboard, assistant: Sparkles, gamepad: Gamepad2 };
const labels = {
  input: ['控制键盘和鼠标', 'Control keyboard and mouse'],
  sound: ['传输电脑声音', 'Stream computer audio'],
  clipboard: ['同步剪贴板文本', 'Sync clipboard text'],
  assistant: ['允许 AI 读屏和操作', 'Allow AI screen access and input'],
  gamepad: ['转发手柄输入', 'Forward gamepad input'],
} as const;

export function describeGrant(grant: HostGrant, zh: boolean) {
  const enabled: string[] = permissionKeys.filter(key => grant[key] && !(grant.extra && key === 'clipboard'))
    .map(key => labels[key][zh ? 0 : 1]);
  if (grant.extra) enabled.push(...extraLabels(extraGrant(grant.extra, grant.clipboard), zh));
  return enabled.length ? enabled.join(' · ') : zh ? '仅查看画面' : 'View only';
}

interface Props {
  host?: boolean;
  known: boolean;
  restricting?: boolean;
  disabled: boolean;
  unattendedAvailable?: boolean;
  unattendedHint?: string;
  allowed: HostGrant;
  permissions: HostGrant;
  setPermissions: (grant: HostGrant) => void;
  mode: AccessMode;
  setMode: (mode: AccessMode) => void;
}

export function NativeDesktopAccess({ host, known, restricting, disabled, unattendedAvailable, unattendedHint, allowed, permissions, setPermissions, mode, setMode }: Props) {
  const group = useId();
  const unavailableId = useId();
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const text = (cn: string, en: string) => zh ? cn : en;
  const modes = [
    ['once', text('仅本次', 'Once')],
    ['remember', text('记住设备', 'Remember device')],
    ['unattended', text('无人值守', 'Unattended')],
  ] as const;
  return <>
    <fieldset disabled={disabled} className="space-y-2">
      <legend className="text-sm font-medium">{restricting
        ? text('保留选中的权限', 'Keep selected permissions')
        : !allowed.input
        ? allowed.sound || allowed.clipboard || hasExtra(allowed.extra)
          ? text('本次无法控制键鼠。可分别选择以下权限。', 'Keyboard and mouse control is unavailable. Select other permissions below.')
          : text('本次连接仅可观看，无法控制键盘和鼠标。', 'View only. Keyboard and mouse control is unavailable for this connection.')
        : host
          ? text('默认仅允许查看。需要时再开启以下权限。', 'View only by default. Grant additional access below.')
          : text('默认仅观看，可申请更多权限', 'View only by default. Request additional access')}</legend>
      {permissionKeys.map(key => {
        if (!allowed[key] || (key === 'clipboard' && allowed.extra)) return null;
        const Icon = icons[key];
        return <label key={key} className="flex min-h-7 items-center gap-2 text-sm has-[:disabled]:text-muted-foreground">
          <Icon size={15} aria-hidden />
          {labels[key][zh ? 0 : 1]}
          <input type="checkbox" className="ml-auto size-4 cursor-pointer accent-primary disabled:cursor-default"
            checked={permissions[key]} disabled={(key === 'assistant' || key === 'gamepad') && !permissions.input}
            onChange={event => {
              const checked = event.target.checked;
              setPermissions({ ...permissions, [key]: checked, ...(key === 'input' && !checked && { assistant: false, gamepad: false, ...(permissions.extra && { extra: { ...permissions.extra, curtain: false } }) }) });
            }} />
        </label>;
      })}
      {allowed.extra && <NativeGrantOptions zh={zh} allowed={{ ...extraGrant(allowed.extra, allowed.clipboard), curtain: !!allowed.extra.curtain && permissions.input }}
        value={extraGrant(permissions.extra, permissions.clipboard)}
        onChange={extra => setPermissions({ ...permissions, extra, clipboard: extra.clipboard.toHost && extra.clipboard.toViewer })} />}
      {allowed.assistant && <p className="text-xs text-muted-foreground">{host
        ? text('AI 操作需先开启键鼠控制。仅在信任对方及其 AI 助手时允许。', 'AI control requires keyboard and mouse access. Allow only if you trust the device and its AI assistant.')
        : text('AI 操作需先勾选键鼠控制，连接后还需在本机单独授权。', 'AI requires keyboard and mouse access and separate local approval after connecting.')}
      </p>}
      {allowed.gamepad && !permissions.input && <p className="text-xs text-muted-foreground">
        {text('手柄输入需先开启键鼠控制。', 'Enable keyboard and mouse control to allow gamepad input.')}
      </p>}
    </fieldset>
    {restricting ? null : known ? <p className="text-xs text-muted-foreground">{text(
      '已配对设备。本次选择不会扩大原有授权。', 'Paired device. This request cannot expand the saved permissions.',
    )}</p> : <fieldset disabled={disabled} className="space-y-2 border-t pt-3">
      <legend className="sr-only">{text('连接授权方式', 'Access duration')}</legend>
      <div className="flex gap-1 rounded-lg bg-muted p-1">
        {modes.map(([id, label]) => <label key={id} className="flex flex-1 cursor-pointer items-center justify-center rounded-md px-1 py-2 text-center text-xs text-muted-foreground has-[:disabled]:cursor-not-allowed has-[:disabled]:opacity-50 has-[:checked]:bg-background has-[:checked]:font-medium has-[:checked]:text-foreground has-[:checked]:shadow-sm has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-ring">
          <input type="radio" className="sr-only" name={group} checked={mode === id} onChange={() => setMode(id)}
            aria-describedby={id === 'unattended' && !unattendedAvailable ? unavailableId : undefined}
            disabled={id === 'unattended' && !unattendedAvailable} />
          {label}
        </label>)}
      </div>
      <p className="text-xs text-muted-foreground">
        {text('两端请选择同一授权方式。', 'Choose the same mode on both devices. ')}
        {mode === 'unattended'
          ? text('双方同意并开启待命后，此设备可以免确认连接。仅用于你信任的设备。', 'With approval on both sides and standby active, this device may connect without confirmation. Only use this on trusted devices.')
          : mode === 'remember'
          ? text('记住设备，下次连接仍需确认。', 'Remember the device but ask before each connection.')
          : text('断开连接后，本次授权失效。', 'Access ends when the session disconnects.')}
      </p>
      {!unattendedAvailable && <p id={unavailableId} className="text-xs text-muted-foreground">{unattendedHint ?? text(
        '无人值守暂不可用。请在被控电脑上选择可信的专用网络或域网络，在「设置 → 被控端」启用待命服务，并通过本机或 RDP 登录和解锁 Windows。待命服务不会代你登录。',
        'Unattended access is unavailable. The host needs a trusted private or domain network and the standby service in Settings → Host. Sign in and unlock Windows locally or via RDP. The service cannot sign in for you.',
      )}</p>}
    </fieldset>}
  </>;
}
