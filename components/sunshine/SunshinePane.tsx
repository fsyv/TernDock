import { LoaderCircle, Monitor, MonitorOff, Pause, Sun } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal, flushSync } from 'react-dom';
import { useSunshineSession, type SunshineSessionStatus } from '../../application/state/useSunshineSession';
import { PowerCountdown } from '../host/DesktopPower';
import { wakeMac } from '../../application/state/nativeWake';
import { isUnanswered } from '../../domain/nativeBoot';
import { useRdpLogin } from '../../application/state/sunshinePairing';
import { useNativeDesktopCapabilities } from '../../application/state/nativeDesktops';
import { useNativeTransferControls } from '../../application/state/useNativeTransfers';
import { DesktopSurfacePicker, isFilteringSurfaces } from '../host/DesktopSurfacePicker';
import { desktopScope } from '../../application/state/nativeQuickLaunch';
import { subscribeWindowFullscreenChanged, watchPaneTopEdge } from '../../application/state/useWindowControls';
import { useSunshineDesktop } from '../../application/state/useSunshineDesktop';
import type { Host } from '../../domain/models';
import { desktopDisplayName, desktopPluginId, desktopProtocol } from '../../domain/nativeDesktop';
import { isGameWindow, type NativeSurfaceTarget } from '../../domain/desktopSurfaces';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { isSunshineAvailable, usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { cn } from '../../lib/utils';
import { isRemoteDesktopGrabReleaseChord } from '../remoteDesktop/remoteDesktopHelpers';
import { RemoteDesktopAuditDialog } from '../remoteDesktop/RemoteDesktopAuditDialog';
import { Button } from '../ui/button';
import { SunshinePairDialog } from './SunshinePairDialog';
import { NativeApprovalCard } from './NativeApprovalCard';
import { NativeConnectionFailure } from './NativeConnectionFailure';
import { RdpLoginAction } from './RdpPairingHint';
import { NativeBootStatus } from './NativeBootStatus';
import { SunshineToolbar, type SunshinePanel } from './SunshineToolbar';
import { useSunshineWebInput } from './useSunshineWebInput';
import { useSunshineLayout } from './useSunshineLayout';
import { useRemoteWindow } from './useRemoteWindow';
import { releaseShortcut, useSunshineText } from './useSunshineText';

import {showApps} from '../../infrastructure/sunshine/applications';

interface SunshinePaneProps {
  nativeTarget?: NativeSurfaceTarget;
  nativeCatalog?: boolean;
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
        <p>{desktopPluginId(props.host)
          ? text('当前客户端不支持此远程桌面。', 'This remote desktop is unavailable on this client.')
          : text('当前客户端不支持 Sunshine。已保留这台主机的串流设置。', 'Sunshine is unavailable on this client. This host’s streaming settings are preserved.')}</p>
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
  const { phase, playing, config, configure, detail, displays, notify, notice, reconnect, stats, native } = session;
  const paused = !!native?.paused;
  const minimized = native?.windowState?.minimized && !!props.nativeTarget;
  const target = native?.surfaces?.find(s => s.id === props.nativeTarget?.nativeSurfaceId);
  // The host cannot capture a minimized window until Restore is requested.
  // Match the active catalog entry and grant even if there is no video yet.
  const showMinimized = !!minimized && !!native?.granted && !paused && (playing || phase === 'starting');
  const reconfiguring = session.reconfiguring && !showMinimized;
  const manageWindow = !!(props.nativeTarget && !paused && !config.viewOnly && native?.granted
    && native.permissions.input && native.permissions.extra?.applications && native.features?.includes('window')
    && (target?.kind === 'app' || target?.kind === 'window') && (playing || showMinimized));
  const canRestore = showMinimized && manageWindow;
  const [restoring, setRestoring] = useState(false);
  useEffect(() => {
    if (!restoring) return;
    if (!canRestore) { setRestoring(false); return; }
    const timeout = window.setTimeout(() => setRestoring(false), 2000);
    return () => window.clearTimeout(timeout);
  }, [restoring, canRestore]);
  const [pasteOffer, setPasteOffer] = useState<Pick<SunshineEvent, 'pasteKind' | 'pasteStamp'>>();
  const transferControls = useNativeTransferControls({
    scope: JSON.stringify([sessionId, native?.peerId]),
    pasteStamp: pasteOffer?.pasteStamp ?? undefined,
    disabled: !playing || paused || !native?.granted || !!props.nativeCatalog || !native.features?.includes('transfers'),
    grant: native?.permissions, transfers: native?.transfers,
    onRequest: async request => {
      await sunshine.nativeTransfer(sessionId, request);
      // Progress is shared by all windows. Only a successful dispatch in
      // this panel can consume its confirmation, never another window's.
      if (request.action === 'sendClipboardFiles' || request.action === 'sendImage' || request.action === 'dropCommit') {
        setPasteOffer(current => current === pasteOffer ? undefined : current);
      }
    },
  });
  useEffect(() => {
    if (panel !== 'transfers' || !playing || paused) setPasteOffer(undefined);
  }, [panel, playing, paused]);
  useEffect(() => { setPasteOffer(undefined); }, [sessionId, native?.peerId]);
  const adapter = desktopPluginId(host);
  const capabilities = useNativeDesktopCapabilities(adapter);
  const assistant = !adapter || (!!native?.permissions.input && native.permissions.assistant && !paused && !minimized && !config.viewOnly);
  const autoHide = fullscreen ? !config.toolbarPinned : !!detached && !config.windowToolbarPinned;
  // A resize invalidates an MCP screenshot but does not transfer ownership
  // of the keyboard or pointer. Keep the WebKit editor on the same target.
  const inputIdentity = [native?.peerId, props.nativeTarget?.nativeParentSessionId,
    props.nativeTarget?.nativeSurfaceId, target?.kind, target?.parentId, native?.selected ?? config.displayId];
  const sourceKey = JSON.stringify([...inputIdentity, target?.width, target?.height,
    native?.layout?.screens.map(s => [s.id, s.x, s.y, s.rotation, s.width, s.height, s.dpi])]);
  const desktop = useSunshineDesktop(sessionId, playing && assistant, host.label || host.hostname, host.hostname,
    session.videoSize.width, session.videoSize.height, Boolean(detached || props.resumeExisting), config.viewOnly,
    adapter ? desktopProtocol(adapter) : 'sunshine', sourceKey);
  const black = !native && playing && !!stats?.blackDesktop && !host.sunshineApp && !config.viewOnly;
  const [dismissed, setDismissed] = useState(false);
  const [confirmRepair, setConfirmRepair] = useState(false);
  useEffect(() => {
    if (!black) setDismissed(false);
    if (!black || !isVisible || panel || audit) setConfirmRepair(false);
  }, [black, isVisible, panel, audit]);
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
  const inputBlocked = panel !== null || audit || confirmRepair || !!minimized || !!native?.approval;
  const afterFocus = useRef<(() => void) | null>(null);
  const releaseInput = useRef<(() => void) | null>(null);
  const captureInput = useRef<(() => void) | null>(null);
  const [pointerLocked, setPointerLocked] = useState(false);
  const surface = useSunshineLayout({
    releaseInput,
    sessionId,
    afterFocus,
    visible: isVisible && !paused && !native?.approval && (playing || !!native?.video || (canRestore && restoring)),
    focused: isFocused && !paused && ((playing && !inputBlocked) ||
      (canRestore && restoring && !panel && !audit)),
    fullscreen,
    onError: notify,
  });

  const placement = useRemoteWindow({
    sessionId, surface, notify, detached, defaultFollow: native?.followWindow, state: native?.windowState, surfaces: native?.surfaces, layout: native?.layout,
    enabled: manageWindow && !!native?.features?.includes('windowPlacement'),
    active: !fullscreen && !inputBlocked && isVisible && isFocused,
    afterDismiss: callback => { afterFocus.current = callback; setPanel(null); },
  });

  const restoreWindow = () => {
    if (!canRestore || restoring) return;
    if (!isFocused) onFocus?.();
    afterFocus.current = () => void sunshine.nativeWindow(sessionId, { action: 'restore' })
      .catch(reason => { setRestoring(false); notify(String(reason)); });
    setPanel(null);
    setRestoring(true);
  };

  const reveal = useCallback(() => {
    window.clearTimeout(hideTimer.current);
    setRevealed(true);
    hideTimer.current = window.setTimeout(() => setRevealed(false), 2200);
  }, []);

  const hideFloatingBar = useCallback(() => {
    setHovering(false);
    if (autoHide) {
      window.clearTimeout(hideTimer.current);
      setRevealed(false);
    }
  }, [autoHide]);

  useEffect(() => {
    if (!autoHide || !isVisible) return;
    // App switching and a system menu can swallow the bar's mouseleave.
    window.addEventListener('blur', hideFloatingBar);
    return () => window.removeEventListener('blur', hideFloatingBar);
  }, [autoHide, isVisible, hideFloatingBar]);

  // Windows renders above the WebView, so the final pointer move may
  // never reach the page. Reuse the native edge check used by RDP.
  useEffect(() => {
    if (!autoHide || !playing || !isVisible || panel || audit) return;
    if (props.nativeTarget && !props.nativeTarget.nativeSurfaceId.startsWith('display:') && detached && !fullscreen) {
      setRevealed(false);
    } else reveal();
    if (!usesSunshineWebInput()) return watchPaneTopEdge(reveal, 250, true);
  }, [autoHide, fullscreen, playing, isVisible, panel, audit, reveal, detached, props.nativeTarget]);

  // A drop on the Windows video surface bypasses DOM drag events. Show the
  // receipt briefly without taking focus from the app or pinning its toolbar.
  const attention = native?.transfers?.find(item => item.state === 'failed'
    || (!item.incoming && item.state === 'offered'));
  const receipt = attention && [attention.incoming, attention.id, attention.state].join(':');
  const lastReceipt = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (receipt && receipt !== lastReceipt.current && isVisible && playing && !panel) reveal();
    lastReceipt.current = receipt;
  }, [receipt, isVisible, playing, panel, reveal]);

  useSunshineWebInput({
    sessionId, sourceKey: native ? JSON.stringify(inputIdentity) : sourceKey,
    native: !!native, macHost: native?.hostPlatform === 'macos', surface, enabled: isVisible && playing && !paused && !inputBlocked,
    applicationWindow: adapter === 'terndock.remote' && /^(?:app|window):/.test(props.nativeTarget?.nativeSurfaceId ?? ''),
    gameWindow: adapter === 'terndock.remote' && isGameWindow(props.nativeTarget?.nativeSurfaceId),
    fullscreen, config, detached, releaseInput, captureInput,
    onLockChange: locked => {
      setPointerLocked(locked);
      if (locked) notify(text(`已锁定鼠标 · ${releaseShortcut()} 释放并显示工具栏`,
        `Pointer locked · ${releaseShortcut()} releases input and shows the toolbar`), 'locked');
      else session.dismissInputHint('locked');
    },
    size: session.videoSize,
    notify, reveal, onFocus, onCapture: () => {
      session.dismissInputHint('released');
      hideFloatingBar();
    },
  });

  const toolbarConfigure: typeof configure = (patch, intent) => {
    if (!usesSunshineWebInput() || patch.lockMouse !== true || !playing || config.viewOnly ||
        paused || audit || (native && !native.permissions.input)) {
      configure(patch, intent);
      return;
    }
    // Replace the IME editor and install the new input handlers synchronously.
    // An effect after the server reply no longer has the click's user activation.
    flushSync(() => {
      onFocus?.();
      setPanel(null);
      configure(patch, intent);
    });
    captureInput.current?.();
  };

  const changeFullscreen = useCallback(async (enabled: boolean, fromWindow = false) => {
    if (nativeFullscreen.current === enabled) return;
    releaseInput.current?.();
    nativeFullscreen.current = enabled;
    setPanel(null);
    setHovering(false);
    setFullscreen(enabled);
    if (enabled) {
      reveal();
      if (usesSunshineWebInput() && playing && !config.viewOnly && config.lockMouse) {
        notify(text(`点击画面锁定鼠标，${releaseShortcut()} 释放并显示工具栏`,
          `Click to lock the pointer. ${releaseShortcut()} releases it and shows the toolbar.`), 'released');
      }
    } else if (playing && !config.viewOnly && (config.lockMouse || config.remoteKeys)) {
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
  }, [sessionId, notify, reveal, text, playing, config.viewOnly, config.lockMouse, config.remoteKeys]);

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
      case 'pasteOffer':
        if (native?.granted && playing && !paused && !props.nativeCatalog && native.features?.includes('transfers')) {
          if (transferControls.sending || transferControls.task) {
            notify(text('正在传输，请完成后再粘贴。', 'A transfer is in progress. Paste again when it finishes.'));
            break;
          }
          reveal();
          setPasteOffer({ pasteKind: event.pasteKind, pasteStamp: event.pasteStamp });
          setPanel('transfers');
        }
        break;
      case 'release':
        notify(text('键鼠已释放，点击画面继续控制', 'Input released. Click the desktop to resume control.'), 'released');
        reveal();
        break;
    }
  }

  useEffect(() => {
    if (paused || (!playing && !reconfiguring)) setPanel(null);
    if (!assistant) setAudit(false);
    if (!isVisible || phase === 'pairing' || native?.approval) {
      setPanel(null);
      void changeFullscreen(false);
    } else if (playing && !initialModeApplied.current) {
      initialModeApplied.current = true;
      if (config.openMode === 'fullscreen' && !detached) void changeFullscreen(true);
      if (!(usesSunshineWebInput() && config.lockMouse && nativeFullscreen.current) && !config.viewOnly && (config.lockMouse || config.remoteKeys)) {
        notify(text(`${releaseShortcut()} 释放键鼠，移至顶部中央显示工具栏`, `${releaseShortcut()} releases input. Hover at the top center for the toolbar.`));
      }
    }
  }, [changeFullscreen, config.lockMouse, config.openMode, config.remoteKeys, config.viewOnly, detached, isVisible, notify, phase, playing, reconfiguring, text, native?.approval, assistant, paused]);

  useEffect(() => () => {
    window.clearTimeout(hideTimer.current);
    if (nativeFullscreen.current) {
      nativeFullscreen.current = false;
      void sunshine.fullscreen(sessionId, false).catch(() => {});
    }
  }, [sessionId]);

  const command = useCallback((action: 'screenshot' | 'ctrlAltDel' | 'paste' | 'release') => {
    const send = () => void sunshine.command(sessionId, action).catch(error => notify(String(error)));
    if (action === 'release') {
      releaseInput.current?.();
      reveal();
    }
    if (action === 'paste' && native && panel) afterFocus.current = send;
    else send();
    setPanel(null);
  }, [sessionId, notify, native, panel, reveal]);

  useEffect(() => {
    if (!isVisible || (!isFocused && !fullscreen)) return;
    const keydown = (event: KeyboardEvent) => {
      const release = isRemoteDesktopGrabReleaseChord(event) || (usesSunshineWebInput() &&
        (fullscreen || detached || config.lockMouse) && event.ctrlKey && event.altKey && !event.metaKey &&
        !event.shiftKey && event.code === 'KeyG');
      if (event.defaultPrevented || event.repeat || (!release && (event.isComposing || event.keyCode === 229)) || isFilteringSurfaces(event)
        || document.querySelector('[data-app-lock-overlay], [role="dialog"][data-state="open"], [role="alertdialog"], [data-sunshine-select][role="listbox"], [data-sunshine-display-menu][data-state="open"]')) return;
      if (event.key === 'Escape' && confirmRepair) {
        setConfirmRepair(false);
      } else if (event.key === 'Escape' && stopControl()) {
        reveal();
      } else if (event.key === 'Escape' && panel) {
        setPanel(null);
      } else if (playing && release) {
        if (!config.viewOnly) command('release');
        else if (fullscreen || detached) reveal();
        else return;
      } else {
        return;
      }
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    window.addEventListener('keydown', keydown, true);
    return () => window.removeEventListener('keydown', keydown, true);
  }, [isFocused, isVisible, playing, config.viewOnly, config.lockMouse, command, stopControl, fullscreen, panel, reveal, confirmRepair, detached]);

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
  const pairingRejected = failed && !native && session.failureCode === 'pairing_rejected';
  const nativeFailure = failed && !!native && !props.nativeTarget;
  const waiting = phase === 'idle';
  const login = useRdpLogin(adapter === 'terndock.remote' && !session.macHostHint && !detached && !props.nativeTarget
    ? sessionId : undefined, host.hostname, failed || waiting ? session.afterLogin : undefined);
  const offerLogin = waiting || (nativeFailure && (session.failureCode === 'boot_timeout'
    || isUnanswered(session.failureCode) || session.failureCode === 'connection_refused'
    || (!session.failureCode && (session.failedAt === 'firstFrame' || session.failedAt === 'recovering'))));
  const title = desktopDisplayName(host);
  const content = (
    <div
      data-section="sunshine-pane"
      data-session-id={sessionId}
      data-sunshine-state={phase}
      onDragOver={native ? e => {
        if (e.dataTransfer.types.includes('Files')) {
          e.preventDefault();
          e.stopPropagation();
          e.dataTransfer.dropEffect = transferControls.canDrop ? 'copy' : 'none';
        }
      } : undefined}
      onDrop={native ? e => {
        if (!e.dataTransfer.types.includes('Files')) return;
        e.preventDefault();
        e.stopPropagation();
        if (!transferControls.canDrop) return;
        reveal();
        setPanel('transfers');
        void transferControls.drop(e.dataTransfer, e.isTrusted);
      } : undefined}
      onPointerDownCapture={event => {
        if (!(event.target as Element).closest('[data-sunshine-stop-ai]')) stopControl();
      }}
      data-remote-desktop-capture={playing && isVisible && isFocused && !config.viewOnly && config.remoteKeys && !inputBlocked ? 'true' : undefined}
      className={cn(
        '@container app-no-drag flex min-h-0 min-w-0 flex-col overflow-hidden bg-background text-foreground',
        fullscreen ? 'fixed inset-0 z-40' : 'relative h-full w-full flex-1',
      )}
    >
      {!props.nativeCatalog && <SunshineToolbar application={native ? !!target && target.kind !== 'display' : !!host.sunshineApp}
        native={native?.permissions}
        macHost={native?.hostPlatform === 'macos'}
        nativePreferences={props.nativeTarget ? undefined : session.nativePreferences}
        nativeCapabilities={capabilities}
        selectedDisplay={props.nativeTarget ? undefined : native?.selected}
        currentSurfaceId={props.nativeTarget?.nativeSurfaceId}
        surfaces={native?.granted && !paused ? native.surfaces?.filter(s => s.kind === 'display'
          || native.permissions.extra?.applications === true) : undefined}
        surfaceFeatures={native?.features}
        nativePower={native?.power}
        onNativePower={request => sunshine.nativePower(sessionId, request)}
        nativeLayout={native?.layout}
        nativeLayoutKey={desktopScope(adapter, host.id, config.port)}
        nativeTransfers={native?.transfers}
        transferControls={transferControls}
        pasteKind={pasteOffer?.pasteKind}
        onNativeLayout={request => sunshine.nativeDisplayLayout(sessionId, request)}
        onNativeTransfer={request => sunshine.nativeTransfer(sessionId, request)}
        onNativeMicrophone={enabled => {
          const send = () => void sunshine.nativeMicrophone(sessionId, enabled).catch(error => notify(String(error)));
          if (enabled && panel) {
            afterFocus.current = send;
            setPanel(null);
          } else send();
        }}
        nativePeerId={native?.peerId}
        windowPlacement={placement}
        windowMinimized={!!minimized}
        onOpenSurface={(id, newInstance) => sunshine.openNativeSurface(sessionId, id, newInstance ? { newInstance } : undefined)}
        onShortcut={chord => {
          if (!playing || config.viewOnly || (native ? !native.permissions.input : !usesSunshineWebInput())) return;
          afterFocus.current = () => void sunshine.nativeShortcut(sessionId, chord).catch(error => notify(String(error)));
          setPanel(null);
        }}
        onWindowAction={action => {
          if (!manageWindow) return;
          if (minimized) {
            if (action === 'restore') restoreWindow();
            return;
          }
          afterFocus.current = () => {
            const rect = surface.current?.getBoundingClientRect();
            if (!rect?.width || !rect.height) return;
            const scale = native?.windowState ? native.windowState.dpi / 96 : window.devicePixelRatio;
            const size = (value: number) => Math.max(64, Math.min(8192, Math.round(value * scale)));
            void sunshine.nativeWindow(sessionId, action !== 'resize' ? { action }
              : { action, width: size(rect.width), height: size(rect.height) }).catch(reason => notify(String(reason)));
          };
          setPanel(null);
        }}
        onRefreshSurfaces={() => sunshine.nativeDiscover(sessionId)}
        onSelectDisplay={id => void sunshine.nativeDisplay(sessionId, id).catch(e => notify(String(e)))}
        sessionId={sessionId}
        hostLabel={title}
        desktop={desktop}
        onAudit={() => { setPanel(null); setAudit(true); }}
        config={config} displays={displays} configure={toolbarConfigure} stats={stats} playing={playing && !paused} reconfiguring={reconfiguring}
        pointerLocked={usesSunshineWebInput() ? pointerLocked : undefined}
        reconnectSeconds={reconfiguring ? reconnectSeconds : undefined} onCancelReconnect={() => void close()}
        fullscreen={fullscreen} detached={!!detached} revealed={((revealed || hovering) && !pointerLocked) ||
          (usesSunshineWebInput() && config.lockMouse && !pointerLocked && !config.viewOnly && (!native || !!native.permissions.input))}
        notice={showMinimized && !panel && !audit ? '' : notice}
        panel={panel} setPanel={setPanel}
        onHover={active => {
          setHovering(active);
          if (!active && autoHide) reveal();
        }}
        onFullscreen={() => void changeFullscreen(!fullscreen)}
        onMove={() => void move()}
        onOpenApps={detached || native ? undefined : () => {
          setPanel(null);
          void changeFullscreen(false).then(() => showApps(host));
        }}
        onClose={() => void close()}
        onReconnect={() => { setPanel(null); reconnect(); }}
        onCommand={command}
      />}
      {native?.power?.state === 'pending' && panel !== 'power' && !paused && (
        <div className="shrink-0 bg-background" data-sunshine-overlay>
          <PowerCountdown key={native.power.requestId} event={native.power}
            cancel={() => sunshine.nativePower(sessionId, { action: 'cancel', requestId: native.power!.requestId })} />
        </div>
      )}
      {audit && <RemoteDesktopAuditDialog open onOpenChange={setAudit} sessionId={sessionId} hostLabel={title} />}
      <div
        ref={surface}
        data-section="sunshine-video"
        className={cn('relative min-h-0 min-w-0 flex-1 overflow-hidden', playing || reconfiguring ? 'bg-black' : 'bg-muted/20')}
      >
        {isVisible && showMinimized && !panel && !audit && (
          <div data-sunshine-overlay className="absolute inset-0 z-10 flex flex-col items-center gap-3 overflow-auto bg-background px-3 py-12 text-center text-sm [&>*]:shrink-0 [&>:first-child]:mt-auto [&>:last-child]:mb-auto">
            <MonitorOff size={24} className="text-muted-foreground" />
            <span>{text('远端应用已最小化', 'Remote application minimized')}</span>
            {!canRestore && usesSunshineWebInput() && <p className="text-xs text-muted-foreground">
              {session.macHostHint
                ? text('请在远端 Mac 上还原窗口后继续。', 'Restore the window on the remote Mac to continue.')
                : text('请在 Windows 上还原窗口后继续。', 'Restore the window on Windows to continue.')}
            </p>}
            {canRestore && <Button size="sm" disabled={restoring} onClick={restoreWindow}>
              {text('还原窗口', 'Restore window')}
            </Button>}
            {notice && <p role="status" className="max-w-sm break-words text-xs text-muted-foreground">{notice}</p>}
          </div>
        )}
        {isVisible && black && !dismissed && !panel && !audit && (
          <div data-sunshine-overlay className="absolute bottom-8 left-1/2 z-10 flex w-max max-w-[95%] -translate-x-1/2 flex-wrap items-center justify-center gap-2 rounded-xl border bg-popover px-3 py-2 text-sm text-popover-foreground">
            <span role="status" className="max-w-sm">
              {confirmRepair
                ? text('重建会断开这台主机上的所有 Sunshine 串流，不会重启电脑。', 'Rebuilding disconnects all Sunshine streams on this host. The PC will stay on.')
                : text('屏幕可能已熄灭。先在画面内移动鼠标，仍然黑屏再重建串流。', 'The display may be asleep. Move the pointer over the desktop first. If it stays black, rebuild the stream.')}
            </span>
            <Button type="button" variant="ghost" size="sm" onClick={() => confirmRepair ? setConfirmRepair(false) : setDismissed(true)}>
              {confirmRepair ? text('取消', 'Cancel') : text('忽略', 'Dismiss')}
            </Button>
            {confirmRepair
              ? <Button key="confirm" type="button" size="sm" onClick={() => {
                  setConfirmRepair(false);
                  void sunshine.command(sessionId, 'rebuildDesktop').catch(error => notify(String(error)));
                }}>{text('确认重建', 'Confirm rebuild')}</Button>
              : <Button key="ask" type="button" size="sm" onClick={() => setConfirmRepair(true)}>
                  {text('重建桌面串流', 'Rebuild desktop stream')}
                </Button>}
          </div>
        )}
        {native?.approval ? (
          <div className="absolute inset-0 flex items-center justify-center overflow-auto p-3">
            <div className="flex max-h-full min-h-0 w-full max-w-[420px] flex-col">
              <NativeApprovalCard key={JSON.stringify([sessionId, native.approval])}
                limitedLocally={session.nativePreferences && (
                  (session.nativePreferences.viewOnly && (!capabilities || capabilities.includes('input'))) ||
                  (!session.nativePreferences.audio && (!capabilities || capabilities.includes('audio'))) ||
                  (!session.nativePreferences.gamepad && (!capabilities || capabilities.includes('gamepad'))) ||
                  (!session.nativePreferences.clipboard && capabilities?.includes('clipboard')))}
                deviceTitle={adapter === 'terndock.remote' ? title : undefined} sessionId={sessionId} peer={native.approval} onClose={() => void close()} />
            </div>
          </div>
        ) : paused ? (
          <div role="status" className="absolute inset-0 flex flex-col items-center gap-3 overflow-auto bg-background p-5 text-center [&>*]:shrink-0 [&>:first-child]:mt-auto [&>:last-child]:mb-auto">
            {native?.recovering
              ? <LoaderCircle size={22} className="animate-spin text-muted-foreground" />
              : <Pause size={22} className="text-muted-foreground" />}
            <h2 className="text-base font-medium">{native?.waitingDesktop
              ? session.macHostHint ? text('正在等待 Mac 桌面恢复', 'Waiting for the Mac desktop')
                : text('正在等待 Windows 桌面恢复', 'Waiting for the Windows desktop')
              : native?.recovering
              ? text('连接中断，正在重新连接…', 'Connection interrupted. Reconnecting…')
              : text('远端已暂停共享', 'Sharing paused by the host')}</h2>
            <p className="max-w-md text-sm text-muted-foreground">{native?.waitingDesktop
              ? session.macHostHint
                ? text('请在远端解锁 Mac。桌面恢复后将自动重连。', 'Unlock the remote Mac. TD will reconnect when the desktop is available.')
                : text('请解锁原来的 Windows 桌面。3 分钟内恢复会自动重连。',
                  'The desktop or network changed. Unlock the original Windows session. Remote will wait up to 3 minutes without sending any input.')
              : native?.recovering
              ? text('已暂停键盘和鼠标输入。', 'Keyboard and mouse input are on hold until the connection resumes.')
              : text('对方继续共享后，画面将自动恢复。', 'Video will resume when the host continues sharing.')}</p>
            {native?.waitingDesktop && <RdpLoginAction targets={login} />}
            <Button variant="outline" size="sm" onClick={() => void close()}>{text('断开连接', 'Disconnect')}</Button>
          </div>
        ) : props.nativeCatalog && native?.granted && native.surfaces && !failed ? (
          <div className="absolute inset-0 overflow-auto p-5">
            <section className="mx-auto max-w-2xl rounded-xl border bg-background shadow-sm">
              <header className="flex items-center justify-between border-b px-4 py-2">
                <h2 className="truncate font-medium"><bdi>{title}</bdi> · {text('远程应用', 'Remote apps')}</h2>
                <Button variant="ghost" size="sm" onClick={() => void close()}>{text('关闭列表', 'Close list')}</Button>
              </header>
              <DesktopSurfacePicker catalog link={{ sessionId, address: host.hostname }} text={text} surfaces={native.surfaces}
                applicationAccess={!native.permissions.extra?.applications ? 'permission'
                  : native.features?.includes('window') ? 'allowed' : 'unsupported'}
                scope={desktopScope(desktopPluginId(host), host.id, config.port!)} peerId={native.peerId}
                canLaunch={!config.viewOnly && native.permissions.input}
                canCreateInstance={native.features?.includes('newInstance')}
                onRefresh={() => sunshine.nativeDiscover(sessionId)}
                onOpen={(id, newInstance) => sunshine.openNativeSurface(sessionId, id, { newInstance })}
                onClose={() => {}} />
            </section>
          </div>
        ) : showMinimized ? null : reconfiguring ? (
          <div className="absolute inset-0 grid place-items-center overflow-auto bg-neutral-950 p-4 text-neutral-200">
            <div className="flex max-w-sm flex-col items-center gap-3 text-center">
              <div role="status" className="flex items-center gap-2 text-sm">
                <LoaderCircle className="animate-spin" size={16} />
                {text('正在恢复画面…', 'Restoring video…')}
              </div>
              {reconnectSeconds >= 6 && <p className="text-xs text-neutral-400">
                {native ? text('画面恢复后即可继续操作。', 'You can continue when the picture returns.')
                  : text('解锁或切换 Windows 会话可能需要几秒钟，无需再次输入 PIN。',
                    'Windows may take a moment to switch desktops. No need to enter your PIN again.')}
              </p>}
              {reconnectSeconds >= 15 && detail && <p className="text-xs text-neutral-400">{detail}</p>}
              <Button type="button" variant="ghost" size="sm" onClick={() => void close()}>
                {text('取消重连', 'Cancel reconnect')}
              </Button>
            </div>
          </div>
        ) : phase === 'pairing' ? (
          <div className="absolute inset-0 grid place-items-center overflow-auto p-5">
            <SunshinePairDialog key={JSON.stringify([host.id, host.hostname, config.port])} host={host}
              inTab tabId={detached ? undefined : sessionId} visible={isVisible}
              onPaired={() => {
                notify(text('配对成功，正在连接', 'Paired. Connecting…'));
                reconnect();
              }} onClose={session.cancelPair} />
          </div>
        ) : !playing && (
          <div className="absolute inset-0 grid place-items-center overflow-auto p-5">
            <div className="flex max-w-md flex-col items-center gap-3 text-center">
              <div className="rounded-2xl border border-border/60 bg-background p-3 shadow-sm">
                {failed ? <MonitorOff size={24} className="text-muted-foreground" /> : native
                  ? <Monitor size={24} className="text-primary" /> : <Sun size={24} className="text-amber-500" />}
              </div>
              <div>
                <h2 className="break-words text-base font-medium">{title}</h2>
                {!nativeFailure && adapter !== 'terndock.remote' && host.hostname !== title && <span className="mt-1 block text-xs text-muted-foreground">{host.hostname}</span>}
              </div>
              {failed || waiting ? (
                <>
                  {nativeFailure && <NativeConnectionFailure host={host} sessionId={sessionId}
                    failedAt={session.failedAt} failureCode={session.failureCode} detail={detail} onClose={close} onRetry={reconnect}
                    onWait={session.waitForHost}
                    onWake={!detached && capabilities?.includes('wake') && wakeMac(host)
                      ? session.wakeAndConnect : undefined}
                    onReattach={detached ? move : undefined} />}
                  {failed && !nativeFailure && (
                    <p role="alert" className="max-w-full break-words text-sm text-muted-foreground">
                      {pairingRejected
                        ? text('Sunshine 在线，但已拒绝这台电脑的配对。请重新配对，并在主机上确认新的 PIN。',
                          'Sunshine is online but rejected this computer’s pairing. Pair again and confirm the new PIN on the host.')
                        : !native && host.sunshineApp && session.startCode === 'START_UNCONFIRMED'
                        ? text('主机未确认应用已启动。如果刚使用过 RDP，请在「远程应用」中打开 Desktop，解锁 Windows 后再切换到该应用。',
                          'The host did not confirm the app started. After using RDP, open Desktop in Remote apps, unlock Windows, then switch to this app.')
                        : detail || text('连接中断', 'Connection interrupted')}
                    </p>
                  )}
                  {failed && props.nativeTarget && !props.nativeTarget.nativeSurfaceId.startsWith('display:') && (
                    <p className="text-xs leading-relaxed text-muted-foreground">
                      {text('若原连接已关闭，请回到主机列表，从「远程应用」重新打开此应用。',
                        'If the original connection closed, reopen this app from Remote apps in the host list.')}
                    </p>
                  )}
                  {offerLogin && <RdpLoginAction targets={login} />}
                  {session.offerVirtual && (
                    <p className="text-xs leading-relaxed text-muted-foreground">
                      {text('试用虚拟副屏不会切断 RDP。连接成功后会记住选择。',
                        'Try a virtual display while keeping the main display and RDP session. The selection is saved after video starts.')}
                    </p>
                  )}
                  {!nativeFailure && <div className="flex flex-wrap justify-center gap-2">
                    <Button type="button" variant="outline" size="sm" onClick={() => void close()}>{text('关闭', 'Close')}</Button>
                    {failed && !native && !detached && !pairingRejected && <Button variant="outline" size="sm" onClick={()=>showApps(host)}>{text('远程应用','Remote apps')}</Button>}
                    {failed && !native && !session.startCode && !pairingRejected && <Button type="button" variant="outline" size="sm" onClick={session.pair}>{text('重新配对', 'Pair again')}</Button>}
                    {session.offerVirtual && <Button type="button" variant="outline" size="sm" onClick={session.retryVirtual}>
                      {text('改用虚拟副屏', 'Try virtual display')}
                    </Button>}
                    <Button type="button" size="sm" onClick={pairingRejected ? session.pair : reconnect}>
                      {pairingRejected ? text('重新配对', 'Pair again')
                        : failed && props.nativeTarget?.nativeNewInstance ? text('重试新建窗口', 'Retry new window')
                        : failed ? text('重新连接', 'Reconnect') : text('连接桌面', 'Connect to desktop')}
                    </Button>
                  </div>}
                </>
              ) : (
                <>
                  {session.bootProgress ? <NativeBootStatus progress={session.bootProgress} visible={isVisible} macHost={session.macHostHint} /> :
                  <div role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
                    <LoaderCircle className="shrink-0 animate-spin" size={15} />
                    {detail || (phase === 'probing'
                      ? text('正在检查主机…', 'Checking host…')
                      : props.nativeCatalog ? text('正在获取应用列表…', 'Loading apps…')
                      : props.nativeTarget && !props.nativeTarget.nativeSurfaceId.startsWith('display:') || !native && host.sunshineApp ? text('正在连接应用…','Connecting to app…') : text('正在连接远程桌面…', 'Connecting to desktop…'))}
                  </div>}
                  {session.waitForLogin && session.booting !== 'login'
                    && <RdpLoginAction targets={login} onWait={session.waitForLogin} />}
                  <Button type="button" variant="ghost" size="sm" onClick={() => {
                    if (!session.bootProgress || session.cancelBoot()) void close();
                  }}>
                    {session.bootProgress ? text('停止重连并关闭', 'Stop reconnecting and close') : text('取消', 'Cancel')}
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
