import { useState } from 'react';
import { editNativeEndpoint } from '../../application/state/nativeEndpoint';
import type { NativeStage } from '../../application/state/useSunshineSession';
import { isUnanswered } from '../../domain/nativeBoot';
import type { Host } from '../../domain/models';
import { desktopPluginId, desktopPort, isLanAddress, isPrivateLanAddress } from '../../domain/nativeDesktop';
import { isValidPort } from '../../domain/protocols/builtins';
import { resolveSettingsPlatform } from '../../domain/settingsSearchCatalog';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { isImeKey } from '../ui/imeKey';
import { useSunshineText } from './useSunshineText';

export function NativeConnectionFailure({ host, sessionId, failedAt, failureCode, detail, onClose, onRetry, onWake, onWait, onReattach }: {
  host: Host;
  sessionId: string;
  failedAt: NativeStage;
  failureCode?: string;
  detail: string;
  onClose: () => void;
  onRetry: () => void;
  onWake?: () => void;
  onWait?: () => void;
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
    approval: t('确认授权', 'Verifying access'),
    firstFrame: t('已获允许，未收到画面', 'Access granted, no video received'),
    playing: t('连接已中断', 'Connection interrupted'),
    recovering: t('未能恢复连接', 'Could not restore the connection'),
  }[failedAt];
  const addressHint = t('请填写对方电脑的局域网地址，例如 192.168.1.10。',
    'Enter the other computer’s LAN address, such as 192.168.1.10.');
  const portHint = t('请输入 1 到 65535 之间的端口。', 'Enter a port from 1 to 65535.');
  const power = failureCode === 'sleep_sent' || failureCode === 'shutdown_sent';
  const localDenied = failureCode === 'local_network_denied';
  const unanswered = isUnanswered(failureCode);
  const checkMacPermission = unanswered && failedAt === 'connecting' && isPrivateLanAddress(host.hostname)
    && resolveSettingsPlatform() === 'mac';
  const wake = power || (failedAt === 'connecting' && unanswered) ? onWake : undefined;
  const summary = localDenied
    ? t('macOS 已阻止访问本地网络。请在「系统设置 → 隐私与安全性 → 本地网络」中允许 TernDock 访问。若列表中没有当前版本，可点「+」添加，再重新连接。',
      'macOS blocked local network access. Allow TernDock in System Settings → Privacy & Security → Local Network. If this version is missing, use “+” to add it, then reconnect.')
    : failureCode === 'sleep_sent' ? t('已发送睡眠请求，连接已断开。', 'Sleep requested. Connection closed.')
    : failureCode === 'shutdown_sent' ? t('已发送关机请求，连接已断开。', 'Shutdown requested. Connection closed.')
    : failureCode === 'boot_timeout' ? t('仍未收到响应，已停止重连。请确认电脑已开机并开启共享后再试。',
      'No response. Automatic retries have stopped. Check that the computer is on and sharing, then try again.')
    : failureCode === 'host_busy' ? t('这台电脑正在共享中，请稍后重试。', 'This computer is already sharing. Try again later.')
    : failureCode === 'connection_refused'
      ? t('连接被拒绝。请确认被控端已开启共享，并核对地址和端口。', 'Connection refused. Check that sharing is on and the address and port are correct.')
    : failureCode === 'network_unreachable'
      ? t('无法到达这台电脑。请检查本机网络和被控端的局域网地址。', 'Host unreachable. Check your network connection and the host’s LAN address.')
    : failureCode === 'network_timeout'
      ? t('连接超时。请确认被控电脑已开机并开启共享。若已显示“等待连接”，请查看被控电脑上的防火墙提示。',
        'No response. Check that the host is on and sharing. If it says “Waiting for connection”, check for a firewall prompt on the host.')
      : detail.trim() === 'deadline has elapsed'
        ? failedAt === 'playing' || failedAt === 'recovering'
          ? t('远程桌面响应超时，请重新连接。', 'The remote desktop stopped responding. Reconnect to continue.')
          : t('等待响应超时，请重试。', 'Timed out waiting for a response. Try again.')
        : undefined;
  const message = failedAt === 'endpoint' ? !isLanAddress(host.hostname) ? addressHint : portHint
    : summary ? summary : /unexpected (?:end of file|eof)|broken pipe/i.test(detail)
      ? t('连接中断，请确认对方仍在共享。',
        'Connection closed unexpectedly. Check the local extension and sharing on the host, then retry.')
      : detail || t('连接中断。请检查共享状态后重试。', 'Connection interrupted. Check sharing on the host, then retry.');

  const cancelEdit = () => { setEditor(undefined); setStale(false); };
  if (editor) return <form className="w-full space-y-3 text-left text-sm" onKeyDown={e => {
    if (e.key !== 'Escape' || isImeKey(e) || e.repeat) return;
    e.preventDefault();
    e.stopPropagation();
    cancelEdit();
  }} onSubmit={e => {
    e.preventDefault();
    if (stale || !addressOk || !portOk || !changed) return;
    if (!editor.apply(address, Number(port))) setStale(true);
    else setEditor(undefined);
  }}>
    <div className="flex flex-wrap gap-2">
      <label className="min-w-44 flex-1">{t('局域网 IPv4 地址', 'LAN IPv4 address')}
        <Input autoFocus={!addressOk || portOk} className="mt-1" value={address} aria-invalid={!addressOk} onChange={e => setAddress(e.target.value)} />
      </label>
      <label className="w-28">{t('端口', 'Port')}
        <Input autoFocus={addressOk && !portOk} className="mt-1" type="number" min={1} max={65535} value={port} aria-invalid={!portOk}
          onChange={e => setPort(e.target.value)} />
      </label>
    </div>
    {(!addressOk || !portOk) && <p role="alert" className="text-xs text-destructive">{addressOk ? portHint : addressHint}</p>}
    {!editor.persist && <p className="text-xs text-muted-foreground">
      {t('仅本次生效。', 'Only this connection changes. The saved host stays unchanged.')}
    </p>}
    {stale && <p role="alert">{t('连接已变化，请取消后重新编辑。', 'Session changed. Cancel and edit again.')}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button type="button" variant="outline" size="sm" onClick={cancelEdit}>
        {t('取消', 'Cancel')}
      </Button>
      <Button type="submit" size="sm" disabled={!addressOk || !portOk || !changed || stale}>
        {editor.persist ? t('保存并重试', 'Save and retry') : t('重试', 'Retry')}
      </Button>
    </div>
  </form>;

  return <>
    <p className="max-w-full break-words text-xs text-muted-foreground">
      {desktopPluginId(host) === 'terndock.remote' ? (!power && stage) : <>
        <bdi>{host.hostname}</bdi> · {t('端口', 'Port')} {desktopPort(host) || '—'}{!power && <> · {stage}</>}
      </>}
    </p>
    <p role={power ? 'status' : 'alert'} className="max-w-full break-words text-sm text-muted-foreground">{message}</p>
    {checkMacPermission && <p className="text-xs text-muted-foreground">
      {t('也请检查此 Mac 的「系统设置 → 隐私与安全性 → 本地网络」是否已允许 TernDock 访问。',
        'Also check that TernDock is allowed in System Settings → Privacy & Security → Local Network on this Mac.')}
    </p>}
    {summary && !power && !localDenied && detail && <details className="max-w-full text-left text-xs text-muted-foreground">
      <summary className="cursor-pointer">{t('连接详情', 'Connection details')}</summary>
      <p className="select-text break-words pt-2">{detail}</p>
    </details>}
    {stale && <p role="status" className="text-xs">{t('会话已变更，请从主机列表重新打开。', 'Session changed. Reopen this host from the list.')}</p>}
    <div className="flex flex-wrap justify-center gap-2">
      <Button type="button" variant="outline" size="sm" onClick={onClose}>{t('关闭', 'Close')}</Button>
      {!power && <Button type="button" variant={failedAt === 'endpoint' ? 'default' : 'outline'} size="sm" onClick={() => {
        if (onReattach) return onReattach();
        const next = editNativeEndpoint(sessionId, host);
        setAddress(host.hostname);
        setPort(String(desktopPort(host) || ''));
        setStale(!next);
        setEditor(next);
      }}>{onReattach ? t('返回标签页编辑', 'Return to tab to edit') : t('编辑主机', 'Edit host')}</Button>}
      {wake && <Button type="button" variant={power ? "default" : "outline"} size="sm" onClick={wake}>{t('唤醒并连接', 'Wake and connect')}</Button>}
      {onWait && !localDenied && <Button type="button" variant="outline" size="sm" onClick={onWait}>{t('等待主机就绪', 'Wait for host')}</Button>}
      {failedAt !== 'endpoint' && <Button type="button" variant={power && wake ? 'outline' : 'default'} size="sm" onClick={onRetry}>{t('重新连接', 'Reconnect')}</Button>}
    </div>
  </>;
}
