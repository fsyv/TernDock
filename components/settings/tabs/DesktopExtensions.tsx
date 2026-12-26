import { useState } from 'react';
import { Monitor, MonitorUp, ShieldCheck, FolderOpen } from 'lucide-react';
import type { usePluginManager } from '../../../application/state/usePluginManager';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { Button } from '../../ui/button';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from '../../ui/dialog';

import { CapabilityReview, standbyNotice } from './DesktopCapabilityReview';
import type { HostSettingsInfo } from './SettingsHostTab';

type Manager = ReturnType<typeof usePluginManager> & { hostInfo?: HostSettingsInfo; onOpenHost?: (value: string) => void };
export const browserPackages = (plugins: Manager['plugins']) =>
  plugins.filter(p => !p.manifest?.main?.native);
export const browserManager = (manager: Manager) => ({
  ...manager, plugins: browserPackages(manager.plugins),
});

export function DesktopExtensions({ manager, landing }: { manager: Manager; landing?: boolean }) {
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale.startsWith('zh');
  const native = manager.plugins.filter(p => p.manifest?.main?.native);
  const notice = manager.desktopImport;
  const imported = notice && manager.statusKnown && !manager.error && !manager.busy && native.find(
    p => p.id === notice.id && p.archiveSha256 === notice.hash,
  );
  if (!manager.available || (!native.length && (!landing || !/Win|Mac/.test(navigator.platform)))) return null;
  return <section className="space-y-3">
    <div className="flex items-center justify-between gap-3">
      <h3 className="text-sm font-medium">{zh ? '桌面扩展' : 'Desktop extensions'} · {native.length}</h3>
      {landing && <Button size="sm" variant="outline" disabled={manager.busy} onClick={() => void manager.importPackage()}>
        <FolderOpen size={15} className="mr-2" />{zh ? '从本地安装' : 'Install from file'}
      </Button>}
    </div>
    {!native.length && <p className="text-sm text-muted-foreground">{zh ? '导入签名的 .ncpkg 文件。安装后由你决定是否启用。' : 'Import a signed .ncpkg file. You decide when to enable it.'}</p>}
    {imported ? <p role="status" className="text-sm">
      {imported.manifest!.name} {imported.activeVersion} · {notice.unchanged
        ? (zh ? '已安装相同版本，当前设置保持不变。' : 'Identical package already installed. Settings unchanged.')
        : (zh ? '已安装。请核对权限后启用。' : 'Installed. Review permissions before enabling.')}
    </p> : null}
    {native.map(plugin => <DesktopCard key={plugin.id + plugin.archiveSha256} {...{ plugin, manager, zh }} />)}
  </section>;
}

