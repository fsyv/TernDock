import { Check, Monitor, Plus, RefreshCw } from 'lucide-react';
import { VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { Button } from '../ui/button';
import { SunshineSelect } from './SunshineSelect';
import type { SunshineDisplayState } from './useSunshineDisplays';
import { useSunshineText } from './useSunshineText';

interface Props {
  displayState: SunshineDisplayState;
  config: Required<SunshineConfig>;
  configure: (patch: SunshineConfig) => void;
  onClose: () => void;
  paused?: boolean;
  stats?: { width?: number; height?: number };
}

export function SunshineDisplaysPanel({ displayState, config, configure, onClose, paused = false, stats }: Props) {
  const text = useSunshineText();
  const {
    inventory, output, fixed, liveCapture, peer, returnTarget, canRequestVirtual,
    active, busy, error, message, refresh, setScale, openPeer,
  } = displayState;
  const unconfirmed = !!inventory && !output;

  function select(displayId: string) {
    configure({ displayId });
    onClose();
  }
  const virtual = output?.isVirtual;
  const section = 'space-y-2 border-t border-border/60 pt-3';
  return (
    <div className="space-y-3 p-3 text-xs">
      <div className="flex items-center justify-between">
        <span className="font-medium">{text('远端屏幕', 'Remote displays')}</span>
        <Button type="button" variant="ghost" className="h-7 gap-1.5 px-2 text-xs" disabled={busy}
          onClick={refresh}>
          <RefreshCw size={13} className={busy ? 'animate-spin' : ''} />{text('刷新', 'Refresh')}
        </Button>
      </div>
      {error && <p role="alert" className="break-words text-destructive">{error}</p>}
      {!inventory && !error && busy && <p role="status" className="text-muted-foreground">
        {text('正在读取当前屏幕和可用显示器…', 'Checking the current display and available outputs…')}
      </p>}
      {message && <p role="status">{message}</p>}
      {unconfirmed && (
        <div role="status" className="flex items-center gap-2.5 rounded-lg border p-2">
          <Monitor size={16} className="shrink-0 text-primary" />
          <div>
            <p className="font-medium">{text('当前串流', 'Current stream')}
              {stats?.width && stats.height ? ' · ' + stats.width + ' × ' + stats.height : null}
            </p>
            {liveCapture && <p className="break-words">{liveCapture}
              {inventory.currentVirtual && text(' · 虚拟屏', ' · Virtual')}
            </p>}
            <p className="text-muted-foreground">{busy
              ? text('正在重新核对主机屏幕…', 'Rechecking host displays…')
              : liveCapture
              ? text('主机列表尚未同步，暂时无法切屏。', 'The host list is out of date. Display switching is temporarily unavailable.')
              : text('未能从主机列表确认当前屏幕。请稍后刷新。', 'The host list could not confirm the current display. Refresh shortly.')}</p>
          </div>
        </div>
      )}
      {fixed && output && <p className="leading-relaxed text-muted-foreground">{text(
        '此端口固定采集一块屏幕。要使用其他屏幕，请连接它对应的端口。',
        'This port captures a fixed display. To use a different screen, connect to its assigned port.',
      )}</p>}
      {inventory?.displays.map(display => {
        const current = output?.id === display.id;
        return (
          <button type="button" key={display.id}
            className="flex w-full items-center gap-2.5 rounded-lg border p-2 text-left enabled:hover:bg-muted disabled:cursor-default"
            disabled={busy || unconfirmed || !!fixed || display.active === false || current}
            onClick={() => select(display.id)}>
            <Monitor size={16} className="shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1">
              <span className="block truncate font-medium">{display.name}</span>
              <span className="text-muted-foreground">{[
                display.primary && text('主屏', 'Primary'),
                display.isVirtual && text('虚拟屏', 'Virtual'),
                display.width && display.height && display.width + ' × ' + display.height,
                display.active === false && text('未启用', 'Inactive'),
              ].filter(Boolean).join(' · ')}</span>
            </span>
            {current && <span className="flex items-center gap-1 text-primary"><Check size={13} />{text('当前', 'Current')}</span>}
          </button>
        );
      })}
      {(output || liveCapture) && inventory?.currentId && !!inventory.scales?.length && (
        <div className="flex items-center justify-between gap-2">
          {text('远端 Windows 缩放', 'Remote Windows scaling')}
          {/* Remount the portaled picker when the native stream suspends. Its
              popup is outside the inert parent and must also stop taking input. */}
          <SunshineSelect key={paused ? 'paused' : 'ready'} label={text('远端 Windows 缩放', 'Remote Windows scaling')} className="w-24"
            disabled={paused || busy} value={inventory.scale == null ? null : String(inventory.scale)}
            options={inventory.scales.map(scale => [String(scale), scale + '%'])}
            onChange={value => void setScale(Number(value))} />
        </div>
      )}
      {!fixed && output && (
        <section className={section}>
          <div className="flex items-center justify-between gap-2">
            <strong className="font-medium">{text('虚拟副屏', 'Virtual secondary display')}</strong>
            {canRequestVirtual &&
              <Button type="button" variant="outline" size="sm" className="h-7 gap-1 text-xs" disabled={busy}
                onClick={() => select(VIRTUAL_SECONDARY_ID)}>
                <Plus size={14} />{text('创建或使用', 'Create or use')}
              </Button>}
          </div>
          <p className="leading-relaxed text-muted-foreground">
            {virtual && active.length === 1
              ? text('当前只有这块虚拟屏可用。主屏恢复后就可以切回。', 'Streaming from a virtual display. It is the only active screen. You can switch back when the primary returns.')
              : virtual
              ? text('当前正在使用虚拟屏幕。切回后，由 Sunshine 决定保留或回收虚拟屏。', 'Streaming from a virtual display. Sunshine decides when to remove it after switching back.')
              : active.some(d => d.isVirtual)
              ? text('已有虚拟屏，请在上方选择。', 'Select the existing virtual display above.')
              : inventory?.vddState === 'ready'
              ? text('保留主屏，重新连接到虚拟副屏。切回后，Sunshine 按主机设置保留或回收虚拟屏。', 'Keep the main display and reconnect to a virtual display. Sunshine decides when to remove it.')
              : text('主机未报告可用的虚拟显示驱动。请在基地版 Sunshine 检查驱动和服务模式。', 'No virtual display driver is ready. Check the Foundation driver and service mode.')}
          </p>
          {returnTarget ? (
            <Button type="button" size="sm" variant="outline" disabled={busy}
              onClick={() => select(returnTarget)}>{text('切回主屏', 'Return to primary')}</Button>
          ) : !virtual && config.displayId && (
            <Button type="button" size="sm" variant="outline" disabled={busy}
              onClick={() => select('')}>{text('切回默认屏幕', 'Return to default display')}</Button>
          )}
        </section>
      )}
      {inventory && <section className={section}>
        <strong className="font-medium">{text('同时使用独立扩展屏', 'Independent displays')}</strong>
        <p className="leading-relaxed text-muted-foreground">
          {fixed && peer
            ? text('首次打开会为此端口保存独立的主机配置并配对。确认两路采集不同屏幕后，在新窗口播放。', 'First use saves a separate host profile and pairs it. A new window opens after verifying distinct outputs.')
            : text('需要同一主机上的多个 Sunshine 实例分别固定采集不同屏幕。可单独添加并配对各端口，普通单端口只支持切屏。', 'Each Sunshine instance must capture a different fixed output. Add and pair each port separately. A single ordinary endpoint supports switching displays.')}
        </p>
        {fixed && peer && <Button type="button" variant="outline" size="sm" className="gap-1.5" disabled={busy || unconfirmed}
          onClick={async () => { if (await openPeer()) onClose(); }}>
          <Plus size={14} />{text('打开扩展屏', 'Open extension')} · {peer}
        </Button>}
      </section>}
    </div>
  );
}
