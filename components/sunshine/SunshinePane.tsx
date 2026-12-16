import { LoaderCircle, MonitorOff, Sun } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useSunshineSession, type SunshineSessionStatus } from '../../application/state/useSunshineSession';
import { subscribeWindowFullscreenChanged, watchPaneTopEdge } from '../../application/state/useWindowControls';
import { useSunshineDesktop } from '../../application/state/useSunshineDesktop';
import type { Host } from '../../domain/models';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { isSunshineAvailable, usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { cn } from '../../lib/utils';
import { isRemoteDesktopGrabReleaseChord } from '../remoteDesktop/remoteDesktopHelpers';
import { RemoteDesktopAuditDialog } from '../remoteDesktop/RemoteDesktopAuditDialog';
import { Button } from '../ui/button';
import { SunshinePairDialog } from './SunshinePairDialog';
import { SunshineToolbar, type SunshinePanel } from './SunshineToolbar';
import { useSunshineWebInput } from './useSunshineWebInput';
import { useSunshineLayout } from './useSunshineLayout';
import { releaseShortcut, useSunshineText } from './useSunshineText';

interface SunshinePaneProps {
  sessionId: string;
  host: Host;
  isVisible: boolean;
  isFocused: boolean;
  detached?: boolean;
  resumeExisting?: boolean;
  restoredDisconnected?: boolean;
  onStatusChange?: (status: SunshineSessionStatus) => void;
  onCloseSession: (sessionId: string) => void;
  onFocus?: () => void;
}

export default function SunshinePane(props: SunshinePaneProps) {
  const text = useSunshineText();
  if (!isSunshineAvailable()) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 text-muted-foreground">
        <MonitorOff size={24} />
        <p>{text('当前客户端不支持 Sunshine。已保留这台主机的串流设置。', 'Sunshine is unavailable on this client. This host’s streaming settings are preserved.')}</p>
        <Button variant="outline" onClick={() => props.onCloseSession(props.sessionId)}>{text('关闭标签页', 'Close tab')}</Button>
      </div>
    );
  }
  return <StreamingPane {...props} />;
}

