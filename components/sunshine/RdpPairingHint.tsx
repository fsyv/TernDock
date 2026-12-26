import { useEffect, useState } from 'react';
import { Check, Sun } from 'lucide-react';
import { activeTabStore, useIsTabActive } from '../../application/state/activeTabStore';
import { useRdpPairing, type useRdpLogin } from '../../application/state/sunshinePairing';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

export function RdpLoginAction({ targets, onWait }: {
  targets: ReturnType<typeof useRdpLogin>;
  onWait?: (open: () => boolean) => void;
}) {
  const t = useSunshineText();
  if (!targets.length) return null;
  return (
    <div className="w-full max-w-md space-y-2 rounded-lg border p-3 text-xs text-muted-foreground">
      <p>{targets[0].connected
        ? t('已有独立的 RDP 会话。查看后可点「返回 TD Remote」，保留 RDP 连接。',
          'A separate RDP session is open. Choose Back to TD Remote to return without disconnecting RDP.')
        : t('RDP 会建立独立连接，可能切换远端桌面。登录后点「返回 TD Remote」。',
          'RDP opens a separate session and may switch the active desktop. After signing in, choose Back to TD Remote.')}</p>
      <div className="flex max-h-36 flex-col items-center gap-1.5 overflow-auto">
        {targets.map(target => (
          <Button key={target.key} type="button" variant="outline" size="sm"
            className="h-auto max-w-full shrink-0 flex-wrap whitespace-normal py-2 text-foreground"
            onClick={() => { if (onWait) onWait(target.open); else target.open(); }}>
            {target.connected ? t('切换到 Windows 远程桌面', 'Switch to Windows Remote Desktop')
              : t('通过 Windows 远程桌面登录', 'Sign in with Windows Remote Desktop')}
            <bdi className="max-w-full break-all">{target.label}</bdi>
          </Button>
        ))}
      </div>
    </div>
  );
}

export function RdpPairingHint({ sessionId }: { sessionId: string }) {
  const ticket = useRdpPairing(sessionId);
  const active = useIsTabActive(sessionId);
  const t = useSunshineText();
  const [revealed, reveal] = useState<string>();
  useEffect(() => {
    if (!revealed) return;
    const hide = () => reveal(undefined);
    if (!active || ticket?.phase !== 'pending' || ticket.name !== revealed) {
      hide();
      return;
    }
    const timer = window.setTimeout(hide, 30000);
    window.addEventListener('blur', hide);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('blur', hide);
    };
  }, [active, ticket, revealed]);
  if (!ticket || !active) return null;
  if (ticket.phase === 'login') return (
    <Button type="button" size="sm" variant="ghost" className="h-7 shrink-0 px-2 text-xs text-primary"
      title={t('保留此 RDP 连接，返回 TD Remote', 'Keep this RDP session open and return to TD Remote')}
      onClick={ticket.returnToSession}>
      {t('返回 TD Remote', 'Back to TD Remote')}
    </Button>
  );
  const success = ticket.phase === 'paired';
  return (
    <div className="flex shrink-0 items-center gap-1 rounded-md bg-primary/10 px-1 text-xs text-foreground"
      data-section="rdp-sunshine-pairing" role="group" aria-label={t('Sunshine 配对', 'Sunshine pairing')}>
      {success ? <Check size={14} className="text-emerald-500" /> : <Sun size={14} className="text-amber-500" />}
      {ticket.phase === 'pending' ? <>
        <span className="font-mono">{ticket.name}</span>
        <Button type="button" size="sm" variant="ghost" className="h-7 px-2 text-xs tabular-nums"
          aria-pressed={revealed === ticket.name}
          onClick={() => reveal(revealed === ticket.name ? undefined : ticket.name)}>
          {revealed === ticket.name ? `PIN  ${ticket.code}` : t('查看 PIN', 'Show PIN')}
        </Button>
      </> : <span role="status">{success ? t('配对成功', 'Paired') : t('配对未完成', 'Pairing failed')}</span>}
      {ticket.phase === 'failed' && (
        <Button type="button" size="sm" variant="ghost" className="h-7 px-2 text-xs text-primary"
          onClick={ticket.retry}>{t('重新配对', 'Try again')}</Button>
      )}
      <Button type="button" size="sm" variant="ghost" className="h-7 px-2 text-xs text-primary"
        onClick={() => activeTabStore.setActiveTabId(ticket.tab)}>
        {success ? t('开始串流', 'Start stream') : t('返回 Sunshine', 'Back to Sunshine')}
      </Button>
    </div>
  );
}
