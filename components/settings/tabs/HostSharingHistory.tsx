import { useI18n } from '../../../application/i18n/I18nProvider';
import type { HostAuditEntry } from '../../../domain/nativeHost';
import { describeGrant } from '../../host/NativeDesktopAccess';
import { transferLabel } from '../../host/transferResult';

const labels = {
  connected: ['连接成功', 'Connected'],
  disconnected: ['已断开', 'Disconnected'],
  denied: ['连接未获授权', 'Connection not approved'],
  paused: ['暂停共享', 'Sharing paused'],
  resumed: ['恢复共享', 'Sharing resumed'],
  revoked: ['撤销授权', 'Access revoked'],
  restricted: ['收紧权限', 'Permissions reduced'],
  assistant: ['AI 操作', 'AI activity'],
  microphone: ['麦克风转发', 'Microphone forwarding'],
  application: ['应用窗口', 'App window'],
  display: ['屏幕管理', 'Display management'],
  sleep: ['睡眠', 'Sleep'],
  shutdown: ['关机', 'Shut down'],
  restart: ['重新启动', 'Restart'],
  powerCancelled: ['已取消电源操作', 'Power action cancelled'],
  transfer: ['传输', 'Transfer'],
} satisfies Record<HostAuditEntry['action'], [string, string]>;

const approvalLabels = {
  timeout: ['等待确认超时', 'Approval timed out'],
  cancelled: ['已取消连接请求', 'Connection request cancelled'],
} satisfies Record<NonNullable<HostAuditEntry['reason']>, [string, string]>;

export function HostSharingHistory({ entries }: { entries: readonly HostAuditEntry[] }) {
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale.startsWith('zh');
  const format = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en-US', { dateStyle: 'short', timeStyle: 'medium' });
  return <details className="rounded-lg border px-3 text-xs">
    <summary className="cursor-pointer py-2.5 font-medium">
      {zh ? '共享记录' : 'Sharing history'} · {entries.length}
    </summary>
    <p className="pb-2 text-muted-foreground">
      {entries.length
        ? (zh ? '最近 32 条，按本机时间显示。' : 'Up to 32 recent events in local time.')
        : (zh ? '暂无记录。' : 'No activity yet.')}
    </p>
    <ol className="max-h-60 divide-y overflow-y-auto">
      {entries.map(({ at, action, permissions, result, reason }, index) => {
        const date = new Date(at * 1000);
        const label = reason ? approvalLabels[reason] : labels[action];
        return <li className="py-2" key={at + '-' + index}>
          <div className="flex flex-wrap items-baseline justify-between gap-x-3">
            <span>{label[zh ? 0 : 1]}{result && ' · ' + transferLabel(result, zh)}</span>
            <time className="tabular-nums text-muted-foreground" dateTime={date.toISOString()}>{format.format(date)}</time>
          </div>
          {permissions && <p className="mt-1 break-words text-muted-foreground">{describeGrant(permissions, zh)}</p>}
        </li>;
      })}
    </ol>
  </details>;
}
