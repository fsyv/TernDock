import { useState, type Ref } from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { HostGrant } from '../../domain/nativeHost';
import { canTransfer, type Transfer, type TransferRequest } from '../../domain/nativeWorkspace';
import { useNativeTransferControls, type NativeTransferControls, type TransferIssue } from '../../application/state/useNativeTransfers';
import { formatFileSize } from '../../application/state/sftp/utils';
import { Button } from '../ui/button';
import { deliveryHint, transferHint, transferLabel } from './transferResult';

const states = {
  preparing: ['准备中', 'Preparing'], offered: ['等待接收', 'Waiting for acceptance'],
  paused: ['已暂停', 'Paused'], resuming: ['正在继续', 'Resuming'],
  sending: ['发送中', 'Sending'], receiving: ['接收中', 'Receiving'],
  complete: ['已完成', 'Complete'], cancelled: ['已取消', 'Cancelled'], failed: ['失败', 'Failed'],
};

const issues: Record<Exclude<TransferIssue, 'tooMany'>, [string, string]> = {
  clipboardChanged: ['剪贴板已变化，请重新粘贴。', 'The clipboard changed. Paste again to confirm the new contents.'],
  clipboardFiles: ['无法读取剪贴板文件，请重新复制或用按钮选择。', 'Copy the files again or choose them with the file picker.'],
  clipboardMany: ['剪贴板文件过多或路径过长，请分批发送。', 'Too many files or long paths. Send smaller batches.'],
  clipboardPrivate: ['剪贴板内容已标记为私密，未发送。', 'Nothing sent. The clipboard contents are marked as private.'],
  dropRead: ['无法读取本机文件。请检查文件是否可用，或用按钮选择。', 'Check local file access or choose the files with the file picker.'],
  dropSize: ['拖放上限为 256 MiB。请改用「发送文件」或「发送文件夹」。', 'Drops are limited to 256 MiB. Use Send files or Send folder.'],
  dropCount: ['拖放最多 256 项，含子文件夹。请分批拖放或用按钮选择。', 'Drop up to 256 items including subfolders. Split the drop or use a picker.'],
  dropDepth: ['文件夹超过 12 层，请分开选择子文件夹。', 'Drops support up to 12 levels. Select subfolders separately.'],
  dropDuplicate: ['有同名项目，请改名或分开发送。', 'Rename duplicate items or send them separately.'],
  dropInvalid: ['无法读取拖放内容。请检查文件名和路径，或用按钮选择。', 'Check the file names and paths or use a picker.'],
  drop: ['拖放失败。请检查连接，或用按钮选择文件。', 'Drop failed. Check the connection or use a picker.'],
  staging: ['无法暂存文件。请检查临时目录和可用空间，或直接用按钮选择文件。', 'Unable to stage files. Check your temporary folder and free space, or use a file picker.'],
  focus: ['请切回当前连接窗口再试。拖入文件时请保持窗口在前台。', 'Return to this session and try again. Keep it active while preparing a drop.'],
  busy: ['已有文件正在准备或发送。请完成或取消当前传输。', 'Finish or cancel the current transfer first.'],
  request: ['操作失败，请检查连接和传输权限。', 'Check access and connection and try again.'],
};

type TransferProps = {
  host?: boolean;
  reviewRef?: Ref<HTMLDivElement>;
  grant: HostGrant;
  transfers?: readonly Transfer[];
  onRequest: (command: TransferRequest) => Promise<void>;
  disabled?: boolean;
  controls?: NativeTransferControls;
  pasteKind?: Transfer['kind'];
  onReturnToSession?: () => void;
};

export function NativeTransfers(props: TransferProps) {
  return props.controls ? <TransferPanel {...props} controls={props.controls} /> : <HostTransfers {...props} />;
}

function HostTransfers(props: TransferProps) {
  const controls = useNativeTransferControls(props);
  return <TransferPanel {...props} controls={controls} />;
}

