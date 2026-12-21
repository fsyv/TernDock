import { useState } from 'react';
import { editNativeEndpoint } from '../../application/state/nativeEndpoint';
import type { NativeStage } from '../../application/state/useSunshineSession';
import type { Host } from '../../domain/models';
import { desktopPort, isLanAddress } from '../../domain/nativeDesktop';
import { isValidPort } from '../../domain/protocols/builtins';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { useSunshineText } from './useSunshineText';

export function NativeConnectionFailure({ host, sessionId, failedAt, detail, onClose, onRetry, onReattach }: {
  host: Host;
  sessionId: string;
  failedAt: NativeStage;
  detail: string;
  onClose: () => void;
  onRetry: () => void;
  onReattach?: () => void;
}) {
  const t = useSunshineText();
  const [editor, setEditor] = useState<ReturnType<typeof editNativeEndpoint>>();
  const [address, setAddress] = useState(host.hostname);
  const [port, setPort] = useState(String(desktopPort(host) || ''));
  const [stale, setStale] = useState(false);
  const addressOk = isLanAddress(address);
  const portOk = /^\d{1,5}$/.test(port) && isValidPort(Number(port));
  const changed = address.trim() !== host.hostname || Number(port) !== desktopPort(host);
  const stage = {
    endpoint: t('检查地址', 'Checking address'),
    connecting: t('连接主机', 'Connecting to host'),
    approval: t('核对设备与授权', 'Verifying access'),
    firstFrame: t('已授权，等待首帧', 'Authorized, waiting for video'),
    playing: t('已进入远程桌面', 'Desktop streaming'),
    recovering: t('恢复连接', 'Restoring connection'),
  }[failedAt];
  const addressHint = t('请使用被控端显示的局域网 IPv4 地址，例如 192.168.1.10。不支持 169.254 开头的地址。',
    'Use the LAN IPv4 address shown by the host, e.g. 192.168.1.10. Addresses starting with 169.254 are unsupported.');
  const portHint = t('请输入 1 到 65535 之间的端口。', 'Enter a port from 1 to 65535.');
  const message = failedAt === 'endpoint' ? !isLanAddress(host.hostname) ? addressHint : portHint
    : /unexpected (?:end of file|eof)|broken pipe/i.test(detail)
      ? t('连接意外中止。请确认本机扩展和被控端共享仍在运行，然后重试。',
        'Connection closed unexpectedly. Check the local extension and sharing on the host, then retry.')
      : detail || t('连接中断。请检查共享状态后重试。', 'Connection interrupted. Check sharing on the host, then retry.');

  if (editor) return <form className="w-full space-y-3 text-left text-sm" onSubmit={e => {
    e.preventDefault();
    if (!addressOk || !portOk || !changed) return;
    if (!editor.apply(address, Number(port))) setStale(true);
    else setEditor(undefined);
  }}>
    <div className="flex flex-wrap gap-2">
      <label className="min-w-44 flex-1">{t('局域网 IPv4 地址', 'LAN IPv4 address')}
        <Input autoFocus className="mt-1" value={address} aria-invalid={!addressOk} onChange={e => setAddress(e.target.value)} />
      </label>
      <label className="w-28">{t('端口', 'Port')}
        <Input className="mt-1" type="number" min={1} max={65535} value={port} aria-invalid={!portOk}
          onChange={e => setPort(e.target.value)} />
      </label>
    </div>
    {(!addressOk || !portOk) && <p role="alert" className="text-xs text-destructive">{addressOk ? portHint : addressHint}</p>}
    {!editor.persist && <p className="text-xs text-muted-foreground">
      {t('只修改本次连接，保留主机原有配置。', 'Only this connection changes. The saved host stays unchanged.')}
    </p>}
    {stale && <p role="alert">{t('会话已变更，请取消后重新编辑。', 'Session changed. Cancel and edit again.')}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button type="button" variant="outline" size="sm" onClick={() => { setEditor(undefined); setStale(false); }}>
        {t('取消', 'Cancel')}
      </Button>
      <Button type="submit" size="sm" disabled={!addressOk || !portOk || !changed || stale}>
        {editor.persist ? t('保存并重试', 'Save and retry') : t('重试', 'Retry')}
      </Button>
    </div>
  </form>;

  return <>
    <p className="max-w-full break-words text-xs text-muted-foreground">
      <bdi>{host.hostname}</bdi> · {t('端口', 'Port')} {desktopPort(host) || '—'} · {stage}
    </p>
    <p role="alert" className="max-w-full break-words text-sm text-muted-foreground">{message}</p>
    {stale && <p role="status" className="text-xs">{t('会话已变更，请从主机列表重新打开。', 'Session changed. Reopen this host from the list.')}</p>}
    <div className="flex flex-wrap justify-center gap-2">
      <Button type="button" variant="outline" size="sm" onClick={onClose}>{t('关闭', 'Close')}</Button>
      <Button type="button" variant={failedAt === 'endpoint' ? 'default' : 'outline'} size="sm" onClick={() => {
        if (onReattach) return onReattach();
        const next = editNativeEndpoint(sessionId, host);
        setAddress(host.hostname);
        setPort(String(desktopPort(host) || ''));
        setStale(!next);
        setEditor(next);
      }}>{onReattach ? t('返回标签页编辑', 'Return to tab to edit') : t('编辑主机', 'Edit host')}</Button>
      {failedAt !== 'endpoint' && <Button type="button" size="sm" onClick={onRetry}>{t('重新连接', 'Reconnect')}</Button>}
    </div>
  </>;
}
