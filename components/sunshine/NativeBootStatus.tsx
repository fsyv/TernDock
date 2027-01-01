import { LoaderCircle } from 'lucide-react';
import { useEffect, useState } from 'react';
import type { BootProgress } from '../../domain/nativeBoot';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

export function NativeBootStatus({ progress, visible, macHost }: { progress: BootProgress; visible: boolean; macHost?: boolean }) {
  const t = useSunshineText();
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!visible || progress.state !== 'waiting') return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [visible, progress]);

  const message = progress.state === 'waking'
    ? t('正在发送唤醒请求…', 'Sending wake request…')
    : progress.state === 'connecting'
      ? t(`正在尝试连接（第 ${progress.attempt} 次）…`, `Connecting (attempt ${progress.attempt})…`)
      : progress.reason === 'wake'
        ? t('已发送唤醒请求，正在等待开机…', 'Wake request sent. Waiting for startup…')
        : progress.reason === 'restart'
          ? t('正在等待电脑重启…', 'Waiting for the computer to restart…')
          : progress.reason === 'ready'
            ? t('正在等待 TD Host 响应…', 'Waiting for TD Host to respond…')
            : t('正在等待共享恢复…', 'Waiting for sharing to resume…');
  const seconds = (time: number) => Math.max(0, Math.ceil((time - now) / 1000));
  return <>
    <div role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <LoaderCircle className="shrink-0 animate-spin" size={15} />{message}
    </div>
    {progress.state === 'waiting' && <>
      {progress.reason === 'ready' && <p className="text-xs text-muted-foreground">
        {macHost ? t('如果 Mac 刚重启，请先在远端登录。共享恢复后会自动连接。',
          'If the remote Mac just restarted, sign in there first. TD will connect when sharing resumes.')
          : t('如果电脑刚重启，请先登录 Windows。共享恢复后会自动连接。',
          'If the computer just restarted, sign in to Windows. TD will connect when sharing resumes.')}
      </p>}
      <p className="text-xs tabular-nums text-muted-foreground">
        {t(`${seconds(progress.nextAt)} 秒后自动连接 · 剩余 ${seconds(progress.until)} 秒`,
          `Connecting in ${seconds(progress.nextAt)}s · ${seconds(progress.until)}s left`)}
      </p>
      {(progress.reason === 'wake' || progress.reason === 'ready' || progress.attempt > 1) &&
        <Button type="button" variant="outline" size="sm" onClick={progress.connectNow}>
          {t('立即连接', 'Connect now')}
        </Button>}
    </>}
  </>;
}
