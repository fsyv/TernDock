import { AppWindow, Clock3, Star } from 'lucide-react';
import { useState } from 'react';
import { useNativeDesktopCapabilities } from '../../application/state/nativeDesktops';
import { browseApplications, useQuickLaunch } from '../../application/state/nativeQuickLaunch';
import type { Host } from '../../domain/models';
import { desktopDisplayName, desktopPort } from '../../domain/nativeDesktop';
import { useSunshineText } from '../sunshine/useSunshineText';
import { Popover, PopoverContent, PopoverTrigger } from '../ui/popover';
import { toast } from '../ui/toast';

const plugin = 'terndock.remote';

export function HostAppButton({ host }: { host: Host }) {
  const capabilities = useNativeDesktopCapabilities(plugin);
  return capabilities?.includes('applications') ? <LaunchButton host={host} /> : null;
}

function LaunchButton({ host }: { host: Host }) {
  const [open, setOpen] = useState(false);
  const text = useSunshineText();
  const port = desktopPort(host);
  const quick = useQuickLaunch(host, plugin, port);
  const pinned = quick?.apps.filter(app => quick.favorites.includes(app.id)) ?? [];
  const recent = quick?.recent.flatMap(id => {
    const app = quick.apps.find(item => item.id === id);
    return app && !quick.favorites.includes(id) ? [app] : [];
  }).slice(0, 4) ?? [];
  const showMenu = pinned.length > 0 || recent.length > 0;
  const run = (task: Promise<void>) => {
    setOpen(false);
    void task.catch(() => toast.error(text('应用或授权已变化，请重新选择。', 'App or access changed. Choose the app again.')));
  };
  const title = text('远程应用', 'Remote apps');
  const name = desktopDisplayName(host, plugin);
  const browse = () => run(browseApplications(host, plugin, port));
  const trigger = <button type="button" title={title} aria-label={title + ' · ' + name}
    className="shrink-0 rounded p-1.5 hover:bg-secondary focus-visible:ring-1" onPointerDown={e => e.stopPropagation()}
    onClick={e => {
      e.stopPropagation();
      if (!showMenu && e.detail < 2) browse();
    }} onDoubleClick={e => e.stopPropagation()}><AppWindow size={15} /></button>;
  if (!showMenu) return trigger;
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger asChild>{trigger}</PopoverTrigger>
    <PopoverContent align="start" className="flex max-h-[min(70vh,var(--radix-popover-content-available-height))] w-60 flex-col gap-1 overflow-y-auto p-1.5" onClick={e => e.stopPropagation()}
      onPointerDown={e => e.stopPropagation()} onDoubleClick={e => e.stopPropagation()}>
      <div className="truncate px-2 py-1.5 text-xs text-muted-foreground">{name} · {title}</div>
      <div className="min-h-0 overflow-y-auto overscroll-contain">
      {quick && pinned.map(app => <button type="button" key={app.id} onClick={() => run(quick.launch(app))}
        className="flex w-full items-center gap-2 rounded px-2 py-2 text-sm hover:bg-accent">
        <Star size={14} className="shrink-0 fill-amber-500 text-amber-500" /><bdi className="truncate" title={app.title}>{app.title}</bdi>
      </button>)}
      {recent.length > 0 && <div className="px-2 pt-2 text-xs text-muted-foreground">{text('最近使用', 'Recent')}</div>}
      {quick && recent.map(app => <button type="button" key={app.id} onClick={() => run(quick.launch(app))}
        className="flex w-full items-center gap-2 rounded px-2 py-2 text-sm hover:bg-accent">
        <Clock3 size={14} className="shrink-0 text-muted-foreground" /><bdi className="truncate" title={app.title}>{app.title}</bdi>
      </button>)}
      </div>
      <button type="button" className="flex w-full items-center gap-2 rounded px-2 py-2 text-sm hover:bg-accent"
        onClick={browse}>
        <AppWindow size={15} />{text('浏览应用和窗口…', 'Browse apps and windows…')}
      </button>
    </PopoverContent>
  </Popover>;
}
