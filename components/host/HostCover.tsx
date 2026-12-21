import { useEffect, useRef, useState } from 'react';
import type { DisplayLayout, LayoutRequest } from '../../domain/nativeWorkspace';
import { useSunshineText } from '../sunshine/useSunshineText';
import { Switch } from '../ui/switch';
import { Button } from '../ui/button';

export function HostCover({layout, send, viewOnly}: {
  layout?: DisplayLayout;
  send: (cmd: LayoutRequest) => Promise<void>;
  viewOnly: boolean;
}) {
  const text = useSunshineText();
  const [pending, setPending] = useState<boolean | 'read'>();
  const sequence = useRef(0);
  const snapshot = useRef(layout);
  const [failed,setFailed] = useState(false);
  const known = typeof layout?.curtain === 'boolean';
  const covered = layout?.curtain === true;
  function request(next: boolean | 'read') {
    const token = ++sequence.current;
    snapshot.current = layout;
    setPending(next);
    setFailed(false);
    void send(next === 'read' ? {action:'read'} : {action:'curtain', enabled:next}).catch(() => {
      if (sequence.current !== token) return;
      setFailed(true);
      setPending(undefined);
    });
  }
  useEffect(() => {
    if (!known) request('read');
  }, [known]);
  useEffect(() => {
    // Only a new status can resolve a request. An error from the previous
    // layout must not cancel the next attempt before it reaches the host.
    if (snapshot.current === layout) return;
    snapshot.current = layout;
    if (known && (pending === undefined || pending === 'read' || pending === covered || layout?.error)) {
      ++sequence.current;
      setPending(undefined);
      setFailed(false);
    }
  }, [layout, pending, known, covered]);
  useEffect(() => {
    if (pending === undefined) return;
    const timer = window.setTimeout(() => { setPending(undefined); setFailed(true); }, 5000);
    return () => window.clearTimeout(timer);
  }, [pending]);
  return <>
    <label className="flex items-center justify-between gap-3">
      {text('隐藏被控端屏幕','Hide host displays')}
      <Switch checked={covered} disabled={!known || pending !== undefined || ((viewOnly || failed) && !covered)}
        onCheckedChange={request} />
    </label>
    <p className="text-xs text-muted-foreground">{text(
      '所有屏幕将显示黑色共享提示。在被控电脑按 Ctrl + Alt + Shift + F10 可立即停止共享。断开后自动恢复。',
      'Shows a black sharing notice on every host screen. Press Ctrl + Alt + Shift + F10 on the host to stop sharing. Disconnecting restores the screens.')}</p>
    <p role="status" className="text-xs">{pending !== undefined ? text('等待主机确认…','Waiting for host…') :
      failed || !known ? text('尚未确认屏幕状态','Host status unknown') :
      covered ? text('主机已确认遮蔽','Cover confirmed by host') : text('被控端屏幕正常显示','Host displays are visible')}</p>
    {pending === undefined && layout?.error && <p role="alert" className="text-xs text-destructive">{layout.error}</p>}
    {pending === undefined && (failed || !known) && <Button variant="outline" size="sm"
      onClick={() => request('read')}>{text('刷新状态','Refresh status')}</Button>}
  </>;
}
