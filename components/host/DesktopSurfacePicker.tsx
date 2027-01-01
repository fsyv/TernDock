import { FileSymlink, AppWindow, ArrowUpRight, LayoutGrid, LoaderCircle, Monitor, RefreshCw, Star } from 'lucide-react';
import { useLayoutEffect, useRef, useState } from 'react';
import { canCreateApplicationLink, createApplicationLink, useFavoriteApps } from '../../application/state/nativeQuickLaunch';
import { windowOwnerId, type DesktopSurface } from '../../domain/desktopSurfaces';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { isImeKey } from '../ui/imeKey';

export function isFilteringSurfaces(event: KeyboardEvent) {
  const target = event.target as HTMLInputElement | null;
  return event.key === 'Escape' && target?.dataset?.surfaceSearch !== undefined && !!target.value;
}

function ApplicationIcon({ pixels }: { pixels: string }) {
  const node = useRef<HTMLCanvasElement>(null);
  useLayoutEffect(() => {
    const context = node.current?.getContext('2d');
    if (!context) return;
    const image = context.createImageData(16, 16);
    const data = atob(pixels);
    for (let i = 0; i < data.length; i++) image.data[i] = data.charCodeAt(i);
    context.putImageData(image, 0, 0);
  }, [pixels]);
  return <canvas ref={node} width={16} height={16} aria-hidden className="shrink-0" />;
}

interface PickerProps {
  text: (zh: string, en: string) => string;
  surfaces: readonly DesktopSurface[];
  link?: { sessionId: string; address: string };
  applicationAccess: 'allowed' | 'preferences' | 'permission' | 'reconnect' | 'private' | 'unsupported';
  catalog?: boolean;
  current?: string;
  scope?: string;
  peerId?: string;
  canCreateInstance?: boolean;
  canLaunch: boolean;
  onRefresh: () => Promise<void>;
  onOpen: (id: string, newInstance?: boolean) => Promise<void>;
  onClose: () => void;
}

