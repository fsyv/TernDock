import { ArrowUp, ChevronRight, Download, File, Folder, FolderOpen, HardDrive, LoaderCircle, RefreshCw } from 'lucide-react';
import { useEffect, useState, useSyncExternalStore } from 'react';
import { sunshine, sunshineRequest } from '../../infrastructure/sunshine/bridge';
import { formatBytes } from '../sftp/utils';
import { Button } from '../ui/button';
import { toast } from '../ui/toast';
import { useSunshineText } from './useSunshineText';

interface Entry {
  kind: 'mapping' | 'directory' | 'file' | 'other';
  name: string;
  id?: string;
  size?: number;
}

interface Listing {
  entries: Entry[];
  downloadable?: boolean;
  truncated?: boolean;
}

interface Location {
  mapping?: string;
  label?: string;
  path: string;
}

interface DownloadResult {
  files: number;
  bytes: number;
  cancelled?: boolean;
}

// Downloads belong to streams. Closing the panel to return to the desktop
// must not cancel a native save or lose access to its cancel button.
type Transfer = ReturnType<typeof trackDownload>;
const downloads = new Map<string, Transfer>();

function trackDownload(sessionId: string, id: string, name: string, finished: Promise<string>) {
  let progress = { bytes: 0, files: 0, cancelling: false };
  const listeners = new Set<() => void>();
  function update(patch: Partial<typeof progress>) {
    progress = { ...progress, ...patch };
    for (const notify of listeners) notify();
  }
  const unsubscribe = sunshine.subscribe(sessionId, event => {
    if (event.type === 'folderProgress' && event.transferId === id) {
      update({ bytes: event.bytes ?? 0, files: event.files ?? 0 });
    }
  });
  return {
    name,
    subscribe(notify: () => void) {
      listeners.add(notify);
      return () => { listeners.delete(notify); };
    },
    getProgress: () => progress,
    cancel() {
      if (progress.cancelling) return;
      update({ cancelling: true });
      void sunshineRequest('folderCancel', { sessionId, transferId: id }).catch(error => {
        update({ cancelling: false });
        toast.error(String(error));
      });
    },
    finished: finished.finally(() => {
      unsubscribe();
      downloads.delete(sessionId);
    }),
  };
}

function TransferProgress({ transfer }: { transfer: Transfer }) {
  const text = useSunshineText();
  const { bytes, files, cancelling } = useSyncExternalStore(transfer.subscribe, transfer.getProgress);
  return (
    <div className="flex items-center gap-2 rounded-md bg-muted/60 p-2">
      <div className="min-w-0 flex-1">
        <p className="truncate" title={transfer.name}><bdi>{transfer.name}</bdi></p>
        <p className="text-muted-foreground">{files} {text('个文件', 'files')} · {formatBytes(bytes)}</p>
      </div>
      <Button type="button" variant="outline" size="sm" className="h-7 px-2 text-xs" disabled={cancelling} onClick={transfer.cancel}>
        {cancelling ? text('正在取消…', 'Cancelling…') : text('取消下载', 'Cancel download')}
      </Button>
    </div>
  );
}

const order = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
const iconClass = 'h-7 w-7 shrink-0';

function isFolder(item: Entry) {
  return item.kind === 'mapping' || item.kind === 'directory';
}

