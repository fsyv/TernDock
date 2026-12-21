import { useEffect, useState } from 'react';
import { Check, Sun } from 'lucide-react';
import { activeTabStore, useIsTabActive } from '../../application/state/activeTabStore';
import { useRdpPairing } from '../../application/state/sunshinePairing';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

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
      onClick={ticket.returnToSession}>
      {t('返回远程连接', 'Return to Remote')}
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
