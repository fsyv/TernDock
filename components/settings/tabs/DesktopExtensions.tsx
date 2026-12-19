import { useState } from 'react';
import { Monitor, ShieldCheck, FolderOpen } from 'lucide-react';
import type { usePluginManager } from '../../../application/state/usePluginManager';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { isLanAddress } from '../../../domain/nativeDesktop';
import { Button } from '../../ui/button';
import { Input } from '../../ui/input';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from '../../ui/dialog';

type Manager = ReturnType<typeof usePluginManager>;
export const browserPackages = (plugins: Manager['plugins']) =>
  plugins.filter(p => !p.manifest?.main?.native);
export const browserManager = (manager: Manager) => ({
  ...manager, plugins: browserPackages(manager.plugins),
});

export function DesktopExtensions({ manager, landing }: { manager: Manager; landing?: boolean }) {
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale.startsWith('zh');
  const native = manager.plugins.filter(p => p.manifest?.main?.native);
  if (!manager.available || (!native.length && (!landing || !/Win/.test(navigator.platform)))) return null;
  return <section className="space-y-3">
    <div className="flex items-center justify-between gap-3">
      <h3 className="text-sm font-medium">{zh ? '桌面扩展' : 'Desktop extensions'}</h3>
      {landing && <Button size="sm" variant="outline" disabled={manager.busy} onClick={() => void manager.importPackage()}>
        <FolderOpen size={15} className="mr-2" />{zh ? '从本地安装' : 'Install from file'}
      </Button>}
    </div>
    {!native.length && <p className="text-sm text-muted-foreground">{zh ? '导入签名的 .ncpkg 文件。安装后由你决定是否启用。' : 'Import a signed .ncpkg file. You decide when to enable it.'}</p>}
    {native.map(plugin => <DesktopCard key={plugin.id + plugin.archiveSha256} {...{ plugin, manager, zh }} />)}
  </section>;
}