function Browser({ sessionId }: { sessionId: string }) {
  const text = useSunshineText();
  const [location, setLocation] = useState<Location>({ path: '' });
  const [listing, setListing] = useState<Listing>();
  const [failure, setFailure] = useState('');
  const [notice, setNotice] = useState('');
  const [transfer, setTransfer] = useState(() => downloads.get(sessionId));
  const { mapping, path, label } = location;
  const title = [label, path].filter(Boolean).join(' / ') || text('主机共享', 'Host shares');
  const up = text('上一级', 'Up one level');
  const refresh = text('刷新', 'Refresh');

  useEffect(() => {
    let current = true;
    setListing(undefined);
    setFailure('');
    void sunshineRequest<Listing>('folderList', { sessionId, mapping: location.mapping, path: location.path })
      .then(result => {
        if (!current) return;
        result.entries.sort((a, b) => Number(isFolder(b)) - Number(isFolder(a)) || order.compare(a.name, b.name));
        setListing(result);
      })
      .catch(error => { if (current) setFailure(String(error)); });
    return () => { current = false; };
  }, [location, sessionId]);

  useEffect(() => {
    if (!transfer) return;
    let current = true;
    void transfer.finished.then(message => {
      if (!current) return;
      setTransfer(undefined);
      setNotice(message);
    });
    return () => { current = false; };
  }, [transfer]);

  function download(name: string, relativePath: string) {
    if (!mapping || downloads.has(sessionId)) return;
    const id = crypto.randomUUID();
    setNotice('');
    const finished = sunshineRequest<DownloadResult>('folderDownload', {
      sessionId, mapping, path: relativePath, transferId: id,
    }).then(result => {
      if (result.cancelled) return text('已取消下载', 'Download cancelled');
      const message = text('下载完成', 'Downloaded') + ' · ' + formatBytes(result.bytes);
      toast.success(message, name);
      return message;
    }).catch(error => {
      toast.error(String(error), name);
      return String(error);
    });
    const task = trackDownload(sessionId, id, name, finished);
    downloads.set(sessionId, task);
    setTransfer(task);
  }

  return (
    <div className="space-y-2 p-3 text-xs">
      <div className="flex items-center gap-1">
        <Button type="button" variant="ghost" size="icon" className={iconClass} disabled={!mapping}
          aria-label={up} title={up} onClick={() => setLocation(path
            ? { ...location, path: path.split('/').slice(0, -1).join('/') } : { path: '' })}>
          <ArrowUp size={15} />
        </Button>
        <button type="button" className="min-w-0 flex-1 truncate text-left font-medium hover:text-primary"
          title={title} disabled={!mapping} aria-label={text('返回共享列表', 'Back to shares')}
          onClick={() => setLocation({ path: '' })}>
          <bdi>{title}</bdi>
        </button>
        <Button type="button" variant="ghost" size="icon" className={iconClass} disabled={!listing && !failure}
          aria-label={refresh} title={refresh} onClick={() => setLocation({ ...location })}>
          <RefreshCw size={14} />
        </Button>
      </div>

      <div className="flex items-center justify-between gap-2 text-muted-foreground">
        <span>{mapping && listing && !listing.downloadable
          ? text('仅可浏览 · 主机未授权下载', 'Browse only · Downloads not authorized')
          : text('只读 · 下载到本机', 'Read only · Save locally')}</span>
        {mapping && listing?.downloadable && (
          <Button type="button" variant="outline" size="sm" className="h-7 gap-1 px-2 text-xs"
            disabled={!!transfer || listing.truncated} onClick={() => download(path.split('/').pop() || label || title, path)}>
            <Download size={13} />{text('下载当前文件夹', 'Download this folder')}
          </Button>
        )}
      </div>
      {failure ? (
        <div role="alert" className="space-y-2 rounded-md bg-muted/60 p-3">
          <p className="break-words">{failure}</p>
          <p className="text-muted-foreground">{text('请检查基地版 Sunshine 的文件夹映射设置和访问权限。',
            'Check folder mapping and access permissions on the Foundation Sunshine host.')}</p>
        </div>
      ) : !listing ? (
        <div role="status" className="flex items-center justify-center gap-2 py-6 text-muted-foreground">
          <LoaderCircle size={14} className="animate-spin" />{text('正在读取…', 'Loading…')}
        </div>
      ) : !listing.entries.length ? (
        <div className="flex flex-col items-center gap-2 py-5 text-center text-muted-foreground">
          <FolderOpen size={22} />
          {mapping ? text('文件夹为空', 'This folder is empty')
            : text('请先在基地版 Sunshine 中添加共享文件夹并授权访问。', 'Add and authorize a shared folder on the Foundation Sunshine host.')}
        </div>
      ) : (
        <ul className="max-h-[min(42vh,340px)] overflow-y-auto rounded-md border border-border/60">
          {listing.entries.map((entry, index) => {
            const folder = isFolder(entry);
            const child = path ? path + '/' + entry.name : entry.name;
            const Icon = entry.kind === 'mapping' ? HardDrive : folder ? Folder : File;
            const save = text('下载 ', 'Download ') + entry.name;
            return (
              <li key={entry.id ?? index} className="flex items-center gap-1 px-1 hover:bg-accent/60">
                <button type="button" disabled={!folder} title={entry.name}
                  className="flex h-9 min-w-0 flex-1 items-center gap-2 rounded px-1 text-left enabled:cursor-pointer"
                  onClick={() => setLocation(entry.kind === 'mapping'
                    ? { mapping: entry.id, label: entry.name, path: '' } : { ...location, path: child })}>
                  <Icon size={15} className={folder ? 'shrink-0 text-primary' : 'shrink-0 text-muted-foreground'} />
                  <bdi className="flex-1 truncate">{entry.name}</bdi>
                  {folder ? <ChevronRight size={13} className="shrink-0 text-muted-foreground" />
                    : entry.size != null && <span className="shrink-0 text-[11px] text-muted-foreground">{formatBytes(entry.size)}</span>}
                </button>
                {listing.downloadable && entry.kind !== 'other' && (
                  <Button type="button" variant="ghost" size="icon" className={iconClass} disabled={!!transfer}
                    title={save} aria-label={save} onClick={() => download(entry.name, child)}>
                    <Download size={14} />
                  </Button>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {listing?.truncated && <p className="text-amber-600">{text('主机只返回了部分内容，请单独下载所需项目。',
        'The host returned a partial list. Download individual items.')}</p>}
      {transfer ? <TransferProgress transfer={transfer} />
        : notice && <p role="status" className="break-words text-muted-foreground">{notice}</p>}
    </div>
  );
}

export function SunshineFolders({ sessionId }: { sessionId: string }) {
  return <Browser key={sessionId} sessionId={sessionId} />;
}
