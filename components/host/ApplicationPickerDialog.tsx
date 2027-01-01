import { useEffect, useRef } from 'react';
import { toast } from '../ui/toast';
import { launchAppLink, desktopScope, openCatalogItem, SharingPausedError, showApplicationPicker, useApplicationPicker } from '../../application/state/nativeQuickLaunch';
import { desktopDisplayName } from '../../domain/nativeDesktop';
import type { Host } from '../../domain/models';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { useSunshineText } from '../sunshine/useSunshineText';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '../ui/dialog';
import { Button } from '../ui/button';
import { DesktopSurfacePicker, isFilteringSurfaces } from './DesktopSurfacePicker';

export function ApplicationPickerDialog({ hosts, initialized }: { hosts: readonly Host[]; initialized: boolean }) {
  const picker = useApplicationPicker();
  const view = picker?.view;
  const text = useSunshineText();
  const current = useRef({ hosts, text });
  current.current = { hosts, text };
  // A hydrated vault can be empty after a host was removed. Consume its stale shortcuts too.
  useEffect(() => {
    if (!initialized) return;
    let disposed = false;
    const subscription = sunshine.receiveAppLaunch(async key => {
      if (disposed) return;
      await launchAppLink(key, current.current.hosts).catch(error => {
        if (disposed) return;
        const t = current.current.text;
        toast.error(error instanceof SharingPausedError
          ? t('共享已暂停。恢复共享后，请重新打开应用。', 'Sharing is paused. Open the app again after sharing resumes.')
          : t('暂时无法从快捷方式打开，请从主机的应用列表重新选择。', 'This shortcut is unavailable. Select the app on the host again.'));
      });
    }, () => disposed).catch(() => {
      if (!disposed) toast.error(current.current.text('无法接收桌面快捷方式，请从主机列表打开应用。',
        'Desktop shortcuts are unavailable. Open apps from the host list.'));
      return undefined;
    });
    return () => { disposed = true; void subscription.then(off => off?.()); };
  }, [initialized]);
  const host = view && hosts.find(h => h.id === view.hostId && h.hostname === view.address);
  if (!picker || !view || !host) return null;
  const close = () => showApplicationPicker();
  const { appId, title, surfaces } = picker;
  const name = desktopDisplayName(host, view.plugin);
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="max-h-[85vh] overflow-auto sm:max-w-xl" aria-describedby={undefined}
      onEscapeKeyDown={event => { if (isFilteringSurfaces(event)) event.preventDefault(); }}>
      <DialogHeader className="min-w-0 pr-8">
        <DialogTitle className="flex min-w-0 items-center gap-2">
          <bdi className="truncate" title={name}>{name}</bdi>
          <span className="shrink-0">· {appId ? text('选择窗口', 'Choose a window') : text('远程应用', 'Remote apps')}</span>
        </DialogTitle>
        {appId && <div className="flex items-center justify-between gap-2 text-sm">
          <bdi className="truncate" title={title}>{title}</bdi>
          <Button variant="ghost" size="sm" onClick={() => showApplicationPicker(view.id)}>
            {text('全部应用', 'All apps')}
          </Button>
        </div>}
      </DialogHeader>
      {appId && !surfaces.length ? <p role="status" className="text-sm text-muted-foreground">
        {text('这些窗口已关闭或不再共享。', 'These windows were closed or are no longer shared.')}
      </p> : <DesktopSurfacePicker key={JSON.stringify([view.id, appId])}
        link={{ sessionId: view.id, address: view.address }} text={text} surfaces={surfaces}
        applicationAccess={!view.canView ? 'reconnect' : view.features?.includes('window') ? 'allowed' : 'unsupported'}
        canLaunch={view.granted && !view.readOnly} canCreateInstance={view.features?.includes('newInstance')}
        scope={desktopScope(view.plugin, host.id, view.port)} peerId={view.peerId}
        onRefresh={() => sunshine.nativeDiscover(view.id, view.peerId)}
        onOpen={(id, newInstance) => openCatalogItem(view, id, newInstance)} onClose={close} />}
    </DialogContent>
  </Dialog>;
}
