import React, { useEffect, useRef, useState } from 'react';
import { AppWindow, ArrowRight, Loader2, Monitor, RefreshCw, Search, Star } from 'lucide-react';
import type { Host } from '../../domain/models';
import { hasSunshine, sunshineConnection } from '../../domain/sunshine';
import {
  applicationAction,
  applicationKey,
  type ApplicationInventory,
  type RemoteApplication,
} from '../../domain/remoteApplications';
import {
  appPrefs,
  cachedApps,
  inventory,
  patchPrefs,
  poster,
  quitApp,
  selectedHost,
  SHOW_APPS,
} from '../../infrastructure/sunshine/applications';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import type { AppSessionRuntime } from '../../application/state/appRuntimeBridge';
import { Dialog, DialogContent, DialogTitle } from '../ui/dialog';
import { SunshineSelect } from './SunshineSelect';
import { ContextMenu, ContextMenuTrigger, ContextMenuContent, ContextMenuItem } from '../ui/context-menu';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

const isDesktop = (app: RemoteApplication) =>
  app.kind === 'desktop' || /^(desktop|桌面)$/i.test(app.name.trim());
type Entry = { host: Host; app: RemoteApplication };
type Group = { data: ApplicationInventory; status: 'loading' | 'unpaired' | 'offline' | 'ready' };
type Confirm = Entry & { running: RemoteApplication; quitOnly: boolean };
function Cover({ host, app }: Entry) {
  const ref = useRef<HTMLDivElement>(null);
  const [src, setSrc] = useState<string>();
  useEffect(() => {
    const abort = new AbortController();
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      void poster(host, app, abort.signal).then((value) => {
        if (!abort.signal.aborted) setSrc(value);
      });
    });
    observer.observe(ref.current!);
    return () => {
      observer.disconnect();
      abort.abort();
    };
  }, [host, app]);
  return (
    <div
      ref={ref}
      className="relative grid aspect-[4/5] place-items-center overflow-hidden rounded-lg bg-muted text-muted-foreground"
    >
      {src ? (
        <img
          loading="lazy"
          alt=""
          src={src}
          onError={() => setSrc(undefined)}
          className="absolute inset-0 size-full object-cover"
        />
      ) : app.kind === 'desktop' ? (
        <Monitor size={34} />
      ) : (
        <AppWindow size={34} />
      )}
    </div>
  );
}

export function RemoteApplications({ hosts, runtime }: { hosts: Host[]; runtime: AppSessionRuntime }) {
  const [scope, setScope] = useState<string>();
  useEffect(() => {
    const show = (event: Event) => setScope((event as CustomEvent<string>).detail || '');
    window.addEventListener(SHOW_APPS, show);
    return () => window.removeEventListener(SHOW_APPS, show);
  }, []);
  if (scope === undefined) return null;
  return (
    <Library
      hosts={hosts.filter(hasSunshine)}
      runtime={runtime}
      initial={scope}
      close={() => setScope(undefined)}
    />
  );
}

