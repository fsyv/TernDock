import { useState, type FormEvent } from 'react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { restrictGrant } from '../../../domain/nativeGrants';
import { viewOnly, type HostAccessPolicy, type HostCommand, type HostGrant } from '../../../domain/nativeHost';
import { NativeDesktopAccess } from '../../host/NativeDesktopAccess';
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
  const [error, setError] = useState('');
  const [remember, setRemember] = useState(false);
  const [permissions, setPermissions] = useState(viewOnly);
  function edit() {
    setError('');
    setRemember(policy.remember);
    setPermissions(restrictGrant(maximum, policy.configured ? policy.permissions : { ...viewOnly, input: true, sound: true }));
    setEditing(true);
  }
  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled) return;
    const data = new FormData(event.currentTarget);
    const password = String(data.get('password') ?? '');
    if ((!policy.configured || password) && ([...password.trim()].length < 10 || new TextEncoder().encode(password).length > 128)) {
      setError(t('请使用至少 10 个字符，最多 128 字节。', 'Use at least 10 characters and at most 128 bytes.'));
      return;
    }
    if (password !== data.get('repeat')) {
      setError(t('两次输入的密码不一致。', 'The passwords do not match.'));
      return;
    }
    send({ type: 'accessPolicy', enabled: true, password, permissions, remember, revision: policy.revision });
    setEditing(false);
  }
  return <SettingsSection title={t('连接验证', 'Connection access')}>
    <SettingCard>
      <SettingRow className="flex-wrap" label={t('访问密码', 'Access password')} description={policy.configured
        ? t('新设备输入访问密码即可连接。已配对设备使用各自的权限。', 'New devices can connect with the password. Paired devices keep their own permissions.')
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
                maxLength={128} placeholder={t('至少 10 个字符', 'At least 10 characters')} />
            </label>
            <label className="block space-y-1 text-sm"><span>{t('再次输入密码', 'Repeat password')}</span>
              <Input type="password" name="repeat" autoComplete="new-password" maxLength={128} required={!policy.configured} />
            </label>
            <p className="text-xs text-muted-foreground">{t('设置或更换密码会关闭所有设备的免密连接，已有权限保持不变。', 'Setting or changing the password turns off automatic sign-in for all devices. Their permissions stay the same.')}</p>
            <SettingRow label={t('记住新设备', 'Remember new devices')} description={t('在专用网络或域网络上，可信设备可以免密重连。公用网络每次都需要密码。', 'Trusted devices can reconnect without a password on private or domain networks. Public networks always require a password.')}>
              <Toggle checked={remember} onChange={setRemember} ariaLabel={t('记住新设备', 'Remember new devices')} />
            </SettingRow>
            <p className="text-sm font-medium">{t('新设备的默认权限', 'Default access for new devices')}</p>
            <NativeDesktopAccess known host restricting disabled={disabled} allowed={maximum}
              permissions={permissions} setPermissions={setPermissions} mode="once" setMode={() => {}} />
          </div>
          {error && <p className="shrink-0 text-sm text-destructive" role="alert">{error}</p>}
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
