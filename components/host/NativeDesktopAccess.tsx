import { useId } from 'react';
import { Gamepad2, Keyboard, Sparkles, Volume2 } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { viewOnly, type AccessMode, type HostGrant } from '../../domain/nativeHost';
import { extraGrant, hasExtra, permissionKeys, restrictGrant } from '../../domain/nativeGrants';
import { extraLabels, NativeGrantOptions } from './NativeGrantOptions';

const icons = { input: Keyboard, sound: Volume2, assistant: Sparkles, gamepad: Gamepad2 };
const labels = {
  input: ['控制键盘和鼠标', 'Control keyboard and mouse'],
  sound: ['传输电脑声音', 'Stream computer audio'],
  assistant: ['允许 AI 读屏和操作', 'Allow AI screen access and input'],
  gamepad: ['转发手柄输入', 'Forward gamepad input'],
} as const;

function grantLabels(grant: HostGrant, zh: boolean) {
  const enabled: string[] = permissionKeys.filter(key => grant[key])
    .map(key => labels[key][zh ? 0 : 1]);
  if (grant.extra) enabled.push(...extraLabels(grant.extra, zh));
  return enabled;
}

export function describeGrant(grant: HostGrant, zh: boolean) {
  return grantLabels(grant, zh).join(' · ') || (zh ? '仅查看画面' : 'View only');
}

export function SavedAccess({ grant, zh, verification }: { grant: HostGrant; zh: boolean; verification: string }) {
  const enabled = grantLabels(grant, zh);
  if (enabled.length <= 3) return <span>{verification} · {describeGrant(grant, zh)}</span>;
  const important = [
    grant.input && (zh ? '键鼠' : 'Input'), grant.sound && (zh ? '声音' : 'Audio'),
    grant.assistant && 'AI', grant.extra?.power && (zh ? '电源' : 'Power'),
  ].filter(Boolean);
  return <details>
    <summary className="cursor-pointer rounded-sm hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring">
      {[verification, ...important, zh ? '共 ' + enabled.length + ' 项权限' : enabled.length + ' permissions'].join(' · ')}
    </summary>
    <ul className="mt-1 grid gap-1 sm:grid-cols-2">
      {enabled.map(label => <li key={label}>{label}</li>)}
    </ul>
  </details>;
}