function TransferPanel({ host = false, grant, transfers = [], controls, disabled, reviewRef, pasteKind, onReturnToSession }:
  TransferProps & { controls: NativeTransferControls }) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const [dragging, setDragging] = useState(false);
  const { task, error, sending, drop, canDrop, cancel, request } = controls;
  const sendFiles = canTransfer(grant, host, false, 'file');
  const sendImage = canTransfer(grant, host, false, 'image');
  const incoming = canTransfer(grant, host, true, 'file') || canTransfer(grant, host, true, 'image');
  if (!incoming && !sendFiles && !sendImage) return null;
  const stale = error === 'clipboardChanged' && !!pasteKind;
  const pasteFiles = !stale && !sending && sendFiles && pasteKind === 'file';
  const pasteImage = !stale && !sending && sendImage && pasteKind === 'image';
  return <div className="min-w-0 space-y-2 p-3 text-xs">
    {(pasteFiles || pasteImage) && <p role="status" className="font-medium">
      {pasteFiles ? t('要发送剪贴板里的文件吗？', 'Send the files on your clipboard?')
        : t('要发送剪贴板里的图片吗？', 'Send the image on your clipboard?')}
    </p>}
    {transfers.some(v => !v.incoming && v.kind === 'file' && v.state === 'failed' && v.result !== 'interrupted') && <p className="text-muted-foreground">
      {t('上次发送失败。可在下方重试，发送新内容会取消上次任务。', 'Retry below or send new content to replace the failed transfer.')}
    </p>}
    {sendFiles && <div className={'rounded-md border border-dashed p-3 text-center ' +
      (dragging ? 'border-primary bg-primary/10' : 'text-muted-foreground')}
      onDragOver={event => {
        event.preventDefault();
        event.stopPropagation();
        const allowed = canDrop && event.dataTransfer.types.includes('Files');
        event.dataTransfer.dropEffect = allowed ? 'copy' : 'none';
        setDragging(allowed);
      }}
      onDragLeave={() => setDragging(false)} onDrop={event => {
        event.preventDefault();
        event.stopPropagation();
        setDragging(false);
        if (event.dataTransfer.types.includes('Files')) void drop(event.dataTransfer, event.isTrusted);
      }}>
      {!task || task.phase === 'request' ? (sending
        ? t('当前传输结束后可继续发送', 'Wait for this transfer before sending more.')
        : t('拖入文件或文件夹，确认后发送', 'Drop files or folders here. Confirm before sending.'))
        : <div className="flex items-center justify-between gap-2">
          <span role="status">{task.phase === 'collect' ? t('正在整理文件…', 'Collecting items…')
            : task.phase === 'confirm' ? t('请在弹窗中确认发送', 'Confirm in the dialog')
            : task.phase === 'commit' ? t('正在提交…', 'Submitting…')
            : t('准备发送', 'Preparing to send') + ' · ' + task.progress + '%'}</span>
          {(task.phase === 'collect' || task.phase === 'stage') &&
            <Button type="button" variant="outline" size="sm" onClick={cancel}>{t('取消', 'Cancel')}</Button>}
        </div>}
    </div>}
    <fieldset disabled={disabled || !!task} className="min-w-0 space-y-2">
    <legend className="sr-only">{t('文件与图片', 'Files and images')}</legend>
    <fieldset disabled={sending} className="flex flex-wrap gap-2">
      {sendFiles && <>
        <Button size="sm" type="button" variant="outline" onClick={() => void request('send')}>
          {t('发送文件', 'Send files')}
        </Button>
        <Button size="sm" type="button" variant="outline" onClick={() => void request('sendFolder')}>
          {t('发送文件夹', 'Send folder')}
        </Button>
        <Button size="sm" type="button" disabled={stale || (controls.boundPaste && pasteKind === 'image')} variant={pasteFiles ? 'default' : 'outline'} onClick={() => void request('sendClipboardFiles')}>
          {t('发送剪贴板中的文件', 'Send clipboard files')}
        </Button>
      </>}
      {sendImage && <Button size="sm" type="button" disabled={stale || (controls.boundPaste && pasteKind === 'file')} variant={pasteImage ? 'default' : 'outline'} onClick={() => void request('sendImage')}>
        {t('发送剪贴板图片', 'Send clipboard image')}
      </Button>}
    </fieldset>
    {incoming && <p className="text-muted-foreground">
      {t('接收前请核对来源。文件由你选择保存位置，接收图片将覆盖本机剪贴板。',
        'Verify the sender. Choose where to save files. Accepting an image replaces your clipboard.')}
    </p>}
    {error && <p role="alert" className="text-destructive">{error === 'tooMany'
      ? transferHint('tooMany', zh)
      : issues[error][zh ? 0 : 1]}</p>}
    {stale && onReturnToSession && <Button size="sm" type="button" onClick={onReturnToSession}>
      {t('返回画面重新粘贴', 'Return to session to paste again')}
    </Button>}
    {transfers.map(item => {
      const { state, kind, incoming, id } = item;
      if (!canTransfer(grant, host, incoming, kind)) return null;
      const allBytes = item.size > 0 && item.done === item.size;
      const progressLabel = allBytes && state === 'sending' ? t('等待对方确认接收', 'Waiting for receipt')
        : allBytes && state === 'receiving' ? t('正在校验', 'Verifying')
        : states[state][zh ? 0 : 1];
      const failedImage = state === 'failed' && kind === 'image';
      const keepBoth = incoming && kind === 'file' && state === 'failed' && item.result === 'nameConflict' && item.canKeepBoth === true;
      const changedClipboard = state === 'cancelled' && item.result === 'changed' &&
        (incoming ? kind === 'image' : item.error === issues.clipboardChanged[0]);
      const clipboardHint = incoming
        ? t('剪贴板已变化，未写入图片。请让对方重新发送。', 'Your clipboard changed. The image was not copied. Ask the sender to send it again.')
        : issues.clipboardChanged[zh ? 0 : 1];
      const hint = changedClipboard ? clipboardHint : keepBoth ? t('已有同名项目。保留两份会为新文件或文件夹自动编号。', 'A name is already in use. Keep both adds a number to the new file or folder.')
        : item.result && transferHint(item.result, zh);
      const detail = !failedImage ? deliveryHint(item, zh) ?? hint ?? item.error : incoming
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
          <span role="status">{changedClipboard ? t('剪贴板已变化', 'Clipboard changed') : item.result ? transferLabel(item.result, zh) : progressLabel}</span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="mr-auto tabular-nums" title={item.size.toLocaleString() + ' B'}>
            {item.size > 0 && ['sending', 'receiving', 'paused', 'resuming'].includes(state) &&
              Math.floor(item.done / item.size * 100) + '% · ' + formatFileSize(item.done) + ' / '}
            {formatFileSize(item.size)}
          </span>
          {incoming && (state === 'offered' || (state === 'failed' && !failedImage)) && <>
            <Button size="sm" type="button" variant="outline" onClick={() => void request('reject', id)}>{t('拒绝', 'Decline')}</Button>
            <Button size="sm" type="button" variant={keepBoth ? 'outline' : 'default'} onClick={() => void request(kind === 'image' ? 'acceptImage' : 'accept', id)}>
              {kind === 'image' ? t('复制到剪贴板', 'Copy to clipboard') : t('选择保存位置…', 'Save to…')}
            </Button>
            {kind === 'file' && <Button type="button" size="sm" variant="outline" onClick={() => void request('acceptCopy', id)}>
              {t('保存并复制到剪贴板…', 'Save and copy to clipboard…')}
            </Button>}
            {keepBoth && <Button type="button" size="sm" onClick={() => void request('acceptKeepBoth', id)}>
              {t('保留两份…', 'Keep both…')}
            </Button>}
            {kind === 'file' && !keepBoth && item.done > 0 && <Button size="sm" type="button" onClick={() => void request('retry', id)}>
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
        {!!item.remaining && <p className="text-muted-foreground">
          {state === 'cancelled'
            ? t(`余下 ${item.remaining} 项未发送。`, `${item.remaining} left unsent in this batch.`)
            : t(`另有 ${item.remaining} 项排队。取消或撤回会停止整批发送。`,
              `${item.remaining} more queued. Cancelling or withdrawing stops the batch.`)}
        </p>}
        {detail && (item.result === 'interrupted' || state === 'complete'
          ? <p className="break-words text-muted-foreground">{detail}</p>
          : <p role="alert" className="break-words text-destructive">{detail}</p>)}
      </div>;
    })}
    </fieldset>
  </div>;
}
