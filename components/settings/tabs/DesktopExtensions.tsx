import { useState } from 'react';
import { Monitor, MonitorUp, ShieldCheck, FolderOpen } from 'lucide-react';
import type { usePluginManager } from '../../../application/state/usePluginManager';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { Button } from '../../ui/button';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from '../../ui/dialog';

import { CapabilityReview, standbyNotice } from './DesktopCapabilityReview';
import type { StandbyInfo } from './SettingsHostTab';

type Manager = ReturnType<typeof usePluginManager> & { standbyInfo?: StandbyInfo; onOpenHost?: (value: string) => void };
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
    {landing && native.length > 0 && !manager.nativeDesktopOnly && <p className="text-xs text-muted-foreground">
      {zh ? '这里管理本机程序。下方的普通插件单独计数，可在插件管理器中浏览。'
        : 'Manage native programs here. Other plugins are counted separately below and available in the plugin manager.'}
    </p>}
    {!native.length && <p className="text-sm text-muted-foreground">{zh ? '导入签名的 .ncpkg 文件。安装后由你决定是否启用。' : 'Import a signed .ncpkg file. You decide when to enable it.'}</p>}
    {imported ? <p role="status" className="text-sm">
      {imported.manifest!.name} {imported.activeVersion} · {notice.unchanged
        ? (zh ? '已安装相同版本，当前设置保持不变。' : 'Identical package already installed. Settings unchanged.')
        : (zh ? '已安装。请核对权限后启用。' : 'Installed. Review permissions before enabling.')}
    </p> : landing && native.some(p => p.enabled) && <p className="text-xs text-muted-foreground">
      {zh ? '更换扩展版本会断开该扩展的连接，之后需要重新启用。' : 'Changing versions ends this extension’s sessions. Enable it again after updating.'}
    </p>}
    {native.map(plugin => <DesktopCard key={plugin.id + plugin.archiveSha256} {...{ plugin, manager, zh }} />)}
  </section>;
}

