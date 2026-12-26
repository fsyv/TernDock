import { useEffect, useRef, useState } from 'react';
import { Moon, Power, RotateCw } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { powerActions, type PowerAction, type PowerEvent, type PowerRequest } from '../../domain/nativePower';
import { Button } from '../ui/button';

const actions = {
  restart: ['重新启动', 'Restart', RotateCw],
  shutdown: ['关机', 'Shut down', Power],
  sleep: ['睡眠', 'Sleep', Moon],
} as const;

export function PowerCountdown({ event, cancel }: { event: PowerEvent; cancel: () => Promise<void> }) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const [now, setNow] = useState(Date.now);
  const [error, setError] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, [event.requestId]);
  const seconds = Math.max(0, Math.min(event.seconds, Math.ceil(((event.deadline ?? 0) - now) / 1000)));
  const name = actions[event.action][zh ? 0 : 1];
  return <div className="space-y-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3">
    <p className="text-sm font-medium">{seconds > 0
      ? zh ? '被控电脑将在 ' + seconds + ' 秒后' + name : name + ' remote PC in ' + seconds + 's'
      : zh ? '等待被控电脑确认…' : 'Waiting for the remote PC…'}</p>
    {seconds > 0 && <Button type="button" variant="outline" size="sm" disabled={busy} onClick={async () => {
      if (Date.now() >= (event.deadline ?? 0)) { setNow(Date.now()); return; }
      setBusy(true);
      setError(false);
      try { await cancel(); } catch { setError(true); } finally { setBusy(false); }
    }}>{zh ? '取消' + name : 'Cancel ' + name.toLowerCase()}</Button>}
    {seconds > 0 && error && <p role="alert">{zh ? '取消失败，请重试。' : 'Could not cancel. Try again.'}</p>}
  </div>;
}

export function DesktopPower({ name, event, send }: {
  name: string; event?: PowerEvent; send: (request: PowerRequest) => Promise<void>;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const [selected, setSelected] = useState<PowerAction>();
  const [waiting, setWaiting] = useState(false);
  const [error, setError] = useState('');
  const inFlight = useRef(false);
  const [cooldown, setCooldown] = useState(false);
  useEffect(() => {
    const confirming = event?.state === 'confirming';
    setCooldown(confirming || event?.state === 'requested');
    if (!confirming && event?.state !== 'requested') return;
    // Windows can defer shutdown, for example when an editor has unsaved files.
    const timer = window.setTimeout(() => setCooldown(false), confirming ? 20000 : 5000);
    return () => window.clearTimeout(timer);
  }, [event]);
  useEffect(() => {
    inFlight.current = false;
    setWaiting(false);
    setError('');
    setSelected(undefined);
  }, [event]);
  useEffect(() => {
    if (!waiting) return;
    const timer = window.setTimeout(() => {
      inFlight.current = false;
      setWaiting(false);
      setSelected(undefined);
      setError(zh ? '未收到确认。请先检查远端状态。' : 'No confirmation. Check the remote PC before retrying.');
    }, 20000);
    return () => window.clearTimeout(timer);
  }, [waiting, zh]);
  if (event?.state === 'pending') return <div className="p-3">
    <PowerCountdown key={event.requestId} event={event} cancel={() => send({ action: 'cancel', requestId: event.requestId })} />
  </div>;
  if (event && cooldown) return <p role="status" className="p-3 text-sm">
    {event.state === 'confirming'
      ? zh ? '等待被控电脑确认…' : 'Waiting for the remote PC…'
      : zh ? '已向 Windows 提交' + actions[event.action][0] + '请求。' : 'Request sent to Windows.'}
  </p>;
  if (selected) return <div className="space-y-3 p-3 text-sm">
    <p className="break-words font-medium">{zh ? '确定让「' + name + '」' + actions[selected][0] + '？'
      : actions[selected][1] + ' ' + name + '?'}</p>
    <p className="text-xs text-muted-foreground">{selected === 'sleep'
      ? zh ? '睡眠会中断连接。双方可在倒计时结束前取消。' : 'The session will end. Either side can cancel before the countdown ends.'
      : zh ? '请先保存远端工作。双方可在倒计时结束前取消。' : 'Save work first. Either side can cancel before the countdown ends.'}</p>
    <div className="flex justify-end gap-2">
      <Button size="sm" type="button" variant="outline" disabled={waiting}
        onClick={() => setSelected(undefined)}>{zh ? '返回' : 'Back'}</Button>
      <Button size="sm" type="button" variant="destructive" disabled={waiting} onClick={async () => {
        if (inFlight.current) return;
        inFlight.current = true;
        setWaiting(true);
        try { await send({ action: selected }); } catch {
          inFlight.current = false;
          setWaiting(false);
          setSelected(undefined);
          setError(zh ? '发送失败，请检查连接。' : 'Could not send. Check the connection.');
        }
      }}>{waiting ? zh ? '等待确认…' : 'Waiting…' : actions[selected][zh ? 0 : 1]}</Button>
    </div>
  </div>;
  return <div className="space-y-1 p-2">
    {powerActions.map(action => {
      const [cn, en, Icon] = actions[action];
      return <Button type="button" variant="ghost" className="w-full justify-start gap-2" key={action}
        onClick={() => { setError(''); setSelected(action); }}><Icon size={15} />{zh ? cn : en}</Button>;
    })}
    {event?.state === 'cancelled' && <p role="status" className="p-2 text-xs">{zh ? '已取消' + actions[event.action][0] : 'Cancelled'}</p>}
    {(error || event?.state === 'failed') && <p role="alert" className="p-2 text-xs text-destructive">
      {error || event?.error || (zh ? '操作未完成。' : 'Action failed.')}
    </p>}
  </div>;
}
