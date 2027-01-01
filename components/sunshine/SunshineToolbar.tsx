import {
  Activity, AppWindow, ArrowDownLeft, Camera, ClipboardPaste, Ellipsis, Gamepad2, Keyboard, Eye, History, OctagonX,
  ChevronLeft, ChevronRight, FolderOpen, LoaderCircle, Maximize, Minimize, MonitorUp, MonitorCog, Power, RefreshCw,
  Mouse, Pin, PinOff, Shield, ShieldCheck, SlidersHorizontal, Usb, Video, Volume2, VolumeX, X,
} from 'lucide-react';
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import type { useSunshineDesktop } from '../../application/state/useSunshineDesktop';
import type { SunshineConfig } from '../../domain/sunshine';
import { isGameWindow, type DesktopSurface } from '../../domain/desktopSurfaces';
import type { DisplayLayout, LayoutRequest, NativeShortcut, Transfer, TransferRequest, WindowAction } from '../../domain/nativeWorkspace';
import { clipboardSyncDirections } from '../../domain/nativeGrants';
import { desktopCapabilities } from '../../domain/protocols/desktopCapabilities';
import type { NativePermissions, SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Switch } from '../ui/switch';
import type { PowerEvent, PowerRequest } from '../../domain/nativePower';
import { DesktopPower } from '../host/DesktopPower';
import { NativeDesktopPreferences } from '../host/NativeDesktopPreferences';
import { DesktopSurfacePicker } from '../host/DesktopSurfacePicker';
import { NativeTransfers } from '../host/NativeTransfers';
import type { NativeTransferControls } from '../../application/state/useNativeTransfers';
import { HostCover } from '../host/HostCover';
import { NativeDisplayLayout } from '../host/NativeDisplayLayout';
import { gameControls, ScalingSelect, SunshineSettings, type SessionOptionsGroup } from './SunshineSettings';
import { SunshineFolders } from './SunshineFolders';
import { SunshineUsb } from './SunshineUsb';
import { SunshineDisplaysPanel } from './SunshineDisplaysPanel';
import { SunshineDisplayStrip } from './SunshineDisplayStrip';
import { SunshineSelect } from './SunshineSelect';
import { useSunshineDisplays } from './useSunshineDisplays';
import { releaseShortcut, useSunshineText } from './useSunshineText';
import { SunshineWaitingBar, SunshineWindowControls } from './SunshineWindowControls';

export type SunshinePanel = 'settings' | 'sound' | 'clipboard' | 'displays' | 'surfaces' | 'folders' | 'usb'
  | 'power' | 'nativeLayout' | 'privacy' | 'transfers' | 'shortcuts' | 'closeWindow' | SessionOptionsGroup | null;

interface ToolbarProps {
  application?: boolean;
  native?: NativePermissions;
  macHost?: boolean;
  nativePreferences?: Required<SunshineConfig>;
  nativeCapabilities?: readonly string[];
  surfaces?: readonly DesktopSurface[];
  surfaceFeatures?: readonly string[];
  currentSurfaceId?: string;
  nativePeerId?: string;
  windowPlacement?: ReactNode;
  windowMinimized?: boolean;
  onOpenSurface?: (id: string, newInstance?: boolean) => Promise<void>;
  onWindowAction?: (action: WindowAction) => void;
  onShortcut?: (chord: NativeShortcut) => void;
  nativePower?: PowerEvent;
  onNativePower?: (request: PowerRequest) => Promise<void>;
  nativeLayout?: DisplayLayout;
  nativeLayoutKey?: string;
  onNativeLayout?: (request: LayoutRequest) => Promise<void>;
  nativeTransfers?: Transfer[];
  transferControls?: NativeTransferControls;
  pasteKind?: Transfer['kind'];
  onNativeTransfer?: (request: TransferRequest) => Promise<void>;
  onNativeMicrophone?: (enabled: boolean) => void;
  onRefreshSurfaces?: () => Promise<void>;
  sessionId: string;
  hostLabel?: string;
  desktop: ReturnType<typeof useSunshineDesktop>;
  onAudit: () => void;
  config: Required<SunshineConfig>;
  configure: (patch: SunshineConfig, intent?: 'mute') => void;
  displays: { id: string; name: string; width?: number; height?: number; primary?: boolean }[];
  selectedDisplay?: string;
  onSelectDisplay?: (id: string) => void;
  stats?: SunshineEvent;
  playing: boolean;
  reconfiguring?: boolean;
  reconnectSeconds?: number;
  onCancelReconnect?: () => void;
  fullscreen: boolean;
  detached: boolean;
  revealed: boolean;
  pointerLocked?: boolean;
  notice: string;
  panel: SunshinePanel;
  setPanel: (panel: ToolbarProps['panel']) => void;
  onHover: (hovering: boolean) => void;
  onFullscreen: () => void;
  onMove: () => void;
  onOpenApps?: () => void;
  onClose: () => void;
  onReconnect: () => void;
  onCommand: (command: 'ctrlAltDel' | 'screenshot' | 'paste' | 'release') => void;
}