export function DesktopSurfacePicker({ link, text, surfaces: inventoryRows, applicationAccess, catalog, current, canLaunch, canCreateInstance, scope, peerId, onRefresh, onOpen, onClose }: PickerProps) {
  const [filter, setFilter] = useState('');
  const [notice, setNotice] = useState('');
  const [pending, setPending] = useState<{ action: 'refresh' | 'open' | 'new' | 'link'; id?: string }>();
  const [error, setError] = useState('');
  const panel = useRef<HTMLDivElement>(null);
  const favorites = useFavoriteApps(scope, peerId);
  const canLink = canLaunch && canCreateApplicationLink(scope, peerId);
  // A permission or privacy change can arrive before the new inventory.
  const surfaces = applicationAccess === 'allowed' ? inventoryRows : inventoryRows.filter(s => s.kind === 'display');
  const hasApps = surfaces.some(s => s.kind !== 'display');
  const searchLabel = !hasApps ? text('搜索屏幕', 'Search displays')
    : surfaces.some(s => s.kind === 'display') ? text('搜索屏幕、窗口或应用', 'Search displays, windows or apps')
      : text('搜索应用或窗口', 'Search apps or windows');
  const accessHint = {
    preferences: text('在本机「更多 → 下次连接」勾选「查看和打开应用窗口」，再重新连接并请对方允许。',
      'Enable “List and open app windows” under More → Next connection on this device. Reconnect and ask the host to allow access.'),
    permission: text('本次连接未获应用权限。请重新连接，并请对方允许「查看和打开应用窗口」。',
      'App access was not granted. Reconnect and ask the host to allow “List and open app windows”.'),
    reconnect: text('当前连接没有应用权限。请先断开，再从主机列表选择「远程应用」，请对方允许「查看和打开应用窗口」。',
      'This session has no app access. Disconnect, choose Remote apps in the host list and ask the host to allow “List and open app windows”.'),
    private: text('当前仅共享虚拟屏。请在「屏幕布局」中查看共享范围。',
      'Only private virtual displays are shared. Check Screen layout for the current sharing scope.'),
    unsupported: text('被控端未提供应用窗口功能。请检查 TD Host 版本。', 'App windows are unavailable. Check the TD Host version.'),
    allowed: hasApps ? undefined : text('对方还没有共享应用。请先断开连接，在对方电脑的「设置 → 被控端 → 管理应用」中添加，再重新连接。',
      'No apps are shared. Disconnect, add a program under TD Host settings → Allowed applications on the host, then reconnect.'),
  }[applicationAccess];
  async function request(id?: string, newFrom?: string) {
    if (pending) return;
    setPending({ action: newFrom ? 'new' : id === undefined ? 'refresh' : 'open', id: newFrom ?? id });
    setNotice('');
    setError('');
    try {
      if (id === undefined) await onRefresh();
      else {
        if (newFrom) await onOpen(id, true);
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
    while (item?.parentId && remaining-- > 0) {
      const id = windowOwnerId(item);
      if (!id) return;
      item = inventory.get(id);
    }
    return item?.kind === 'app' ? item : undefined;
  }
  const pinnedIds = new Set(favorites.ids);
  const favorite = (surface: DesktopSurface) => pinnedIds.has(owner(surface)?.id || '');
  const query = filter.trim().toLocaleLowerCase();
  // Request a known window explicitly. A stale "launch" operation must
  // not reopen a process that the host closed while the picker was open.
  const running = new Set(surfaces.map(windowOwnerId));
  const results = surfaces.filter(s => (s.kind !== 'app' || !running.has(s.id)) &&
    (!query || s.title.toLocaleLowerCase().includes(query)
      || (s.parentId && titles.get(s.parentId)?.toLocaleLowerCase().includes(query))
      || owner(s)?.title.toLocaleLowerCase().includes(query)))
    .sort((a, b) => {
      const rank = (s: DesktopSurface) => {
        const recent = favorites.recent.indexOf(owner(s)?.id ?? '');
        return (favorite(s) ? 0 : 10) + (recent === -1 ? 9 : recent);
      };
      return rank(a) - rank(b);
    });
  const groups = [
    ['window', text('已打开的窗口', 'Open windows'), AppWindow],
    ['app', text('可启动的应用', 'Available apps'), LayoutGrid],
    ['display', text('显示器', 'Displays'), Monitor],
  ] as const;
  const canOpen = (s: DesktopSurface) => s.id !== current && (s.kind !== 'app' || canLaunch);
  return (
    <div ref={panel} className="space-y-3 p-3 text-xs" aria-busy={!!pending}>
      {surfaces.length > 0 && <div className="flex items-center gap-2">
        <Input type="search" data-surface-search="" className="h-8 min-w-0 text-xs" maxLength={128}
          aria-label={searchLabel} placeholder={searchLabel}
          onKeyDown={event => {
            if (isImeKey(event) || event.repeat) return;
            if (isFilteringSurfaces(event.nativeEvent)) {
              event.preventDefault();
              event.stopPropagation();
              setFilter('');
            } else if (event.key === 'Enter' && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey
              && query && results.length === 1 && canOpen(results[0])) {
              event.preventDefault();
              event.stopPropagation();
              void request(results[0].id);
            }
          }}
          value={filter} onChange={e => setFilter(e.target.value)} />
        <Button type="button" variant="ghost" size="icon" className="size-8 shrink-0"
          aria-label={text('刷新列表', 'Refresh list')} disabled={!!pending} onClick={() => void request()}>
          {pending?.action === 'refresh' ? <LoaderCircle size={14} className="animate-spin" /> : <RefreshCw size={14} />}
        </Button>
      </div>}
      {hasApps && !canLaunch && <p role="status" className="rounded-md bg-muted/60 p-2">
        {text('仅观看 · 可以查看已打开的窗口，无法操作或启动应用。', 'View only · You can view open windows, but cannot control or launch apps.')}
      </p>}
      {(hasApps || surfaces.some(s => s.id !== current)) && <p className="text-muted-foreground">
        {catalog && hasApps
          ? text('连接期间可继续打开其他窗口，无需重复验证。', 'Open more windows without verifying again while connected.')
          : text('各窗口可单独打开和关闭。', 'Open and close each window independently.')}
        {scope && surfaces.some(s => s.kind === 'app') && (peerId
          ? text(' 星标应用名保存在本机，方便从主机菜单打开。', ' Starred app names are saved locally for quick access from the host menu.')
          : text(' 星标应用会排在主机菜单前面。', ' Starred apps appear first in the connected host’s menu.'))}
      </p>}
      {notice && !error && <p role="status" className="text-muted-foreground">{notice}</p>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
      {!results.length && (!accessHint || (surfaces.length > 0 && query)) && <p role="status" className="py-4 text-center text-muted-foreground">
        {query ? text('没有匹配的结果', 'No matches')
          : text('没有可打开的屏幕或应用。请稍后刷新。', 'No views available. Refresh later.')}
      </p>}
      {groups.map(([kind, label, Icon]) => {
        const entries = results.filter(s => s.kind === kind);
        if (!entries.length) return null;
        return <section key={kind} aria-label={label}>
          <h3 className="mb-1 px-1 text-muted-foreground">{label} · {entries.length}</h3>
          {entries.map(s => {
            const parent = s.parentId && titles.get(s.parentId);
            const selected = s.id === current;
            const working = pending?.id === s.id ? pending.action : undefined;
            const application = scope ? owner(s) : undefined;
            const starred = favorite(s);
            return <div key={s.id} className="flex items-center">
              <button type="button" title={s.title} disabled={!!pending || !canOpen(s)}
              aria-current={selected || undefined} onClick={() => void request(s.id)}
              className="flex min-w-0 flex-1 items-center gap-2 rounded-md p-2 text-left enabled:hover:bg-foreground/5 disabled:text-muted-foreground">
              {application?.icon ? <ApplicationIcon pixels={application.icon} /> : <Icon size={15} className="shrink-0" />}
              <span className="min-w-0 flex-1">
                <bdi className="block truncate text-sm">{s.title}</bdi>
                {parent && <bdi className="block truncate text-muted-foreground">{parent}</bdi>}
              </span>
              {application && favorites.recent.includes(application.id) && <span className="text-muted-foreground">{text('最近', 'Recent')}</span>}
              {!!s.width && !!s.height && (s.kind !== 'window' || Math.max(s.width, s.height) >= 64) && <span className="text-muted-foreground">{s.width}×{s.height}</span>}
              {selected ? <span className="shrink-0 rounded bg-primary/10 px-1.5 py-0.5 text-primary">{text('当前', 'Current')}</span> : working === 'open'
                ? <LoaderCircle size={14} className="animate-spin" /> : <ArrowUpRight size={14} />}
              </button>
              {application && canCreateInstance && canLaunch && s.kind === 'window' &&
                <Button type="button" size="sm" variant="ghost" className="h-8 shrink-0 px-2 text-xs"
                  disabled={!!pending} aria-label={text('新开窗口', 'New window') + ' · ' + application.title}
                  onClick={() => void request(application.id, s.id)}>
                  {working === 'new' && <LoaderCircle size={14} className="animate-spin" />}
                  {working === 'new' ? text('正在打开', 'Opening') : text('新窗口', 'New')}
                </Button>}
              {canLink && link && application && scope && peerId && <Button type="button" size="icon"
                className="size-8 shrink-0" variant="ghost" disabled={!!pending}
                aria-label={text('创建桌面快捷方式', 'Create desktop shortcut') + ' · ' + application.title}
                title={text('创建桌面快捷方式', 'Create desktop shortcut')}
                onClick={async () => {
                  setError(''); setNotice(''); setPending({ action: 'link', id: s.id });
                  try {
                    const { created } = await createApplicationLink(link.sessionId, scope, link.address, peerId, application);
                    setNotice(created
                      ? text('快捷方式已添加到本机桌面。', 'Shortcut added to your desktop.')
                      : text('本机桌面已有这个快捷方式。', 'This shortcut is already on your desktop.'));
                  } catch { setError(text('没有创建快捷方式，请刷新列表后重试。', 'Shortcut not created. Refresh and try again.')); }
                  finally { setPending(undefined); }
                }}>{working === 'link' ? <LoaderCircle size={15} className="animate-spin" /> : <FileSymlink size={15} />}</Button>}
              {application && <Button type="button" size="icon" variant="ghost" className="size-8 shrink-0"
                aria-pressed={starred} aria-label={text('星标应用', 'Favorite app') + ' · ' + application.title}
                onClick={() => {
                  setError(favorites.toggle(application) ? '' : text('未能保存星标，请检查本机存储空间。',
                    'Could not save favorites. Check local storage.'));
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
