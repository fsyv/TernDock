import { useApprovalSeconds } from '../host/useApprovalSeconds';
import { LoaderCircle, ShieldCheck } from 'lucide-react';
import { useRef, useState } from 'react';
import { NativeDesktopAccess } from '../host/NativeDesktopAccess';
import { viewOnly } from '../../domain/nativeHost';
import { hasExtra, restrictGrant } from '../../domain/nativeGrants';
import { sunshine, type NativeApproval, type NativeDecision } from '../../infrastructure/sunshine/bridge';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

export function NativeApprovalCard({ sessionId, peer, onClose, limitedLocally }: {
  sessionId: string;
  peer: NativeApproval;
  onClose: () => void;
  limitedLocally?: boolean;
}) {
  const text = useSunshineText();
  const [permissions, setPermissions] = useState(viewOnly);
  const [mode, setMode] = useState<NativeDecision['mode']>('once');
  const [sending, setSending] = useState(false);
  const [error, setError] = useState('');
  const sent = useRef(false);
  const remaining = useApprovalSeconds();
  const deviceName = peer.known && peer.label !== peer.address ? peer.label : undefined;
  const connectLabel = permissions.input ? text('请求控制', 'Request control')
    : hasExtra(permissions.extra) ? text('连接并申请所选权限', 'Connect and request selected access')
    : permissions.clipboard && permissions.sound ? text('申请声音和剪贴板', 'Request audio and clipboard')
    : permissions.clipboard ? text('申请剪贴板同步', 'Request clipboard sync')
    : permissions.sound ? text('连接并收听声音', 'Connect with audio')
    : text('连接观看', 'Connect to view');
  const decide = async (type: NativeDecision['type']) => {
    if (sent.current) return;
    sent.current = true;
    setSending(true);
    setError('');
    try {
      await sunshine.nativeDecision(sessionId, {
        type, peerId: peer.peerId, code: peer.code, label: peer.label,
        mode: type === 'approve' ? mode : 'once',
        permissions: type === 'approve' ? restrictGrant(peer.permissions, permissions) : viewOnly,
      });
      if (type === 'deny') onClose();
    } catch (reason) {
      sent.current = false;
      setSending(false);
      setError(reason instanceof Error ? reason.message : String(reason));
    }
  };
  return (
    <section data-host-security-surface="" aria-label={text('核对远程设备', 'Verify remote device')}
      className="flex max-h-full w-full max-w-[420px] flex-col gap-3 rounded-2xl border bg-card p-5 text-card-foreground shadow-sm">
      <div className="min-h-0 space-y-3 overflow-y-auto overscroll-contain px-1 pb-1">
      <header className="flex min-w-0 items-center gap-3">
        <ShieldCheck size={22} className="shrink-0 text-primary" />
        <div className="min-w-0">
          <h2 className="truncate text-base font-medium" dir="auto">{deviceName || peer.address}</h2>
          <p className="break-words text-xs text-muted-foreground" title={peer.peerId}>
            {peer.known ? text('已知设备', 'Known device') : text('新设备', 'New device')}
            {deviceName && <> · <bdi dir="ltr">{peer.address}</bdi></>}
          </p>
        </div>
      </header>
      {(peer.identityChanged || peer.needsRepair) && (
        <p role="alert" className="text-sm text-destructive">
          {peer.identityChanged
            ? text('这个地址的设备身份已变更。请先确认连接的是预期的电脑。', 'The device at this address has changed. Verify the computer before connecting.')
            : text('两端的授权记录不一致，请重新核对设备。', 'The saved permissions no longer match. Check both devices again.')}
        </p>
      )}
      <div className="space-y-1 rounded-xl bg-muted/60 px-3 py-3 text-center">
        <p className="text-xs text-muted-foreground">{text('请与远端核对验证码，一致后再连接', 'Check that this code matches the host before connecting.')}</p>
        <p dir="ltr" className="break-all font-mono text-2xl font-semibold tracking-[0.18em]">{peer.code}</p>
      </div>
      <NativeDesktopAccess known={peer.known} disabled={sending} allowed={peer.permissions}
        unattendedAvailable={peer.unattendedAvailable}
        permissions={permissions} setPermissions={setPermissions} mode={mode} setMode={setMode} />
      {limitedLocally && <p className="text-xs text-muted-foreground">
        {text('本机已为此主机关闭部分功能。连接后可在「更多 → 下次连接」中调整。',
          'Some features are disabled locally for this host. After connecting, adjust them in More → Next connection.')}
      </p>}
      {sending && <p className="text-xs text-muted-foreground" role="status">
        {text('请在对方电脑的 TernDock 中核对并确认本次请求。', 'Check and approve this request in TernDock on the other computer.')}
      </p>}
      {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
      </div>
      <footer className="flex shrink-0 flex-wrap items-center justify-end gap-2 border-t pt-3">
        <span role="timer" className="mr-auto text-xs tabular-nums text-muted-foreground">{text('剩余 ' + remaining + ' 秒', remaining + 's left')}</span>
        <Button type="button" variant="outline" size="sm" onClick={() => sending ? onClose() : void decide('deny')}>
          {text('取消', 'Cancel')}
        </Button>
        <Button type="button" size="sm" disabled={sending || remaining === 0} onClick={() => void decide('approve')}>
          {sending ? <><LoaderCircle size={14} className="animate-spin" />{text('等待远端确认', 'Waiting for host')}</>
            : connectLabel}
        </Button>
      </footer>
    </section>
  );
}
