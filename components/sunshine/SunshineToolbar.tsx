import {
  Activity, ArrowDownLeft, Camera, ClipboardPaste, Ellipsis, Gamepad2, Keyboard, Eye, History, OctagonX,
  ChevronLeft, ChevronRight, FolderOpen, LoaderCircle, Maximize, Minimize, MonitorUp, MonitorCog, Power, RefreshCw,
  Shield, ShieldCheck, SlidersHorizontal, Usb, Video, Volume2, VolumeX, X,
} from 'lucide-react';
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import type { useSunshineDesktop } from '../../application/state/useSunshineDesktop';
import type { SunshineConfig } from '../../domain/sunshine';
import type { SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Switch } from '../ui/switch';
import { gameControls, ScalingSelect, SunshineSettings, type SessionOptionsGroup } from './SunshineSettings';
import { SunshineFolders } from './SunshineFolders';
import { SunshineUsb } from './SunshineUsb';
import { SunshineDisplaysPanel } from './SunshineDisplaysPanel';
import { SunshineDisplayStrip } from './SunshineDisplayStrip';
import { useSunshineDisplays } from './useSunshineDisplays';
import { useSunshineText } from './useSunshineText';

export type SunshinePanel = 'settings' | 'sound' | 'clipboard' | 'displays' | 'folders' | 'usb' | SessionOptionsGroup | null;

interface ToolbarProps {
  sessionId: string;
  desktop: ReturnType<typeof useSunshineDesktop>;
  onAudit: () => void;
  config: Required<SunshineConfig>;
  configure: (patch: SunshineConfig) => void;
  displays: { id: string; name: string }[];
  stats?: SunshineEvent;
  playing: boolean;
  reconfiguring?: boolean;
  reconnectSeconds?: number;
  onCancelReconnect?: () => void;
  fullscreen: boolean;
  detached: boolean;
  revealed: boolean;
  notice: string;
  panel: SunshinePanel;
  setPanel: (panel: ToolbarProps['panel']) => void;
  onHover: (hovering: boolean) => void;
  onFullscreen: () => void;
  onMove: () => void;
  onClose: () => void;
  onReconnect: () => void;
  onCommand: (command: 'ctrlAltDel' | 'screenshot' | 'paste' | 'release') => void;
}

function metric(value: number | undefined, unit: string, precision = 0) {
  return value == null || !Number.isFinite(value) ? '—' : value.toFixed(precision) + unit;
}

function StreamStatistics({ stats, onHide }: { stats?: SunshineEvent; onHide: () => void }) {
  const text = useSunshineText();
  return (
    <button
      type="button"
      data-sunshine-overlay=""
      aria-label={text('隐藏性能统计', 'Hide statistics')}
      onClick={onHide}
      className="absolute bottom-3 left-3 z-10 space-y-1 rounded-lg border border-white/15 bg-zinc-950 px-3 py-2 text-left font-mono text-[11px] tabular-nums text-zinc-100 shadow-lg"
    >
      <span className="flex items-center justify-between gap-4">
        <span>{stats?.width && stats.height ? `${stats.width} × ${stats.height}` : '—'}</span>
        <span>{stats?.codec} {stats?.hardware === true ? 'GPU' : stats?.hardware === false ? 'CPU' : ''}</span>
      </span>
      <span className="grid grid-cols-2 gap-x-5 gap-y-1">
        <span>{text('接收', 'Received')} {metric(stats?.receivedFps, ' FPS', 1)}</span>
        <span>{text('显示', 'Displayed')} {metric(stats?.fps, ' FPS', 1)}</span>
        <span>{text('网络', 'Network')} {metric(stats?.latency, ' ms')}</span>
        <span>{text('解码', 'Decode')} {metric(stats?.decodeMs, ' ms', 1)}</span>
        <span>{metric(stats?.bitrate, ' Mbps', 1)}</span>
        <span>{text('丢帧', 'Dropped')} {metric(stats?.loss, '%', 2)}</span>
      </span>
    </button>
  );
}

