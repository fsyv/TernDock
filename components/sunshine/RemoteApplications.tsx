import React, { useEffect, useRef, useState } from 'react';
import { AppWindow, ArrowRight, Loader2, Monitor, RefreshCw, Search, Star, X } from 'lucide-react';
import type { Host } from '../../domain/models';
import { browseApplications, useQuickLaunch } from '../../application/state/nativeQuickLaunch';
import { useNativeDesktopCapabilities } from '../../application/state/nativeDesktops';
import { desktopDisplayName, desktopPluginId, desktopPort } from '../../domain/nativeDesktop';
import { toast } from '../ui/toast';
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
import { ConfirmDialog } from '../ui/confirm-dialog';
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
      if (abort.signal.aborted || !entry.isIntersecting) return;
      observer.disconnect();
      void poster(host, app, abort.signal).then((value) => {
        if (!abort.signal.aborted) setSrc(value);
      }).catch(() => { /* Keep the placeholder if the local cover cache is unreadable. */ });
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

function NativeLibraryRow({host, close, query, filter, disabled}: {host: Host; close: () => void; query: string; filter: string; disabled: boolean}) {
  const plugin = 'terndock.remote';
  const t = useSunshineText();
  const quick = useQuickLaunch(host, plugin, desktopPort(host));
  const [clearHistory, setClearHistory] = useState(false);
  const matches = (value: string) => value.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase());
  const byHost = matches(desktopDisplayName(host)) || matches(host.hostname);
  const ids = filter === 'recent' ? quick?.recent : filter === 'star' ? quick?.favorites : undefined;
  const apps = quick?.apps.filter(a => (!ids || ids.includes(a.id)) && (byHost || matches(a.title))) ?? [];
  if (ids) apps.sort((a, b) => ids.indexOf(a.id) - ids.indexOf(b.id));
  const recent = filter === 'recent';
  const canClear = recent && !!quick?.recent.length && !query.trim();
  if (!apps.length && !canClear && (!byHost || filter !== 'all')) return null;
  function forget(id?: string) {
    if (!quick?.forgetRecent(id)) toast.error(t('未能更新最近记录，请重试。', 'Could not update recent apps. Try again.'));
  }
  function open(task: Promise<void>) {
    close();
    void task.catch(() => toast.error(t('应用或授权已变化，请重新选择。','App or access changed. Choose the app again.')));
  }
  return <section data-native-apps="" className="peer mb-3 flex flex-wrap items-center gap-2 rounded-lg bg-muted/50 p-2">
    <Button variant="ghost" disabled={disabled} className="min-w-0 max-w-full gap-2"
      onClick={() => open(browseApplications(host, plugin, desktopPort(host)))}>
      <AppWindow size={16} /><bdi className="truncate">{desktopDisplayName(host)}</bdi>
      <span className="text-xs text-muted-foreground">{t('浏览应用和窗口','Browse apps and windows')}</span>
      <ArrowRight size={14} />
    </Button>
    {quick && apps.map(a => <div key={a.id} className="flex min-w-0 max-w-full items-center">
      <Button variant="outline" disabled={disabled} title={a.title} className={`min-w-0 max-w-52 gap-1 ${recent ? 'rounded-r-none' : ''}`} onClick={() => open(quick.launch(a))}>
        {quick.favorites.includes(a.id) ? <Star size={14} className="fill-amber-500 text-amber-500"/> : <AppWindow size={14}/>}<bdi className="truncate">{a.title}</bdi>
      </Button>
      {recent && <Button variant="outline" disabled={disabled} className="-ml-px shrink-0 rounded-l-none px-2"
        title={t('从最近使用中移除', 'Remove from recent apps')}
        aria-label={t('从最近使用中移除', 'Remove from recent apps') + ' · ' + a.title}
        onClick={() => forget(a.id)}><X size={14} /></Button>}
    </div>)}
    {canClear && <Button variant="ghost" disabled={disabled} className="ml-auto text-xs text-muted-foreground" onClick={() => setClearHistory(true)}>
      {t('清空最近记录', 'Clear recent apps')}
    </Button>}
    {canClear && <ConfirmDialog open={clearHistory} onOpenChange={setClearHistory}
      title={t('清空最近记录？', 'Clear recent apps?')}
      message={t('仅清空这台主机的最近记录，保留收藏和快捷方式。', 'Only recent apps for this host will be cleared. Favorites and shortcuts will stay.')}
      confirmLabel={t('清空', 'Clear')} onConfirm={() => { setClearHistory(false); forget(); }} />}
  </section>;
}