const shortcut = 'min-h-7 rounded-md border px-2 text-xs font-medium text-primary enabled:hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:text-muted-foreground';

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
  const pictureOnly = !permissionKeys.some(key => permissions[key]) && !hasExtra(permissions.extra);
  const all = restrictGrant(allowed, allowed);
  const total = grantLabels(all, zh).length;
  const count = grantLabels(restrictGrant(all, permissions), zh).length;
  const modes = [
    ['once', text('仅本次', 'Once')],
    ['remember', text('记住设备', 'Remember device')],
    ['unattended', text('无人值守', 'Unattended')],
  ] as const;
  return <>
    <fieldset disabled={disabled} className="space-y-2">
      <legend className="text-sm font-medium">{restricting
        ? text('允许的操作', 'Allowed actions')
        : !allowed.input
        ? allowed.sound || hasExtra(allowed.extra)
          ? text('键鼠不可用，仍可选择其他权限。', 'Keyboard and mouse control is unavailable. Select other permissions below.')
          : text('本次连接仅可观看，无法控制键盘和鼠标。', 'View only. Keyboard and mouse control is unavailable for this connection.')
        : known && host ? text('本次允许的操作', 'Allowed this time')
        : text('选择允许的操作。未勾选时只能观看。', 'View only by default. Choose what to allow.')}</legend>
      {total > 0 && <div className="flex flex-wrap items-center gap-1.5">
        <span role="status" className="mr-auto text-xs tabular-nums text-muted-foreground">
          {zh ? '已选 ' + count + '/' + total : count + ' of ' + total + ' selected'}
        </span>
        {all.input && all.sound && total > 2 && <button type="button" className={shortcut}
          disabled={permissions.input && permissions.sound}
          onClick={() => setPermissions(restrictGrant(all, { ...permissions, input: true, sound: true }))}>
          {text('勾选键鼠和声音', 'Select keyboard, mouse and audio')}
        </button>}
        <button type="button" className={shortcut} disabled={count === total}
          onClick={() => setPermissions(all)}>{text('全选', 'Select all')}</button>
        <button type="button" className={shortcut} disabled={!count}
          onClick={() => setPermissions(viewOnly)}>{text('清空', 'Clear all')}</button>
      </div>}
      {count === total && all.extra?.power && <p className="text-xs text-muted-foreground">
        {text('已包含睡眠、重启和关机权限。', 'Includes permission to sleep, restart and shut down this computer.')}
      </p>}
      {allowed.extra?.applications && <label className="flex min-h-7 items-center gap-2 text-sm">
        {text('查看和打开应用窗口', 'List and open app windows')}
        <input type="checkbox" className="ml-auto size-4 cursor-pointer accent-primary"
          checked={!!permissions.extra?.applications}
          onChange={event => setPermissions(restrictGrant(allowed, {
            ...permissions, extra: extraGrant({ ...permissions.extra, applications: event.target.checked }),
          }))} />
      </label>}
      {permissionKeys.map(key => {
        if (!allowed[key]) return null;
        const Icon = icons[key];
        return <label key={key} className="flex min-h-7 items-center gap-2 text-sm has-[:disabled]:text-muted-foreground">
          <Icon size={15} aria-hidden />
          {labels[key][zh ? 0 : 1]}
          <input type="checkbox" className="ml-auto size-4 cursor-pointer accent-primary disabled:cursor-default"
            checked={permissions[key]} disabled={(key === 'assistant' || key === 'gamepad') && !permissions.input}
            onChange={event => setPermissions(restrictGrant(allowed, {
              ...permissions, [key]: event.target.checked,
            }))} />
        </label>;
      })}
      {allowed.extra && <NativeGrantOptions zh={zh} allowed={{ ...allowed.extra, applications: false, curtain: !!allowed.extra.curtain && permissions.input,
        power: !!allowed.extra.power && permissions.input }}
        value={extraGrant(permissions.extra)}
        onChange={extra => setPermissions(restrictGrant(allowed, { ...permissions, extra }))} />}
      {allowed.assistant && <p className="text-xs text-muted-foreground">{host
        ? text('AI 操作需先开启键鼠控制。仅在信任对方及其 AI 助手时允许。', 'AI control requires keyboard and mouse access. Allow only if you trust the device and its AI assistant.')
        : text('AI 操作需先勾选键鼠控制，连接后还需在本机单独授权。', 'AI requires keyboard and mouse access and separate local approval after connecting.')}
      </p>}
      {allowed.gamepad && !permissions.input && <p className="text-xs text-muted-foreground">
        {text('手柄输入需先开启键鼠控制。', 'Enable keyboard and mouse control to allow gamepad input.')}
      </p>}
    </fieldset>
    {restricting ? null : known ? <p className="text-xs text-muted-foreground">
      {host
        ? text('本次只能使用已授权的功能。', 'This connection is limited to saved permissions. ')
        : text('只显示「连接偏好」和已保存的授权都允许的功能。', 'Options depend on both connection preferences and saved permissions. ')}
      {text('可在被控电脑的「已配对设备」中管理权限。', 'Manage access under Settings → Host → Paired devices on the host.')}
    </p> : <fieldset disabled={disabled} className="space-y-2 border-t pt-3">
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
        {!host && text('两端请选择同一授权方式。', 'Choose the same mode on both devices. ')}
        {mode === 'unattended'
          ? text('此设备可在可信网络上直接连接。请仅允许你信任的设备。', 'This device can reconnect on a trusted network without asking. Only allow devices you trust.')
          : mode === 'remember'
          ? text('记住设备，下次连接仍需确认。', 'Remember the device but ask before each connection.')
          : text('断开连接后，本次授权失效。', 'Access ends when the session disconnects.')}
      </p>
      {mode !== 'once' && <p role="status" className="text-xs font-medium">
        {pictureOnly
          ? text('只保存观看权限。', 'This will save view-only access.')
          : text('可在「已配对设备」中管理权限。', 'Manage permissions under Paired devices.')}
      </p>}
      {!unattendedAvailable && <p id={unavailableId} className="text-xs text-muted-foreground">{unattendedHint ?? text(
        '无人值守暂不可用。请在被控电脑的「设置 → 被控端」检查待命服务，并确认 Windows 已登录、已解锁。',
        'Unattended access is unavailable. The host needs a trusted private or domain network and the standby service in Settings → Host. Sign in and unlock Windows locally or via RDP. The service cannot sign in for you.',
      )}</p>}
    </fieldset>}
  </>;
}