function Action({ label, icon, shortcut, onClick, destructive, disabled, next }: {
  label: string;
  icon: ReactNode;
  shortcut?: string;
  onClick: () => void;
  destructive?: boolean;
  disabled?: boolean;
  next?: boolean;
}) {
  return (
    <Button
      type="button" variant="ghost" size="sm"
      className={cn('h-auto min-h-8 w-full min-w-0 justify-start gap-2 whitespace-normal px-2 py-1.5 text-left text-xs [&>svg]:shrink-0', destructive && 'text-destructive hover:text-destructive')}
      disabled={disabled}
      onClick={onClick}
    >
      {icon} {label}
      {shortcut && <kbd className="ml-auto text-[10px] text-muted-foreground">{shortcut}</kbd>}
      {next && <ChevronRight className="ml-auto text-muted-foreground" size={13} />}
    </Button>
  );
}

export function SunshineToolbar({
  sessionId, desktop, onAudit, config, configure, displays, stats, playing, reconfiguring = false, fullscreen, detached, revealed, notice,
  panel, setPanel, onHover, onFullscreen, onMove, onClose, onReconnect, onCommand,
  reconnectSeconds, onCancelReconnect = onClose,
}: ToolbarProps) {
  const text = useSunshineText();
  const latency = stats?.latency;
  const muted = !config.audio || config.volume === 0;
  const fullscreenLabel = fullscreen ? text('退出全屏', 'Exit fullscreen') : text('全屏', 'Fullscreen');
  const soundLabel = text('音量', 'Volume');
  const statsLabel = text('性能统计', 'Statistics');
  const moreLabel = text('更多', 'More');
  const disconnectLabel = text('断开连接', 'Disconnect');
  const screenshotLabel = text('截图', 'Screenshot');
  const pasteLabel = text('键入剪贴板文本', 'Type clipboard text');
  const viewOnlyLabel = text('仅观看', 'View only');
  const cancelLabel = text('取消重连', 'Cancel reconnect');
  const titles = {
    settings: text('会话设置', 'Session options'), sound: soundLabel,
    clipboard: text('剪贴板', 'Clipboard'),
    displays: text('显示器和缩放', 'Displays and scaling'),
    folders: text('文件夹映射', 'Folder mapping'), usb: text('USB 设备映射', 'USB devices'),
    input: text('操控设置', 'Input settings'), video: text('画质设置', 'Video settings'),
    audio: text('音频设置', 'Audio settings'), options: text('高级设置', 'Advanced settings'),
  };
  const subpanel = !!panel && panel !== 'settings' && panel !== 'sound' && panel !== 'clipboard';
  const devices = panel === 'folders' || panel === 'usb' || panel === 'displays';
  const displayState = useSunshineDisplays(sessionId, playing, config.displayId, panel === 'displays');
  const gameLabel = text('游戏操控', 'Game controls');
  const inputDisabled = !playing || config.viewOnly;
  const iconButton = 'size-7 shrink-0 rounded-md';
  const keyboardFocus = '[&_button:focus-visible]:ring-2 [&_button:focus-visible]:ring-ring';
  const [displayMenuOpen, setDisplayMenuOpen] = useState(false);
  const showToolbar = playing || reconfiguring;
  const barVisible = !fullscreen || revealed || !!panel || displayMenuOpen || desktop.controlling || desktop.viewing || reconfiguring;
  const bar = useRef<HTMLDivElement>(null);
  const [panelTop, setPanelTop] = useState<number>();
  const menuChanged = (open: boolean) => {
    setDisplayMenuOpen(open);
    if (!open && fullscreen) onHover(!!bar.current?.matches(':hover'));
  };
  useLayoutEffect(() => {
    if (!playing) setDisplayMenuOpen(false);
    if (!panel || !bar.current) return;
    const target = bar.current;
    // The action row wraps on narrow split panes. Keep the panel below the
    // actual toolbar rather than covering the More and Back controls.
    const measure = () => setPanelTop(target.offsetTop + target.offsetHeight + 6);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(target);
    return () => observer.disconnect();
  }, [showToolbar, playing, panel, fullscreen]);
  const privacyLabel = desktop.blocked
    ? text('解除隐私锁，允许已授权的 AI 读屏和控制', 'Unlock AI screen reading and control')
    : text('开启隐私锁，禁止 AI 读屏和控制', 'Block AI screen reading and control');

  if (!showToolbar) {
    return fullscreen ? (
      <Button type="button" variant="ghost" size="sm" className="absolute right-2 top-2 z-10 gap-1"
        aria-label={fullscreenLabel} onClick={onFullscreen}>
        <Minimize size={15} /> {fullscreenLabel}
      </Button>
    ) : null;
  }

  return (
    <>
      <div
          ref={bar}
          data-sunshine-overlay=""
          data-section="sunshine-toolbar"
          style={barVisible ? undefined : { display: 'none' }}
          className={cn(
            'app-no-drag z-20 flex min-h-9 shrink-0 flex-wrap items-center gap-1 bg-background px-2 text-xs text-foreground select-none',
            keyboardFocus,
            fullscreen
              ? 'absolute left-1/2 top-2 w-max max-w-full -translate-x-1/2 rounded-2xl border border-border/70 px-3 shadow-xl'
              : 'w-full border-b border-border/60',
          )}
          onMouseEnter={() => onHover(true)}
          onMouseLeave={() => onHover(false)}
        >
          {reconfiguring ? (
            <div className="flex h-7 items-center gap-1 px-1 text-xs tabular-nums">
              <LoaderCircle size={14} className="animate-spin text-amber-500" />
              <span role="status">{text('重连中', 'Reconnecting')}</span>
              {reconnectSeconds !== undefined && <span role="timer" className="text-muted-foreground">
                {reconnectSeconds} {text('秒', 's')}
              </span>}
            </div>
          ) : <Button
            type="button" size="sm" variant="ghost"
            onClick={() => configure({ statistics: !config.statistics })}
            title={statsLabel} aria-label={statsLabel} aria-pressed={config.statistics}
            className={cn('h-7 gap-1.5 px-1.5 text-[11px] tabular-nums', config.statistics && 'bg-muted')}
          >
            <span className={cn('size-1.5 rounded-full',
              latency == null || latency < 50 ? 'bg-emerald-500' : latency < 100 ? 'bg-amber-500' : 'bg-red-500')} />
            {latency == null ? <Activity size={14} /> : metric(latency, ' ms')}
          </Button>}
          <div className="mx-0.5 hidden h-4 border-r border-border/70 @md:block" />
          <SunshineSettings key={playing ? 'ready' : 'waiting'} config={config} onChange={configure}
            disabled={!playing} inSession section="display" onDisplayMenuChange={menuChanged} />
          <div className="mx-1 hidden h-4 border-r border-border/70 @md:block" />
          <SunshineDisplayStrip displayState={displayState} configure={configure} playing={playing}
            detached={detached} onMove={onMove} onOpenPanel={() => setPanel('displays')} onOpenChange={menuChanged} />
          {playing && <div className="hidden items-center gap-2 @min-[64rem]:flex">
            <div className="mx-1 h-4 border-r border-border/70" />
            <ScalingSelect compact config={config} onChange={configure} onDisplayMenuChange={menuChanged} />
          </div>}
          <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-0.5">
            {reconfiguring && <Button type="button" variant="ghost" size="sm" className="h-7 gap-1 px-1.5 text-xs"
              title={cancelLabel} aria-label={cancelLabel} onClick={onCancelReconnect}>
              <X size={14} /> <span className="hidden @3xl:inline">{cancelLabel}</span>
            </Button>}
            {desktop.controlling ? (
              <Button type="button" variant="destructive" size="sm" className="h-7 gap-1 px-2 text-xs"
                onClick={desktop.stop} data-sunshine-stop-ai>
                <OctagonX size={14} />{text('停止 AI 控制', 'Stop AI')}
              </Button>
            ) : desktop.viewing && !desktop.blocked && (
              <span role="status" className="px-1.5 text-xs text-primary">{text('AI 已读屏', 'AI captured screen')}</span>
            )}
            <Button type="button" variant="ghost" size="icon" className={cn(iconButton, desktop.blocked && 'text-amber-500')}
              title={privacyLabel} aria-label={privacyLabel} aria-pressed={desktop.blocked} onClick={desktop.toggle}>
              {desktop.blocked ? <ShieldCheck size={15} /> : <Shield size={15} />}
            </Button>
            {playing && <div className="hidden items-center gap-0.5 @min-[46rem]:flex">
              <Button type="button" variant="ghost" size="icon"
                className={cn(iconButton, config.gameMode && !config.viewOnly && 'bg-primary/10 text-primary')}
                disabled={config.viewOnly} aria-label={gameLabel} aria-pressed={config.gameMode && !config.viewOnly}
                title={config.viewOnly ? viewOnlyLabel : config.gameMode
                  ? text('切换到办公操控', 'Switch to desktop controls')
                  : text('游戏操控 · Ctrl+Alt+Shift 释放键鼠', 'Game controls · Ctrl+Alt+Shift to release input')}
                onClick={() => configure(gameControls(!config.gameMode))}>
                <Gamepad2 size={16} />
              </Button>
              <Button type="button" variant="ghost" size="icon" className={iconButton} disabled={config.viewOnly}
                title={config.viewOnly ? viewOnlyLabel : titles.clipboard} aria-label={titles.clipboard}
                aria-expanded={panel === 'clipboard'} onClick={() => setPanel(panel === 'clipboard' ? null : 'clipboard')}>
                <ClipboardPaste size={15} />
              </Button>
              <Button type="button" variant="ghost" size="icon" className={iconButton}
                title={screenshotLabel} aria-label={screenshotLabel} onClick={() => onCommand('screenshot')}>
                <Camera size={15} />
              </Button>
            </div>}
            <Button type="button" variant="ghost" size="icon" disabled={!playing}
              className={cn(iconButton, config.viewOnly && 'w-auto gap-1 bg-primary/10 px-1.5 text-xs text-primary')}
              title={config.viewOnly ? text('退出仅观看', 'Exit view only') : viewOnlyLabel}
              aria-label={viewOnlyLabel} aria-pressed={config.viewOnly}
              onClick={() => { if (panel === 'clipboard') setPanel(null); configure({ viewOnly: !config.viewOnly }); }}>
              <Eye size={15} />{config.viewOnly && <span className="hidden @min-[68rem]:inline">{viewOnlyLabel}</span>}
            </Button>
            <Button
              type="button" variant="ghost" size="icon" className={iconButton}
              disabled={!playing}
              title={soundLabel} aria-label={soundLabel} aria-expanded={panel === 'sound'}
              onClick={() => setPanel(panel === 'sound' ? null : 'sound')}
            >
              {muted ? <VolumeX size={15} /> : <Volume2 size={15} />}
            </Button>
            <Button
              type="button" variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-xs"
              title={`${fullscreenLabel} (F11)`} aria-label={fullscreenLabel} onClick={onFullscreen}
            >
              {fullscreen ? <Minimize size={15} /> : <Maximize size={15} />}
              <span className="hidden @min-[72rem]:inline">{fullscreenLabel}</span>
            </Button>
            <Button
              type="button" variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-xs"
              title={`${moreLabel} (F8)`} aria-label={moreLabel}
              aria-expanded={panel === 'settings' || subpanel} onClick={() => setPanel(panel === 'settings' || subpanel ? null : 'settings')}
            >
              <Ellipsis size={16} /><span className="hidden @min-[72rem]:inline">{moreLabel}</span>
            </Button>
            {!reconfiguring && (
              <Button
                type="button" variant="ghost" size="icon"
                className={cn(iconButton, 'text-muted-foreground hover:bg-destructive/10 hover:text-destructive')}
                title={disconnectLabel} aria-label={disconnectLabel} onClick={onClose}
              >
                <Power size={13} />
              </Button>
            )}
          </div>
      </div>
      {panel && (
        <section
          key={panel}
          data-sunshine-overlay=""
          style={panelTop ? { top: panelTop, maxHeight: 'calc(100% - ' + (panelTop + 8) + 'px)' } : undefined}
          aria-label={panel === 'settings' ? moreLabel : titles[panel]}
          className={cn(
            'app-no-drag absolute right-2 top-11 z-30 max-h-[calc(100%-3.5rem)] max-w-[calc(100%-1rem)] overflow-y-auto overscroll-contain rounded-xl border border-border bg-popover text-popover-foreground shadow-xl',
            keyboardFocus,
            fullscreen && 'top-14 max-h-[calc(100%-4rem)]',
            devices ? 'w-[406px]' : panel === 'sound' || panel === 'clipboard' ? 'w-64' : 'w-[324px]',
          )}
        >
          <header className="sticky top-0 z-10 flex items-center justify-between border-b border-border/60 bg-popover px-3 py-2">
            <div className="flex items-center gap-1 text-sm font-medium">
              {subpanel && <Button type="button" variant="ghost" size="icon" className={iconButton}
                aria-label={text('返回会话设置', 'Back to session options')} onClick={() => setPanel('settings')}>
                <ChevronLeft size={15} />
              </Button>}
              {titles[panel]}
            </div>
            <Button type="button" variant="ghost" size="icon" className={iconButton}
              aria-label={text('关闭', 'Close')} onClick={() => setPanel(null)}>
              <X size={14} />
            </Button>
          </header>
          {devices ? (
            <div inert={!playing} aria-busy={!playing} className={cn(!playing && 'opacity-60')}>
              {/* A reconnect can keep the same session ID but revokes USB links
                  and share access. Drop pending confirmations and stale listings. */}
              {!playing && panel !== 'displays' ? (
                <p role="status" className="p-3 text-xs text-muted-foreground">
                  {text('恢复串流后将重新检查映射状态。', 'Mappings will be checked when the stream resumes.')}
                </p>
              ) : panel === 'folders' ? <SunshineFolders sessionId={sessionId} />
                : panel === 'usb' ? <SunshineUsb sessionId={sessionId} />
                : <SunshineDisplaysPanel displayState={displayState} config={config} configure={configure} paused={!playing} stats={stats}
                  onClose={() => setPanel(null)} />}
            </div>
          ) : panel === 'clipboard' ? (
            <div className="space-y-1 p-2">
              <Action disabled={inputDisabled} icon={<ClipboardPaste size={14} />} label={pasteLabel}
                onClick={() => onCommand('paste')} />
              <label className="flex items-center justify-between gap-2 px-2 py-1 text-xs">
                {text('剪贴板同步', 'Sync clipboard')}
                <Switch checked={config.clipboard} disabled={inputDisabled}
                  aria-label={text('剪贴板同步', 'Sync clipboard')} onCheckedChange={clipboard => configure({ clipboard })} />
              </label>
            </div>
          ) : panel === 'sound' ? (
            <div className="flex items-center gap-2 p-3">
              <Button type="button" size="icon" variant="ghost" className={iconButton}
                disabled={!playing} aria-label={muted ? text('取消静音', 'Unmute') : text('静音', 'Mute')}
                onClick={() => configure({ audio: muted, volume: config.volume || 50 })}>
                {muted ? <VolumeX size={16} /> : <Volume2 size={16} />}
              </Button>
              <input type="range" min={0} max={100} className="min-w-0 flex-1 accent-primary"
                disabled={!playing} aria-label={soundLabel} value={muted ? 0 : config.volume}
                onChange={event => configure({ audio: true, volume: Number(event.target.value) })} />
              <span className="w-10 text-right text-xs tabular-nums">{muted ? 0 : config.volume}%</span>
            </div>
          ) : panel !== 'settings' ? (
            <div inert={!playing} aria-busy={!playing} className={cn('p-3', !playing && 'opacity-60')}>
              {/* Portaled pickers sit outside the inert panel. Discard them on a stream transition. */}
              <SunshineSettings key={playing ? 'ready' : 'waiting'} config={config} onChange={configure}
                inSession section="advanced" group={panel} displays={displays} />
            </div>
          ) : (
            <>
              <div className="space-y-0.5 border-b border-border/60 p-2">
                <Action disabled={!playing} icon={detached ? <ArrowDownLeft size={14} /> : <MonitorUp size={14} />}
                  label={detached ? text('合并到主窗口', 'Return to main window') : text('移动到独立窗口', 'Move to new window')} onClick={onMove} />
                <Action disabled={!playing} icon={<MonitorCog size={14} />} label={titles.displays} next onClick={() => setPanel('displays')} />
                <Action disabled={!playing} icon={<FolderOpen size={14} />} label={titles.folders} next onClick={() => setPanel('folders')} />
                {!usesSunshineWebInput() && <Action disabled={!playing} icon={<Usb size={14} />} label={titles.usb} next onClick={() => setPanel('usb')} />}
                <Action icon={<History size={14} />} label={text('AI 操作记录', 'AI activity')} onClick={onAudit} />
              </div>
              <div className="space-y-0.5 border-b border-border/60 p-2">
                <Action disabled={inputDisabled} icon={<Keyboard size={14} />} label={text('释放键鼠', 'Release input')}
                  shortcut="Ctrl+Alt+Shift" onClick={() => onCommand('release')} />
                <Action disabled={inputDisabled} icon={<Keyboard size={14} />} label={text('发送 Ctrl+Alt+Del', 'Send Ctrl+Alt+Del')}
                  onClick={() => onCommand('ctrlAltDel')} />
                <Action disabled={inputDisabled} icon={<ClipboardPaste size={14} />} label={pasteLabel}
                  onClick={() => onCommand('paste')} />
                <Action disabled={!playing} icon={<Camera size={14} />} label={screenshotLabel} onClick={() => onCommand('screenshot')} />
              </div>
              <div className="space-y-0.5 p-2">
                <Action disabled={!playing} icon={<Gamepad2 size={14} />} label={titles.input} next onClick={() => setPanel('input')} />
                <Action disabled={!playing} icon={<Video size={14} />} label={titles.video} next onClick={() => setPanel('video')} />
                <Action disabled={!playing} icon={<Volume2 size={14} />} label={titles.audio} next onClick={() => setPanel('audio')} />
                <Action disabled={!playing} icon={<SlidersHorizontal size={14} />} label={titles.options} next onClick={() => setPanel('options')} />
              </div>
              <footer className="sticky bottom-0 flex items-center gap-1 border-t border-border/60 bg-popover p-2">
                <Action disabled={!playing} icon={<RefreshCw size={14} />} label={text('重新连接', 'Reconnect')} onClick={onReconnect} />
                <Action icon={<Power size={14} />} label={disconnectLabel} destructive onClick={onClose} />
              </footer>
            </>
          )}
        </section>
      )}
      {playing && config.statistics && <StreamStatistics stats={stats} onHide={() => configure({ statistics: false })} />}
      {playing && notice && (
        <div data-sunshine-overlay="" role="status"
          className="absolute bottom-4 left-1/2 z-10 max-w-[80%] -translate-x-1/2 rounded-lg border border-white/15 bg-zinc-950 px-3 py-2 text-xs text-white shadow-lg">
          {notice}
        </div>
      )}
    </>
  );
}