function DesktopCard({ plugin, manager, zh }: { plugin: NetcattyInstalledPlugin; manager: Manager; zh: boolean }) {
  const [dialog, setDialog] = useState<'enable' | 'remove' | 'installer' | 'disable' | 'rollback' | null>(null);
  const [version, setVersion] = useState('');
  const [address, setAddress] = useState('');
  const [clear, setClear] = useState(false);
  const [message, setMessage] = useState('');
  const text = (a: string, b: string) => zh ? a : b;
  const entry = plugin.manifest!.main.native!;
  const name = plugin.manifest!.name;
  const running = plugin.runtime.status === 'running';
  const run = async (action: Parameters<Manager['desktopAction']>[1] | 'disable') => {
    setMessage('');
    try {
      if (action === 'disable') await manager.setEnabled(plugin.id, false);
      else await manager.desktopAction(plugin, action, { version, address: address.trim() });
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
      <Monitor className="text-primary" size={22} /><span className="font-medium">{name}</span>
      <span className="text-xs text-muted-foreground">{plugin.activeVersion}</span>
      <span className="inline-flex items-center gap-1 text-xs text-muted-foreground"><ShieldCheck size={14}/>{text('签名已验证', 'Signature verified')}</span>
      <span className="ml-auto text-xs">{running ? text('运行中', 'Running') : plugin.enabled ? text('已启用', 'Enabled') : text('未启用', 'Disabled')}</span>
      <Button size="sm" variant={plugin.enabled ? 'outline' : 'default'} disabled={manager.busy} onClick={() => setDialog(plugin.enabled ? 'disable' : 'enable')}>{plugin.enabled ? titles.disable : titles.enable}</Button>
    </div>
    {plugin.enabled ? <>
      <form className="flex gap-2" onSubmit={e => { e.preventDefault(); if (isLanAddress(address)) void run('connect'); }}>
        <Input aria-label={text('被控端地址', 'Host address')} placeholder={text('输入对方的局域网 IPv4 地址', 'Enter the Host LAN IPv4 address')} value={address} onChange={e => setAddress(e.target.value)} />
        <Button type="submit" disabled={manager.busy || !isLanAddress(address)}>{text('连接', 'Connect')}</Button>
      </form>
      {address.trim() && !isLanAddress(address) && <p className="text-xs text-destructive">{text('请填写局域网 IPv4 地址，例如 192.168.1.10', 'Enter a LAN IPv4 address, e.g. 192.168.1.10')}</p>}
      <p className="text-xs text-muted-foreground">{text('请先在对方电脑打开 Host 并允许连接。也可以右击已有主机进行连接，或在新建主机时保存。', 'Open Host and allow connections on the other computer. You can also right-click an existing host or save a new host.')}</p>
    </> : <p className="text-muted-foreground">{text('按需启动独立窗口，停用后会关闭该扩展的连接。', 'Opens in its own window. Disabling ends its connections.')}</p>}
    <div className="flex flex-wrap items-center gap-1">
      {plugin.enabled && entry.hostInstaller && <Button variant="outline" size="sm" disabled={manager.busy} onClick={() => setDialog('installer')}>{titles.installer}</Button>}
      {plugin.enabled && <Button variant="ghost" size="sm" disabled={manager.busy} onClick={() => void run('probe')}>{text('自检', 'Self-test')}</Button>}
      {running && <Button variant="ghost" size="sm" disabled={manager.busy} onClick={() => void run('stop')}>{text('结束会话', 'End sessions')}</Button>}
      {plugin.otherVersions?.map(v => <Button key={v} size="sm" variant="outline" disabled={manager.busy} onClick={() => {setVersion(v);setDialog('rollback');}}>{text('切换到', 'Switch to')} {v}</Button>)}
      <Button className="ml-auto text-destructive" variant="ghost" size="sm" disabled={manager.busy} onClick={() => {setClear(false);setDialog('remove');}}>{titles.remove}</Button>
    </div>
    {message && <p role="status">{message}</p>}
    {plugin.runtime.lastError && <p role="alert" className="text-destructive">{plugin.runtime.lastError}</p>}
    <Dialog open={!!dialog} onOpenChange={v => { if (!v && !manager.busy) setDialog(null); }}>
      <DialogContent className="max-w-md">
        <DialogHeader><DialogTitle>{dialog && titles[dialog]} · {name}</DialogTitle></DialogHeader>
        <div className="text-sm space-y-3 leading-relaxed">
          {dialog === 'enable' && <>
            <p>{text('此扩展将以当前 Windows 用户身份运行独立程序，具有本机程序的权限。请确认你信任发布者。', 'This runs a native program with your Windows user privileges. Only continue if you trust the publisher.')}</p>
            <p>{plugin.manifest!.publisher} · {plugin.activeVersion}</p>
            <p>{entry.capabilities.map(c => ({lan:text('局域网连接','LAN access'),input:text('键鼠输入','Keyboard and mouse'),audio:text('播放远端声音','Remote audio'),clipboard:text('手动发送剪贴板文本','Send clipboard text on request')})[c]).join(' · ')}</p>
            <p>{text('启用不会安装被控端，也不会自动允许别人连接这台电脑。','Enabling does not install Host or allow incoming connections.')}</p>
          </>}
          {dialog === 'installer' && <p>{text('被控端用于让其他设备连接此电脑。只需要控制另一台电脑时，请在那台电脑上安装 Host。', 'Host allows incoming connections on this PC. To control a different PC, install Host there instead.')}</p>}
          {dialog && ['disable','rollback','remove'].includes(dialog) && <p>{text('此扩展的窗口和连接将关闭。独立安装的 Host 不受影响。','This will close extension windows and connections. A separately installed Host is unaffected.')}</p>}
          {dialog === 'remove' && <label className="flex items-center gap-2"><input type="checkbox" checked={clear} onChange={e => setClear(e.target.checked)} />{text('同时删除本机配对记录与设置', 'Also delete local pairings and preferences')}</label>}
          {manager.error && <p role="alert" className="text-destructive">{manager.error}</p>}
        </div>
        <DialogFooter><Button variant="outline" disabled={manager.busy} onClick={() => setDialog(null)}>{text('取消','Cancel')}</Button>
          {dialog && <Button disabled={manager.busy} onClick={() => void run(dialog === 'remove' && clear ? 'clear' : dialog)}>{titles[dialog]}</Button>}</DialogFooter>
      </DialogContent>
    </Dialog>
  </article>;
}
