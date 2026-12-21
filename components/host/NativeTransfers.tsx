import { useEffect, useRef, useState, type DragEvent, type Ref } from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { HostGrant } from '../../domain/nativeHost';
import { canTransfer, type Transfer, type TransferAction, type TransferRequest } from '../../domain/nativeWorkspace';
import { stageNativeDrop } from '../../application/state/nativeDesktops';
import { Button } from '../ui/button';
import { transferHint, transferLabel } from './transferResult';

const states = {
  preparing: ['准备中', 'Preparing'], offered: ['等待接收', 'Waiting for acceptance'],
  paused: ['已暂停', 'Paused'], resuming: ['正在继续', 'Resuming'],
  sending: ['发送中', 'Sending'], receiving: ['接收中', 'Receiving'],
  complete: ['已完成', 'Complete'], cancelled: ['已取消', 'Cancelled'], failed: ['失败', 'Failed'],
};

export function NativeTransfers({ host = false, grant, transfers = [], onRequest, disabled, reviewRef }: {
  host?: boolean;
  reviewRef?: Ref<HTMLDivElement>;
  grant: HostGrant;
  transfers?: readonly Transfer[];
  onRequest: (command: TransferRequest) => Promise<void>;
  disabled?: boolean;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const [error, setError] = useState<'request' | 'drop' | 'tooMany'>();
  const [busy, setBusy] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [progress, setProgress] = useState<number>();
  const active = useRef<AbortController | undefined>(undefined);
  const sendFiles = canTransfer(grant, host, false, 'file');
  const sendImage = canTransfer(grant, host, false, 'image');
  const incoming = canTransfer(grant, host, true, 'file') || canTransfer(grant, host, true, 'image');
  const sending = transfers.some(item => !item.incoming && ['preparing', 'offered', 'sending', 'paused', 'resuming'].includes(item.state));
  useEffect(() => () => { active.current?.abort(); }, []);
  useEffect(() => {
    if (!sendFiles || disabled) active.current?.abort();
  }, [sendFiles, disabled]);
  if (!incoming && !sendFiles && !sendImage) return null;
  async function request(action: TransferAction, id?: number) {
    if (active.current || busy || disabled) return;
    setError(undefined);
    setBusy(true);
    try {
      await onRequest({ type: 'transfer', action, id });
    } catch (cause) {
      const reason = cause instanceof Error ? cause.message : String(cause);
      setError(reason.includes('2048 项') ? 'tooMany' : 'request');
    } finally {
      setBusy(false);
    }
  }
  async function drop(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    event.stopPropagation();
    setDragging(false);
    if (!sendFiles || active.current || busy || disabled || sending) return;
    const controller = new AbortController();
    active.current = controller;
    setProgress(0);
    setError(undefined);
    try {
      await stageNativeDrop(event.dataTransfer, onRequest, controller.signal, setProgress);
    } catch (cause) {
      const detail = cause instanceof Error ? cause.message : String(cause);
      if (!controller.signal.aborted && detail !== '已取消发送') setError('drop');
    } finally {
      active.current = undefined;
      setProgress(undefined);
    }
  }
  return <div className="min-w-0 space-y-2 p-3 text-xs">
    {transfers.some(v => !v.incoming && v.kind === 'file' && v.state === 'failed' && v.result !== 'interrupted') && <p className="text-muted-foreground">
      {t('上次发送失败。可在下方重试，发送新内容会取消上次任务。', 'Retry below or send new content to replace the failed transfer.')}
    </p>}
    {sendFiles && <div className={'rounded-md border border-dashed p-3 text-center ' +
      (dragging ? 'border-primary bg-primary/10' : 'text-muted-foreground')}
      onDragOver={event => {
        event.preventDefault();
        event.stopPropagation();
        const canDrop = !busy && !disabled && !sending && !active.current && event.dataTransfer.types.includes('Files');
        event.dataTransfer.dropEffect = canDrop ? 'copy' : 'none';
        setDragging(canDrop);
      }}
      onDragLeave={() => setDragging(false)} onDrop={event => void drop(event)}>
      {progress === undefined ? t('拖放文件或文件夹到这里，确认后发送', 'Drop files or folders here. Confirm before sending.')
        : <div className="flex items-center justify-between gap-2">
          <span role="status">{t('准备发送', 'Preparing to send')} · {Math.round(progress * 100)}%</span>
          <Button type="button" variant="outline" size="sm" onClick={() => active.current?.abort()}>{t('取消', 'Cancel')}</Button>
        </div>}
    </div>}
    <fieldset disabled={disabled || busy || progress !== undefined} className="min-w-0 space-y-2">
    <legend className="sr-only">{t('文件与图片', 'Files and images')}</legend>
    <fieldset disabled={sending} className="flex flex-wrap gap-2">
      {sendFiles && <>
        <Button size="sm" type="button" variant="outline" onClick={() => void request('send')}>
          {t('发送文件', 'Send files')}
        </Button>
        <Button size="sm" type="button" variant="outline" onClick={() => void request('sendFolder')}>
          {t('发送文件夹', 'Send folder')}
        </Button>
        <Button size="sm" type="button" variant="outline" onClick={() => void request('sendClipboardFiles')}>
          {t('发送剪贴板中的文件', 'Send clipboard files')}
        </Button>
      </>}
      {sendImage && <Button size="sm" type="button" variant="outline" onClick={() => void request('sendImage')}>
        {t('发送剪贴板图片', 'Send clipboard image')}
      </Button>}
    </fieldset>
    {incoming && <p className="text-muted-foreground">
      {t('接收前请核对来源。文件由你选择保存位置，接收图片将覆盖本机剪贴板。',
        'Verify the sender. Choose where to save files. Accepting an image replaces your clipboard.')}
    </p>}
    {error && <p role="alert" className="text-destructive">{error === 'tooMany'
      ? transferHint('tooMany', zh)
      : error === 'drop'
      ? t('无法完成拖放。最多支持 256 项、共 256 MiB。也可以点击按钮选择文件或文件夹。',
        'Could not finish the drop. Drops support up to 256 items and 256 MiB in total. You can also use the file or folder picker.')
      : t('无法完成操作，请检查传输权限和连接。', 'Check access and connection and try again.')}</p>}
    {transfers.map(item => {
      const { state, kind, incoming, id } = item;
      if (!canTransfer(grant, host, incoming, kind)) return null;
      const failedImage = state === 'failed' && kind === 'image';
      const hint = item.result && transferHint(item.result, zh);
      const detail = !failedImage ? hint ?? item.error : incoming
        ? t('图片接收失败，请让对方重新发送。', 'Could not receive the image. Ask the sender to send it again.')
        : t('图片发送失败，请重新复制图片并点击「发送剪贴板图片」。', 'Copy the image again, then click “Send clipboard image”.');
      const review = host && incoming && state === 'offered' && item.reviewId ? reviewRef : undefined;
      return <div key={String(incoming) + id} ref={review}
        tabIndex={review ? -1 : undefined} role={review ? 'group' : undefined}
        aria-label={review ? item.name || t('待收文件', 'Incoming file') : undefined}
        className="space-y-2 rounded-md border p-2 focus-visible:ring-2 focus-visible:ring-primary">
        <div className="flex items-center gap-2">
          <span className="shrink-0">{incoming ? t('收到', 'From peer') : t('发出', 'Outgoing')}</span>
          {item.folder && <span className="shrink-0 rounded bg-muted px-1">
            {t('文件夹', 'Folder')}{item.entries != null && ' · ' + item.entries.toLocaleString()}
          </span>}
          <bdi className="min-w-0 flex-1 truncate font-medium" title={item.name}>
            {item.name || (kind === 'image' ? t('剪贴板图片', 'Clipboard image') : t('文件', 'File'))}
          </bdi>
          <span role="status">{item.result ? transferLabel(item.result, zh) : states[state][zh ? 0 : 1]}</span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="mr-auto break-all tabular-nums">{item.done.toLocaleString()} / {item.size.toLocaleString()} B</span>
          {incoming && (state === 'offered' || (state === 'failed' && !failedImage)) && <>
            <Button size="sm" type="button" variant="outline" onClick={() => void request('reject', id)}>{t('拒绝', 'Decline')}</Button>
            <Button size="sm" type="button" onClick={() => void request(kind === 'image' ? 'acceptImage' : 'accept', id)}>
              {kind === 'image' ? t('复制到剪贴板', 'Copy to clipboard') : t('选择保存位置…', 'Save to…')}
            </Button>
            {kind === 'file' && <Button type="button" size="sm" variant="outline" onClick={() => void request('acceptCopy', id)}>
              {t('保存并复制到剪贴板…', 'Save and copy to clipboard…')}
            </Button>}
            {kind === 'file' && item.done > 0 && <Button size="sm" type="button" onClick={() => void request('retry', id)}>
              {t('继续接收', 'Continue receiving')}
            </Button>}
          </>}
          {kind === 'file' && (state === 'sending' || state === 'receiving') &&
            <Button size="sm" type="button" variant="outline" onClick={() => void request('pause', id)}>{t('暂停','Pause')}</Button>}
          {state === 'paused' && item.localHold &&
            <Button size="sm" type="button" onClick={() => void request('resume', id)}>{t('继续','Resume')}</Button>}
          {state === 'paused' && item.peerHold && <span role="status">{t('对方已暂停','Paused by peer')}</span>}
          {(failedImage || ['preparing', 'sending', 'receiving', 'paused', 'resuming'].includes(state) || (!incoming && (state === 'offered' || state === 'failed'))) &&
            <Button size="sm" type="button" variant="outline" onClick={() => void request('cancel', id)}>
              {state === 'offered' ? t('撤回', 'Withdraw') : t('取消', 'Cancel')}
            </Button>}
          {state === 'failed' && !incoming && kind === 'file' &&
            <Button size="sm" type="button" variant="outline" onClick={() => void request('retry', id)}>{t('重试', 'Retry')}</Button>}
        </div>
        {item.size > 0 && ['preparing', 'sending', 'receiving', 'paused', 'resuming'].includes(state) &&
          <progress className="h-1.5 w-full accent-primary" aria-label={item.name || t('传输进度', 'Transfer progress')}
            max={item.size} value={item.done} />}
        {detail && (item.result === 'interrupted' || state === 'complete'
          ? <p className="break-words text-muted-foreground">{detail}</p>
          : <p role="alert" className="break-words text-destructive">{detail}</p>)}
      </div>;
    })}
    </fieldset>
  </div>;
}