function StreamingPane(props: SunshinePaneProps) {
  const { sessionId, host, isVisible, isFocused, detached, onCloseSession, onFocus } = props;
  const text = useSunshineText();
  const [panel, setPanel] = useState<SunshinePanel>(null);
  const [fullscreen, setFullscreen] = useState(false);
  const [revealed, setRevealed] = useState(true);
  const [hovering, setHovering] = useState(false);
  const hideTimer = useRef<number | undefined>(undefined);
  const initialModeApplied = useRef(!!props.resumeExisting);
  const nativeFullscreen = useRef(false);
  const session = useSunshineSession({ ...props, onAction: handleNativeAction });
  const [audit, setAudit] = useState(false);
  const { phase, playing, reconfiguring, config, configure, detail, displays, notify, notice, reconnect, stats } = session;
  const autoHide = fullscreen ? !config.toolbarPinned : !!detached && !config.windowToolbarPinned;
  const desktop = useSunshineDesktop(sessionId, playing, host.label || host.hostname, host.hostname,
    stats?.width || config.width, stats?.height || config.height, Boolean(detached || props.resumeExisting), config.viewOnly);
  const [reconnectSeconds, setReconnectSeconds] = useState(0);
  // Keep one clock across transport retries, including time spent in a background tab.
  useEffect(() => {
    if (!reconfiguring) {
      setReconnectSeconds(0);
      return;
    }
    const started = performance.now();
    const timer = window.setInterval(() => {
      setReconnectSeconds(Math.floor((performance.now() - started) / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [sessionId, reconfiguring]);
  const stopControl = desktop.stop;
  const surface = useSunshineLayout({
    sessionId,
    visible: isVisible && playing,
    focused: isFocused && panel === null,
    fullscreen,
    onError: notify,
  });

  const reveal = useCallback(() => {
    window.clearTimeout(hideTimer.current);
    setRevealed(true);
    hideTimer.current = window.setTimeout(() => setRevealed(false), 2200);
  }, []);

  // Windows renders above the WebView, so the final pointer move may
  // never reach the page. Reuse the native edge check used by RDP.
  useEffect(() => {
    if (!autoHide || !playing || !isVisible || panel || audit) return;
    reveal();
    if (!usesSunshineWebInput()) return watchPaneTopEdge(reveal, 250, true);
  }, [autoHide, fullscreen, playing, isVisible, panel, audit, reveal]);

  useSunshineWebInput({
    sessionId, surface, enabled: isVisible && playing && !panel && !audit, fullscreen, config, detached,
    size: { width: stats?.width || config.width, height: stats?.height || config.height },
    notify, reveal, onFocus,
  });

  const changeFullscreen = useCallback(async (enabled: boolean, fromWindow = false) => {
    if (nativeFullscreen.current === enabled) return;
    nativeFullscreen.current = enabled;
    setPanel(null);
    setHovering(false);
    setFullscreen(enabled);
    if (enabled) reveal();
    else if (playing && !config.viewOnly && (config.lockMouse || config.remoteKeys)) {
      // The native video child can retain mouse confinement after the WebView
      // switches back to tab layout. Release it before returning to the tab.
      void sunshine.command(sessionId, 'release').catch(error => notify(String(error)));
    }
    if (fromWindow) return;
    try {
      await sunshine.fullscreen(sessionId, enabled);
    } catch (error) {
      if (nativeFullscreen.current === enabled) {
        nativeFullscreen.current = !enabled;
        setFullscreen(!enabled);
        notify(String(error));
      }
    }
  }, [sessionId, notify, reveal, playing, config.viewOnly, config.lockMouse, config.remoteKeys]);

  const syncFullscreen = useRef(changeFullscreen);
  syncFullscreen.current = changeFullscreen;
  const observeFullscreen = detached || fullscreen;
  useEffect(() => {
    if (!observeFullscreen) return;
    // Ignore the initial windowed sample while the OS is entering fullscreen.
    // A detached player also owns entries via the macOS green window button.
    let confirmed = false;
    return subscribeWindowFullscreenChanged(active => {
      if (active && detached) void syncFullscreen.current(true, true);
      if (!active && confirmed) void syncFullscreen.current(false, true);
      confirmed = active;
    });
  }, [observeFullscreen, detached]);

  function handleNativeAction(event: SunshineEvent) {
    switch (event.type) {
      case 'focus':
        setPanel(null);
        onFocus?.();
        break;
      case 'release':
        notify(text('键鼠已释放，点击画面继续控制', 'Input released. Click the desktop to resume control.'));
        reveal();
        break;
    }
  }

  useEffect(() => {
    if (!playing && !reconfiguring) setPanel(null);
    if (!isVisible || phase === 'pairing') {
      setPanel(null);
      void changeFullscreen(false);
    } else if (playing && !initialModeApplied.current) {
      initialModeApplied.current = true;
      if (config.openMode === 'fullscreen' && !detached) void changeFullscreen(true);
      if (!config.viewOnly && (config.lockMouse || config.remoteKeys)) {
        notify(text(`${releaseShortcut()} 释放键鼠，移至顶部中央显示工具栏`, `${releaseShortcut()} releases input. Hover at the top center for the toolbar.`));
      }
    }
  }, [changeFullscreen, config.lockMouse, config.openMode, config.remoteKeys, config.viewOnly, detached, isVisible, notify, phase, playing, reconfiguring, text]);

  useEffect(() => () => {
    window.clearTimeout(hideTimer.current);
    if (nativeFullscreen.current) {
      nativeFullscreen.current = false;
      void sunshine.fullscreen(sessionId, false).catch(() => {});
    }
  }, [sessionId]);

  const command = useCallback((action: 'screenshot' | 'ctrlAltDel' | 'paste' | 'release') => {
    setPanel(null);
    void sunshine.command(sessionId, action).catch(error => notify(String(error)));
  }, [sessionId, notify]);

  useEffect(() => {
    if (!isVisible || (!isFocused && !fullscreen)) return;
    const keydown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.repeat || event.isComposing || event.keyCode === 229
        || document.querySelector('[data-app-lock-overlay], [role="dialog"][data-state="open"], [role="alertdialog"], [data-sunshine-select][role="listbox"], [data-sunshine-display-menu][data-state="open"]')) return;
      if (event.key === 'Escape' && stopControl()) {
        reveal();
      } else if (event.key === 'Escape' && panel) {
        setPanel(null);
      } else if (playing && !config.viewOnly && isRemoteDesktopGrabReleaseChord(event)) {
        command('release');
      } else {
        return;
      }
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    window.addEventListener('keydown', keydown, true);
    return () => window.removeEventListener('keydown', keydown, true);
  }, [isFocused, isVisible, playing, config.viewOnly, command, stopControl, fullscreen, panel, reveal]);

  const move = async () => {
    setPanel(null);
    await changeFullscreen(false);
    try {
      if (detached) await sunshine.reattach(sessionId);
      else await sunshine.detach(sessionId);
    } catch (error) {
      notify(String(error));
    }
  };
  const close = async () => {
    await changeFullscreen(false);
    onCloseSession(sessionId);
  };
  const failed = phase === 'failed';
  const waiting = phase === 'idle';
  const title = host.label || host.hostname;
  const content = (
    <div
      data-section="sunshine-pane"
      data-session-id={sessionId}
      data-sunshine-state={phase}
      onPointerDownCapture={event => {
        if (!(event.target as Element).closest('[data-sunshine-stop-ai]')) stopControl();
      }}
      data-remote-desktop-capture={playing && isVisible && isFocused && !config.viewOnly && config.remoteKeys && !panel ? 'true' : undefined}
      className={cn(
        '@container app-no-drag flex min-h-0 min-w-0 flex-col overflow-hidden bg-background text-foreground',
        fullscreen ? 'fixed inset-0 z-40' : 'relative h-full w-full flex-1',
      )}
    >
      <SunshineToolbar
        sessionId={sessionId}
        hostLabel={title}
        desktop={desktop}
        onAudit={() => { setPanel(null); setAudit(true); }}
        config={config} displays={displays} configure={configure} stats={stats} playing={playing} reconfiguring={reconfiguring}
        reconnectSeconds={reconfiguring ? reconnectSeconds : undefined} onCancelReconnect={() => void close()}
        fullscreen={fullscreen} detached={!!detached} revealed={revealed || hovering} notice={notice}
        panel={panel} setPanel={setPanel}
        onHover={active => {
          setHovering(active);
          if (!active && autoHide) reveal();
        }}
        onFullscreen={() => void changeFullscreen(!fullscreen)}
        onMove={() => void move()}
        onClose={() => void close()}
        onReconnect={() => { setPanel(null); reconnect(); }}
        onCommand={command}
      />
      {audit && <RemoteDesktopAuditDialog open onOpenChange={setAudit} sessionId={sessionId} hostLabel={title} />}
      <div
        ref={surface}
        data-section="sunshine-video"
        className={cn('relative min-h-0 min-w-0 flex-1 overflow-hidden', playing ? 'bg-black' : 'bg-muted/20')}
      >
        {phase === 'pairing' ? (
          <div className="absolute inset-0 grid place-items-center overflow-auto p-5">
            <SunshinePairDialog key={JSON.stringify([host.id, host.hostname, config.port])} host={host}
              inTab visible={isVisible} onPaired={reconnect} onClose={session.cancelPair} />
          </div>
        ) : !playing && (
          <div className="absolute inset-0 grid place-items-center overflow-auto p-5">
            <div className="flex max-w-md flex-col items-center gap-3 text-center">
              <div className="rounded-2xl border border-border/60 bg-background p-3 shadow-sm">
                {failed ? <MonitorOff size={24} className="text-muted-foreground" /> : <Sun size={24} className="text-amber-500" />}
              </div>
              <div>
                <h2 className="break-words text-base font-medium">{reconfiguring
                  ? text('正在恢复远程桌面', 'Restoring your desktop') : title}</h2>
                {reconfiguring
                  ? <span className="mt-1 block break-words text-xs text-muted-foreground">{title}</span>
                  : host.hostname !== title && <span className="mt-1 block text-xs text-muted-foreground">{host.hostname}</span>}
              </div>
              {failed || waiting ? (
                <>
                  {failed && (
                    <p role="alert" className="max-w-full break-words text-sm text-muted-foreground">
                      {detail || text('连接中断', 'Connection interrupted')}
                    </p>
                  )}
                  {session.offerVirtual && (
                    <p className="text-xs leading-relaxed text-muted-foreground">
                      {text('可以尝试虚拟副屏，保留主屏和 RDP 连接。收到画面后会为此主机记住选择。',
                        'Try a virtual display while keeping the main display and RDP session. The selection is saved after video starts.')}
                    </p>
                  )}
                  <div className="flex flex-wrap justify-center gap-2">
                    <Button type="button" variant="outline" size="sm" onClick={() => void close()}>{text('关闭', 'Close')}</Button>
                    {failed && !session.startCode && <Button type="button" variant="outline" size="sm" onClick={session.pair}>{text('重新配对', 'Pair again')}</Button>}
                    {session.offerVirtual && <Button type="button" variant="outline" size="sm" onClick={session.retryVirtual}>
                      {text('改用虚拟副屏', 'Try virtual display')}
                    </Button>}
                    <Button type="button" size="sm" onClick={reconnect}>
                      {failed ? text('重新连接', 'Reconnect') : text('连接桌面', 'Connect to desktop')}
                    </Button>
                  </div>
                </>
              ) : (
                <>
                  <div role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
                    <LoaderCircle className="shrink-0 animate-spin" size={15} />
                    {detail || (reconfiguring ? text('正在等待主机恢复画面…', 'Waiting for the host to resume video…') : phase === 'probing'
                      ? text('正在检查主机…', 'Checking host…')
                      : text('正在连接远程桌面…', 'Connecting to desktop…'))}
                  </div>
                  {reconfiguring && <span role="timer" className="text-xs tabular-nums text-muted-foreground">
                    {text(`已等待 ${reconnectSeconds} 秒`, `Waiting for ${reconnectSeconds} s`)}
                  </span>}
                  <Button type="button" variant="ghost" size="sm" onClick={() => void close()}>
                    {reconfiguring ? text('取消重连', 'Cancel reconnect') : text('取消', 'Cancel')}
                  </Button>
                </>
              )}
              {notice && notice !== detail && <p role="status" className="text-xs text-muted-foreground">{notice}</p>}
            </div>
          </div>
        )}
      </div>
    </div>
  );

  return fullscreen && isVisible && phase !== 'pairing'
    ? createPortal(content, document.querySelector('[data-app-lock-background]') ?? document.body)
    : content;
}
