import { useState } from 'react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import type { HostApplications, HostApplicationsRequest } from '../../../domain/nativeWorkspace';
import { Button } from '../../ui/button';
import { ConfirmDialog } from '../../ui/confirm-dialog';
import { SettingCard, SettingHint, SettingsSection } from '../settings-ui';

export function HostAllowedApplications({ anchorId, applications, send, busy, connected }: {
  anchorId: string;
  applications?: HostApplications;
  send: (request: HostApplicationsRequest) => void;
  busy: boolean;
  connected?: boolean;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const [remove, setRemove] = useState<string>();
  const item = applications?.items.find(a => a.id === remove);
  return <SettingsSection anchorId={anchorId} title={t('允许启动的应用', 'Allowed applications')}
    actions={<Button size="sm" variant="outline" disabled={busy}
      onClick={() => send({ type: 'applications', action: 'read' })}>
      {applications ? t('刷新', 'Refresh') : t('查看列表', 'Show list')}
    </Button>}>
    <SettingHint>{connected
      ? t('共享中可以查看列表。请先断开连接再添加或移除应用。', 'The list is read-only while connected. Disconnect to add or remove apps.')
      : t('已获应用权限的设备可以看到所选程序的窗口和标题。有键鼠权限时还可以启动程序。程序更新后，请重新选择文件确认。',
        'Devices with app access can see the selected apps’ windows and titles. Input access also allows launching them. Select the file again after an update.')}</SettingHint>
    <SettingCard divided>
      {applications?.items.map(app => <div key={app.id} className="flex items-center justify-between gap-2 py-2">
        <bdi className="min-w-0 truncate text-sm" title={app.title}>{app.title}</bdi>
        <Button size="sm" variant="outline" disabled={busy || connected} onClick={() => setRemove(app.id)}>{t('移除', 'Remove')}</Button>
      </div>)}
      {applications && !applications.items.length && <p className="py-2 text-sm text-muted-foreground">
        {t('尚未添加应用。', 'No apps added.')}
      </p>}
      {applications?.error && <p role="alert" className="break-words py-2 text-destructive">{applications.error}</p>}
      <div className="py-2"><Button size="sm" disabled={busy || connected}
        onClick={() => send({ type: 'applications', action: 'add' })}>{t('选择本机应用…', 'Select an app…')}</Button></div>
    </SettingCard>
    {item && !busy && !connected && <ConfirmDialog open hostSecuritySurface title={t('从允许列表中移除？', 'Remove from allowed apps?')}
      message={item.title} destructive confirmLabel={t('移除', 'Remove')}
      onOpenChange={open => { if (!open) setRemove(undefined); }} onConfirm={() => {
        send({ type: 'applications', action: 'remove', id: item.id });
        setRemove(undefined);
      }} />}
  </SettingsSection>;
}