function DesktopCard({ plugin, manager, zh }: { plugin: NetcattyInstalledPlugin; manager: Manager; zh: boolean }) {
  const [dialog, setDialog] = useState<'enable' | 'remove' | 'installer' | 'disable' | 'rollback' | null>(null);
  const [version, setVersion] = useState('');
  const [clear, setClear] = useState(false);
  const [removeStandby, setRemoveStandby] = useState(false);
  const [message, setMessage] = useState('');
  const text = (a: string, b: string) => zh ? a : b;
  const entry = plugin.manifest!.main.native!;
  const host = entry.kind === 'host';
  const history = plugin.capabilityHistory;
  const previous = history?.previous ? history.versions[history.previous] : undefined;
  const info = manager.standbyInfo;
  const service = standbyNotice(info?.id === plugin.id && info.digest === plugin.archiveSha256 ? info : undefined, zh);
  const canRemoveStandby = service.removable && host && plugin.id === 'terndock.host' && entry.api === 2 &&
    entry.platform === 'windows-x86_64' && plugin.enabled && !!plugin.archiveSha256 && entry.capabilities.includes('standby');
  const Icon = host ? MonitorUp : Monitor;
  const name = plugin.manifest!.name;
  const running = plugin.runtime.status === 'running';
  const run = async (action: Parameters<Manager['desktopAction']>[1] | 'disable') => {
    setMessage('');
    try {
      if (action === 'disable') await manager.setEnabled(plugin.id, false, true);
      else await manager.desktopAction(plugin, action, {
        version, ...(dialog === 'remove' && canRemoveStandby && removeStandby ? { removeStandby: true } : {}),
      });
      if (action === 'probe') setMessage(text('启动自检通过', 'Startup check passed'));
      setDialog(null);
    } catch { /* manager exposes the reason and refreshes the actual installed state */ }
  };
  const titles = {
    enable: text('启用', 'Enable'), disable: text('停用', 'Disable'), remove: text('卸载', 'Uninstall'),
    installer: text('在本机安装被控端', 'Install Host here'), rollback: text('切换到', 'Switch to') + ' ' + version,
  };
  return <article className="rounded-xl border bg-card p-4 space-y-3 text-sm">
    <div className="flex flex-wrap items-center gap-3">
      <Icon className="text-primary" size={22} /><span className="font-medium">{name}</span>
      <span className="text-xs text-muted-foreground">{plugin.activeVersion}</span>
      <span className="inline-flex items-center gap-1 text-xs text-muted-foreground"><ShieldCheck size={14}/>{text('签名已验证', 'Signature verified')}</span>
      <span className="ml-auto text-xs">{running ? text('运行中', 'Running') : plugin.enabled ? text('已启用', 'Enabled') : text('未启用', 'Disabled')}</span>
      <Button size="sm" variant={plugin.enabled ? 'outline' : 'default'} disabled={manager.busy} onClick={() => setDialog(plugin.enabled ? 'disable' : 'enable')}>{plugin.enabled ? titles.disable : titles.enable}</Button>
    </div>
    <p className="text-xs text-muted-foreground">
      {host
        ? text('启用后，在设置侧栏选择「被控端」管理连接与授权。', 'After enabling, open Host in the Settings sidebar to manage access.')
        : text('启用后，在「新建主机」中选择此协议，或右击已有的局域网主机进行连接。', 'After enabling, choose this protocol in New Host or right-click an existing LAN host to connect.')}
    </p>
    <details>
      <summary className="cursor-pointer text-primary">{text('查看扩展能力', 'Review capabilities')}</summary>
      <CapabilityReview capabilities={entry.capabilities} previous={previous} zh={zh} />
    </details>
    <div className="flex flex-wrap items-center gap-1">
      {plugin.enabled && host && entry.api === 2 && manager.onOpenHost &&
        <Button variant="outline" size="sm" onClick={() => manager.onOpenHost?.('host:' + plugin.id)}>
          {text('打开被控端设置', 'Open Host settings')}
        </Button>}
      {plugin.enabled && entry.api === 1 && entry.hostInstaller && <Button variant="outline" size="sm" disabled={manager.busy} onClick={() => setDialog('installer')}>{titles.installer}</Button>}
      {plugin.enabled && <Button variant="ghost" size="sm" disabled={manager.busy} onClick={() => void run('probe')}>{text('自检', 'Self-test')}</Button>}
      {running && entry.api === 1 && <Button variant="ghost" size="sm" disabled={manager.busy} onClick={() => void run('stop')}>{text('结束会话', 'End sessions')}</Button>}
      {plugin.otherVersions?.map(v => <Button key={v} size="sm" variant="outline" disabled={manager.busy} onClick={() => {setVersion(v);setDialog('rollback');}}>{text('切换到', 'Switch to')} {v}</Button>)}
      <Button className="ml-auto text-destructive" variant="ghost" size="sm" disabled={manager.busy} onClick={() => {setClear(false);setRemoveStandby(false);setDialog('remove');}}>{titles.remove}</Button>
    </div>
    {message && <p role="status">{message}</p>}
    {plugin.runtime.lastError && <p role="alert" className="text-destructive">{plugin.runtime.lastError}</p>}
    <Dialog open={!!dialog} onOpenChange={v => { if (!v && !manager.busy) setDialog(null); }}>
      <DialogContent data-host-security-surface="" className="flex max-h-[90dvh] max-w-lg flex-col overflow-hidden">
        <DialogHeader><DialogTitle>{dialog && titles[dialog]} · {name}</DialogTitle></DialogHeader>
        <div className="min-h-0 overflow-y-auto text-sm space-y-3 leading-relaxed">
          {dialog === 'enable' && <>
            <p>{plugin.manifest!.publisher} · {plugin.activeVersion}</p>
            <CapabilityReview capabilities={entry.capabilities} previous={previous} zh={zh} />
            <p>{host
              ? text('如果此前开启了自动待命，更新后启用会恢复原有共享。新设备仍需你确认。请在「设置 → 被控端」管理授权。', 'Enabling an update restores existing standby sharing if previously requested. New devices still need approval. Manage access in Settings → Host.')
              : text('在「新建主机」中选择此协议，连接另一台电脑。', 'Choose this protocol in New Host to connect to another computer.')}</p>
          </>}
          {dialog === 'installer' && <p>{text('被控端用于让其他设备连接此电脑。只需要控制另一台电脑时，请在那台电脑上安装 Host。', 'Host allows incoming connections on this PC. To control a different PC, install Host there instead.')}</p>}
          {dialog && ['disable','rollback','remove'].includes(dialog) && <p>{text('此扩展的窗口和连接将关闭。','This will close extension windows and connections.')}</p>}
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
          {manager.error && <p role="alert" className="text-destructive">{manager.error}</p>}
        </div>
        <DialogFooter><Button variant="outline" disabled={manager.busy} onClick={() => setDialog(null)}>{text('取消','Cancel')}</Button>
          {dialog && <Button disabled={manager.busy} onClick={() => void run(dialog === 'remove' && clear ? 'clear' : dialog)}>{titles[dialog]}</Button>}</DialogFooter>
      </DialogContent>
    </Dialog>
  </article>;
}