function DesktopCard({ plugin, manager, zh }: { plugin: NetcattyInstalledPlugin; manager: Manager; zh: boolean }) {
  const [dialog, setDialog] = useState<'enable' | 'remove' | 'disable' | 'rollback' | 'removeVersions' | null>(null);
  const [version, setVersion] = useState('');
  const [removing, setRemoving] = useState<string[]>([]);
  const [clear, setClear] = useState(false);
  const [removeStandby, setRemoveStandby] = useState(false);
  const [message, setMessage] = useState('');
  const [failed, setFailed] = useState(false);
  const text = (a: string, b: string) => zh ? a : b;
  const entry = plugin.manifest!.main.native!;
  const host = entry.kind === 'host';
  const history = plugin.capabilityHistory;
  const versions = (plugin.otherVersions ?? []).filter(v => v !== plugin.activeVersion);
  const removable = versions.filter(v => v !== history?.previous);
  const canSwitch = (v: string) => versions.includes(v) && Array.isArray(history?.versions[v]);
  const stale = (dialog === 'removeVersions' && removing.some(v => !removable.includes(v)))
    || (dialog === 'rollback' && !canSwitch(version));
  const previous = history?.previous ? history.versions[history.previous] : undefined;
  const info = manager.hostInfo;
  const currentHost = host && plugin.enabled && plugin.archiveSha256 && info?.id === plugin.id
    && info.digest === plugin.archiveSha256 ? info : undefined;
  const service = standbyNotice(currentHost, zh);
  const canRemoveStandby = service.removable && host && plugin.id === 'terndock.host' && entry.api === 2 &&
    entry.platform === 'windows-x86_64' && plugin.enabled && !!plugin.archiveSha256 && entry.capabilities.includes('standby');
  const Icon = host ? MonitorUp : Monitor;
  const name = plugin.manifest!.name;
  const running = plugin.runtime.status === 'running';
  function openDialog(next: NonNullable<typeof dialog>) {
    setFailed(false);
    setMessage('');
    setClear(false);
    setRemoveStandby(false);
    setDialog(next);
  }
  const run = async (action: Parameters<Manager['desktopAction']>[1] | 'disable') => {
    if (manager.busy || stale) return;
    setMessage('');
    setFailed(false);
    try {
      if (action === 'disable') await manager.setEnabled(plugin.id, false, true);
      else await manager.desktopAction(plugin, action, {
        ...(action === 'removeVersions' ? { versions: removing } : { version }), ...(dialog === 'remove' && canRemoveStandby && removeStandby ? { removeStandby: true } : {}),
      });
      if (action === 'removeVersions') setMessage(text('已删除旧版本', 'Previous versions removed'));
      if (action === 'probe') setMessage(text('启动自检通过', 'Startup check passed'));
      setDialog(null);
    } catch { setFailed(true); }
  };
  const titles = {
    enable: text('启用', 'Enable'), disable: text('停用', 'Disable'), remove: text('卸载', 'Uninstall'),
    removeVersions: text('删除旧版本', 'Delete previous versions'),
    rollback: text('切换到', 'Switch to') + ' ' + version,
  };
  return <article className="rounded-xl border bg-card p-4 space-y-3 text-sm">
    <div className="flex flex-wrap items-center gap-3">
      <Icon className="text-primary" size={22} /><span className="font-medium">{name}</span>
      <span className="text-xs text-muted-foreground">{plugin.activeVersion}</span>
      <span className="inline-flex items-center gap-1 text-xs text-muted-foreground"><ShieldCheck size={14}/>{text('签名已验证', 'Signature verified')}</span>
      <span className="ml-auto text-xs" role="status">
        {!plugin.enabled ? text('未启用', 'Disabled') : host
          ? text('已启用', 'Enabled') + (currentHost?.sharingLabel ? ' · ' + currentHost.sharingLabel : '')
          : running ? text('运行中', 'Running') : text('已启用', 'Enabled')}
      </span>
      {entry.api === 2 && <Button size="sm" variant={plugin.enabled ? 'outline' : 'default'} disabled={manager.busy} onClick={() => openDialog(plugin.enabled ? 'disable' : 'enable')}>{plugin.enabled ? titles.disable : titles.enable}</Button>}
    </div>
    <p className="text-xs text-muted-foreground">
      {entry.api !== 2
        ? text('此版本无法使用。请安装支持 API 2 的扩展包。', 'This version is unsupported. Install a desktop extension for API 2.')
        : currentHost?.canStartSharing
        ? text('在「被控端」开启共享，开始接收连接请求。', 'Start sharing in Host settings to accept connections.')
        : host
        ? text('在「被控端」管理共享和访问权限。', 'Manage sharing and access in Host settings.')
        : text('连接其他电脑，使用远程桌面和应用。', 'Use desktops and apps on other computers.')}
    </p>
    <details>
      <summary className="cursor-pointer text-primary">{text('功能与权限', 'Review capabilities')}</summary>
      <CapabilityReview capabilities={entry.capabilities} previous={previous} zh={zh} />
    </details>
    <div className="flex flex-wrap items-center gap-1">
      {plugin.enabled && host && entry.api === 2 && manager.onOpenHost &&
        <Button variant="outline" size="sm" onClick={() => manager.onOpenHost?.('host:' + plugin.id)}>
          {currentHost?.canStartSharing ? text('前往开启共享', 'Go to sharing settings') : text('打开被控端设置', 'Open Host settings')}
        </Button>}
      {plugin.enabled && entry.api === 2 && <Button variant="ghost" size="sm" disabled={manager.busy} onClick={() => void run('probe')}>{text('自检', 'Self-test')}</Button>}
      <Button className="ml-auto text-destructive" variant="ghost" size="sm" disabled={manager.busy} onClick={() => openDialog('remove')}>{titles.remove}</Button>
    </div>
    {!!versions.length && <details>
      <summary className="cursor-pointer text-xs text-muted-foreground">{text('旧版本', 'Previous versions')} · {versions.length}</summary>
      <div className="mt-2 divide-y rounded-lg border px-3">
        {versions.map(v => <div key={v} className="flex flex-wrap items-center gap-2 py-1">
          <span className="mr-auto break-all tabular-nums">{v}</span>
          {history?.previous === v && <span className="text-xs text-muted-foreground">{text('保留用于恢复', 'Kept for recovery')}</span>}
          {canSwitch(v) ? <Button size="sm" variant="ghost" disabled={manager.busy} aria-label={text('切换到 ', 'Switch to ') + v}
            onClick={() => { setVersion(v); openDialog('rollback'); }}>{text('切换', 'Switch')}</Button>
            : <span className="text-xs text-muted-foreground">{text('无法切换', 'Unavailable')}</span>}
          <Button size="sm" variant="ghost" className="text-destructive" disabled={manager.busy || history?.previous === v}
            aria-label={text('删除 ', 'Delete ') + v} onClick={() => { setRemoving([v]); openDialog('removeVersions'); }}>{text('删除', 'Delete')}</Button>
        </div>)}
        {removable.length < versions.length && <p className="py-2 text-xs text-muted-foreground">{text('成功启用当前版本后，即可删除保留的版本。', 'Once you enable the current version successfully, you can delete the recovery version.')}</p>}
        {removable.length > 1 && <div className="flex justify-end py-1">
          <Button size="sm" variant="ghost" className="text-destructive" disabled={manager.busy}
            onClick={() => { setRemoving(removable); openDialog('removeVersions'); }}>
            {removable.length === versions.length ? text('删除全部旧版本', 'Delete all previous versions')
              : text('删除其余旧版本', 'Delete other versions')}
          </Button>
        </div>}
      </div>
    </details>}
    {message && <p role="status">{message}</p>}
    {plugin.runtime.lastError && <p role="alert" className="text-destructive">{plugin.runtime.lastError}</p>}
    <Dialog open={!!dialog} onOpenChange={v => { if (!v && !manager.busy) setDialog(null); }}>
      <DialogContent data-host-security-surface="" className="flex max-h-[90dvh] max-w-lg flex-col overflow-hidden">
        <DialogHeader><DialogTitle>{dialog && titles[dialog]} · {name}</DialogTitle></DialogHeader>
        <div className="min-h-0 overflow-y-auto text-sm space-y-3 leading-relaxed">
          {dialog === 'removeVersions' && <>
            <p className="break-words">{removing.join(zh ? '、' : ', ')}</p>
            <p>{text('保留当前版本、设置和配对。删除后如需切换，请重新导入安装包。', 'Your current version, settings and pairings stay intact. To switch back, import the package again.')}</p>
          </>}
          {dialog === 'enable' && <>
            <p>{plugin.manifest!.publisher} · {plugin.activeVersion}</p>
            <CapabilityReview capabilities={entry.capabilities} previous={previous} zh={zh} />
            <p>{host
              ? text('启用后，请到「被控端」开启共享。若之前设置了自动恢复，TernDock 会尝试恢复共享。', 'After enabling, start sharing in Host settings. If you enabled automatic resumption, TernDock will try to resume sharing.')
              : text('在「新建主机」中选择此协议，连接另一台电脑。', 'Choose this protocol in New Host to connect to another computer.')}</p>
          </>}
          {dialog && ['disable','rollback','remove'].includes(dialog) && <p>{text('此扩展的窗口和连接将关闭。','This will close extension windows and connections.')}</p>}
          {dialog === 'rollback' && <p>{text('切换后需要重新启用。', 'Enable the extension again after switching.')}</p>}
          {dialog === 'rollback' && history?.versions[version] && (
            <CapabilityReview capabilities={history.versions[version]} previous={entry.capabilities} zh={zh} />)}
          {host && entry.capabilities.includes('standby') && (dialog === 'disable' || dialog === 'remove') &&
            <div className="rounded-md bg-muted p-3 space-y-2">
              <p>{service.label}</p>
              {dialog === 'remove' && canRemoveStandby && <>
                <label className="flex items-center gap-2">
                  <input type="checkbox" disabled={manager.busy} checked={removeStandby}
                    onChange={e => setRemoveStandby(e.target.checked)} />
                  {text('同时移除 Windows 待命服务', 'Also remove the Windows standby service')}
                </label>
                {removeStandby && <p role="alert">{text('移除服务将影响这台电脑上的所有用户，需管理员确认。取消授权或移除失败会停止共享，但保留插件和配对记录。', 'Removal affects all users of this PC and requires administrator approval. Cancelling or failing to remove the service stops sharing and keeps the extension and pairings.')}</p>}
              </>}
            </div>}
          {dialog === 'remove' && <label className="flex items-center gap-2"><input type="checkbox" disabled={manager.busy} checked={clear} onChange={e => setClear(e.target.checked)} />{text('同时删除本机配对记录与设置', 'Also delete local pairings and preferences')}</label>}
        </div>
        {stale ? <p role="alert" className="text-sm text-destructive">{text('版本列表已更新，请取消后重新选择。', 'Versions changed. Cancel and select again.')}</p>
          : failed && manager.error && <p role="alert" className="max-h-24 overflow-y-auto break-words text-sm text-destructive">{manager.error}</p>}
        <DialogFooter><Button variant="outline" disabled={manager.busy} onClick={() => setDialog(null)}>{text('取消','Cancel')}</Button>
          {dialog && <Button variant={dialog === 'remove' || dialog === 'removeVersions' ? 'destructive' : 'default'}
            disabled={manager.busy || stale} onClick={() => void run(dialog === 'remove' && clear ? 'clear' : dialog)}>{titles[dialog]}</Button>}</DialogFooter>
      </DialogContent>
    </Dialog>
  </article>;
}