export function RemoteApplications({ hosts, runtime }: { hosts: Host[]; runtime: AppSessionRuntime }) {
  const [scope, setScope] = useState<string>();
  const remote = useNativeDesktopCapabilities('terndock.remote')?.includes('applications');
  useEffect(() => {
    const show = (event: Event) => setScope((event as CustomEvent<string>).detail || '');
    window.addEventListener(SHOW_APPS, show);
    return () => window.removeEventListener(SHOW_APPS, show);
  }, []);
  if (scope === undefined) return null;
  return (
    <Library
      hosts={hosts.filter(hasSunshine)}
      remoteHosts={remote && !scope ? hosts.filter(h => desktopPluginId(h) === 'terndock.remote') : []}
      runtime={runtime}
      initial={scope}
      close={() => setScope(undefined)}
    />
  );
}

function Library({
  hosts, remoteHosts,
  runtime,
  initial,
  close,
}: {
  hosts: Host[];
  remoteHosts: Host[];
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
  const currentHost = (host: Host) => alive.current
    ? latest.current.hosts.find(h => applicationKey(h) === applicationKey(host)) : undefined;
  function connect({ host, app }: Entry) {
    const target = currentHost(host);
    if (!target) return;
    const desktop = isDesktop(app);
    latest.current.runtime.connectToHost(desktop ? sunshineConnection(target) : selectedHost(target, app));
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
      if (!currentHost(host)) return;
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
        const checkSession = () => {
          const remaining = currentSession(host);
          if (remaining && remaining.id !== session?.id)
            throw Error(t('连接已切换，请重新选择应用。', 'The connection changed. Select the app again.'));
        };
        if (session) await sunshine.command(session.id, 'stop');
        if (!currentHost(host)) return;
        checkSession();
        await quitApp(host, running);
        if (!currentHost(host)) return;
        refresh((x) => x + 1);
        if (quitOnly) return;
        checkSession();
      } else if (approved) throw Error(t('会话已变化，请重新选择。', 'Session changed. Select again.'));
      const session = currentSession(host);
      if (
        session &&
        (approved || (session.sunshineApp?.id !== app.id && (session.sunshineApp || !isDesktop(app))))
      ) {
        if (session.status !== 'disconnected' && !approved)
          throw Error(t('已有连接正在切换，请稍后重试。', 'A connection is changing. Try again shortly.'));
        latest.current.runtime.closeSession(session.id);
        for (let i = 0; i < 25 && currentHost(host) && currentSession(host)?.id === session.id; i++)
          await new Promise((resolve) => setTimeout(resolve, 80));
        if (!currentHost(host)) return;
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
  const nativeList = remoteHosts.filter(h => !scope || h.id === scope);
  const choices = [...new Map([...hosts, ...remoteHosts].map(h => [h.id, h])).values()];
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
          {!confirm && !nativeList.length && list.length === 1 && (
            <span className="mr-7 min-w-0 truncate text-sm font-normal text-muted-foreground">
              {desktopDisplayName(list[0])}
            </span>
          )}
        </DialogTitle>
        {confirm ? (
          <div className="space-y-4 break-words">
            <h3 className="text-lg font-semibold">
              {desktopDisplayName(confirm.host)} · {confirm.running.name}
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
              {choices.length > 1 && (
                <SunshineSelect
                  disabled={!!busy}
                  value={scope}
                  label={t('主机', 'Host')}
                  className="h-9 max-w-40"
                  options={[
                    ['', t('所有主机', 'All hosts')],
                    ...choices.map((h) => [h.id, desktopDisplayName(h)] as const),
                  ]}
                  onChange={setScope}
                />
              )}
              {list.length > 0 && <Button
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
              </Button>}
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
              {nativeList.map(host => <NativeLibraryRow key={host.id} host={host}
                query={query} filter={filter} close={close} disabled={!!busy} />)}
              {list.map((host) => {
                const status = groups[host.id]?.status ?? 'loading';
                if (status === 'ready' && groups[host.id].data.apps.length) return null;
                return (
                  <div key={host.id} className="mb-3 flex items-center gap-2 text-sm text-muted-foreground">
                    {desktopDisplayName(host)} ·{' '}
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
                                title={desktopDisplayName(host)}
                                className="truncate text-xs text-muted-foreground"
                              >
                                {desktopDisplayName(host)}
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
                <p className="my-16 text-center text-muted-foreground peer-data-[native-apps]:hidden">
                  {query.trim()
                    ? t('没有匹配的应用', 'No matching apps')
                    : filter === 'star'
                      ? t('点击应用上的星标即可收藏', 'Select a star to add favorites')
                      : filter === 'recent'
                        ? t('暂无使用记录', 'No recent apps')
                        : t('暂无可用的远程应用', 'No remote apps available')}
                </p>
              )}
            </div>
            <p className="text-xs text-muted-foreground">
              {nativeList.length > 0 && t(
                'TD Remote 仅显示已授权的应用。关闭本地窗口后，应用仍在远端运行。',
                'TD Remote shows authorized apps. Closing a local window leaves the app running remotely.',
              )}
              {list.length > 0 && t(
                'Sunshine 串流可能显示整个远端桌面，关闭窗口会保留会话。',
                'Sunshine may show the full desktop. Closing the window keeps the session.',
              )}
            </p>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
