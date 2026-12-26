import { useEffect, useState } from 'react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import type { HostApplications, HostApplicationsRequest } from '../../../domain/nativeWorkspace';
import { Input } from '../../ui/input';
import { Button } from '../../ui/button';
import { ConfirmDialog } from '../../ui/confirm-dialog';
import { SettingCard, SettingHint, SettingsSection } from '../settings-ui';

// Keep the executable name and full path visible alongside familiar search terms.
function searchTerms(title: string) {
  switch (title.toLowerCase()) {
    case 'code': return 'visual studio code vscode vs code';
    case 'notepad': return '记事本';
    default: return '';
  }
}

export function HostAllowedApplications({ anchorId, applications, savingSteamGames, send, busy, connected }: {
  anchorId: string;
  applications?: HostApplications;
  savingSteamGames?: string;
  send: (request: HostApplicationsRequest) => void;
  busy: boolean;
  connected?: boolean;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const steamLabel = t('允许通过 Steam 启动的游戏', 'Allow games launched through Steam');
  const steamEnabled = applications?.items.some(app => app.steamGames === true);
  const steamGuide = !applications?.supportsSteamGames && !applications?.items.some(app => app.steamGames !== undefined)
    ? null : steamEnabled
    ? t('更新 Steam 时请保留原条目，从「添加应用」重新选择「Steam（游戏库）」。手动选择 Steam.exe 只会添加客户端。',
      'When updating Steam, keep the existing entry and choose Add applications → Steam (game library) again. Selecting Steam.exe adds only the Steam client.')
    : t('要共享游戏，请在「添加应用」中选择「Steam（游戏库）」，再开启游戏共享。选择 Steam.exe 只共享客户端。',
      'Choose Add applications → Steam (game library), then enable game sharing. Selecting Steam.exe adds only the Steam client.');
  const [remove, setRemove] = useState<string[]>([]);
  const [review, setReview] = useState(false);
  const [selection, select] = useState<string[]>([]);
  const [query, search] = useState('');
  const [running, filterRunning] = useState(false);
  const candidates = !connected && applications?.candidates;
  const deadline = candidates ? applications?.candidatesExpireAt : undefined;
  const [expiredAt, markExpired] = useState<number>();
  const expired = deadline !== undefined && (deadline === expiredAt || Date.now() >= deadline);
  useEffect(() => {
    if (deadline === undefined) return;
    const timer = setTimeout(() => markExpired(deadline), Math.min(600_000, Math.max(0, deadline - Date.now())));
    return () => clearTimeout(timer);
  }, [deadline]);
  useEffect(() => {
    setReview(false);
    setRemove([]);
    search('');
    select([]);
  }, [candidates, connected]);
  const rows = candidates || applications?.items || [];
  const term = query.trim().toLocaleLowerCase();
  const visible = candidates ? candidates.filter(row => (!running || row.running) &&
    ([row.title, row.path, searchTerms(row.title)].join(' ')).toLocaleLowerCase().includes(term))
    .sort((a, b) => Number(b.running) - Number(a.running) || a.title.localeCompare(b.title)) : rows.filter(row => [row.title, searchTerms(row.title)].join(' ').toLocaleLowerCase().includes(term));
  const selectedIds = new Set(selection);
  const selectedRows = rows.filter(item => selectedIds.has(item.id));
  const selected = selectedRows.map(item => item.id);
  const visibleIds = new Set(visible.map(row => row.id));
  const hiddenSelection = selected.filter(id => !visibleIds.has(id));
  const all = visible.length > 0 && visible.every(item => selectedIds.has(item.id));
  const picked = candidates ? candidates.filter(row => selectedIds.has(row.id)) : [];
  const reviewRequired = picked.length > 2 || new Set(picked.map(row => row.title.toLowerCase())).size < picked.length;
  const removing = applications?.items.filter(a => remove.includes(a.id)) ?? [];
  const change = (request: HostApplicationsRequest) => {
    setReview(false); select([]); search(''); filterRunning(false); send(request);
  };
  const rescan = () => {
    select([]);
    send({ type: 'applications', action: 'browse' });
  };
  const confirmSelection = () => {
    // A suspended WebView can dispatch a click before the expiry timer runs.
    if (!candidates || busy || !picked.length || expired) return;
    if (deadline !== undefined && Date.now() >= deadline) {
      markExpired(deadline);
      return;
    }
    change({ type: 'applications', action: 'allow', ids: selected });
  };
  return <SettingsSection anchorId={anchorId} title={t('允许启动的应用', 'Allowed applications')}
    actions={<Button size="sm" variant="outline" disabled={busy}
      onClick={() => {
        if (candidates) rescan();
        else change({ type: 'applications', action: 'read' });
      }}>
      {candidates ? t('重新扫描', 'Rescan') : applications ? t('刷新', 'Refresh') : t('查看列表', 'Show list')}
    </Button>}>
    <SettingHint>{connected
      ? steamEnabled
        ? t('连接期间可以关闭 Steam 游戏共享，其他更改请先断开连接。', 'You can turn off Steam game sharing now. Disconnect to make other changes.')
        : t('连接期间只能查看列表，断开后可修改。', 'The list is read-only while connected. Disconnect to make changes.')
      : t('获得应用权限的设备可以查看这些窗口和标题。有键鼠权限时也能启动应用。更新应用后需重新确认。',
        'Devices with app access can see the selected apps’ windows and titles. Input access also allows launching them. Confirm the app again after an update.')}</SettingHint>
    <SettingCard divided>
      {!candidates && (rows.length > 8 || !!query) && <Input type="search" className="my-2"
        aria-label={t('搜索已允许的应用', 'Search allowed apps')}
        placeholder={t('搜索已允许的应用', 'Search allowed apps')} value={query} onChange={e => search(e.target.value)} />}
      {!candidates && !!rows.length && !visible.length && <p className="py-2 text-sm">{t('没有匹配的应用。', 'No matching apps.')}</p>}
      {candidates && <div className="space-y-2 py-2">
        <Input type="search" autoFocus aria-label={t('搜索应用或路径', 'Search apps or paths')}
          placeholder={t('搜索应用名称或程序路径', 'Search by app name or executable path')}
          value={query} onChange={e => search(e.target.value)} />
        <label className="flex items-center gap-2 text-xs"><input type="checkbox" checked={running}
          onChange={e => filterRunning(e.target.checked)} />{t('只看正在运行', 'Running only')}</label>
        <p className="text-xs text-muted-foreground">{t('同名应用请核对路径。通过快捷方式添加时，不会带上启动参数。', 'Check the path for apps with the same name. Shortcut arguments are ignored.')}</p>
        {steamGuide && <p className="text-xs text-muted-foreground">{steamGuide}</p>}
      </div>}
      {expired && <div role="alert" className="flex items-center gap-2 py-2 text-sm">
        {t('列表已过期，请重新扫描并选择应用。', 'This list expired. Rescan and select the apps again.')}
        <Button size="sm" disabled={busy} onClick={rescan}>{t('重新扫描', 'Rescan')}</Button>
      </div>}
      {!expired && !connected && selected.length > 0 && (candidates || !!hiddenSelection.length) && <p role="status" className="max-h-24 overflow-auto break-words py-2 text-xs">
        {candidates ? t('待确认', 'Pending approval') : t('已选择', 'Selected')} · {selectedRows.map(row => row.title).join(zh ? '、' : ', ')}
      </p>}
      {(!visible.length || !!hiddenSelection.length) && (term || (candidates && running)) && !expired &&
        <div className="flex flex-wrap items-center gap-2 py-1 text-xs text-muted-foreground">
          {!!hiddenSelection.length && !connected && <span>{t(`有 ${hiddenSelection.length} 项已选应用不在当前结果中`, `${hiddenSelection.length} selected outside these results`)}</span>}
          <Button size="sm" variant="ghost" onClick={() => { search(''); filterRunning(false); }}>
            {t('显示全部', 'Show all')}
          </Button>
          {!!hiddenSelection.length && !connected && <Button size="sm" variant="ghost" disabled={busy} onClick={() => select([])}>
            {t('清空选择', 'Clear selection')}
          </Button>}
        </div>}
      {(visible.length > 0 || selected.length > 0) && !connected && <div className="flex flex-wrap items-center gap-2 py-2">
        <Button variant="ghost" size="sm" disabled={busy || expired || !visible.length} onClick={() =>
          select(all ? hiddenSelection : [...new Set([...selected, ...visibleIds])])}>
          {all ? t('取消全选', 'Deselect all') : t('全选', 'Select all')}{visible.length > 1 && t(` ${visible.length} 项`, ` (${visible.length})`)}</Button>
        {selected.length > 0 && <span className="text-xs text-muted-foreground" role="status">{t(`已选 ${selected.length} 项`, `${selected.length} selected`)}</span>}
        {candidates ? <Button size="sm" disabled={busy || expired || !selected.length}
          onClick={() => reviewRequired ? setReview(true) : confirmSelection()}>
          {reviewRequired ? t(`核对 ${picked.length} 个应用…`, `Review ${picked.length} apps…`) : t('允许所选应用', 'Allow selected')}</Button>
          : !!selected.length && <Button variant="outline" size="sm" disabled={busy} onClick={() => setRemove(selected)}>{t('移除所选', 'Remove selected')}</Button>}
      </div>}
      <div className="max-h-80 overflow-auto">
        {visible.map(app => <div key={app.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
          <label className="flex min-w-0 flex-1 items-center gap-2">
            {!connected && <input type="checkbox" disabled={busy || expired} checked={selectedIds.has(app.id)}
              onChange={e => select(e.target.checked ? [...selected, app.id] : selected.filter(id => id !== app.id))} />}
            <span className="min-w-0 text-sm"><bdi className="block truncate" title={app.title}>{app.title}
              {app.title.toLowerCase() === 'code' && ' · VS Code'}
              {zh && app.title.toLowerCase() === 'notepad' && ' · 记事本'}
            </bdi>
              {'path' in app && <bdi className="block break-all text-xs text-muted-foreground">{String(app.path)}</bdi>}</span>
          </label>
          {!candidates && <Button size="sm" variant="outline" disabled={busy || connected}
            aria-label={t('移除 ', 'Remove ') + app.title} onClick={() => setRemove([app.id])}>{t('移除', 'Remove')}</Button>}
          {!candidates && 'steamGames' in app && typeof app.steamGames === 'boolean' &&
            <label className="flex basis-full items-start gap-2 pl-6 text-sm">
              <input type="checkbox" className="mt-1" aria-label={steamLabel} checked={app.steamGames}
                disabled={busy || (connected && !app.steamGames)}
                onChange={e => {
                  const enabled = e.currentTarget.checked;
                  if (busy || (connected && (enabled || app.steamGames !== true))) return;
                  send({ type: 'applications', action: 'steamGames', id: app.id, enabled });
                }} />
              <span>{steamLabel}
                {savingSteamGames === app.id && <span role="status" className="ml-2 text-xs">{t('保存中…', 'Saving…')}</span>}
                <span className="block text-xs text-muted-foreground">
                  {t('仅限远程连接时从 Steam 库启动的游戏，无需逐个授权。',
                    'Only games launched remotely from the Steam library are included. No need to approve each game.')}
                </span>
              </span>
            </label>}
        </div>)}
        {candidates && !visible.length && <p className="py-2 text-sm">{t('没找到？请在这台电脑上打开应用，再点「重新扫描」，或直接选择 .exe 文件。', 'Open the app on this PC and select Rescan, or choose its .exe file.')}</p>}
      </div>
      {!candidates && applications && !applications.items.length && <p className="py-2 text-sm text-muted-foreground">
        {t('尚未添加应用。点击「添加应用」从运行中的窗口和快捷方式中选择。', 'No apps added. Select Add applications to browse running windows and shortcuts.')}
      </p>}
      {applications?.error && <p role="alert" className="break-words py-2 text-destructive">{applications.error}</p>}
      <div className="flex flex-wrap gap-2 py-2"><Button data-add-app="" size="sm" disabled={busy || connected}
        onClick={() => change({ type: 'applications', action: candidates ? 'read' : 'browse' })}>
        {candidates ? t('返回允许列表', 'Back to allowed apps') : t('添加应用…', 'Add applications…')}</Button>
        <Button variant="outline" size="sm" disabled={busy || connected}
        onClick={() => send({ type: 'applications', action: 'add' })}>{t('选择 .exe 文件…', 'Choose .exe file…')}</Button>
        {!connected && !candidates && steamGuide && <p className="basis-full text-xs text-muted-foreground">{steamGuide}</p>}
      </div>
    </SettingCard>
    {review && reviewRequired && !busy && !expired && !connected && <ConfirmDialog open hostSecuritySurface
      title={t('允许远程访问这些应用？', 'Allow remote access to these apps?')}
      message={picked.map(row => `${row.title}\n${row.path}`).join('\n\n')}
      confirmLabel={t(`允许 ${picked.length} 个应用`, `Allow ${picked.length} apps`)}
      onOpenChange={setReview} onConfirm={confirmSelection} />}
    {!!removing.length && !busy && !connected && <ConfirmDialog open hostSecuritySurface title={t('从允许列表中移除？', 'Remove from allowed apps?')}
      message={removing.map(item => item.title).join(zh ? '、' : ', ') + (removing.some(item => item.steamGames)
        ? t('\n移除 Steam 也会关闭游戏共享。', '\nRemoving Steam will also turn off game sharing.') : '')}
      destructive confirmLabel={t('移除', 'Remove')}
      onOpenChange={open => { if (!open) setRemove([]); }} onConfirm={() => {
        change({ type: 'applications', action: 'removeMany', ids: removing.map(a => a.id) });
        setRemove([]);
      }} />}
  </SettingsSection>;
}