function Library({
  hosts,
  runtime,
  initial,
  close,
}: {
  hosts: Host[];
  runtime: AppSessionRuntime;
  initial: string;
  close: () => void;
}) {
  const t = useSunshineText();
  const [scope, setScope] = useState(initial);
  const [filter, setFilter] = useState('all');
  const [query, setQuery] = useState('');
  const [groups, setGroups] = useState<Record<string, Group>>({});
  const [revision, refresh] = useState(0);
  const [, redraw] = useState(0);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [confirm, setConfirm] = useState<Confirm>();
  const pending = useRef(false);
  const alive = useRef(true);
  const latest = useRef({ hosts, runtime });
  latest.current = { hosts, runtime };
  const endpoints = JSON.stringify(hosts.map((h) => applicationKey(h)));
  useEffect(() => {
    alive.current = true;
    let active = true;
    const queue = latest.current.hosts.filter((host) => !scope || scope === host.id);
    const update = (host: Host, group: Group) => {
      if (active) setGroups((prev) => ({ ...prev, [host.id]: group }));
    };
    async function worker() {
      while (active && queue.length) {
        const host = queue.shift()!;
        let data: ApplicationInventory = { apps: [], current: null };
        update(host, { data: { apps: [], current: null }, status: 'loading' });
        try {
          if (!(await sunshine.hasPairing(host.id))) {
            update(host, { data: { apps: [], current: null }, status: 'unpaired' });
          } else if (active) {
            data = { apps: cachedApps(host), current: null };
            update(host, { data, status: 'loading' });
            update(host, { data: await inventory(host), status: 'ready' });
          }
        } catch {
          update(host, { data, status: 'offline' });
        }
      }
    }
    for (let i = 0; i < 3; i++) void worker();
    return () => {
      active = false;
      alive.current = false;
    };
  }, [endpoints, revision, scope]);
  const currentSession = (host: Host) =>
    latest.current.runtime.sessions.find((s) => s.protocol === 'sunshine' && s.hostId === host.id);
  function connect({ host, app }: Entry) {
    if (!alive.current) return;
    const desktop = isDesktop(app);
    latest.current.runtime.connectToHost(desktop ? sunshineConnection(host) : selectedHost(host, app));
    close();
  }
  async function launch(entry: Entry, quitOnly = false, approved?: RemoteApplication) {
    if (pending.current) return;
    pending.current = true;
    const { host, app } = entry;
    setBusy(app.name);
    setError('');
    try {
      const data = await inventory(host);
      if (!alive.current || !latest.current.hosts.some((h) => applicationKey(h) === applicationKey(host)))
        return;
      setGroups((prev) => ({ ...prev, [host.id]: { data, status: 'ready' } }));
      const action = applicationAction(data, app);
      if (action === 'stale') throw Error(t('应用已变化，请重新选择。', 'App changed. Select it again.'));
      const running = data.apps.find((a) => a.id === data.current);
      if (quitOnly || action === 'conflict') {
        if (!running || (quitOnly && running.id !== app.id))
          throw Error(t('会话已变化，请刷新。', 'Session changed. Refresh the list.'));
        if (!approved) {
          setConfirm({ ...entry, running, quitOnly });
          return;
        }
        if (approved.id !== running.id || approved.name !== running.name)
          throw Error(t('主机上的应用已变化，已取消操作。', 'Active app changed. Action cancelled.'));
        const session = currentSession(host);
        if (
          session &&
          (session.sunshineApp ? session.sunshineApp.id !== running.id : !isDesktop(running)) &&
          session.status !== 'disconnected'
        ) {
          throw Error(t('当前连接已变化，请刷新后重试。', 'Connection changed. Refresh and try again.'));
        }
        if (session) await sunshine.command(session.id, 'stop');
        if (!alive.current || !latest.current.hosts.some((h) => applicationKey(h) === applicationKey(host)))
          return;
        await quitApp(host, running);
        refresh((x) => x + 1);
        if (quitOnly) return;
      } else if (approved) throw Error(t('会话已变化，请重新选择。', 'Session changed. Select again.'));
      const session = currentSession(host);
      if (
        session &&
        (approved || (session.sunshineApp?.id !== app.id && (session.sunshineApp || !isDesktop(app))))
      ) {
        if (session.status !== 'disconnected' && !approved)
          throw Error(t('已有连接正在切换，请稍后重试。', 'A connection is changing. Try again shortly.'));
        latest.current.runtime.closeSession(session.id);
        for (let i = 0; i < 25 && currentSession(host); i++)
          await new Promise((resolve) => setTimeout(resolve, 80));
        if (currentSession(host)) throw Error(t('请先关闭原会话。', 'Close the previous session first.'));
      }
      connect(entry);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      pending.current = false;
      setBusy('');
    }
  }
  const list = hosts.filter((h) => !scope || h.id === scope);
  const items = list
    .flatMap((host) =>
      (groups[host.id]?.data.apps ?? []).map((app) => ({
        host,
        app,
        prefs: appPrefs(applicationKey(host, app)),
      })),
    )
    .filter(
      ({ host, app, prefs }) =>
        (filter === 'all' || (filter === 'star' ? prefs.favorite : prefs.recent)) &&
        (app.name + ' ' + host.label + ' ' + host.hostname)
          .toLowerCase()
          .includes(query.trim().toLowerCase()),
    );
  if (filter === 'recent') items.sort((a, b) => (b.prefs.recent ?? 0) - (a.prefs.recent ?? 0));
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) {
          if (confirm) setConfirm(undefined);
          else close();
        }
      }}
    >
      <DialogContent
        className={
          confirm
            ? 'flex max-h-[90vh] w-[94vw] max-w-lg flex-col gap-5 overflow-auto p-6'
            : 'flex max-h-[90vh] min-h-[min(460px,90vh)] w-[94vw] max-w-3xl flex-col gap-4 overflow-hidden p-5'
        }
      >
        <DialogTitle className="flex items-center gap-2">
          <AppWindow size={20} />
          {t('远程应用', 'Remote apps')}
          {!confirm && list.length === 1 && (
            <span className="mr-7 min-w-0 truncate text-sm font-normal text-muted-foreground">
              {list[0].label || list[0].hostname}
            </span>
          )}
        </DialogTitle>
        {confirm ? (
          <div className="space-y-4 break-words">
            <h3 className="text-lg font-semibold">
              {confirm.host.label || confirm.host.hostname} · {confirm.running.name}
            </h3>
            <p>
              {t(
                '结束此应用会断开这台主机上的所有 Sunshine 串流，未保存的内容可能丢失。请先保存工作。',
                'Ending this app disconnects all Sunshine streams on this host. Save any unsaved work first.',
              )}
            </p>
            <div className="flex flex-wrap justify-end gap-2">
              <Button variant="outline" autoFocus onClick={() => setConfirm(undefined)}>
                {t('取消', 'Cancel')}
              </Button>
              {!confirm.quitOnly && (
                <Button
                  variant="secondary"
                  onClick={() => {
                    setConfirm(undefined);
                    void launch({ host: confirm.host, app: confirm.running });
                  }}
                >
                  {t('继续使用', 'Resume')} {confirm.running.name}
                </Button>
              )}
              <Button
                variant="destructive"
                onClick={() => {
                  setConfirm(undefined);
                  void launch(confirm, confirm.quitOnly, confirm.running);
                }}
              >
                {confirm.quitOnly
                  ? t('结束应用', 'End app')
                  : t('结束并切换到 ', 'End and switch to ') + confirm.app.name}
              </Button>
            </div>
          </div>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <div className="flex rounded-lg bg-muted p-1">
                {[
                  ['all', t('全部', 'All')],
                  ['star', t('收藏', 'Favorites')],
                  ['recent', t('最近使用', 'Recent')],
                ].map(([key, label]) => (
                  <button
                    key={key}
                    aria-pressed={filter === key}
                    className="rounded-md px-3 py-1 text-sm aria-pressed:bg-background aria-pressed:shadow-sm"
                    onClick={() => setFilter(key)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <label className="flex min-w-32 flex-1 items-center gap-2 rounded-lg border px-2 focus-within:border-primary">
                <Search size={15} />
                <input
                  type="search"
                  placeholder={t('搜索应用或主机', 'Search apps or hosts')}
                  className="h-9 w-full bg-transparent text-sm outline-none"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
              </label>
              {hosts.length > 1 && (
                <SunshineSelect
                  disabled={!!busy}
                  value={scope}
                  label={t('主机', 'Host')}
                  className="h-9 max-w-40"
                  options={[
                    ['', t('所有主机', 'All hosts')],
                    ...hosts.map((h) => [h.id, h.label || h.hostname] as const),
                  ]}
                  onChange={setScope}
                />
              )}
              <Button
                variant="ghost"
                size="icon"
                disabled={!!busy}
                aria-label={t('刷新应用', 'Refresh apps')}
                onClick={() => {
                  refresh((x) => x + 1);
                  setError('');
                }}
              >
                <RefreshCw size={16} />
              </Button>
            </div>
            {busy && (
              <div role="status" className="flex gap-2 text-sm">
                <Loader2 className="animate-spin" size={17} />
                {busy}…
              </div>
            )}
            {error && (
              <div role="alert" className="text-sm text-destructive">
                {error}
              </div>
            )}
            <div className="min-h-0 flex-auto overflow-y-auto p-1">
              {list.map((host) => {
                const status = groups[host.id]?.status ?? 'loading';
                if (status === 'ready' && groups[host.id].data.apps.length) return null;
                return (
                  <div key={host.id} className="mb-3 flex items-center gap-2 text-sm text-muted-foreground">
                    {host.label || host.hostname} ·{' '}
                    {status === 'offline'
                      ? t(
                          '暂时无法连接，请检查主机后刷新',
                          'Host unavailable. Check the connection and refresh.',
                        )
                      : status === 'unpaired'
                        ? t('尚未配对', 'Not paired')
                        : status === 'loading'
                          ? t('正在读取应用…', 'Loading apps…')
                          : t('请先在 Sunshine 中添加应用', 'Add apps in Sunshine first')}
                    {status === 'unpaired' && (
                      <Button
                        disabled={!!busy}
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          runtime.connectToHost(sunshineConnection(host));
                          close();
                        }}
                      >
                        {t('配对', 'Pair')}
                      </Button>
                    )}
                  </div>
                );
              })}
              <div className="grid grid-cols-[repeat(auto-fill,minmax(140px,1fr))] gap-4">
                {items.map(({ host, app, prefs }) => {
                  const key = applicationKey(host, app);
                  const running = groups[host.id].data.current === app.id;
                  const open = () => void launch({ host, app });
                  const favorite = () => {
                    patchPrefs(key, { favorite: !prefs.favorite });
                    redraw((x) => x + 1);
                  };
                  return (
                    <ContextMenu key={key}>
                      <ContextMenuTrigger asChild>
                        <article className="group relative rounded-xl bg-muted/40 p-2 hover:bg-muted focus-within:ring-1 focus-within:ring-primary">
                          <button
                            className="block w-full text-left"
                            disabled={!!busy}
                            onDoubleClick={open}
                            onClick={(e) => {
                              if (e.detail === 0) open();
                            }}
                            title={t('双击打开', 'Double-click to open') + ' ' + app.name}
                          >
                            <Cover host={host} app={app} />
                            <div className="mt-2 truncate font-medium">{app.name}</div>
                            {list.length > 1 && (
                              <div
                                title={host.label || host.hostname}
                                className="truncate text-xs text-muted-foreground"
                              >
                                {host.label || host.hostname}
                              </div>
                            )}
                            {running && (
                              <span className="absolute left-3 top-3 rounded-md bg-black/75 px-2 py-1 text-xs text-white">
                                {t('运行中', 'Running')}
                              </span>
                            )}
                          </button>
                          <button
                            aria-pressed={!!prefs.favorite}
                            aria-label={t('收藏', 'Favorite') + ' ' + app.name}
                            className="absolute right-3 top-3 rounded-full bg-black/60 p-1.5 text-white hover:text-amber-300"
                            onClick={favorite}
                          >
                            <Star
                              size={15}
                              className={prefs.favorite ? 'fill-amber-300 text-amber-300' : ''}
                            />
                          </button>
                          <div className="mt-2 flex items-center justify-between text-xs">
                            <button
                              disabled={!!busy}
                              onClick={open}
                              className="flex items-center gap-1 py-1 font-medium text-primary"
                            >
                              {running ? t('继续使用', 'Resume') : t('打开', 'Open')}
                              <ArrowRight size={14} />
                            </button>
                            {running && (
                              <button
                                disabled={!!busy}
                                className="py-1 text-muted-foreground hover:text-destructive"
                                onClick={() => void launch({ host, app }, true)}
                              >
                                {t('结束应用', 'End app')}
                              </button>
                            )}
                          </div>
                        </article>
                      </ContextMenuTrigger>
                      <ContextMenuContent>
                        <ContextMenuItem disabled={!!busy} onSelect={open}>
                          {running ? t('继续使用', 'Resume') : t('打开', 'Open')}
                        </ContextMenuItem>
                        <ContextMenuItem onSelect={favorite}>
                          {prefs.favorite ? t('取消收藏', 'Remove from favorites') : t('收藏', 'Favorite')}
                        </ContextMenuItem>
                        {running && (
                          <ContextMenuItem
                            disabled={!!busy}
                            onSelect={() => void launch({ host, app }, true)}
                          >
                            {t('结束应用', 'End app')}
                          </ContextMenuItem>
                        )}
                      </ContextMenuContent>
                    </ContextMenu>
                  );
                })}
              </div>
              {!items.length && list.every((h) => groups[h.id]?.status === 'ready') && (
                <p className="my-16 text-center text-muted-foreground">
                  {query
                    ? t('没有匹配的应用', 'No matching apps')
                    : filter === 'star'
                      ? t('点击应用上的星标即可收藏', 'Select a star to add favorites')
                      : t('暂无使用记录', 'No recent apps')}
                </p>
              )}
            </div>
            <p className="text-xs text-muted-foreground">
              {t(
                '应用由主机的 Sunshine 提供。串流可能显示整个远端桌面，关闭窗口会保留会话。',
                'Apps come from Sunshine. The full desktop may be visible. Closing the window keeps the session.',
              )}
            </p>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
