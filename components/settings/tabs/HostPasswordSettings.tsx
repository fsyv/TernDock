import { useId, useState, type FormEvent } from 'react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { restrictGrant } from '../../../domain/nativeGrants';
import { viewOnly, type HostAccessPolicy, type HostCommand, type HostGrant } from '../../../domain/nativeHost';
import { NativeDesktopAccess, describeGrant } from '../../host/NativeDesktopAccess';
import { Input } from '../../ui/input';
import { Button } from '../../ui/button';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../../ui/dialog';
import { ConfirmDialog } from '../../ui/confirm-dialog';
import { SettingCard, SettingRow, SettingsSection, Toggle } from '../settings-ui';

export function HostPasswordSettings({ policy, maximum, disabled, send }: {
  policy: HostAccessPolicy;
  maximum: HostGrant;
  disabled: boolean;
  send: (command: HostCommand) => void;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const [editing, setEditing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const errorId = useId();
  const [error, setError] = useState<{ field: 'password' | 'repeat'; message: string }>();
  const [remember, setRemember] = useState(false);
  const [permissions, setPermissions] = useState(viewOnly);
  function edit() {
    setError(undefined);
    setRemember(policy.remember);
    setPermissions(restrictGrant(maximum, policy.configured ? policy.permissions : { ...viewOnly, input: true, sound: true }));
    setEditing(true);
  }
  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled) return;
    const form = event.currentTarget;
    const invalid = (field: 'password' | 'repeat', message: string) => {
      setError({ field, message });
      const input = form.elements.namedItem(field) as HTMLInputElement;
      input.focus();
      input.select();
    };
    const data = new FormData(form);
    const password = String(data.get('password') ?? '');
    if ((!policy.configured || password) && [...password.trim()].length < 10) {
      invalid('password', t('密码至少需要 10 个字符，首尾空格不计入长度。', 'Use at least 10 characters, excluding spaces at the start and end.'));
      return;
    }
    if (new TextEncoder().encode(password).length > 128) {
      invalid('password', t('密码过长，请缩短后重试。', 'This password is too long. Try a shorter one.'));
      return;
    }
    if (password !== data.get('repeat')) {
      invalid('repeat', t('两次输入的密码不一致，请重新确认。', 'The passwords do not match. Enter the password again.'));
      return;
    }
    send({ type: 'accessPolicy', enabled: true, password, permissions, remember, revision: policy.revision });
    setEditing(false);
  }
  return <SettingsSection title={t('连接验证', 'Connection access')}>
    <SettingCard>
      <SettingRow className="flex-wrap" label={t('访问密码', 'Access password')} description={policy.configured
        ? t('输入正确的密码即可连接，无需在这里再次确认。', 'The correct password grants access without another approval here.')
        : t('未设置密码时，新设备连接需要你在这台电脑上允许。', 'Without a password, you approve new devices on this computer.')}>
        <div className="flex gap-2">
          {policy.configured && <Button variant="outline" size="sm" disabled={disabled} onClick={() => setRemoving(true)}>
            {t('停用', 'Disable')}</Button>}
          <Button size="sm" variant="outline" disabled={disabled} onClick={edit}>
            {policy.configured ? t('管理', 'Manage') : t('设置密码', 'Set password')}</Button>
        </div>
      </SettingRow>
    </SettingCard>
    {editing && <Dialog open onOpenChange={setEditing}>
      <DialogContent data-host-security-surface="" className="flex max-h-[94dvh] min-h-0 flex-col gap-3 overflow-hidden p-4 sm:p-5">
        <DialogHeader className="shrink-0 pr-8"><DialogTitle>{t('访问密码', 'Access password')}</DialogTitle></DialogHeader>
        <form onSubmit={save} autoComplete="off" className="flex min-h-0 flex-col gap-3">
          <div className="min-h-0 space-y-4 overflow-y-auto overscroll-contain px-1 pb-1">
            <label className="block space-y-1 text-sm">
              <span>{policy.configured ? t('新密码（留空则不修改）', 'New password (leave blank to keep)') : t('密码', 'Password')}</span>
              <Input type="password" name="password" autoComplete="new-password" required={!policy.configured} autoFocus
                aria-invalid={error?.field === 'password'} aria-describedby={error?.field === 'password' ? errorId : undefined}
                onInput={() => setError(undefined)}
                maxLength={128} placeholder={t('至少 10 个字符', 'At least 10 characters')} />
            </label>
            <label className="block space-y-1 text-sm"><span>{t('再次输入密码', 'Repeat password')}</span>
              <Input type="password" name="repeat" autoComplete="new-password" maxLength={128} required={!policy.configured}
                aria-invalid={error?.field === 'repeat'} aria-describedby={error?.field === 'repeat' ? errorId : undefined}
                onInput={() => { if (error?.field === 'repeat') setError(undefined); }} />
            </label>
            <p className="text-xs text-muted-foreground">{t('对方输入正确的密码即可连接，无需你再次确认。', 'The correct password grants access without another approval.')}</p>
            {(policy.configured || policy.remember) && <p className="text-xs text-muted-foreground">{t('设置或更换密码会关闭所有设备的免密连接，已有权限保持不变。', 'Setting or changing the password turns off automatic sign-in for all devices. Their permissions stay the same.')}</p>}
            <SettingRow label={t('记住新设备', 'Remember new devices')} description={t('允许新设备下次免密连接。无法确认网络安全时，仍会要求输入密码。', 'Let new devices reconnect without a password when the network is trusted.')}>
              <Toggle checked={remember} onChange={setRemember} ariaLabel={t('记住新设备', 'Remember new devices')} />
            </SettingRow>
            <details className="rounded-lg border p-3 text-sm">
              <summary className="cursor-pointer font-medium">
                {t('新设备的默认权限', 'Default access for new devices')}
                <span className="mt-1 block break-words text-xs font-normal text-muted-foreground">{describeGrant(permissions, zh)}</span>
              </summary>
              <div className="pt-3">
            <NativeDesktopAccess known host restricting disabled={disabled} allowed={maximum}
              permissions={permissions} setPermissions={setPermissions} mode="once" setMode={() => {}} />
              </div>
            </details>
          </div>
          {error && <p id={errorId} className="shrink-0 text-sm text-destructive" role="alert">{error.message}</p>}
          <DialogFooter className="shrink-0 flex-row flex-wrap items-center justify-end gap-2 border-t pt-3 sm:space-x-0">
            <Button type="button" variant="outline" onClick={() => setEditing(false)}>{t('取消', 'Cancel')}</Button>
            <Button type="submit" disabled={disabled}>{t('保存', 'Save')}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>}
    {removing && <ConfirmDialog open title={t('停用访问密码？', 'Disable access password?')}
      message={t('这会一并关闭免密连接。之后需要你在本机允许连接。', 'This also turns off automatic access. Future connections need your approval here.')}
      confirmLabel={t('停用', 'Disable')} onOpenChange={setRemoving} onConfirm={() => {
        if (!disabled) send({ type: 'accessPolicy', revision: policy.revision, enabled: false, remember: false, permissions: viewOnly });
        setRemoving(false);
      }} />}
  </SettingsSection>;
}
