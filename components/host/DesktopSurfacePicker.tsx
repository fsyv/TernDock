import { AppWindow, ArrowUpRight, LayoutGrid, LoaderCircle, Monitor, RefreshCw, Star } from 'lucide-react';
import { useRef, useState } from 'react';
import { useFavoriteApps } from '../../application/state/nativeQuickLaunch';
import type { DesktopSurface } from '../../domain/desktopSurfaces';
import { Button } from '../ui/button';
import { Input } from '../ui/input';

interface PickerProps {
  text: (zh: string, en: string) => string;
  surfaces: readonly DesktopSurface[];
  applicationAccess: 'allowed' | 'permission' | 'private' | 'unsupported';
  current?: string;
  scope?: string;
  peerId?: string;
  canCreateInstance?: boolean;
  canLaunch: boolean;
  onRefresh: () => Promise<void>;
  onOpen: (id: string, newInstance?: boolean) => Promise<void>;
  onClose: () => void;
}

export function DesktopSurfacePicker({ text, surfaces: inventoryRows, applicationAccess, current, canLaunch, canCreateInstance, scope, peerId, onRefresh, onOpen, onClose }: PickerProps) {
  const [filter, setFilter] = useState('');
  const [pending, setPending] = useState<{ id?: string }>();
  const [error, setError] = useState('');
  const panel = useRef<HTMLDivElement>(null);
  const favorites = useFavoriteApps(scope, peerId);
  // A permission or privacy change can arrive before the new inventory.
  const surfaces = applicationAccess === 'allowed' ? inventoryRows : inventoryRows.filter(s => s.kind === 'display');
  const hasApps = surfaces.some(s => s.kind !== 'display');
  const accessHint = applicationAccess === 'permission'
    ? text('本次连接未获应用权限。重新连接时请求「查看和打开应用窗口」，并请被控端允许。',
      'App access was not granted. Reconnect and request List and open app windows, then ask the host to allow it.')
    : applicationAccess === 'private'
      ? text('当前只共享独立虚拟屏，不提供应用窗口。可在「屏幕布局」中查看共享范围。',
        'Only private virtual displays are shared. Check Screen layout for the current sharing scope.')
      : applicationAccess === 'unsupported'
        ? text('被控端未提供应用窗口功能。请检查 TD Host 版本。', 'App windows are unavailable. Check the TD Host version.')
        : !hasApps
          ? text('尚无可共享的应用。请先断开连接，在被控端的 TD Host 设置 → 允许启动的应用中添加程序，再重新连接。',
            'No apps are shared. Disconnect, add a program under TD Host settings → Allowed applications on the host, then reconnect.')
          : undefined;
  async function request(id?: string, newInstance = false) {
    if (pending) return;
    setPending({ id });
    setError('');
    try {
      if (id === undefined) await onRefresh();
      else {
        if (newInstance) await onOpen(id, true);
        else await onOpen(id);
        if (panel.current) onClose();
      }
    } catch {
      setError(id === undefined
        ? text('刷新失败，请检查当前连接。', 'Unable to refresh. Check the connection.')
        : text('暂时无法打开，请刷新列表后重试。', 'Cannot open this view. Refresh the list and try again.'));
    } finally {
      setPending(undefined);
    }
  }

  const titles = new Map(surfaces.map(s => [s.id, s.title]));
  const inventory = new Map(surfaces.map(s => [s.id, s]));
  function owner(surface: DesktopSurface) {
    let item: DesktopSurface | undefined = surface;
    let remaining = surfaces.length;
    while (item?.parentId && remaining-- > 0) item = inventory.get(item.parentId);
    return item?.kind === 'app' ? item : undefined;
  }
  const favorite = (surface: DesktopSurface) => favorites.ids.includes(owner(surface)?.id || '');
  const query = filter.trim().toLocaleLowerCase();
  // Request a known window explicitly. A stale "launch" operation must
  // not reopen a process that the host closed while the picker was open.
  const running = new Set(surfaces.map(s => s.parentId));
  const results = surfaces.filter(s => (s.kind !== 'app' || !running.has(s.id)) &&
    (!query || s.title.toLocaleLowerCase().includes(query)
      || (s.parentId && titles.get(s.parentId)?.toLocaleLowerCase().includes(query))
      || owner(s)?.title.toLocaleLowerCase().includes(query)))
    .sort((a, b) => Number(favorite(b)) - Number(favorite(a)));
  const groups = [
    ['display', text('显示器', 'Displays'), Monitor],
    ['window', text('已打开的窗口', 'Open windows'), AppWindow],
    ['app', text('可启动的应用', 'Available apps'), LayoutGrid],
  ] as const;
  return (
    <div ref={panel} className="space-y-3 p-3 text-xs" aria-busy={!!pending}>
      <div className="flex items-center gap-2">
        <Input type="search" className="h-8 min-w-0 text-xs" maxLength={128}
          aria-label={hasApps ? text('搜索可用窗口', 'Search available views') : text('搜索屏幕', 'Search displays')}
          placeholder={hasApps ? text('搜索屏幕、窗口或应用', 'Search displays, windows or apps') : text('搜索屏幕', 'Search displays')}
          value={filter} onChange={e => setFilter(e.target.value)} />
        <Button type="button" variant="ghost" size="icon" className="size-8 shrink-0"
          aria-label={text('刷新列表', 'Refresh list')} disabled={!!pending} onClick={() => void request()}>
          {pending && !pending.id ? <LoaderCircle size={14} className="animate-spin" /> : <RefreshCw size={14} />}
        </Button>
      </div>
      {(hasApps || surfaces.some(s => s.id !== current)) && <p className="text-muted-foreground">
        {text('在独立窗口打开。关闭窗口只断开这一视图。', 'Open in a separate window. Closing it ends only that view.')}
        {scope && surfaces.some(s => s.kind === 'app') && (peerId
          ? text(' 星标会在本机保存应用名称，之后可从主机菜单直接连接。', 'Favorites save app names locally for quick access from the host menu.')
          : text(' 星标应用会排在主机右键菜单的前面。', ' Starred apps appear first in the connected host’s menu.'))}
      </p>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
      {!results.length && (query || !accessHint) && <p role="status" className="py-4 text-center text-muted-foreground">
        {query ? text('没有匹配的结果', 'No matches')
          : text('没有可打开的屏幕或应用。请稍后刷新。', 'No views available. Refresh later.')}
      </p>}
      {groups.map(([kind, label, Icon]) => {
        const entries = results.filter(s => s.kind === kind);
        if (!entries.length) return null;
        return <section key={kind} aria-label={label}>
          <h3 className="mb-1 px-1 text-muted-foreground">{label} · {entries.length}</h3>
          {kind === 'app' && !canLaunch && <p className="mb-1 px-1 text-muted-foreground">
            {text('启动应用需要键鼠控制权限并关闭仅观看。', 'To launch an app, request input access and turn off View only.')}
          </p>}
          {entries.map(s => {
            const parent = s.parentId && titles.get(s.parentId);
            const selected = s.id === current;
            const application = scope ? owner(s) : undefined;
            const starred = favorite(s);
            return <div key={s.id} className="flex items-center">
              <button type="button" title={s.title} disabled={!!pending || selected || (kind === 'app' && !canLaunch)}
              aria-current={selected || undefined} onClick={() => void request(s.id)}
              className="flex min-w-0 flex-1 items-center gap-2 rounded-md p-2 text-left enabled:hover:bg-foreground/5 disabled:text-muted-foreground">
              <Icon size={15} className="shrink-0" />
              <span className="min-w-0 flex-1">
                <bdi className="block truncate text-sm">{s.title}</bdi>
                {parent && <bdi className="block truncate text-muted-foreground">{parent}</bdi>}
              </span>
              {s.width && s.height && <span className="text-muted-foreground">{s.width}×{s.height}</span>}
              {selected ? <span className="shrink-0 rounded bg-primary/10 px-1.5 py-0.5 text-primary">{text('当前', 'Current')}</span> : pending?.id === s.id
                ? <LoaderCircle size={14} className="animate-spin" /> : <ArrowUpRight size={14} />}
              </button>
              {application && canCreateInstance && canLaunch && s.kind === 'window' &&
                <Button type="button" size="sm" variant="ghost" className="h-8 shrink-0 px-2 text-xs"
                  disabled={!!pending} aria-label={text('新开窗口', 'New window') + ' · ' + application.title}
                  onClick={() => void request(application.id, true)}>
                  {text('新窗口', 'New')}
                </Button>}
              {application && <Button type="button" size="icon" variant="ghost" className="size-8 shrink-0"
                aria-pressed={starred} aria-label={text('星标应用', 'Favorite app') + ' · ' + application.title}
                onClick={() => {
                  setError(favorites.toggle(application) ? '' : text('无法更新星标。每台主机最多保存 32 项。',
                    'Unable to save. Up to 32 favorites per host.'));
                }}>
                <Star size={15} className={starred ? 'fill-current text-amber-500' : 'text-muted-foreground'} />
              </Button>}
            </div>;
          })}
        </section>;
      })}
      {accessHint && <div role="status" className="space-y-1 rounded-md bg-muted/60 p-2 leading-relaxed">
        <p className="font-medium">{text('应用窗口', 'App windows')}</p>
        <p className="text-muted-foreground">{accessHint}</p>
      </div>}
    </div>
  );
}