function metric(value: number | null | undefined, unit: string, precision = 0) {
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
      className="absolute bottom-3 left-3 z-10 space-y-1 rounded-lg border border-white/15 bg-zinc-950 px-3 py-2 text-left font-mono text-[11px] tabular-nums text-zinc-100"
    >
      <span className="flex items-center justify-between gap-4">
        <span>{stats?.width && stats.height ? `${stats.width} × ${stats.height}` : '—'}</span>
        <span>{stats?.codec} {stats?.hardware === true ? 'GPU' : stats?.hardware === false ? 'CPU' : ''}</span>
      </span>
      <span className="grid grid-cols-2 gap-x-5 gap-y-1">
        {stats?.decodedFps != null ? <>
          {stats.receivedFps != null && <span>{text('接收', 'Received')} {metric(stats.receivedFps, ' FPS', 1)}</span>}
          <span>{text('解码帧率', 'Decoded')} {metric(stats.decodedFps, ' FPS', 1)}</span>
          <span>{text('提交帧率', 'Submitted')} {metric(stats.submittedFps, ' FPS', 1)}</span>
          {stats.renderedFps != null && <span>{text('呈现帧率', 'Rendered')} {metric(stats.renderedFps, ' FPS', 1)}</span>}
          {stats.rendererDrops != null && <span>{text('渲染丢帧', 'Renderer drops')} {stats.rendererDrops}</span>}
        </> : <>
          <span>{text('接收', 'Received')} {metric(stats?.receivedFps, ' FPS', 1)}</span>
          <span>{text('显示', 'Displayed')} {metric(stats?.fps, ' FPS', 1)}</span>
        </>}
        <span>{text('网络', 'Network')} {metric(stats?.latency, ' ms')}</span>
        <span>{text('解码', 'Decode')} {metric(stats?.decodeMs, ' ms', 1)}</span>
        {(stats?.captureMs != null || stats?.encodeMs != null) && <>
          <span>{text('主机采集', 'Capture')} {metric(stats?.captureMs, ' ms', 1)}</span>
          <span>{text('主机编码', 'Encode')} {metric(stats?.encodeMs, ' ms', 1)}</span>
        </>}
        <span>{text('实收', 'Actual')} {metric(stats?.bitrate, ' Mbps', 1)}</span>
        {stats?.videoGapPct != null
          ? <span>{text('缺帧', 'Frame gaps')} {metric(stats.videoGapPct, '%', 2)}</span>
          : <span>{text('丢帧', 'Dropped')} {metric(stats?.loss, '%', 2)}</span>}
        <span>{text('目标', 'Target')} {metric(stats?.targetBitrate, ' Mbps', 1)}</span>
        {!!stats?.hostMaxBitrate && <span>{text('主机上限', 'Host cap')} {metric(stats.hostMaxBitrate, ' Mbps', 1)}</span>}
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

function NativeAccessNotice({ grant, preferences, capabilities }: {
  grant: NativePermissions;
  preferences?: Required<SunshineConfig>;
  capabilities?: readonly string[];
}) {
  const text = useSunshineText();
  const input = !grant.input && (!capabilities || capabilities.includes('input'));
  const audio = !grant.sound && (!capabilities || capabilities.includes('audio'));
  if (!input && !audio) return null;
  const missing = input && audio ? text('键鼠和声音', 'Keyboard, mouse and audio')
    : input ? text('键鼠', 'Keyboard and mouse') : text('声音', 'Audio');
  const enableInput = input && preferences?.viewOnly;
  const enableAudio = audio && preferences?.audio === false;
  const setting = enableInput && enableAudio ? text('键鼠控制和远端声音', 'keyboard, mouse and audio')
    : enableInput ? text('「允许键鼠控制」', '“Allow keyboard and mouse”')
      : enableAudio ? text('「允许播放远端声音」', '“Allow remote audio”') : undefined;
  // A local preference may account for only one of two missing grants.
  const hostOnly = preferences && input && audio && !!enableInput !== !!enableAudio
    ? enableInput ? text('声音', 'audio') : text('键鼠', 'keyboard and mouse')
    : undefined;
  const hint = hostOnly
    ? text(`在下方「下次连接」开启${setting}。重连时请对方同时允许${hostOnly}。`,
      `Enable ${setting} under Next connection. When reconnecting, ask the host to also allow ${hostOnly}.`)
    : setting
    ? text(`在下方「下次连接」开启${setting}，再重新连接并请对方允许。`,
      `Enable ${setting} under Next connection, then reconnect and ask the host to allow access.`)
    : !preferences
      ? text(`在本机「连接偏好」检查${missing}设置，重新连接时请对方允许。`,
        `Check ${missing.toLowerCase()} in Connection preferences and ask the host to allow access when reconnecting.`)
      : text(`重连时请对方允许${missing}。如已配对，请对方检查「设置 → 被控端 → 已配对设备」。`,
        `Ask the host to allow ${missing.toLowerCase()} when reconnecting. If paired, check Settings → Host → Paired devices on the host.`);
  return <div className="space-y-1 border-b border-border/60 p-3 text-xs">
    <p className="font-medium">{text(`本次未授权${missing}`, `${missing} access not granted`)}</p>
    <p className="text-muted-foreground">{hint}</p>
  </div>;
}

export function SunshineToolbar({
  sessionId, application, hostLabel = 'Sunshine', desktop, onAudit, config, configure, displays, stats, playing, reconfiguring = false, fullscreen, detached, revealed, notice,
  panel, setPanel, onHover, onFullscreen, onMove, onOpenApps, onClose, onReconnect, onCommand,
  reconnectSeconds, onCancelReconnect = onClose, native, macHost, nativePreferences, nativeCapabilities, selectedDisplay, onSelectDisplay,
  surfaces, surfaceFeatures, currentSurfaceId, nativePeerId, windowPlacement, windowMinimized, onOpenSurface, onRefreshSurfaces, onWindowAction, onShortcut,
  nativePower, onNativePower, nativeLayout, nativeLayoutKey, onNativeLayout, nativeTransfers, onNativeTransfer, onNativeMicrophone,
  transferControls, pasteKind, pointerLocked,
}: ToolbarProps) {
  const text = useSunshineText();
  const latency = stats?.latency;
  const lastAudible = useRef(50);
  useLayoutEffect(() => {
    if (config.volume > 0) lastAudible.current = config.volume;
  }, [config.volume]);
  const muted = !config.audio || config.volume === 0;
  const output = playing ? stats?.audioOutput : undefined;
  const audioIssue = !muted && (output?.state === 'unavailable' || output?.state === 'decodeError');
  const outputLabel = muted ? text('已静音', 'Muted') : output && {
    waiting: text('等待远端音频', 'Waiting for remote audio'),
    playing: text('正在输出声音', 'Playing audio'),
    silent: text('当前没有声音信号', 'No sound signal'),
    unavailable: text('本机输出不可用，正在重试', 'Local output unavailable. Retrying…'),
    decodeError: text('远端音频解码失败', 'Remote audio decoding failed'),
  }[output.state];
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
    surfaces: text('屏幕与应用', 'Displays and apps'),
    transfers: text('文件与图片', 'Files and images'),
    privacy: text('隐私与控制', 'Privacy and control'),
    power: text('电源管理', 'Power'),
    nativeLayout: text('屏幕布局', 'Screen layout'),
    closeWindow: text('关闭远端窗口？', 'Close remote window?'),
    shortcuts: text('发送快捷键', 'Send shortcut'),
    folders: text('文件夹映射', 'Folder mapping'), usb: text('USB 设备映射', 'USB devices'),
    input: text('操控设置', 'Input settings'), video: text('画质设置', 'Video settings'),
    audio: text('音频设置', 'Audio settings'), options: text('高级设置', 'Advanced settings'),
  };
  const subpanel = !!panel && panel !== 'settings' && panel !== 'sound' && panel !== 'clipboard';
  const devices = panel === 'folders' || panel === 'usb' || panel === 'displays';
  const tools = desktopCapabilities(native ? 'native' : 'sunshine', {
    grant: native, childView: !!currentSurfaceId, hasInventory: surfaces !== undefined,
    features: surfaceFeatures, webInput: usesSunshineWebInput(),
  });
  const displayState = useSunshineDisplays(sessionId, playing && tools.displayManager, config.displayId, panel === 'displays');
  const { input: canControl, sound: canHear, assistant: canAssist, clipboard: hasClipboardAccess } = tools;
  const sessionMic = tools.microphone && (!!native || usesSunshineWebInput());
  const syncDirections = native && clipboardSyncDirections(config.extra, native.extra);
  const canOpenView = tools.independentViews && playing && !!onOpenSurface && !!onRefreshSurfaces;
  // Only the main desktop exposes the next-connection preferences. A catalog
  // requests apps separately, even if the saved desktop preference is off.
  const appAccessOff = nativePreferences && nativeCapabilities?.includes('applications')
    && !nativePreferences.extra?.applications;
  const canManageWindow = tools.windowActions && !windowMinimized && surfaces?.some(s => s.id === currentSurfaceId && s.kind !== 'display');
  const desktopTarget = !currentSurfaceId || surfaces?.some(s => s.id === currentSurfaceId && s.kind === 'display');
  // A minimized Mac stream has no WebKit input surface or edge hotspot.
  // Keep local controls reachable without dispatching keys to a hidden app.
  const macMinimized = !!windowMinimized && usesSunshineWebInput();
  const inputDisabled = !playing || config.viewOnly || macMinimized;
  const canSendKeys = (!!native || usesSunshineWebInput()) && !!onShortcut && canControl && !inputDisabled;
  const canTransfer = tools.nativeTransfers && playing && !!onNativeTransfer;
  const showPower = !!native && !currentSurfaceId && playing && !!onNativePower
    && (nativeCapabilities?.includes('power') === true || surfaceFeatures?.includes('power') === true);
  const protectedDesktop = nativeLayout?.curtain || nativeLayout?.screens.some(screen => screen.private);
  const canPower = showPower && native?.input && native.extra?.power && (nativePower?.state === 'pending'
    || (!config.viewOnly && !protectedDesktop && surfaceFeatures?.includes('power')));
  const canArrange = tools.nativeDisplays && !config.viewOnly && playing && !!onNativeLayout && !!nativeLayoutKey;
  const incoming = canTransfer && nativeTransfers?.some(item => item.incoming && item.state === 'offered');
  const activeTransfer = nativeTransfers?.find(item => ['sending', 'receiving', 'paused', 'offered', 'preparing', 'resuming'].includes(item.state));
  const preparing = transferControls?.task;
  const transferLabel = incoming ? text('待接收', 'Incoming')
    : preparing && preparing.phase !== 'request' ? text('准备发送', 'Preparing') +
      (preparing.phase === 'stage' ? ' ' + preparing.progress + '%' : '…')
    : activeTransfer?.state === 'offered' ? text('待对方接收', 'Awaiting acceptance')
    : activeTransfer?.state === 'paused' ? text('已暂停', 'Paused')
    : activeTransfer ? text('传输中', 'Transferring') +
      (activeTransfer.size > 0 ? ' ' + Math.floor(activeTransfer.done / activeTransfer.size * 100) + '%' : '')
    : transferControls?.error || nativeTransfers?.some(item => item.state === 'failed')
      ? text('查看传输', 'Review transfer')
    : undefined;
  useLayoutEffect(() => {
    if ((!canOpenView && panel === 'surfaces') || (!tools.displayManager && panel === 'displays')
      || (!canManageWindow && panel === 'closeWindow') || (!canTransfer && panel === 'transfers')
      || (!canSendKeys && panel === 'shortcuts')
      || (!showPower && panel === 'power')
      || (!canArrange && panel === 'nativeLayout') || (!tools.nativeCurtain && panel === 'privacy')
      || (!tools.folders && panel === 'folders') || (!tools.usb && panel === 'usb')
      || (!canControl && panel === 'input') || (!canHear && (panel === 'sound' || panel === 'audio'))
      || (!hasClipboardAccess && panel === 'clipboard')) setPanel(null);
  }, [showPower, tools.nativeCurtain, canSendKeys, canManageWindow, canOpenView, canArrange, canTransfer, tools.displayManager, tools.folders, tools.usb, canControl, canHear, hasClipboardAccess, panel, setPanel]);
  const gameLabel = text('游戏操控', 'Game controls');
  const lockLabel = text('锁定鼠标', 'Lock mouse');
  const waitingForLock = pointerLocked === false && config.lockMouse && !config.viewOnly;
  const gamePaused = !native && waitingForLock && config.gameMode;
  const clipboardDisabled = !playing || (!native && config.viewOnly);
  const iconButton = 'size-7 shrink-0 rounded-md';
  const keyboardFocus = '[&_button:focus-visible]:ring-2 [&_button:focus-visible]:ring-ring';
  const [displayMenuOpen, setDisplayMenuOpen] = useState(false);
  const showToolbar = playing || reconfiguring;
  const windowed = detached && !fullscreen;
  const floating = fullscreen || detached;
  const immersive = application && native && floating;
  const pinKey = fullscreen ? 'toolbarPinned' : 'windowToolbarPinned';
  const pinned = config[pinKey];
  const pinLabel = pinned ? text('自动隐藏工具栏', 'Auto-hide toolbar') : text('固定工具栏', 'Pin toolbar');
  const barVisible = !floating || pinned || revealed || macMinimized || !!panel || displayMenuOpen || desktop.controlling
    || desktop.viewing || reconfiguring || !!incoming;
  const bar = useRef<HTMLDivElement>(null);
  const popup = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const node = popup.current;
    if (!panel || !node) return;
    // Return focus from the native player so Esc can close the panel.
    node.focus({ preventScroll: true });
    const dismiss = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Element) || node.contains(target)) return;
      // Nested selectors and dialogs are portaled outside the panel.
      if (target.closest('[data-sunshine-select], [data-sunshine-display-menu], [data-radix-popper-content-wrapper], [role="dialog"], [role="alertdialog"]')) return;
      if (bar.current?.contains(target) && target.closest('[data-sunshine-panel-toggle]')) return;
      const field = document.activeElement;
      if (field instanceof HTMLInputElement && field.type === 'number' && node.contains(field)) field.blur();
      // macOS hit-tests the video in the WebView. Windows consumes the
      // native mouse-down and sends the equivalent "focus" action.
      if (target.closest('[data-section="sunshine-video"]')) {
        event.preventDefault();
        event.stopPropagation();
      }
      setPanel(null);
    };
    // WebView2 can lose focus to the native video without receiving a DOM
    // pointer event. Allow the player to consume the click before re-enabling
    // input. Keep device transfers and native file pickers alive.
    let frame = 0;
    const blur = () => {
      if (frame || devices || panel === 'transfers' || usesSunshineWebInput()) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        if (!document.hasFocus() && !document.querySelector(
          '[aria-modal="true"], [data-sunshine-select][role="listbox"], [data-sunshine-display-menu][data-state="open"]',
        )) setPanel(null);
      });
    };
    document.addEventListener('pointerdown', dismiss, true);
    window.addEventListener('blur', blur);
    return () => {
      if (frame) cancelAnimationFrame(frame);
      document.removeEventListener('pointerdown', dismiss, true);
      window.removeEventListener('blur', blur);
    };
  }, [devices, panel, setPanel, showToolbar]);
  const [panelTop, setPanelTop] = useState<number>();
  const menuChanged = (open: boolean) => {
    setDisplayMenuOpen(open);
    if (!open && floating) onHover(!!bar.current?.matches(':hover'));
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
    if (windowed) return <SunshineWaitingBar title={hostLabel} onClose={onClose} />;
    return fullscreen ? (
      <Button type="button" variant="ghost" size="sm" className="absolute right-2 top-2 z-20 gap-1"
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
            'z-20 flex min-h-9 shrink-0 flex-wrap items-center gap-1 bg-background px-2 text-xs text-foreground select-none',
            windowed ? 'app-drag' : 'app-no-drag',
            keyboardFocus,
            immersive && !pinned
              ? 'absolute left-1/2 top-1.5 w-max max-w-[calc(100%-1rem)] -translate-x-1/2 rounded-xl border border-border/70 shadow-md'
              : windowed && !pinned
              ? 'absolute inset-x-2 top-2 min-h-10 rounded-xl border border-border/70'
              : fullscreen
              ? 'absolute left-1/2 top-2 w-max max-w-full -translate-x-1/2 rounded-2xl border border-border/70 px-3'
              : 'w-full border-b border-border/60',
          )}
          onMouseEnter={() => onHover(true)}
          onMouseLeave={() => onHover(false)}
        >
          {windowed && <div className="app-drag flex h-8 min-w-7 items-center gap-1.5 px-1" title={hostLabel}>
            <span aria-hidden className="pointer-events-none h-3 w-1.5 border-x-2 border-muted-foreground/40" />
            <bdi className={immersive ? 'max-w-32 truncate font-medium' : 'hidden max-w-48 truncate font-medium @min-[78rem]:block'}>{hostLabel}</bdi>
          </div>}
          {reconfiguring ? (
            <div className="flex h-7 items-center gap-1 px-1 text-xs tabular-nums">
              <LoaderCircle size={14} className="animate-spin text-amber-500" />
              <span role="status">{text('重连中', 'Reconnecting')}</span>
              {reconnectSeconds !== undefined && <span role="timer" className="text-muted-foreground">
                {reconnectSeconds} {text('秒', 's')}
              </span>}
            </div>
          ) : immersive ? null : <Button
            type="button" size="sm" variant="ghost"
            onClick={() => configure({ statistics: !config.statistics })}
            title={statsLabel} aria-label={statsLabel} aria-pressed={config.statistics}
            className={cn('h-7 gap-1.5 px-1.5 text-[11px] tabular-nums', config.statistics && 'bg-muted')}
          >
            <span className={cn('size-1.5 rounded-full',
              latency == null || latency < 50 ? 'bg-emerald-500' : latency < 100 ? 'bg-amber-500' : 'bg-red-500')} />
            {latency == null ? <Activity size={14} /> : metric(latency, ' ms')}
          </Button>}
          {!immersive && <div className={windowed ? 'hidden @min-[56rem]:contents' : 'contents'}>
            <div className="mx-0.5 hidden h-4 border-r border-border/70 @md:block" />
            <SunshineSettings native={native} macHost={macHost} child={!!currentSurfaceId} application={application} key={playing ? 'ready' : 'waiting'} config={config} onChange={configure}
              receivedSize={playing && stats?.width && stats.height ? `${stats.width}×${stats.height}` : undefined}
              requestedFps={playing ? stats?.requestedFps : undefined}
              disabled={!playing} inSession section="display" onDisplayMenuChange={menuChanged} />
          </div>}
          {tools.switchDisplay && selectedDisplay && displays.length > 1 && onSelectDisplay && (
            <SunshineSelect label={text('切换显示器', 'Switch display')} value={selectedDisplay}
              disabled={!playing} onOpenChange={menuChanged} onChange={onSelectDisplay}
              options={displays.map(d => [d.id,
                text(`屏幕 ${d.id}${d.primary ? '（主屏）' : ''}`, `Screen ${d.id}${d.primary ? ' (Primary)' : ''}`)
                + (d.width && d.height ? ` · ${d.width}×${d.height}` : '')] as const)} />
          )}
          {canOpenView && <Button type="button" variant="ghost" size="sm"
            className="hidden h-7 gap-1 px-1.5 text-xs @min-[46rem]:flex" data-sunshine-panel-toggle
            aria-expanded={panel === 'surfaces'} title={titles.surfaces} aria-label={titles.surfaces}
            onClick={() => setPanel(panel === 'surfaces' ? null : 'surfaces')}>
            <AppWindow size={15} /><span className="hidden @min-[68rem]:inline">{titles.surfaces}</span>
          </Button>}
          {tools.displayManager && <>
            <div className="mx-1 hidden h-4 border-r border-border/70 @md:block" />
            <SunshineDisplayStrip displayState={displayState} configure={configure} playing={playing}
              detached={detached} onMove={onMove} onOpenPanel={() => setPanel('displays')} onOpenChange={menuChanged} />
          </>}
          {!immersive && playing && <div className={cn("hidden items-center gap-2", windowed ? "@min-[68rem]:flex" : "@min-[64rem]:flex")}>
            <div className="mx-1 h-4 border-r border-border/70" />
            <ScalingSelect compact config={config} onChange={configure} onDisplayMenuChange={menuChanged} />
          </div>}
          <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-0.5">
            {reconfiguring && <Button type="button" variant="ghost" size="sm" className="h-7 gap-1 px-1.5 text-xs"
              title={cancelLabel} aria-label={cancelLabel} onClick={onCancelReconnect}>
              <X size={14} /> <span className="hidden @3xl:inline">{cancelLabel}</span>
            </Button>}
            {canTransfer && transferLabel && <Button type="button" size="sm" data-sunshine-panel-toggle
              variant={incoming ? 'default' : 'outline'} aria-expanded={panel === 'transfers'}
              className="h-7 gap-1 text-xs" onClick={() => setPanel(panel === 'transfers' ? null : 'transfers')}>
              <FolderOpen size={14} />{transferLabel}
            </Button>}
            {sessionMic && config.microphone && onNativeMicrophone &&
              <Button type="button" size="sm" variant="destructive" className="h-7 text-xs" data-sunshine-panel-toggle
                onClick={() => onNativeMicrophone(false)}>{text('关闭麦克风', 'Mute mic')}</Button>}
            {desktop.controlling ? (
              <Button type="button" variant="destructive" size="sm" className="h-7 gap-1 px-2 text-xs"
                onClick={desktop.stop} data-sunshine-stop-ai>
                <OctagonX size={14} />{text('停止 AI 控制', 'Stop AI')}
              </Button>
            ) : desktop.viewing && !desktop.blocked && (
              <span role="status" className="px-1.5 text-xs text-primary">{text('AI 已读屏', 'AI captured screen')}</span>
            )}
            {immersive && !desktop.blocked && !nativeLayout?.curtain ? null : tools.nativeCurtain && onNativeLayout && playing ? <Button type="button" variant="ghost" size="icon"
              className={cn(iconButton, (nativeLayout?.curtain || desktop.blocked) && 'text-amber-500')}
              aria-expanded={panel === 'privacy'} data-sunshine-panel-toggle aria-label={titles.privacy}
              title={nativeLayout?.curtain ? text('被控端屏幕已隐藏', 'Host displays covered') : titles.privacy}
              onClick={() => setPanel(panel === 'privacy' ? null : 'privacy')}>
              {nativeLayout?.curtain || desktop.blocked ? <ShieldCheck size={15}/> : <Shield size={15}/>}
            </Button> : canAssist && <Button type="button" variant="ghost" size="icon" className={cn(iconButton, desktop.blocked && 'text-amber-500')}
              title={privacyLabel} aria-label={privacyLabel} aria-pressed={desktop.blocked} onClick={desktop.toggle}>
              {desktop.blocked ? <ShieldCheck size={15} /> : <Shield size={15} />}
            </Button>}
            {waitingForLock && playing && canControl && !inputDisabled && !panel && (
              <Button type="button" variant="outline" size="sm" className="h-7 gap-1 px-2 text-xs"
                onClick={() => configure({ lockMouse: true })}>
                {gamePaused ? <Gamepad2 size={14} /> : <Mouse size={14} />}
                {text('恢复控制', 'Resume control')}
              </Button>
            )}
            {playing && native && canControl && (!immersive || isGameWindow(currentSurfaceId)) &&
              <Button type="button" variant="ghost" size="icon"
                className={cn(iconButton, 'hidden @min-[46rem]:inline-flex', config.lockMouse && !waitingForLock && !inputDisabled && 'bg-primary/10 text-primary')}
                disabled={inputDisabled} aria-label={lockLabel} aria-pressed={!!config.lockMouse && !waitingForLock && !inputDisabled}
                title={config.viewOnly ? viewOnlyLabel : config.lockMouse
                  ? text('取消鼠标锁定', 'Unlock mouse')
                  : text(`锁定鼠标 · ${releaseShortcut()} 释放键鼠`, `Lock mouse · ${releaseShortcut()} to release input`)}
                onClick={() => configure({ lockMouse: !config.lockMouse })}>
                <Mouse size={16} />
              </Button>}
            {!immersive && playing && <div className="hidden items-center gap-0.5 @min-[46rem]:flex">
              {canSendKeys && <Button type="button" variant="ghost" size="icon" className={iconButton}
                title={titles.shortcuts} aria-label={titles.shortcuts} data-sunshine-panel-toggle
                aria-expanded={panel === 'shortcuts'} onClick={() => setPanel(panel === 'shortcuts' ? null : 'shortcuts')}>
                <Keyboard size={16} />
              </Button>}
              {canControl && !native && (gamePaused ? <Button type="button" variant="ghost" size="sm"
                className="h-7 shrink-0 gap-1 px-2 text-xs" disabled={inputDisabled}
                title={text('关闭游戏操控，恢复普通鼠标和输入法', 'Turn off game controls and restore the pointer and text input')}
                onClick={() => configure(gameControls(false))}>
                <Mouse size={14} />{text('桌面操控', 'Desktop controls')}
              </Button> : <Button type="button" variant="ghost" size="icon"
                className={cn(iconButton, config.gameMode && !waitingForLock && !config.viewOnly && 'bg-primary/10 text-primary')}
                disabled={inputDisabled} aria-label={gameLabel} aria-pressed={!!config.gameMode && !waitingForLock && !config.viewOnly}
                title={config.viewOnly ? viewOnlyLabel : config.gameMode
                  ? text('关闭游戏操控', 'Turn off game controls')
                  : text(`游戏操控 · ${releaseShortcut()} 释放键鼠`, `Game controls · ${releaseShortcut()} to release input`)}
                onClick={() => configure(gameControls(!config.gameMode))}>
                <Gamepad2 size={16} />
              </Button>)}
              {hasClipboardAccess && <Button type="button" variant="ghost" size="icon" className={iconButton} disabled={clipboardDisabled}
                title={clipboardDisabled ? viewOnlyLabel : titles.clipboard} aria-label={titles.clipboard}
                data-sunshine-panel-toggle aria-expanded={panel === 'clipboard'} onClick={() => setPanel(panel === 'clipboard' ? null : 'clipboard')}>
                <ClipboardPaste size={15} />
              </Button>}
              <Button type="button" variant="ghost" size="icon" className={iconButton}
                disabled={macMinimized} title={screenshotLabel} aria-label={screenshotLabel} onClick={() => onCommand('screenshot')}>
                <Camera size={15} />
              </Button>
            </div>}
            {!canControl ? <button type="button" data-sunshine-panel-toggle
              className="inline-flex items-center gap-1 rounded-md bg-muted px-2 py-1 text-xs hover:bg-foreground/10"
              aria-label={text('查看仅观看原因', 'View only details')} aria-expanded={panel === 'settings'}
              title={text('查看本次连接权限', 'Show session permissions')}
              onClick={() => setPanel(panel === 'settings' ? null : 'settings')}>
              <Eye size={14} />{viewOnlyLabel}
            </button> : immersive && !config.viewOnly ? null : <Button type="button" variant="ghost" size="icon" disabled={!playing}
              className={cn(iconButton, config.viewOnly && 'w-auto gap-1 bg-primary/10 px-1.5 text-xs text-primary')}
              title={config.viewOnly ? text('退出仅观看', 'Exit view only') : viewOnlyLabel}
              aria-label={viewOnlyLabel} aria-pressed={config.viewOnly}
              onClick={() => { if (panel === 'clipboard') setPanel(null); configure({ viewOnly: !config.viewOnly }); }}>
              <Eye size={15} />{config.viewOnly && <span className="hidden @min-[68rem]:inline">{viewOnlyLabel}</span>}
            </Button>}
            {canHear && <Button
              type="button" variant="ghost" size="icon" className={iconButton}
              disabled={!playing}
              data-sunshine-panel-toggle title={audioIssue ? outputLabel : soundLabel} aria-label={soundLabel} aria-expanded={panel === 'sound'}
              onClick={() => setPanel(panel === 'sound' ? null : 'sound')}
            >
              {muted || audioIssue ? <VolumeX size={15} className={audioIssue ? 'text-amber-500' : undefined} /> : <Volume2 size={15} />}
            </Button>}
            {floating && <Button type="button" variant="ghost" size="icon"
              className={cn(iconButton, pinned && 'bg-primary/10 text-primary')}
              title={pinLabel} aria-label={pinLabel} aria-pressed={pinned}
              onClick={() => configure({ [pinKey]: !pinned })}>
              {pinned ? <PinOff size={15} /> : <Pin size={15} />}
            </Button>}
            <Button
              type="button" variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-xs"
              title={fullscreenLabel} aria-label={fullscreenLabel} onClick={onFullscreen}
            >
              {fullscreen ? <Minimize size={15} /> : <Maximize size={15} />}
              <span className="hidden @min-[72rem]:inline">{fullscreenLabel}</span>
            </Button>
            <Button
              type="button" variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-xs"
              data-sunshine-panel-toggle title={moreLabel} aria-label={moreLabel}
              aria-expanded={panel === 'settings' || subpanel} onClick={() => setPanel(panel === 'settings' || subpanel ? null : 'settings')}
            >
              <Ellipsis size={16} /><span className="hidden @min-[72rem]:inline">{moreLabel}</span>
            </Button>
            {!windowed && !reconfiguring && (
              <Button
                type="button" variant="ghost" size="icon"
                className={cn(iconButton, 'text-muted-foreground hover:bg-destructive/10 hover:text-destructive')}
                title={disconnectLabel} aria-label={disconnectLabel} onClick={onClose}
              >
                <Power size={13} />
              </Button>
            )}
          </div>
          {windowed && <SunshineWindowControls onClose={onClose} />}
      </div>
      {panel && (
        <section
          key={panel}
          ref={popup}
          tabIndex={-1}
          data-sunshine-overlay=""
          style={panelTop ? { top: panelTop, maxHeight: 'calc(100% - ' + (panelTop + 8) + 'px)' } : undefined}
          aria-label={panel === 'settings' ? moreLabel : titles[panel]}
          className={cn(
            'app-no-drag absolute right-2 top-11 z-30 max-h-[calc(100%-3.5rem)] max-w-[calc(100%-1rem)] overflow-y-auto overscroll-contain rounded-xl border border-border bg-popover text-popover-foreground outline-none',
            keyboardFocus,
            fullscreen && 'top-14 max-h-[calc(100%-4rem)]',
            devices || panel === 'surfaces' || panel === 'transfers' || panel === 'nativeLayout'
              ? 'w-[406px]' : panel === 'sound' || panel === 'clipboard' ? 'w-64' : 'w-[324px]',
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
          {panel === 'surfaces' ? canOpenView && surfaces && onOpenSurface && onRefreshSurfaces && (
            <DesktopSurfacePicker text={text} surfaces={surfaces} current={currentSurfaceId ?? (selectedDisplay && 'display:' + selectedDisplay)}
              applicationAccess={!native?.extra?.applications ? (appAccessOff ? 'preferences' : 'permission')
                : nativeLayout?.screens.some(s => s.private) ? 'private'
                : surfaceFeatures?.includes('window') ? 'allowed' : 'unsupported'}
              canLaunch={canControl && !config.viewOnly && surfaceFeatures?.includes('window') === true} scope={nativeLayoutKey}
              peerId={nativePeerId} canCreateInstance={surfaceFeatures?.includes('newInstance')}
              onRefresh={onRefreshSurfaces} onOpen={onOpenSurface} onClose={() => setPanel(null)} />
          ) : panel === 'shortcuts' ? canSendKeys && onShortcut && (
            <div className="space-y-1 p-2">
              {desktopTarget && macHost && <Action icon={<AppWindow size={14} />} label={text('切换应用', 'Switch app')} shortcut="⌘+Tab" onClick={() => onShortcut('switchWindow')} />}
              {desktopTarget && !macHost && <>
                <Action icon={<AppWindow size={14} />} label={text('开始菜单', 'Start menu')} shortcut={usesSunshineWebInput() ? '⌘ / Win' : 'Win'} onClick={() => onShortcut('startMenu')} />
                <Action icon={<MonitorUp size={14} />} label={text('显示桌面', 'Show desktop')} shortcut={usesSunshineWebInput() ? '⌘D / Win+D' : 'Win+D'} onClick={() => onShortcut('showDesktop')} />
                <Action icon={<AppWindow size={14} />} label={text('切换窗口', 'Switch window')} shortcut="Alt+Tab" onClick={() => onShortcut('switchWindow')} />
                <Action icon={<FolderOpen size={14} />} label={text('文件资源管理器', 'File Explorer')} shortcut="Win+E" onClick={() => onShortcut('explorer')} />
                <Action icon={<Activity size={14} />} label={text('任务管理器', 'Task Manager')} shortcut="Ctrl+Shift+Esc" onClick={() => onShortcut('taskManager')} />
              </>}
              <Action icon={<Keyboard size={14} />} label={text('全选', 'Select all')} shortcut={macHost ? '⌘+A' : 'Ctrl+A'} onClick={() => onShortcut('selectAll')} />
              <Action icon={<Keyboard size={14} />} label={text('远端复制', 'Copy on remote')} shortcut={macHost ? '⌘+C' : 'Ctrl+C'} onClick={() => onShortcut('copy')} />
              <Action icon={<Keyboard size={14} />} label={text('远端粘贴', 'Paste on remote')} shortcut={macHost ? '⌘+V' : 'Ctrl+V'} onClick={() => onShortcut('paste')} />
              <Action icon={<Keyboard size={14} />} label={text('取消', 'Escape')} shortcut="Esc" onClick={() => onShortcut('escape')} />
            </div>
          ) : panel === 'transfers' ? canTransfer && native && onNativeTransfer && (
            <NativeTransfers grant={native} transfers={nativeTransfers} controls={transferControls} pasteKind={pasteKind}
              onReturnToSession={() => setPanel(null)} onRequest={onNativeTransfer} />
          ) : panel === 'privacy' ? tools.nativeCurtain && onNativeLayout && (
            <div className="space-y-3 p-3 text-sm">
              <HostCover layout={nativeLayout} send={onNativeLayout} viewOnly={!!config.viewOnly} />
              {canArrange && <Action icon={<MonitorCog size={14} />} label={titles.nativeLayout} next onClick={() => setPanel('nativeLayout')} />}
              {canAssist && <label className="flex items-center justify-between gap-3">{text('禁止 AI 读屏和控制', 'Block AI reading and control')}
                <Switch checked={desktop.blocked} onCheckedChange={desktop.toggle} /></label>}
            </div>
          ) : panel === 'power' ? showPower && onNativePower && (
            canPower ? <DesktopPower name={hostLabel} event={nativePower} send={onNativePower} />
              : <div className="space-y-3 p-3 text-xs">
                <p>{!native?.extra?.power
                  ? nativePreferences?.extra?.power
                    ? text('请在被控电脑的「已配对设备」中检查电源权限。', 'Check power access under Paired devices on the host.')
                    : text('下次连接前，先允许键鼠控制和电源操作。', 'Enable input and power access before reconnecting.')
                  : config.viewOnly ? text('请先退出「仅观看」。', 'Exit view-only mode first.')
                  : protectedDesktop ? text('请先关闭屏幕遮蔽或私密虚拟屏。', 'Turn off screen cover or private displays first.')
                  : text('此连接暂不支持电源操作。', 'Power controls are unavailable for this session.')}</p>
                {!native?.extra?.power && nativePreferences &&
                  <NativeDesktopPreferences grant={native} preferences={nativePreferences}
                    capabilities={nativeCapabilities} onChange={configure} />}
              </div>
          ) : panel === 'nativeLayout' ? canArrange && onNativeLayout && nativeLayoutKey && (
            <NativeDisplayLayout layout={nativeLayout} peerId={nativePeerId} layoutKey={nativeLayoutKey} physicalAllowed={canControl && !config.viewOnly}
              privateAllowed={tools.nativePrivacy} onRequest={onNativeLayout} />
          ) : panel === 'closeWindow' ? canManageWindow && onWindowAction && (
            <div className="space-y-2 p-3 text-xs">
              <p>{text('会关闭远端的应用窗口。只想离开，请选「断开连接」。', 'This asks the app to close its remote window. Use Disconnect to end only this view.')}</p>
              <div className="flex justify-end gap-2">
                <Button size="sm" variant="outline" onClick={() => setPanel(null)}>{text('取消', 'Cancel')}</Button>
                <Button size="sm" variant="destructive" disabled={inputDisabled} onClick={() => onWindowAction('close')}>{text('关闭远端窗口', 'Close remote window')}</Button>
              </div>
            </div>
          ) : devices ? (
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
              {tools.paste && canControl && hasClipboardAccess && <Action disabled={inputDisabled} icon={<ClipboardPaste size={14} />} label={pasteLabel}
                onClick={() => onCommand('paste')} />}
              {syncDirections && syncDirections.toHost !== syncDirections.toViewer && <p className="px-2 text-xs text-muted-foreground">
                {syncDirections.toHost ? text('仅本机到远端', 'Local to remote only') : text('仅远端到本机', 'Remote to local only')}
              </p>}
              {native && !syncDirections ? (
                <p className="px-2 py-1 text-xs text-muted-foreground">
                  {text('本次授权与所选的同步方向不一致。请在主窗口的「更多 → 下次连接」中调整。',
                    'No clipboard direction matches this session’s access. Check More → Next connection in the main session.')}
                </p>
              ) : (
                <label className="flex items-center justify-between gap-2 px-2 py-1 text-xs">
                  {text('剪贴板同步', 'Sync clipboard')}
                  <Switch checked={config.clipboard} disabled={clipboardDisabled}
                    aria-label={text('剪贴板同步', 'Sync clipboard')} onCheckedChange={clipboard => configure({ clipboard })} />
                </label>
              )}
            </div>
          ) : panel === 'sound' ? (
            <div className="space-y-2 p-3">
              <div className="flex items-center gap-2">
                <Button type="button" size="icon" variant="ghost" className={iconButton}
                  disabled={!playing} aria-label={muted ? text('取消静音', 'Unmute') : text('静音', 'Mute')}
                  onClick={() => configure({ audio: muted, volume: config.volume || lastAudible.current }, 'mute')}>
                  {muted ? <VolumeX size={16} /> : <Volume2 size={16} />}
                </Button>
                <input type="range" min={0} max={100} className="min-w-0 flex-1 accent-primary"
                  disabled={!playing} aria-label={soundLabel} value={muted ? 0 : config.volume}
                  onChange={event => configure({ audio: true, volume: Number(event.target.value) })} />
                <span className="w-10 text-right text-xs tabular-nums">{muted ? 0 : config.volume}%</span>
              </div>
              {native && application && usesSunshineWebInput() && <p className="text-xs text-muted-foreground">
                {text('同一连接的远程应用共用音量。', 'Remote apps on this connection share one volume level.')}
              </p>}
              {output && <div className="space-y-1 border-t border-border/60 pt-2 text-xs">
                {output.device && <p className="break-words">{output.device}</p>}
                <p className={audioIssue ? 'text-amber-500' : 'text-muted-foreground'}>{outputLabel}</p>
              </div>}
            </div>
          ) : panel !== 'settings' ? (
            <div inert={!playing} aria-busy={!playing} className={cn('p-3', !playing && 'opacity-60')}>
              {/* Portaled pickers sit outside the inert panel. Discard them on a stream transition. */}
              <SunshineSettings native={native} macHost={macHost} child={!!currentSurfaceId} application={application} key={playing ? 'ready' : 'waiting'} config={config} onChange={configure}
                inSession section="advanced" group={panel} displays={displays}
                activeFormat={playing ? stats : undefined}
                requestedBitrate={stats?.requestedBitrate} hostMaxBitrate={stats?.hostMaxBitrate} />
            </div>
          ) : (
            <>
              {native && playing && <NativeAccessNotice grant={native} preferences={nativePreferences} capabilities={nativeCapabilities} />}
              {windowed && playing && <div className="border-b border-border/60 p-2 @min-[56rem]:hidden">
                <SunshineSettings native={native} config={config} onChange={configure} inSession section="display" />
              </div>}
              <div className="space-y-0.5 border-b border-border/60 p-2">
                <Action disabled={!playing} icon={detached ? <ArrowDownLeft size={14} /> : <MonitorUp size={14} />}
                  label={detached ? text('合并到主窗口', 'Return to main window') : text('移动到独立窗口', 'Move to new window')} onClick={onMove} />
                {canOpenView && <Action icon={<AppWindow size={14} />} label={titles.surfaces} next onClick={() => setPanel('surfaces')} />}
                {canArrange && <Action icon={<MonitorCog size={14} />} label={titles.nativeLayout} next onClick={() => setPanel('nativeLayout')} />}
                {tools.nativeCurtain && <Action icon={<Shield size={14}/>} label={titles.privacy} next onClick={() => setPanel('privacy')} />}
                {canTransfer && <Action icon={<FolderOpen size={14} />} label={titles.transfers} next onClick={() => setPanel('transfers')} />}
                {showPower && <Action icon={<Power size={14} />} next
                  label={nativePower?.state === 'pending' ? text('查看电源操作', 'View power action') : titles.power}
                  onClick={() => setPanel('power')} />}
                {sessionMic && onNativeMicrophone && <label className="flex items-center justify-between px-2 py-1.5 text-xs">
                  <span>{text('转发本机麦克风', 'Forward local microphone')}
                    <span className="block text-muted-foreground">{native
                      ? text('切换窗口或断开后停止', 'Stops on focus loss or disconnect')
                      : text('首次需短暂重连，随后再次点击开启。切换窗口后停止。', 'First reconnect to prepare the channel, then switch on. Stops on focus loss.')}</span>
                  </span>
                  <Switch disabled={!playing || (usesSunshineWebInput() && config.viewOnly && !config.microphone)} checked={config.microphone}
                    aria-label={text('转发本机麦克风', 'Forward local microphone')} onCheckedChange={onNativeMicrophone} />
                </label>}
                {canManageWindow && onWindowAction && <>
                  {windowPlacement}
                  <Action disabled={inputDisabled} icon={<AppWindow size={14} />} onClick={() => onWindowAction('activate')}
                    label={text('在远端激活窗口', 'Activate remote window')} />
                  <Action disabled={inputDisabled} icon={<Maximize size={14} />} onClick={() => onWindowAction('resize')}
                    label={text('让远端窗口适应当前尺寸', 'Resize remote window to fit')} />
                  <Action disabled={inputDisabled} icon={<Minimize size={14} />} onClick={() => onWindowAction('minimize')}
                    label={text('最小化远端窗口', 'Minimize remote window')} />
                  <Action disabled={inputDisabled} icon={<Maximize size={14} />} onClick={() => onWindowAction('maximize')}
                    label={text('最大化远端窗口', 'Maximize remote window')} />
                  <Action disabled={inputDisabled} icon={<ArrowDownLeft size={14} />} onClick={() => onWindowAction('restore')}
                    label={text('还原远端窗口', 'Restore remote window')} />
                  <Action disabled={inputDisabled} icon={<X size={14} />} destructive onClick={() => setPanel('closeWindow')}
                    label={text('关闭远端窗口…', 'Close remote window…')} />
                </>}
                {tools.applications && onOpenApps && <Action disabled={!playing} icon={<AppWindow size={14} />}
                  label={text('远程应用', 'Remote apps')} onClick={onOpenApps} />}
                {tools.displayManager && <Action disabled={!playing} icon={<MonitorCog size={14} />} label={titles.displays} next onClick={() => setPanel('displays')} />}
                {tools.folders && <Action disabled={!playing} icon={<FolderOpen size={14} />} label={titles.folders} next onClick={() => setPanel('folders')} />}
                {tools.usb && <Action disabled={!playing} icon={<Usb size={14} />} label={titles.usb} next onClick={() => setPanel('usb')} />}
                {canAssist && <Action icon={<History size={14} />} label={text('AI 操作记录', 'AI activity')} onClick={onAudit} />}
              </div>
              <div className="space-y-0.5 border-b border-border/60 p-2">
                {canSendKeys && <Action icon={<Keyboard size={14} />} label={titles.shortcuts} next onClick={() => setPanel('shortcuts')} />}
                {canControl && <Action disabled={inputDisabled} icon={<Keyboard size={14} />} label={text('释放键鼠', 'Release input')}
                  shortcut={releaseShortcut()} onClick={() => onCommand('release')} />}
                {tools.secureAttention && <Action disabled={inputDisabled} icon={<Keyboard size={14} />} label={text('发送 Ctrl+Alt+Del', 'Send Ctrl+Alt+Del')}
                  onClick={() => onCommand('ctrlAltDel')} />}
                {!native && <Action disabled={inputDisabled} icon={<ClipboardPaste size={14} />} label={pasteLabel}
                  onClick={() => onCommand('paste')} />}
                {native && hasClipboardAccess && <Action disabled={clipboardDisabled} icon={<ClipboardPaste size={14} />}
                  label={titles.clipboard} next onClick={() => setPanel('clipboard')} />}
                <Action disabled={!playing || macMinimized} icon={<Camera size={14} />} label={screenshotLabel} onClick={() => onCommand('screenshot')} />
              </div>
              <div className="space-y-0.5 p-2">
                {canControl && <Action disabled={!playing} icon={<Gamepad2 size={14} />} label={titles.input} next onClick={() => setPanel('input')} />}
                <Action disabled={!playing} icon={<Video size={14} />} label={titles.video} next onClick={() => setPanel('video')} />
                {canHear && <Action disabled={!playing} icon={<Volume2 size={14} />} label={titles.audio} next onClick={() => setPanel('audio')} />}
                <Action disabled={!playing} icon={<SlidersHorizontal size={14} />} label={titles.options} next onClick={() => setPanel('options')} />
                {native && nativePreferences && playing && <NativeDesktopPreferences
                  grant={native} preferences={nativePreferences} capabilities={nativeCapabilities} onChange={configure} />}
              </div>
              <footer className="sticky bottom-0 flex items-center gap-1 border-t border-border/60 bg-popover p-2">
                {tools.reconnect && <Action disabled={!playing} icon={<RefreshCw size={14} />} label={text('重新连接', 'Reconnect')} onClick={onReconnect} />}
                <Action icon={<Power size={14} />} label={disconnectLabel} destructive onClick={onClose} />
              </footer>
            </>
          )}
        </section>
      )}
      {playing && config.statistics && <StreamStatistics stats={stats} onHide={() => configure({ statistics: false })} />}
      {playing && notice && (
        <div data-sunshine-overlay="" role="status"
          className="pointer-events-none absolute bottom-4 left-1/2 z-10 max-w-[80%] -translate-x-1/2 rounded-lg border border-white/15 bg-zinc-950 px-3 py-2 text-xs text-white">
          {notice}
        </div>
      )}
    </>
  );
}
