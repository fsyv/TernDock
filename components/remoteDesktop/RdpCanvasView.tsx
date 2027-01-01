import { isLocalAppSwitch, pendingCommandKeys } from './commandChord';
import { useCanvasGesture } from './canvasGesture';
import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { AlertCircle, UploadCloud } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { useClipboardBackend } from '../../application/state/useClipboardBackend';
import { buildRdpClipboardItemData, nextRdpClipboardGuardState, selectRdpClipboardData, shouldPushLocalClipboardToRdp } from '../../domain/rdpClipboard';
import type { RdpServerRedirectionEvent } from '../../domain/rdpRedirection';
import { ironrdp } from '../../packages/netcatty-ironrdp-wasm/package.json';
import {
  DEFAULT_RDP_HIGH_DPI,
  mapViewportToVirtualDesktopCoords,
  resolveEffectiveRdpSecurityMode,
  resolveNextRdpAutoFallback,
  resolveRdpViewport,
  splitWindowsUserDomain,
  type MonitorLayoutSpec,
  type NormalizedRdpConfig,
  type RdpAutoFallbackStage,
  type RdpDisplayControlCaps,
  type RdpNegotiatedSecurityInfo,
} from '../../domain/remoteDesktop';
import {
  permilleToFramebufferCoord,
  resolveChordToRdpScancodes,
  resolveKeyToRdpScancode,
  type RemoteDesktopAction,
} from '../../domain/remoteDesktopActionCodec';
import { buildRdpFileContentsRequest, buildRdpFileContentsResponse } from '../../infrastructure/remoteDesktop/rdpFileContents';
import { scheduleRemoteInput, waitForRemoteInput } from '../../infrastructure/remoteDesktop/remoteInputTiming';
import { isRemoteDesktopAiControlling } from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import type { RemoteDesktopSharedFolder } from '../../infrastructure/remoteDesktop/remoteDesktopSharedFolders';
import {
  captureFrameFromCanvas,
  type RemoteDesktopCaptureRequest,
  type RemoteDesktopProviderFrame,
} from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';
import { cn } from '../../lib/utils';
import { toast } from '../ui/toast';
import { RDP_TEXT_PAUSE_MS, rdpTextUnits } from '../../domain/rdpText';
import { RdpAudioPlayer, type RdpAudioMessage } from './rdpAudioPlayer';
import { observeRdpDisplay, rdpDisplayScale, rdpInitialSize, rdpNativeCanvasSize } from './rdpDisplay';
import { createRdpCursorStyleHandler } from './rdpCursor';
import {
  createRdpLockKeySynchronizer,
  dispatchRdpKeyboardInput,
  isRdpLockKeyEvent,
  isRdpLockKeyShortcutEvent,
} from './rdpLockKeys';
import { domCodeToRdpScancode, rdpKeyboardCode, RDP_SPECIAL_CHORDS } from './rdpScancodeMap';
import {
  computeClipboardUploadProgress,
  getRemoteDesktopBridge,
  isRemoteDesktopGrabReleaseChord,
  tr,
  type ClipboardPushResult,
  type RemoteDesktopCanvasHandle,
  type RemoteDesktopClipboardFileOffer,
  type RemoteDesktopClipboardTransferState,
  type RemoteDesktopDisplayMode,
  type RemoteDesktopRdpdrRequest,
  type RemoteDesktopRecordingCaptureHandle,
} from './remoteDesktopHelpers';
import {
  captureCanvasPng,
  captureCanvasThumbnailJpeg,
  createStableCanvasCaptureStream,
} from './remoteDesktopVideoCapture';
import type { RemoteDesktopSpecialKeyId } from './vncKeymap';
import {
  focusRemoteDesktopInput,
  redirectRemoteDesktopFocus,
  anchorRemoteIme,
  positionRemoteImeInput,
  remoteImeProps,
  resetRemoteIme,
  shouldSkipImeKeyDown,
  syncRemoteDesktopImeFocus,
} from './remoteDesktopImeInput';

import type {
  ClipboardData as IronClipboardData,
  DeviceEvent as IronDeviceEvent,
  Session as IronSession,
} from '@netcatty/ironrdp-wasm';

type IronRdpModule = typeof import('@netcatty/ironrdp-wasm');
// The package manifest describes the WASM actually shipped. The source patch
// can land before a new bundle, and older builders reject unknown extensions.
const supportsServerRedirection = ironrdp.patches.includes('0014-follow-server-redirection.patch');
type BuildDeviceEvents = (mod: IronRdpModule) => IronDeviceEvent[];

function submitDeviceEvents(session: IronSession, mod: IronRdpModule, build: BuildDeviceEvents) {
  const tx = new mod.InputTransaction();
  for (const event of build(mod)) tx.addEvent(event);
  session.applyInputs(tx);
}

// Windows Terminal can still reorder text in 24-character transactions.
// Pace complete Unicode scalars, keeping press/release in the same transaction.
type DeferredKey = { code: string; scan: number; down: boolean };
type LocalText = {
  queue: (string | DeferredKey)[];
  next: number;
  held: Map<string, number>;
  releaseSentKeys: () => void;
  cancelStep?: () => void;
};

function deferKey(job: LocalText, code: string, scan: number, down: boolean) {
  job.queue.push({ code, scan, down });
  if (down) job.held.set(code, scan);
  else job.held.delete(code);
}

function rdpTextEvents(ch: string): BuildDeviceEvents {
  return ({ DeviceEvent }) => {
    if (ch === '\n' || ch === '\t') {
      const code = ch === '\n' ? 0x001c : 0x000f;
      return [DeviceEvent.keyPressed(code), DeviceEvent.keyReleased(code)];
    }
    return [DeviceEvent.unicodePressed(ch), DeviceEvent.unicodeReleased(ch)];
  };
}

let ironRdpInitPromise: Promise<IronRdpModule> | null = null;

async function loadIronRdp(): Promise<IronRdpModule> {
  if (!ironRdpInitPromise) {
    ironRdpInitPromise = (async () => {
      const mod = await import('@netcatty/ironrdp-wasm');
      await mod.default();
      mod.setup('warn');
      return mod;
    })().catch((err) => {
      ironRdpInitPromise = null;
      throw err;
    });
  }
  return ironRdpInitPromise;
}

const FILE_CONTENTS_FLAG_SIZE = 0x00000001;
const FILE_CONTENTS_FLAG_RANGE = 0x00000002;
const FILE_CHUNK_SIZE = 64 * 1024;
const PROGRESS_THROTTLE_MS = 100;

interface WebkitFileSystemEntryLike {
  isDirectory?: boolean;
}

export interface RdpIronErrorKindMap {
  General: number;
  WrongPassword: number;
  LogonFailure: number;
  AccessDenied: number;
  RDCleanPath: number;
  ProxyConnect: number;
  NegotiationFailure: number;
}

export interface RdpConnectFailureOutcome {
  nextFallbackStage: Exclude<RdpAutoFallbackStage, 'none'> | null;
  message: string;
  isAuthError: boolean;
  kind?: number;
}

export function classifyRdpConnectFailure(
  err: unknown,
  errorKinds: RdpIronErrorKindMap,
  configuredMode: NormalizedRdpConfig['securityMode'] | undefined,
  currentStage: RdpAutoFallbackStage,
): RdpConnectFailureOutcome {
  const ironErr = err as { kind?: () => number; backtrace?: () => string; message?: string };
  const kind = typeof ironErr?.kind === 'function' ? ironErr.kind() : undefined;
  const rawMsg = typeof ironErr?.backtrace === 'function'
    ? ironErr.backtrace()
    : err instanceof Error
      ? err.message
      : String(err);

  const isAuthError =
    kind === errorKinds.WrongPassword
    || kind === errorKinds.LogonFailure
    || kind === errorKinds.AccessDenied;
  const canTriggerAutoFallback =
    kind === errorKinds.NegotiationFailure
    || kind === errorKinds.General;

  // CRITICAL: In `auto` mode, if negotiation fails BEFORE credentials are sent,
  // step through NLA -> TLS -> Standard RDP. NEVER auto-retry on WrongPassword /
  // LogonFailure / AccessDenied (or transport/proxy/unknown errors) to prevent
  // Windows NLA account lockout or false downgrades!
  const nextFallbackStage = canTriggerAutoFallback
    ? resolveNextRdpAutoFallback({
        configuredMode,
        currentStage,
        isNegotiationFailure: kind === errorKinds.NegotiationFailure,
        isAuthError,
        errorMessage: rawMsg,
      })
    : null;

  return {
    nextFallbackStage,
    message: rawMsg.split('\n')[0] || 'RDP connection failed',
    isAuthError,
    kind,
  };
}

function getDataTransferItemEntry(item: DataTransferItem): WebkitFileSystemEntryLike | null {
  const maybeItem = item as DataTransferItem & {
    webkitGetAsEntry?: () => WebkitFileSystemEntryLike | null;
  };
  return typeof maybeItem.webkitGetAsEntry === 'function' ? maybeItem.webkitGetAsEntry() : null;
}

export interface RdpCanvasViewProps {
  sessionId: string;
  wsUrl: string;
  hostname: string;
  port: number;
  username: string;
  password: string;
  domain: string;
  rdpConfig: NormalizedRdpConfig;
  autoFallbackStage: RdpAutoFallbackStage;
  isVisible: boolean;
  isFocused?: boolean;
  displayMode: RemoteDesktopDisplayMode;
  highDpi?: boolean;
  mapCmdToCtrl?: boolean;
  viewOnly: boolean;
  clipboardSyncEnabled: boolean;
  audioMuted: boolean;
  audioVolume: number;
  keyboardGrabActive: boolean;
  sharedFolders?: readonly RemoteDesktopSharedFolder[];
  fixedResolution?: { width: number; height: number } | null;
  monitorLayout?: readonly MonitorLayoutSpec[];
  activeMonitorIndex?: 'all' | number;
  onDisplayControlCaps?: (caps: RdpDisplayControlCaps) => void;
  onFpsChange?: (fps: number) => void;
  onRequestReleaseGrab: () => void;
  onConnected: (info: {
    width: number;
    height: number;
    encrypted?: boolean;
    securityInfo?: RdpNegotiatedSecurityInfo;
  }) => void;
  onDesktopResize: (size: { width: number; height: number }) => void;
  onRemoteClipboardFilesChange?: (files: RemoteDesktopClipboardFileOffer[]) => void;
  onClipboardFileTransferStatus?: (status: string | null) => void;
  onClipboardTransferChange?: (transfer: RemoteDesktopClipboardTransferState | null) => void;
  onNegotiationFallbackNeeded?: (nextStage: Exclude<RdpAutoFallbackStage, 'none'>) => void;
  redirectedSessionId?: number;
  redirectionPasswordCookie?: Uint8Array;
  onServerRedirection?: (event: RdpServerRedirectionEvent) => void;
  onError: (error: { message: string; isAuthError?: boolean; kind?: number }) => void;
  onDisconnected: (reason?: string) => void;
}

function extractAuthTokenFromWsUrl(wsUrl: string): string {
  try {
    const parsed = new URL(wsUrl);
    return parsed.searchParams.get('token') || 'netcatty';
  } catch {
    return 'netcatty';
  }
}

export const RdpCanvasView = React.memo(forwardRef<RemoteDesktopCanvasHandle, RdpCanvasViewProps>(
  function RdpCanvasView(
    {
      sessionId,
      wsUrl,
      hostname,
      port,
      username,
      password,
      domain,
      rdpConfig,
      autoFallbackStage,
      isVisible,
      isFocused = true,
      displayMode,
      highDpi = DEFAULT_RDP_HIGH_DPI,
      mapCmdToCtrl = false,
      viewOnly,
      clipboardSyncEnabled,
      audioMuted,
      audioVolume,
      keyboardGrabActive,
      sharedFolders = [],
      fixedResolution = null,
      monitorLayout = [],
      activeMonitorIndex = 'all',
      onDisplayControlCaps,
      onFpsChange,
      onRequestReleaseGrab,
      onConnected,
      onDesktopResize,
      onRemoteClipboardFilesChange,
      onClipboardFileTransferStatus,
      onClipboardTransferChange,
      onNegotiationFallbackNeeded,
      redirectedSessionId,
      redirectionPasswordCookie,
      onServerRedirection,
      onError,
      onDisconnected,
    },
    ref,
  ) {
    const { t } = useI18n();
    const { readClipboardForSync, writeClipboardText } = useClipboardBackend();
    const containerRef = useRef<HTMLDivElement | null>(null);
    const viewportRef = useRef<HTMLDivElement | null>(null);
    const canvasRef = useRef<HTMLCanvasElement | null>(null);
    const [containerSize, setContainerSize] = useState(() => ({
      width: 0,
      height: 0,
      dpr: typeof window === 'undefined' ? 1 : window.devicePixelRatio || 1,
    }));
    const pendingPointerRef = useRef<{ clientX: number; clientY: number } | null>(null);
    const pointerRafRef = useRef<number | null>(null);
    const lastSentPointerRef = useRef<{ x: number; y: number } | null>(null);
    const pressedButtons = useRef(new Set<number>());
    const pressedScancodes = useRef(new Map<string, number>());
    const inputGeneration = useRef(0);
    const localText = useRef<LocalText | null>(null);
    const cancelLocalText = useCallback(() => {
      const job = localText.current;
      localText.current = null;
      job?.cancelStep?.();
      job?.releaseSentKeys();
    }, []);
    const capturedPointer = useRef<number | null>(null);
    const imeInputRef = useRef<HTMLTextAreaElement | null>(null);
    const imeAnchor = useRef<{ x: number; y: number } | null>(null);
    const resetIme = useCallback(() => resetRemoteIme(imeInputRef.current), []);
    useLayoutEffect(() => {
      resetIme();
      return cancelLocalText;
    }, [cancelLocalText, resetIme, sessionId, wsUrl, keyboardGrabActive, isVisible, isFocused, viewOnly, activeMonitorIndex]);
    const sessionRef = useRef<IronSession | null>(null);
    const displayRef = useRef<ReturnType<typeof observeRdpDisplay> | null>(null);
    // A clipboard read may finish after a newer copy, or after the user
    // switches away and back to the same session. A focus check alone cannot
    // distinguish either case.
    const clipboardRevision = useRef(0);
    useLayoutEffect(() => {
      clipboardRevision.current++;
    }, [sessionId, wsUrl, isVisible, isFocused, viewOnly, clipboardSyncEnabled]);
    const announcedClipboardSessions = useRef(new WeakSet<IronSession>());
    // A CLIPRDR reply can arrive after an automated Ctrl+C finishes. Keep the
    // local clipboard isolated until the user resumes input on this desktop.
    const automatedInput = useRef(false);
    const modRef = useRef<IronRdpModule | null>(null);
    const isLocalInputHeld = useCallback(() => localText.current !== null
      || pressedButtons.current.size > 0 || pressedScancodes.current.size > 0, []);
    const [lockKeySync] = useState(() => createRdpLockKeySynchronizer({ isInputHeld: isLocalInputHeld }));
    const audioPlayerRef = useRef<RdpAudioPlayer | null>(null);
    const lastAltRightUpRef = useRef(0);
    const lastClipboardGuardStateRef = useRef<ReturnType<typeof nextRdpClipboardGuardState>>({
      lastText: '', lastPngFingerprint: null,
    });
    const uploadedFilesRef = useRef<File[]>([]);
    const uploadTransferIdRef = useRef<string>('');
    const uploadedHighWaterByIndexRef = useRef<Map<number, number>>(new Map());
    const lastUploadProgressEmitRef = useRef<number>(0);
    const remoteFilesRef = useRef<{ clipDataId?: number; files: RemoteDesktopClipboardFileOffer[] }>({ files: [] });
    const nextStreamIdRef = useRef(1);
    const pendingDownloadsRef = useRef<
      Map<
        number,
        {
          transferId: string;
          file: RemoteDesktopClipboardFileOffer;
          fileIndex: number;
          clipDataId?: number;
          stage: 'size' | 'range';
          totalSize: number;
          offset: number;
          saveStreamId: string | null;
          lastProgressEmitAt: number;
        }
      >
    >(new Map());
    const dragDepthRef = useRef(0);
    const [remoteSize, setRemoteSize] = useState<{ width: number; height: number }>({
      width: rdpConfig.width || 1920,
      height: rdpConfig.height || 1080,
    });
    const [cursorCss, setCursorCss] = useState<string>('default');
    const [dragOverlayState, setDragOverlayState] = useState<{
      active: boolean;
      itemCount: number;
      blockedReason?: 'disabled' | 'view-only';
    }>({ active: false, itemCount: 0 });

    const callbacksRef = useRef({
      onConnected,
      onDesktopResize,
      onRemoteClipboardFilesChange,
      onClipboardFileTransferStatus,
      onClipboardTransferChange,
      onNegotiationFallbackNeeded,
      onServerRedirection,
      onDisplayControlCaps,
      onFpsChange,
      onError,
      onDisconnected,
      onRequestReleaseGrab,
    });
    callbacksRef.current = {
      onConnected,
      onDesktopResize,
      onRemoteClipboardFilesChange,
      onClipboardFileTransferStatus,
      onClipboardTransferChange,
      onNegotiationFallbackNeeded,
      onServerRedirection,
      onDisplayControlCaps,
      onFpsChange,
      onError,
      onDisconnected,
      onRequestReleaseGrab,
    };

    const propsRef = useRef({
      sessionId,
      viewOnly,
      clipboardSyncEnabled,
      isVisible,
      isFocused,
      keyboardGrabActive,
      displayMode,
      highDpi,
      mapCmdToCtrl,
      sharedFolders,
      fixedResolution,
      monitorLayout,
      activeMonitorIndex,
    });
    propsRef.current = {
      sessionId,
      viewOnly,
      clipboardSyncEnabled,
      isVisible,
      isFocused,
      keyboardGrabActive,
      displayMode,
      highDpi,
      mapCmdToCtrl,
      sharedFolders,
      fixedResolution,
      monitorLayout,
      activeMonitorIndex,
    };

    const activeMonitorRect = useMemo(
      () => activeMonitorIndex === 'all' ? null : resolveRdpViewport(remoteSize, monitorLayout, activeMonitorIndex),
      [activeMonitorIndex, monitorLayout, remoteSize],
    );

    // IronRDP resizes its backing canvas before React gets the resize event.
    // Read the actual bitmap dimensions for screenshots and each video frame.
    const readViewport = useCallback(() => {
      const canvas = canvasRef.current;
      const current = propsRef.current;
      return canvas ? resolveRdpViewport(canvas, current.monitorLayout, current.activeMonitorIndex) : null;
    }, []);

    const activeMonitorRectRef = useRef(activeMonitorRect);
    activeMonitorRectRef.current = activeMonitorRect;

    // A different monitor or scale has its own origin.
    useLayoutEffect(() => {
      imeAnchor.current = null;
      const container = containerRef.current;
      if (container) {
        container.scrollLeft = 0;
        container.scrollTop = 0;
      }
    }, [activeMonitorIndex, displayMode]);

    useLayoutEffect(() => {
      const input = imeInputRef.current;
      const container = containerRef.current;
      if (input && container) positionRemoteImeInput(input, container, imeAnchor.current);
    }, [containerSize, activeMonitorIndex, displayMode]);

    // Sync user mute / volume to audio player
    useEffect(() => {
      if (audioPlayerRef.current) {
        audioPlayerRef.current.setMuted(audioMuted);
        audioPlayerRef.current.setVolume(audioVolume);
      }
    }, [audioMuted, audioVolume]);

    const applyDeviceEvents = useCallback((buildEvents: BuildDeviceEvents) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod) return;
      try {
        submitDeviceEvents(session, mod, buildEvents);
      } catch {
        // Session may have just closed
      }
    }, []);

    const discardPointerMove = useCallback(() => {
      if (pointerRafRef.current !== null) {
        window.cancelAnimationFrame(pointerRafRef.current);
        pointerRafRef.current = null;
      }
      pendingPointerRef.current = null;
    }, []);

    const releaseCapture = useCallback(() => {
      const id = capturedPointer.current;
      capturedPointer.current = null;
      const canvas = canvasRef.current;
      if (id !== null && canvas?.hasPointerCapture(id)) canvas.releasePointerCapture(id);
    }, []);

    const resetInputState = useCallback(() => {
      inputGeneration.current += 1;
      cancelLocalText();
      discardPointerMove();
      pressedButtons.current.clear();
      pressedScancodes.current.clear();
      lastAltRightUpRef.current = 0;
      releaseCapture();
      lastSentPointerRef.current = null;
    }, [cancelLocalText, discardPointerMove, releaseCapture]);

    const releaseAllInputs = useCallback(() => {
      resetInputState();
      lockKeySync.onInputsReleased();
      try {
        sessionRef.current?.releaseAllInputs();
      } catch { /* ignore */ }
    }, [lockKeySync, resetInputState]);

    // Only the physical keyboard/pointer lose focus on a tab switch. Sending
    // releaseAllInputs for an unrelated blur breaks in-flight MCP drags/chords.
    const releaseLocalInputs = useCallback(() => {
      cancelLocalText();
      resetIme();
      clipboardRevision.current++;
      if (isLocalInputHeld()) {
        releaseAllInputs();
        return;
      }
      discardPointerMove();
      releaseCapture();
      lockKeySync.markNeedsSync();
    }, [cancelLocalText, discardPointerMove, isLocalInputHeld, lockKeySync, releaseAllInputs, releaseCapture, resetIme]);

    // Stop an in-flight drag or AI gesture before its coordinates can land
    // on another monitor, even if both displays have identical dimensions.
    useLayoutEffect(() => {
      if (sessionRef.current) releaseAllInputs();
    }, [activeMonitorIndex, activeMonitorRect?.left, activeMonitorRect?.top,
      activeMonitorRect?.width, activeMonitorRect?.height, releaseAllInputs]);

    const sendSpecialKey = useCallback(
      (id: RemoteDesktopSpecialKeyId) => {
        if (propsRef.current.viewOnly) return;
        const chord = RDP_SPECIAL_CHORDS[id];
        if (!chord || chord.length === 0) return;
        cancelLocalText();
        applyDeviceEvents((mod) => [
          ...chord.map((sc) => mod.DeviceEvent.keyPressed(sc)),
          ...[...chord].reverse().map((sc) => mod.DeviceEvent.keyReleased(sc)),
        ]);
      },
      [applyDeviceEvents, cancelLocalText],
    );

    const typeText = useCallback(
      (text: string) => {
        const session = sessionRef.current;
        const mod = modRef.current;
        const current = propsRef.current;
        if (!session || !mod || !text || current.viewOnly || !current.isVisible || !current.isFocused) return;
        const units = rdpTextUnits(text);
        if (localText.current) {
          for (const ch of units) localText.current.queue.push(ch);
          return;
        }
        // Keep short IME commits immediate. Enter and Tab in a paste always
        // get a cancellation point before they can submit or move focus.
        if (units.length === 1 || (units.length <= 4 && !/[\r\n\t]/.test(text))) {
          return applyDeviceEvents(m => units.flatMap(ch => rdpTextEvents(ch)(m)));
        }
        const sent = new Map<string, number>();
        const job: LocalText = {
          queue: units,
          next: 0,
          held: new Map(),
          releaseSentKeys() {
            // A queued chord can be interrupted. If interrupted, only
            // release keys that this paste actually pressed in this session.
            if (!sent.size || sessionRef.current !== session) return;
            for (const key of sent.keys()) pressedScancodes.current.delete(key);
            applyDeviceEvents(m => Array.from(sent.values(), scan => m.DeviceEvent.keyReleased(scan)));
          },
        };
        localText.current = job;
        const step = () => {
          if (localText.current !== job) return;
          const live = propsRef.current;
          if (sessionRef.current !== session || live.viewOnly || !live.isVisible || !live.isFocused
            || !canvasRef.current?.ownerDocument.hasFocus()
            || isRemoteDesktopAiControlling(live.sessionId)) return cancelLocalText();
          try {
            const item = job.queue[job.next++];
            if (typeof item === 'string') {
              submitDeviceEvents(session, mod, rdpTextEvents(item));
            } else {
              const { code, scan, down } = item;
              submitDeviceEvents(session, mod, m => [
                down ? m.DeviceEvent.keyPressed(scan) : m.DeviceEvent.keyReleased(scan),
              ]);
              if (down) {
                pressedScancodes.current.set(code, scan);
                sent.set(code, scan);
              } else {
                pressedScancodes.current.delete(code);
                sent.delete(code);
              }
            }
          } catch {
            // Never send the suffix (especially Enter) after a failed transaction.
            return cancelLocalText();
          }
          if (localText.current !== job) return;
          if (job.next === job.queue.length) localText.current = null;
          else job.cancelStep = scheduleRemoteInput(step, RDP_TEXT_PAUSE_MS);
        };
        step();
      },
      [applyDeviceEvents, cancelLocalText],
    );

    const captureScreenshot = useCallback(async (): Promise<Blob | null> => {
      const canvas = canvasRef.current;
      const viewport = readViewport();
      return canvas && viewport ? captureCanvasPng(canvas, viewport) : null;
    }, [readViewport]);

    const captureFrame = useCallback(
      (
        options?: RemoteDesktopCaptureRequest & {
          maxWidth?: number;
          protocol?: 'vnc' | 'rdp';
          hostLabel?: string;
          hostname?: string;
          includePreview?: boolean;
        },
      ): RemoteDesktopProviderFrame | null => {
        const canvas = canvasRef.current;
        const viewport = readViewport();
        if (!canvas || !viewport) return null;
        return captureFrameFromCanvas(canvas, {
          ...options,
          protocol: 'rdp',
        }, viewport);
      },
      [readViewport],
    );

    const getCanvasRect = useCallback((): DOMRect | null => {
      if (propsRef.current.activeMonitorIndex === 'all') return canvasRef.current?.getBoundingClientRect() ?? null;
      return activeMonitorRectRef.current ? viewportRef.current?.getBoundingClientRect() ?? null : null;
    }, []);

    const captureThumbnailJpeg = useCallback(async (): Promise<Uint8Array | null> => {
      const canvas = canvasRef.current;
      const viewport = readViewport();
      return canvas && viewport ? captureCanvasThumbnailJpeg(canvas, { viewport }) : null;
    }, [readViewport]);

    const createRecordingCapture = useCallback(
      (fps: number, includeAudio?: boolean): RemoteDesktopRecordingCaptureHandle | null => {
        const canvas = canvasRef.current;
        if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
        const audioPlayer = includeAudio ? audioPlayerRef.current : null;
        const audioStream = audioPlayer?.ensureCaptureAudioStream() ?? null;
        return createStableCanvasCaptureStream(canvas, fps, {
          readViewport,
          audioStream,
          onReleaseAudio: audioStream && audioPlayer
            ? () => audioPlayer.releaseCaptureAudioStream()
            : undefined,
        });
      },
      [readViewport],
    );

    const emitClipboardTransfer = useCallback((transfer: RemoteDesktopClipboardTransferState | null) => {
      callbacksRef.current.onClipboardTransferChange?.(transfer);
      callbacksRef.current.onClipboardFileTransferStatus?.(transfer?.message ?? null);
    }, []);

    const clearLocalClipboardFiles = useCallback(() => {
      if (uploadedFilesRef.current.length === 0) return;
      uploadedFilesRef.current = [];
      uploadedHighWaterByIndexRef.current.clear();
      uploadTransferIdRef.current = '';
      lastUploadProgressEmitRef.current = 0;
      emitClipboardTransfer(null);
    }, [emitClipboardTransfer]);

    const downloadRemoteClipboardFile = useCallback(async (fileIndex: number) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      const bridge = getRemoteDesktopBridge();
      if (!session || !mod || !bridge) return;
      const clipboard = remoteFilesRef.current;
      const file = clipboard.files.find((f) => f.index === fileIndex);
      if (!file || file.isDirectory) return;

      const beginRes = await bridge.saveClipboardFile({
        action: 'begin',
        fileName: file.name,
      });
      if (!beginRes?.ok || beginRes.canceled || !beginRes.streamId) {
        return;
      }
      if (sessionRef.current !== session || (clipboard.clipDataId === undefined && remoteFilesRef.current !== clipboard)) {
        void bridge.saveClipboardFile({ action: 'abort', streamId: beginRes.streamId }).catch(() => {});
        return;
      }

      const streamId = nextStreamIdRef.current++;
      const transferId = `clip-down-${Date.now()}-${streamId}`;
      const totalSize = file.size > 0 ? file.size : 0;
      const clipDataId = clipboard.clipDataId;
      const initialStage: 'size' | 'range' = totalSize > 0 ? 'range' : 'size';
      pendingDownloadsRef.current.set(streamId, {
        transferId,
        file,
        fileIndex,
        clipDataId,
        stage: initialStage,
        totalSize,
        offset: 0,
        saveStreamId: beginRes.streamId,
        lastProgressEmitAt: Date.now(),
      });
      emitClipboardTransfer({
        id: transferId,
        direction: 'download',
        phase: 'transferring',
        fileName: file.name,
        fileCount: 1,
        transferredBytes: 0,
        totalBytes: totalSize,
        percent: 0,
        message: `Downloading ${file.name}...`,
      });

      try {
        session.invokeExtension(
          new mod.Extension('request_file_contents', buildRdpFileContentsRequest({
            streamId,
            fileIndex,
            flags: initialStage === 'size' ? FILE_CONTENTS_FLAG_SIZE : FILE_CONTENTS_FLAG_RANGE,
            position: 0,
            size: initialStage === 'size' ? 8 : Math.min(FILE_CHUNK_SIZE, totalSize),
            clipDataId,
          })),
        );
      } catch (err) {
        pendingDownloadsRef.current.delete(streamId);
        await bridge.saveClipboardFile({ action: 'abort', streamId: beginRes.streamId }).catch(() => {});
        const errMessage = err instanceof Error ? `Download failed: ${err.message}` : 'Download failed';
        emitClipboardTransfer({
          id: transferId,
          direction: 'download',
          phase: 'error',
          fileName: file.name,
          fileCount: 1,
          transferredBytes: 0,
          totalBytes: totalSize,
          percent: 0,
          message: errMessage,
          error: errMessage,
        });
      }
    }, [emitClipboardTransfer]);

    const uploadLocalClipboardFiles = useCallback(async (filesInput: FileList | File[]) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod || propsRef.current.viewOnly) return;
      const files = Array.from(filesInput).filter((f) => Boolean(f?.name));
      if (files.length === 0) return;
      uploadedFilesRef.current = files;
      uploadedHighWaterByIndexRef.current.clear();
      const transferId = `clip-up-${Date.now()}-${nextStreamIdRef.current++}`;
      uploadTransferIdRef.current = transferId;
      lastUploadProgressEmitRef.current = 0;
      const totalBytes = files.reduce((sum, file) => sum + Math.max(0, Number(file.size) || 0), 0);
      const metadata = files.map((file) => ({
        name: file.name,
        size: file.size,
        lastModified: file.lastModified,
      }));
      try {
        session.invokeExtension(new mod.Extension('initiate_file_copy', metadata));
        const stagedMessage = tr(
          t,
          'remoteDesktop.clipboard.readyToPaste',
          'Ready to transfer {count} file(s). Open the destination folder on the remote desktop and press Ctrl+V.',
          { count: files.length },
        );
        emitClipboardTransfer({
          id: transferId,
          direction: 'upload',
          phase: 'staged',
          fileName: files[0].name,
          fileCount: files.length,
          transferredBytes: 0,
          totalBytes,
          percent: 0,
          message: stagedMessage,
        });
        toast.info(stagedMessage);
      } catch (err) {
        uploadedFilesRef.current = [];
        uploadedHighWaterByIndexRef.current.clear();
        uploadTransferIdRef.current = '';
        lastUploadProgressEmitRef.current = 0;
        const errMessage = err instanceof Error ? err.message : 'Server does not support clipboard file transfer';
        emitClipboardTransfer({
          id: transferId,
          direction: 'upload',
          phase: 'error',
          fileName: files[0].name,
          fileCount: files.length,
          transferredBytes: 0,
          totalBytes,
          percent: 0,
          message: errMessage,
          error: errMessage,
        });
      }
    }, [emitClipboardTransfer, t]);

    const focusInput = useCallback(() => {
      // Only an actual focus change should request lock-state synchronization.
      focusRemoteDesktopInput({
        keyboardGrabActive: propsRef.current.keyboardGrabActive,
        canvas: canvasRef.current,
        imeInput: imeInputRef.current,
      });
    }, []);

    const ownsClipboard = useCallback((force = false) => {
      const current = propsRef.current;
      const doc = canvasRef.current?.ownerDocument;
      if (!current.isVisible || !current.isFocused || !doc || doc.hidden || !doc.hasFocus()
        || isRemoteDesktopAiControlling(current.sessionId)) return false;
      return force || (!automatedInput.current
        && (doc.activeElement === canvasRef.current || doc.activeElement === imeInputRef.current));
    }, []);

    // Sync local clipboard to remote when focused or manually requested
    const syncLocalClipboardToRdp = useCallback(async (force = false): Promise<ClipboardPushResult> => {
      if (!ownsClipboard(force) || !shouldPushLocalClipboardToRdp({
        ...propsRef.current,
        force,
        stagedLocalFileCount: uploadedFilesRef.current.length,
      })) return 'cancelled';
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod) return 'cancelled';
      const revision = ++clipboardRevision.current;
      try {
        const snapshot = await readClipboardForSync();
        // A file drop or session change can happen while clipboard reads are pending.
        if (revision !== clipboardRevision.current || sessionRef.current !== session || !ownsClipboard(force) || !shouldPushLocalClipboardToRdp({
          ...propsRef.current,
          force,
          stagedLocalFileCount: uploadedFilesRef.current.length,
        })) return 'cancelled';
        const { text, pngBytes } = selectRdpClipboardData({
          text: snapshot.text,
          pngBytes: snapshot.pngBytes,
          ...lastClipboardGuardStateRef.current,
          force,
        });
        if (!text && !pngBytes) {
          return snapshot.failed ? 'failed' : 'empty';
        }
        const data = new mod.ClipboardData();
        try {
          if (text) data.addText('text/plain', text);
          if (pngBytes) data.addBinary('image/png', pngBytes);
          await session.onClipboardPaste(data);
          if (revision !== clipboardRevision.current || sessionRef.current !== session) return 'cancelled';
          if (force) clearLocalClipboardFiles();
          announcedClipboardSessions.current.add(session);
          lastClipboardGuardStateRef.current = nextRdpClipboardGuardState({ text, pngBytes });
          return 'sent';
        } finally {
          try { data.free(); } catch { /* ignore */ }
        }
      } catch {
        return 'failed';
      }
    }, [clearLocalClipboardFiles, ownsClipboard, readClipboardForSync]);

    const syncClipboardNow = useCallback(() => syncLocalClipboardToRdp(true), [syncLocalClipboardToRdp]);

    const resizeToPreset = useCallback((width: number, height: number) => {
      const session = sessionRef.current;
      if (!session) return;
      const clampedW = Math.min(8192, Math.max(200, Math.floor(width)));
      const clampedH = Math.min(8192, Math.max(200, Math.floor(height)));
      const evenW = clampedW - (clampedW % 2);
      const evenH = clampedH - (clampedH % 2);
      const rawDpr = typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1;
      const { scaleFactor } = rdpDisplayScale(propsRef.current.highDpi, rawDpr);
      try {
        // The framebuffer observer will confirm the new dimensions.
        session.resize(evenW, evenH, scaleFactor);
      } catch {
        // Ignore resize error if server does not support Display Control
      }
    }, []);

    const setMonitorLayout = useCallback((monitors: MonitorLayoutSpec[]) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod || !Array.isArray(monitors) || monitors.length === 0) return;
      try {
        // Keep pointer coordinates in sync with the actual framebuffer.
        session.invokeExtension(new mod.Extension('set_monitor_layout', monitors));
      } catch {
        // Ignore if display control extension is not ready
      }
    }, []);

    const addSharedDrive = useCallback((drive: { deviceId: number; name: string }) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod) return;
      try {
        session.invokeExtension(new mod.Extension('rdpdr_add_drive', drive));
      } catch {
        // Session may have closed or RDPDR not active
      }
    }, []);

    const removeSharedDrive = useCallback((deviceId: number) => {
      const session = sessionRef.current;
      const mod = modRef.current;
      if (!session || !mod) return;
      try {
        session.invokeExtension(new mod.Extension('rdpdr_remove_drive', deviceId));
      } catch {
        // Session may have closed or RDPDR not active
      }
    }, []);

    const performAiAction = useCallback(
      async (action: RemoteDesktopAction, options?: { signal?: AbortSignal }): Promise<void> => {
        const signal = options?.signal;
        if (signal?.aborted) return;
        if (propsRef.current.viewOnly) {
          throw new Error('RDP session is in view-only mode.');
        }
        const session = sessionRef.current;
        const mod = modRef.current;
        if (!session || !mod) {
          throw new Error('RDP session is not connected.');
        }
        clipboardRevision.current++;
        discardPointerMove();
        const generation = inputGeneration.current;
        const isCancelled = () => {
          if (signal?.aborted) return true;
          if (propsRef.current.viewOnly || sessionRef.current !== session || inputGeneration.current !== generation) {
            throw new Error('RDP input was reset while the action was running.');
          }
          return false;
        };
        // The registry releases all inputs synchronously on takeover. A delayed
        // release must never move the pointer or release the human's new drag.
        const applyAiEvents = (build: BuildDeviceEvents) => {
          if (isCancelled()) return;
          try {
            automatedInput.current = true;
            submitDeviceEvents(session, mod, build);
          } catch {
            throw new Error('RDP input transaction failed.');
          }
        };
        const sleep = (ms: number) => isCancelled() ? Promise.resolve() : waitForRemoteInput(ms, signal);
        const viewport = readViewport();
        if (!viewport) throw new Error('The selected RDP monitor is unavailable.');
        const pixelX = (value: number) => viewport.left + permilleToFramebufferCoord(value, viewport.width);
        const pixelY = (value: number) => viewport.top + permilleToFramebufferCoord(value, viewport.height);

        const glidePointerTo = async (targetX: number, targetY: number) => {
          if (isCancelled()) return;
          const prev = lastSentPointerRef.current;
          if (!prev) {
            lastSentPointerRef.current = { x: targetX, y: targetY };
            applyAiEvents((m) => [m.DeviceEvent.mouseMove(targetX, targetY)]);
            return;
          }
          const dx = targetX - prev.x;
          const dy = targetY - prev.y;
          const dist = Math.hypot(dx, dy);
          if (dist < 6) {
            lastSentPointerRef.current = { x: targetX, y: targetY };
            applyAiEvents((m) => [m.DeviceEvent.mouseMove(targetX, targetY)]);
            return;
          }
          const steps = Math.max(6, Math.min(14, Math.round(dist / 85) + 5));
          const stepDelay = 14;
          for (let step = 1; step <= steps; step += 1) {
            if (isCancelled()) return;
            const t = step / steps;
            // Cubic ease-out for natural cursor deceleration
            const eased = 1 - Math.pow(1 - t, 3);
            const ix = Math.round(prev.x + dx * eased);
            const iy = Math.round(prev.y + dy * eased);
            lastSentPointerRef.current = { x: ix, y: iy };
            applyAiEvents((m) => [m.DeviceEvent.mouseMove(ix, iy)]);
            if (step < steps) {
              await sleep(stepDelay);
            }
          }
        };

        switch (action.type) {
          case 'wait':
            await sleep(action.ms);
            return;

          case 'move': {
            const x = pixelX(action.x);
            const y = pixelY(action.y);
            await glidePointerTo(x, y);
            return;
          }

          case 'click': {
            const x = pixelX(action.x);
            const y = pixelY(action.y);
            const btn = action.button === 'right' ? 2 : action.button === 'middle' ? 1 : 0;
            const clickCount = action.clickCount ?? 1;
            await glidePointerTo(x, y);
            if (isCancelled()) return;
            const modCodes: number[] = [];
            for (const mk of action.modifiers ?? []) {
              const code = resolveKeyToRdpScancode(mk);
              if (code !== null) modCodes.push(code);
            }
            let buttonHeld = false;
            let modsHeld = false;
            try {
              if (modCodes.length > 0) {
                applyAiEvents((m) => modCodes.map((sc) => m.DeviceEvent.keyPressed(sc)));
                modsHeld = true;
              }
              for (let i = 0; i < clickCount; i += 1) {
                if (isCancelled()) break;
                if (i > 0) {
                  await sleep(45);
                  if (isCancelled()) break;
                }
                applyAiEvents((m) => [
                  m.DeviceEvent.mouseMove(x, y),
                  m.DeviceEvent.mouseButtonPressed(btn),
                ]);
                buttonHeld = true;
                await sleep(24);
                applyAiEvents((m) => [
                  m.DeviceEvent.mouseMove(x, y),
                  m.DeviceEvent.mouseButtonReleased(btn),
                ]);
                buttonHeld = false;
              }
            } finally {
              if (buttonHeld) {
                const pos = lastSentPointerRef.current ?? { x, y };
                applyAiEvents((m) => [
                  m.DeviceEvent.mouseMove(pos.x, pos.y),
                  m.DeviceEvent.mouseButtonReleased(btn),
                ]);
              }
              if (modsHeld && modCodes.length > 0) {
                applyAiEvents((m) => [...modCodes].reverse().map((sc) => m.DeviceEvent.keyReleased(sc)));
              }
            }
            return;
          }

          case 'drag': {
            const startX = pixelX(action.fromX);
            const startY = pixelY(action.fromY);
            const endX = pixelX(action.toX);
            const endY = pixelY(action.toY);
            const btn = action.button === 'right' ? 2 : 0;
            const steps = Math.max(6, Math.min(40, Math.round(action.steps ?? 12)));
            await glidePointerTo(startX, startY);
            if (isCancelled()) return;
            await sleep(20);
            if (isCancelled()) return;
            let buttonHeld = false;
            try {
              applyAiEvents((m) => [
                m.DeviceEvent.mouseMove(startX, startY),
                m.DeviceEvent.mouseButtonPressed(btn),
              ]);
              buttonHeld = true;
              for (let step = 1; step <= steps; step += 1) {
                if (isCancelled()) break;
                await sleep(16);
                if (isCancelled()) break;
                const t = step / steps;
                const eased = t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
                const ix = Math.round(startX + (endX - startX) * eased);
                const iy = Math.round(startY + (endY - startY) * eased);
                lastSentPointerRef.current = { x: ix, y: iy };
                applyAiEvents((m) => [m.DeviceEvent.mouseMove(ix, iy)]);
              }
              if (!isCancelled()) {
                await sleep(18);
              }
              if (!isCancelled()) {
                lastSentPointerRef.current = { x: endX, y: endY };
                applyAiEvents((m) => [
                  m.DeviceEvent.mouseMove(endX, endY),
                  m.DeviceEvent.mouseButtonReleased(btn),
                ]);
                buttonHeld = false;
              }
            } finally {
              if (buttonHeld) {
                const pos = lastSentPointerRef.current ?? { x: startX, y: startY };
                applyAiEvents((m) => [
                  m.DeviceEvent.mouseMove(pos.x, pos.y),
                  m.DeviceEvent.mouseButtonReleased(btn),
                ]);
              }
            }
            return;
          }

          case 'scroll': {
            const x = pixelX(action.x);
            const y = pixelY(action.y);
            await glidePointerTo(x, y);
            if (isCancelled()) return;
            const dy = action.deltaY ?? 0;
            const dx = action.deltaX ?? 0;
            applyAiEvents((m) => {
              const evs: IronDeviceEvent[] = [m.DeviceEvent.mouseMove(x, y)];
              if (dy !== 0) {
                const rawDelta = -dy;
                const amount = Math.sign(rawDelta) * Math.max(1, Math.min(120, Math.round(Math.abs(rawDelta))));
                evs.push(m.DeviceEvent.wheelRotations(true, amount, m.RotationUnit.Pixel));
              }
              if (dx !== 0) {
                const amount = Math.sign(dx) * Math.max(1, Math.min(120, Math.round(Math.abs(dx))));
                evs.push(m.DeviceEvent.wheelRotations(false, amount, m.RotationUnit.Pixel));
              }
              return evs;
            });
            return;
          }

          case 'type': {
            const units = rdpTextUnits(action.text);
            for (const ch of units) {
              applyAiEvents(rdpTextEvents(ch));
              if (units.length > 1) {
                await sleep(RDP_TEXT_PAUSE_MS);
                // A reset during the last pause must also stop a following key.
                if (isCancelled()) return;
              }
            }
            return;
          }

          case 'key': {
            if (isCancelled()) return;
            const chord = resolveChordToRdpScancodes(action.key);
            if (!chord || chord.length === 0) {
              throw new Error(`Unsupported RDP key chord: ${action.key}`);
            }
            applyAiEvents((m) => chord.map((sc) => m.DeviceEvent.keyPressed(sc)));
            try {
              await sleep(20);
            } finally {
              applyAiEvents((m) => [...chord].reverse().map((sc) => m.DeviceEvent.keyReleased(sc)));
            }
            return;
          }
        }
      },
      [discardPointerMove, readViewport],
    );

    useImperativeHandle(
      ref,
      () => ({
        sendSpecialKey,
        typeText,
        releaseAllInputs,
        isLocalInputHeld,
        captureScreenshot,
        captureThumbnailJpeg,
        captureFrame,
        getCanvasRect,
        createRecordingCapture,
        focusInput,
        syncClipboardNow,
        downloadRemoteClipboardFile,
        uploadLocalClipboardFiles,
        resizeToPreset,
        setMonitorLayout,
        addSharedDrive,
        removeSharedDrive,
        performAiAction,
      }),
      [
        addSharedDrive,
        captureFrame,
        captureScreenshot,
        captureThumbnailJpeg,
        createRecordingCapture,
        downloadRemoteClipboardFile,
        focusInput,
        getCanvasRect,
        isLocalInputHeld,
        performAiAction,
        releaseAllInputs,
        removeSharedDrive,
        resizeToPreset,
        sendSpecialKey,
        setMonitorLayout,
        syncClipboardNow,
        typeText,
        uploadLocalClipboardFiles,
      ],
    );

    // View-only applies to all input. A background pane still owns its live
    // protocol session and can receive explicitly authorized remote actions.
    useEffect(() => {
      if (viewOnly) releaseAllInputs();
      else if (!isVisible || !isFocused) releaseLocalInputs();
      else lockKeySync.markNeedsSync();
    }, [isVisible, isFocused, lockKeySync, releaseAllInputs, releaseLocalInputs, viewOnly]);

    // Switch keyboard focus between the non-IME canvas (Keys: Remote) and the
    // hidden IME textarea (Keys: Local) whenever keyboardGrabActive flips.
    useEffect(() => {
      syncRemoteDesktopImeFocus({
        keyboardGrabActive,
        isVisible: propsRef.current.isVisible,
        canvas: canvasRef.current,
        imeInput: imeInputRef.current,
        container: containerRef.current,
        activeElement: typeof document !== 'undefined' ? document.activeElement : null,
      });
    }, [keyboardGrabActive]);

    // Connect IronRDP WASM session
    useEffect(() => {
      let disposed = false;
      const cursorRatio = (dpr: number) => rdpDisplayScale(propsRef.current.highDpi, dpr).ratio;
      const cursor = createRdpCursorStyleHandler(setCursorCss, cursorRatio(window.devicePixelRatio));
      const rdpdrSessionId = sessionId;
      let registeredDrives = false;
      let ownedSession: IronSession | undefined;
      const pendingDownloads = pendingDownloadsRef.current;
      const uploadedHighWater = uploadedHighWaterByIndexRef.current;
      const audioPlayer = rdpConfig.audioEnabled
        ? new RdpAudioPlayer({ muted: audioMuted, volume: audioVolume })
        : null;
      audioPlayerRef.current = audioPlayer;

      const start = async () => {
        const canvas = canvasRef.current;
        if (!canvas) return;
        const mod = await loadIronRdp();
        if (disposed) return;
        modRef.current = mod;

        const container = containerRef.current;
        if (!container) return;
        const current = propsRef.current;
        const { width: alignedW, height: alignedH, scaleFactor: initialScaleFactor } = rdpInitialSize({
          viewport: current.isVisible && !document.hidden ? container.getBoundingClientRect() : null,
          configured: rdpConfig,
          fixed: rdpConfig.resolutionMode === 'fixed' && current.displayMode !== 'dynamic',
          preset: current.fixedResolution,
          highDpi: current.highDpi,
          devicePixelRatio: window.devicePixelRatio,
        });
        canvas.width = alignedW;
        canvas.height = alignedH;
        setCursorCss('default');
        cursor.setDevicePixelRatio(cursorRatio(window.devicePixelRatio));
        setRemoteSize({ width: alignedW, height: alignedH });

        const { username: cleanUser, domain: cleanDomain } = splitWindowsUserDomain(username, domain);
        const authToken = extractAuthTokenFromWsUrl(wsUrl);
        const securityMode = rdpConfig.securityMode ?? 'auto';
        const effectiveSecurityMode = resolveEffectiveRdpSecurityMode(securityMode, autoFallbackStage);
        const enableCredSsp = effectiveSecurityMode === 'nla' || effectiveSecurityMode === 'auto';
        const enableStandardRdp = effectiveSecurityMode === 'rdp';
        let negotiatedSecurityInfo: RdpNegotiatedSecurityInfo | null = null;

        const bridgeForRdpdr = getRemoteDesktopBridge();
        let initialRdpdrDrives: Array<{ deviceId: number; name: string }> = [];
        if (bridgeForRdpdr?.rdpdrRegisterDrives && rdpdrSessionId) {
          const desiredDrives = (propsRef.current.sharedFolders ?? []).map((folder) => ({
            deviceId: folder.deviceId,
            name: folder.name,
            path: folder.path,
            readOnly: folder.readOnly,
          }));
          try {
            registeredDrives = true;
            const regRes = await bridgeForRdpdr.rdpdrRegisterDrives(rdpdrSessionId, desiredDrives);
            if (disposed) return;
            if (regRes?.ok && Array.isArray(regRes.registered)) {
              initialRdpdrDrives = regRes.registered.map((d) => ({
                deviceId: d.deviceId,
                name: d.name,
              }));
            }
          } catch {
            if (disposed) return;
            // Proceed without initial drives if registration fails
          }
        }

        const builder = new mod.SessionBuilder()
          .username(cleanUser)
          .password(password)
          .destination(`${hostname}:${port}`)
          .proxyAddress(wsUrl)
          .authToken(authToken)
          .renderCanvas(canvas)
          .desktopSize(new mod.DesktopSize(alignedW, alignedH))
          .setCursorStyleCallbackContext({})
          .setCursorStyleCallback(cursor.handleCursorStyle);

        if (cleanDomain) {
          builder.serverDomain(cleanDomain);
        }

        builder
          .extension(new mod.Extension('display_control', true))
          .extension(
            new mod.Extension('display_control_caps_callback', (caps: RdpDisplayControlCaps) => {
              if (disposed) return;
              callbacksRef.current.onDisplayControlCaps?.(caps);
              displayRef.current?.controlReady();
            }),
          )
          .extension(new mod.Extension('desktop_scale_factor', initialScaleFactor))
          .extension(new mod.Extension('color_depth', rdpConfig.colorDepth || 32))
          .extension(new mod.Extension('enable_credssp', enableCredSsp))
          .extension(new mod.Extension('enable_standard_rdp_security', enableStandardRdp))
          .extension(
            new mod.Extension('security_info_callback', (info: RdpNegotiatedSecurityInfo) => {
              negotiatedSecurityInfo = info;
            }),
          )
          .extension(new mod.Extension('client_name', 'TernDock'))
          // Netcatty #4854: keep font smoothing and skip menu animations,
          // but allow the server to move window contents during a drag.
          .extension(new mod.Extension('performance_flags', 0x84));

        // RDPDR sandboxed local drive redirection (always attach callback so live hotplug works)
        if (bridgeForRdpdr?.rdpdrOp && rdpdrSessionId) {
          builder
            .extension(new mod.Extension('rdpdr_drives', initialRdpdrDrives))
            .extension(
              new mod.Extension('rdpdr_request_callback', (req: RemoteDesktopRdpdrRequest) => {
                if (disposed) return;
                const bridge = getRemoteDesktopBridge();
                if (!bridge?.rdpdrOp) return;
                void bridge
                  .rdpdrOp(rdpdrSessionId, req)
                  .then((res) => {
                    if (disposed) return;
                    const activeSession = sessionRef.current;
                    if (!activeSession) return;
                    try {
                      activeSession.invokeExtension(new mod.Extension('rdpdr_response', res));
                    } catch {
                      // Session may have just closed
                    }
                  })
                  .catch(() => {
                    if (disposed || !sessionRef.current || req.op === 'reset') return;
                    try {
                      sessionRef.current.invokeExtension(
                        new mod.Extension('rdpdr_response', {
                          op: req.op,
                          deviceId: req.deviceId,
                          completionId: req.completionId,
                          status: 0xc0000001, // STATUS_UNSUCCESSFUL
                        }),
                      );
                    } catch {
                      // Ignore closed session errors
                    }
                  });
              }),
            );
        }

        let redirected = false;
        if (supportsServerRedirection && callbacksRef.current.onServerRedirection) {
          builder.extension(
            new mod.Extension('server_redirection_callback', (info: RdpServerRedirectionEvent) => {
              if (disposed || redirected) return;
              redirected = true;
              callbacksRef.current.onServerRedirection?.(info);
            }),
          );
          if (typeof redirectedSessionId === 'number' && Number.isFinite(redirectedSessionId) && redirectedSessionId > 0) {
            builder.extension(new mod.Extension('redirected_session_id', redirectedSessionId));
          }
          if (redirectionPasswordCookie && redirectionPasswordCookie.byteLength > 0) {
            builder.extension(new mod.Extension('redirection_password_cookie', redirectionPasswordCookie));
          }
        }

        if (rdpConfig.loadBalanceInfo) {
          builder.extension(new mod.Extension('load_balance_info', rdpConfig.loadBalanceInfo));
        }
        if (rdpConfig.alternateShell) {
          builder.extension(new mod.Extension('alternate_shell', rdpConfig.alternateShell));
        }
        if (rdpConfig.shellWorkingDir) {
          builder.extension(new mod.Extension('work_dir', rdpConfig.shellWorkingDir));
        }

        if (audioPlayer) {
          builder.extension(
            new mod.Extension('audio_playback', (msg: RdpAudioMessage) => {
              if (!disposed) audioPlayer.handleMessage(msg);
            }),
          );
        }

        // Clipboard (text / HTML / PNG)
        builder.remoteClipboardChangedCallback((clipboardData: IronClipboardData) => {
          if (disposed) return;
          try {
            const items = clipboardData.items();
            let plainText: string | null = null;
            let pngBytes: Uint8Array | null = null;
            for (const item of items) {
              const mime = item.mimeType();
              const val = item.value();
              if (mime === 'text/plain' && typeof val === 'string') {
                plainText = val;
              } else if (mime === 'image/png' && val instanceof Uint8Array) {
                pngBytes = val;
              }
            }
            if (plainText !== null || pngBytes !== null) {
              clearLocalClipboardFiles();
              if (remoteFilesRef.current.files.length > 0) {
                remoteFilesRef.current = { files: [] };
                callbacksRef.current.onRemoteClipboardFilesChange?.([]);
              }
            }
            if (!propsRef.current.clipboardSyncEnabled || !ownsClipboard() || (plainText === null && !pngBytes)) return;
            const revision = ++clipboardRevision.current;
            const canWrite = () => !disposed && revision === clipboardRevision.current
              && propsRef.current.clipboardSyncEnabled && ownsClipboard();
            lastClipboardGuardStateRef.current = nextRdpClipboardGuardState({ text: plainText, pngBytes });
            if (pngBytes && typeof ClipboardItem !== 'undefined' && navigator.clipboard?.write) {
              const data = buildRdpClipboardItemData({ text: plainText, pngBytes });
              void navigator.clipboard.write([new ClipboardItem(data)]).catch(async () => {
                if (plainText !== null && canWrite()) {
                  // Some clipboards reject mixed formats; keep the PNG if possible.
                  try {
                    await navigator.clipboard.write([new ClipboardItem({ 'image/png': data['image/png'] })]);
                  } catch {
                    if (canWrite()) await writeClipboardText(plainText).catch(() => {});
                  }
                }
              });
            } else if (plainText !== null) {
              void writeClipboardText(plainText).catch(() => {});
            }
          } catch {
            // Ignore clipboard errors
          }
        });

        builder.forceClipboardUpdateCallback(async () => {
          if (disposed) return;
          const activeSession = sessionRef.current;
          const announced = announcedClipboardSessions.current;
          if (activeSession && !announced.has(activeSession)
            && (rdpConfig.clipboardFilesEnabled || propsRef.current.clipboardSyncEnabled)
            && uploadedFilesRef.current.length === 0) {
            // IronRDP sends the clipboard capabilities with its first local format list.
            const empty = new mod.ClipboardData();
            announced.add(activeSession);
            try {
              await activeSession.onClipboardPaste(empty);
            } catch {
              announced.delete(activeSession);
            } finally {
              empty.free();
            }
          }
          if (!disposed && sessionRef.current === activeSession) await syncLocalClipboardToRdp();
        });

        // CLIPRDR bidirectional file transfer
        if (rdpConfig.clipboardFilesEnabled) {
          builder.extension(
            new mod.Extension(
              'files_available_callback',
              (
                files: Array<{ name?: string; size?: number; isDirectory?: boolean }>,
                clipDataId?: number,
              ) => {
                if (disposed) return;
                const offers: RemoteDesktopClipboardFileOffer[] = (Array.isArray(files) ? files : []).map(
                  (f, idx) => ({
                    index: idx,
                    name: String(f?.name || `file-${idx}`),
                    size: Number(f?.size) || 0,
                    isDirectory: Boolean(f?.isDirectory),
                  }),
                );
                if (offers.length > 0) clearLocalClipboardFiles();
                remoteFilesRef.current = { clipDataId, files: offers };
                callbacksRef.current.onRemoteClipboardFilesChange?.(offers);
              },
            ),
          );

          builder.extension(
            new mod.Extension(
              'file_contents_request_callback',
              (req: {
                streamId: number;
                index: number;
                flags: number;
                position: number;
                size: number;
              }) => {
                if (disposed) return;
                const session = sessionRef.current;
                if (!session) return;
                const file = uploadedFilesRef.current[req.index];
                if (!file) {
                  try {
                    session.invokeExtension(
                      new mod.Extension(
                        'submit_file_contents',
                        buildRdpFileContentsResponse(req.streamId, true, new Uint8Array(0)),
                      ),
                    );
                  } catch { /* ignore */ }
                  return;
                }

                if ((req.flags & FILE_CONTENTS_FLAG_SIZE) !== 0) {
                  const sizeBuf = new ArrayBuffer(8);
                  const dv = new DataView(sizeBuf);
                  const low = file.size >>> 0;
                  const high = Math.floor(file.size / 0x100000000) >>> 0;
                  dv.setUint32(0, low, true);
                  dv.setUint32(4, high, true);
                  try {
                    session.invokeExtension(
                      new mod.Extension(
                        'submit_file_contents',
                        buildRdpFileContentsResponse(req.streamId, false, new Uint8Array(sizeBuf)),
                      ),
                    );
                  } catch { /* ignore */ }
                  return;
                }

                const startOffset = Math.max(0, Number(req.position) || 0);
                const requestedSize = Math.max(0, Number(req.size) || 0);
                const slice = file.slice(startOffset, startOffset + requestedSize);
                void slice
                  .arrayBuffer()
                  .then((ab) => {
                    if (disposed || sessionRef.current !== session) return;
                    session.invokeExtension(
                      new mod.Extension(
                        'submit_file_contents',
                        buildRdpFileContentsResponse(req.streamId, false, new Uint8Array(ab)),
                      ),
                    );
                    if (uploadedFilesRef.current[req.index] !== file) return;
                    const prevHighWater = uploadedHighWaterByIndexRef.current.get(req.index) ?? 0;
                    const nextHighWater = Math.max(
                      prevHighWater,
                      Math.min(file.size, startOffset + ab.byteLength),
                    );
                    uploadedHighWaterByIndexRef.current.set(req.index, nextHighWater);
                    const { transferredBytes, totalBytes, percent } = computeClipboardUploadProgress(
                      uploadedFilesRef.current,
                      uploadedHighWaterByIndexRef.current,
                    );
                    const isDone = totalBytes === 0
                      ? uploadedHighWaterByIndexRef.current.size >= uploadedFilesRef.current.length
                      : transferredBytes >= totalBytes;
                    const now = Date.now();
                    if (isDone || now - lastUploadProgressEmitRef.current >= PROGRESS_THROTTLE_MS) {
                      lastUploadProgressEmitRef.current = now;
                      const fileCount = uploadedFilesRef.current.length;
                      emitClipboardTransfer({
                        id: uploadTransferIdRef.current || `clip-up-${now}`,
                        direction: 'upload',
                        phase: isDone ? 'completed' : 'transferring',
                        fileName: file.name,
                        fileCount,
                        transferredBytes,
                        totalBytes,
                        percent: isDone ? 100 : percent,
                        message: isDone
                          ? `Sent ${fileCount > 1 ? `${fileCount} files` : file.name}`
                          : `Sending ${file.name} (${percent}%)`,
                      });
                    }
                  })
                  .catch((err) => {
                    if (disposed || sessionRef.current !== session) return;
                    try {
                      session.invokeExtension(
                        new mod.Extension(
                          'submit_file_contents',
                          buildRdpFileContentsResponse(req.streamId, true, new Uint8Array(0)),
                        ),
                      );
                    } catch { /* ignore */ }
                    if (uploadedFilesRef.current[req.index] !== file) return;
                    const errMessage = err instanceof Error
                      ? `Failed to send ${file.name}: ${err.message}`
                      : `Failed to send ${file.name}`;
                    const { transferredBytes, totalBytes, percent } = computeClipboardUploadProgress(
                      uploadedFilesRef.current,
                      uploadedHighWaterByIndexRef.current,
                    );
                    emitClipboardTransfer({
                      id: uploadTransferIdRef.current || `clip-up-${Date.now()}`,
                      direction: 'upload',
                      phase: 'error',
                      fileName: file.name,
                      fileCount: uploadedFilesRef.current.length || 1,
                      transferredBytes,
                      totalBytes,
                      percent,
                      message: errMessage,
                      error: errMessage,
                    });
                  });
              },
            ),
          );

          builder.extension(
            new mod.Extension(
              'file_contents_response_callback',
              (res: { streamId: number; isError?: boolean; data?: Uint8Array }) => {
                if (disposed) return;
                const state = pendingDownloadsRef.current.get(res.streamId);
                if (!state) return;
                pendingDownloadsRef.current.delete(res.streamId);
                const bridge = getRemoteDesktopBridge();
                const session = sessionRef.current;

                const abortDownload = async (msg: string) => {
                  if (state.saveStreamId && bridge) {
                    await bridge.saveClipboardFile({ action: 'abort', streamId: state.saveStreamId }).catch(() => {});
                  }
                  if (disposed) return;
                  const pct = state.totalSize > 0
                    ? Math.min(100, Math.round((state.offset / state.totalSize) * 100))
                    : 0;
                  emitClipboardTransfer({
                    id: state.transferId,
                    direction: 'download',
                    phase: 'error',
                    fileName: state.file.name,
                    fileCount: 1,
                    transferredBytes: state.offset,
                    totalBytes: state.totalSize,
                    percent: pct,
                    message: msg,
                    error: msg,
                  });
                };

                const finishDownload = async (totalSize: number) => {
                  if (!state.saveStreamId || !bridge) return;
                  try {
                    const result = await bridge.saveClipboardFile({
                      action: 'finish',
                      streamId: state.saveStreamId,
                      expectedBytes: totalSize,
                    });
                    if (!result?.ok) {
                      await abortDownload(result?.error || `Failed to save ${state.file.name}`);
                      return;
                    }
                    if (disposed) return;
                    emitClipboardTransfer({
                      id: state.transferId,
                      direction: 'download',
                      phase: 'completed',
                      fileName: state.file.name,
                      fileCount: 1,
                      transferredBytes: totalSize,
                      totalBytes: totalSize,
                      percent: 100,
                      message: `Saved ${state.file.name}`,
                    });
                  } catch (err) {
                    await abortDownload(err instanceof Error ? err.message : `Failed to save ${state.file.name}`);
                  }
                };

                if (res.isError) {
                  void abortDownload(`Failed to download ${state.file.name}`);
                  return;
                }
                if (state.clipDataId === undefined && remoteFilesRef.current.files[state.fileIndex] !== state.file) {
                  void abortDownload(`Remote clipboard changed while receiving ${state.file.name}`);
                  return;
                }

                const bytes = res.data instanceof Uint8Array ? res.data : new Uint8Array(0);
                if (state.stage === 'size') {
                  if (bytes.byteLength < 8) {
                    void abortDownload(`Invalid file size for ${state.file.name}`);
                    return;
                  }
                  const dv = new DataView(bytes.buffer, bytes.byteOffset, 8);
                  const totalSize = dv.getUint32(0, true) + dv.getUint32(4, true) * 0x100000000;
                  if (!Number.isSafeInteger(totalSize)) {
                    void abortDownload(`Invalid file size for ${state.file.name}`);
                    return;
                  }
                  if (totalSize === 0) {
                    void finishDownload(0);
                    return;
                  }
                  if (!session) {
                    void abortDownload(`Disconnected while preparing ${state.file.name}`);
                    return;
                  }
                  const nextStreamId = nextStreamIdRef.current++;
                  pendingDownloadsRef.current.set(nextStreamId, {
                    ...state,
                    stage: 'range',
                    totalSize,
                    offset: 0,
                    lastProgressEmitAt: Date.now(),
                  });
                  emitClipboardTransfer({
                    id: state.transferId,
                    direction: 'download',
                    phase: 'transferring',
                    fileName: state.file.name,
                    fileCount: 1,
                    transferredBytes: 0,
                    totalBytes: totalSize,
                    percent: 0,
                    message: `Downloading ${state.file.name}...`,
                  });
                  try {
                    session.invokeExtension(
                      new mod.Extension('request_file_contents', buildRdpFileContentsRequest({
                        streamId: nextStreamId,
                        fileIndex: state.fileIndex,
                        flags: FILE_CONTENTS_FLAG_RANGE,
                        position: 0,
                        size: Math.min(FILE_CHUNK_SIZE, totalSize),
                        clipDataId: state.clipDataId,
                      })),
                    );
                  } catch {
                    pendingDownloadsRef.current.delete(nextStreamId);
                    void abortDownload(`Download interrupted for ${state.file.name}`);
                  }
                  return;
                }

                void (async () => {
                  if (!state.saveStreamId || !bridge) return;
                  const nextOffset = state.offset + bytes.byteLength;
                  if (!bytes.byteLength || nextOffset > state.totalSize) {
                    await abortDownload(`Invalid file data for ${state.file.name}`);
                    return;
                  }
                  const chunkRes = await bridge.saveClipboardFile({
                    action: 'chunk',
                    streamId: state.saveStreamId,
                    data: bytes,
                  });
                  if (!chunkRes?.ok) {
                    await abortDownload(chunkRes?.error || `Write error saving ${state.file.name}`);
                    return;
                  }
                  if (!session || sessionRef.current !== session || disposed) {
                    await abortDownload(`Disconnected while saving ${state.file.name}`);
                    return;
                  }
                  if (nextOffset === state.totalSize) {
                    await finishDownload(state.totalSize);
                    return;
                  }
                  const now = Date.now();
                  let nextProgressEmitAt = state.lastProgressEmitAt;
                  if (now - state.lastProgressEmitAt >= PROGRESS_THROTTLE_MS) {
                    nextProgressEmitAt = now;
                    const pct = state.totalSize > 0
                      ? Math.min(99, Math.round((nextOffset / state.totalSize) * 100))
                      : 0;
                    emitClipboardTransfer({
                      id: state.transferId,
                      direction: 'download',
                      phase: 'transferring',
                      fileName: state.file.name,
                      fileCount: 1,
                      transferredBytes: nextOffset,
                      totalBytes: state.totalSize,
                      percent: pct,
                      message: `Downloading ${state.file.name} (${pct}%)`,
                    });
                  }
                  const nextStreamId = nextStreamIdRef.current++;
                  pendingDownloadsRef.current.set(nextStreamId, {
                    ...state,
                    offset: nextOffset,
                    lastProgressEmitAt: nextProgressEmitAt,
                  });
                  try {
                    session.invokeExtension(
                      new mod.Extension('request_file_contents', buildRdpFileContentsRequest({
                        streamId: nextStreamId,
                        fileIndex: state.fileIndex,
                        flags: FILE_CONTENTS_FLAG_RANGE,
                        position: nextOffset,
                        size: Math.min(FILE_CHUNK_SIZE, state.totalSize - nextOffset),
                        clipDataId: state.clipDataId,
                      })),
                    );
                  } catch {
                    pendingDownloadsRef.current.delete(nextStreamId);
                    await abortDownload(`Download interrupted for ${state.file.name}`);
                  }
                })().catch(err => abortDownload(err instanceof Error ? err.message : `Failed to save ${state.file.name}`));
              },
            ),
          );
        }

        let session: IronSession;
        try {
          session = await builder.connect();
        } catch (err) {
          if (disposed || redirected) return;
          const outcome = classifyRdpConnectFailure(
            err,
            mod.IronErrorKind,
            securityMode,
            autoFallbackStage,
          );
          if (outcome.nextFallbackStage) {
            callbacksRef.current.onNegotiationFallbackNeeded?.(outcome.nextFallbackStage);
            return;
          }

          callbacksRef.current.onError({
            message: outcome.message,
            isAuthError: outcome.isAuthError,
            kind: outcome.kind,
          });
          return;
        } finally {
          try { builder.free(); } catch { /* ignore */ }
        }

        if (disposed || redirected) {
          try { session.shutdown(); } catch { /* ignore */ }
          try { session.free(); } catch { /* ignore */ }
          return;
        }

        automatedInput.current = false;
        ownedSession = session;
        sessionRef.current = session;
        lockKeySync.onSessionReady(session, { viewOnly: propsRef.current.viewOnly });
        const size = session.desktopSize();
        const w = size.width || alignedW;
        const h = size.height || alignedH;
        try { size.free(); } catch { /* ignore */ }
        setRemoteSize({ width: w, height: h });
        const display = observeRdpDisplay({
          canvas,
          container,
          initialSize: { width: w, height: h },
          initialScaleFactor,
          dynamicOptions: () => {
            const current = propsRef.current;
            if (disposed || !current.isVisible || current.displayMode !== 'dynamic'
              || current.fixedResolution || current.monitorLayout.length > 1) return null;
            return { highDpi: current.highDpi };
          },
          onViewportChange: (next) => {
            cursor.setDevicePixelRatio(cursorRatio(next.dpr));
            setContainerSize(prev => prev.width === next.width && prev.height === next.height && prev.dpr === next.dpr
              ? prev : next);
          },
          onDesktopResize: (confirmed) => {
            setRemoteSize(confirmed);
            callbacksRef.current.onDesktopResize(confirmed);
          },
          resize: ({ width, height, scaleFactor: scale }) => session.resize(width, height, scale),
        });
        displayRef.current = display;
        callbacksRef.current.onConnected({
          width: w,
          height: h,
          encrypted: !enableStandardRdp,
          securityInfo: negotiatedSecurityInfo ?? undefined,
        });

        try {
          const termInfo = await session.run();
          if (!disposed && !redirected) {
            callbacksRef.current.onDisconnected(termInfo?.reason?.() || undefined);
          }
          try { termInfo?.free?.(); } catch { /* ignore */ }
        } catch (runErr) {
          if (disposed || redirected) return;
          const ironErr = runErr as { kind?: () => number; backtrace?: () => string };
          const kind = typeof ironErr?.kind === 'function' ? ironErr.kind() : undefined;
          const msg = typeof ironErr?.backtrace === 'function'
            ? ironErr.backtrace()
            : runErr instanceof Error
              ? runErr.message
              : String(runErr);
          const isAuthError =
            kind === mod.IronErrorKind.WrongPassword
            || kind === mod.IronErrorKind.LogonFailure
            || kind === mod.IronErrorKind.AccessDenied;
          callbacksRef.current.onError({
            message: msg.split('\n')[0] || 'RDP session terminated',
            isAuthError,
            kind,
          });
        } finally {
          if (sessionRef.current === session) sessionRef.current = null;
        }
      };

      // Run on a transport failure as well as React cleanup. A closed tab
      // need not unmount immediately, and a previous run() can resolve after
      // a new connection has already taken ownership of these refs.
      const dispose = () => {
        if (disposed) return;
        disposed = true;
        cursor.dispose();
        window.clearTimeout(startTimer);
        displayRef.current?.dispose();
        displayRef.current = null;
        const session = sessionRef.current;
        sessionRef.current = null;
        resetInputState();
        lockKeySync.onSessionClosed();
        if (session) {
          try { session.releaseAllInputs(); } catch { /* ignore */ }
          try { session.shutdown(); } catch { /* ignore */ }
        }
        audioPlayer?.dispose();
        audioPlayerRef.current = null;
        const bridge = getRemoteDesktopBridge();
        if (registeredDrives && bridge?.rdpdrCleanup && rdpdrSessionId) {
          void bridge.rdpdrCleanup(rdpdrSessionId).catch(() => {});
        }
        for (const pending of pendingDownloads.values()) {
          if (pending.saveStreamId && bridge) {
            void bridge.saveClipboardFile({ action: 'abort', streamId: pending.saveStreamId }).catch(() => {});
          }
        }
        pendingDownloads.clear();
        uploadedHighWater.clear();
        uploadedFilesRef.current = [];
        remoteFilesRef.current = { files: [] };
        lastClipboardGuardStateRef.current = { lastText: '', lastPngFingerprint: null };
        emitClipboardTransfer(null);
      };
      // Defer connect so StrictMode's synthetic unmount cannot consume the
      // one-time loopback token. WASM loading and builder setup can also fail
      // before connect() gets a chance to report a negotiation error.
      const startTimer = window.setTimeout(() => {
        if (disposed) return;
        void start().catch((err: unknown) => {
          if (disposed) return;
          const message = err instanceof Error ? err.message : String(err);
          callbacksRef.current.onError({ message: message.split('\n')[0] || 'RDP initialization failed' });
        }).finally(() => {
          dispose();
          // Running WASM calls retain the session until run() settles. The
          // handle belongs to this attempt, never to the replacement socket.
          try { ownedSession?.free(); } catch { /* ignore */ }
        });
      }, 0);
      return dispose;
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [wsUrl, autoFallbackStage, writeClipboardText]);

    // Switching back to a tab need not change its bounding box or fire a resize.
    useEffect(() => {
      displayRef.current?.refresh();
    }, [displayMode, fixedResolution, highDpi, isVisible, monitorLayout.length]);

    const mapPointerCoords = useCallback((clientX: number, clientY: number) => {
      const canvas = canvasRef.current;
      if (!canvas || !canvas.width || !canvas.height) return null;
      const slice = activeMonitorRectRef.current;
      const target = slice ? viewportRef.current : canvas;
      const rect = target?.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return null;
      return mapViewportToVirtualDesktopCoords(
        clientX,
        clientY,
        rect,
        { width: canvas.width, height: canvas.height },
        slice,
      );
    }, []);

    const flushPendingPointerMove = useCallback(() => {
      const point = pendingPointerRef.current;
      discardPointerMove();
      if (!point || !sessionRef.current || propsRef.current.viewOnly || !propsRef.current.isVisible
        || isRemoteDesktopAiControlling(propsRef.current.sessionId)) return;
      // Tab transitions and ancestor scroll can move a canvas without resizing it.
      // Measure once per coalesced frame, after the final layout change.
      const pending = mapPointerCoords(point.clientX, point.clientY);
      if (!pending) return;
      const lastSent = lastSentPointerRef.current;
      if (lastSent && lastSent.x === pending.x && lastSent.y === pending.y) return;
      lastSentPointerRef.current = pending;
      applyDeviceEvents((mod) => [mod.DeviceEvent.mouseMove(pending.x, pending.y)]);
    }, [applyDeviceEvents, discardPointerMove, mapPointerCoords]);

    // Capture the physical pointer, but keep using mouse events for the RDP
    // button transitions. Pointer events alone miss secondary button chords.
    const canvasGesture = useCanvasGesture();
    const captureMouse = useCallback((e: React.PointerEvent<HTMLCanvasElement>) => {
      if (e.defaultPrevented || e.pointerType !== 'mouse' || !sessionRef.current || propsRef.current.viewOnly) return;
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
        capturedPointer.current = e.pointerId;
      } catch {
        // A window-level mouseup handles browsers without capture support.
      }
    }, []);

    const cancelMouse = useCallback((e: React.PointerEvent<HTMLCanvasElement>) => {
      if (e.pointerId !== capturedPointer.current) return;
      // Normal implicit loss follows pointerup, just before the final mouseup.
      if (e.type === 'pointercancel' || e.buttons !== 0) releaseAllInputs();
    }, [releaseAllInputs]);

    const handleMouseEnter = useCallback(
      (e: React.MouseEvent<HTMLCanvasElement>) => {
        if (pressedButtons.current.size || isRemoteDesktopAiControlling(propsRef.current.sessionId)) return;
        lockKeySync.syncFromEvent(sessionRef.current, e, {
          viewOnly: propsRef.current.viewOnly,
        });
      },
      [lockKeySync],
    );

    const handleMouseMove = useCallback(
      (e: React.MouseEvent<HTMLCanvasElement>) => {
        if (propsRef.current.viewOnly || !propsRef.current.isVisible
          || isRemoteDesktopAiControlling(propsRef.current.sessionId)) return;
        if (pressedButtons.current.size && e.buttons === 0) {
          // Re-entered after an out-of-window release with no mouseup.
          releaseAllInputs();
        }
        if (!pressedButtons.current.size) lockKeySync.syncIfPendingFromEvent(sessionRef.current, e);
        pendingPointerRef.current = { clientX: e.clientX, clientY: e.clientY };
        if (pointerRafRef.current === null) {
          pointerRafRef.current = window.requestAnimationFrame(flushPendingPointerMove);
        }
      },
      [flushPendingPointerMove, lockKeySync, releaseAllInputs],
    );

    const handleMouseDown = useCallback(
      (e: React.MouseEvent<HTMLCanvasElement>) => {
        automatedInput.current = false;
        cancelLocalText();
        anchorRemoteIme(e, containerRef.current, imeInputRef.current, imeAnchor);
        focusInput();
        audioPlayerRef.current?.resume();
        if (propsRef.current.viewOnly || !propsRef.current.isVisible || !sessionRef.current) return;
        e.preventDefault();
        if (pressedButtons.current.has(e.button)) return;
        const point = mapPointerCoords(e.clientX, e.clientY);
        if (!point) return;
        lockKeySync.syncFromEvent(sessionRef.current, e);
        pressedButtons.current.add(e.button);
        discardPointerMove();
        const { x, y } = point;
        lastSentPointerRef.current = { x, y };
        applyDeviceEvents((mod) => [
          mod.DeviceEvent.mouseMove(x, y),
          mod.DeviceEvent.mouseButtonPressed(e.button),
        ]);
      },
      [applyDeviceEvents, cancelLocalText, discardPointerMove, focusInput, lockKeySync, mapPointerCoords],
    );

    const handleContainerMouseDown = useCallback(
      (e: React.MouseEvent<HTMLDivElement>) => {
        if (e.target !== e.currentTarget && e.target !== viewportRef.current) return;
        focusInput();
        if (!propsRef.current.viewOnly) lockKeySync.syncFromEvent(sessionRef.current, e);
      },
      [focusInput, lockKeySync],
    );

    useEffect(() => {
      const handleMouseUp = (e: MouseEvent) => {
        if (!pressedButtons.current.delete(e.button)) return;
        if (!pressedButtons.current.size) releaseCapture();
        discardPointerMove();
        const point = mapPointerCoords(e.clientX, e.clientY);
        if (!point) {
          // A minimize can collapse the viewport before blur. Release in place
          // instead of dragging the current selection to the top-left corner.
          releaseAllInputs();
          return;
        }
        const { x, y } = point;
        lastSentPointerRef.current = { x, y };
        applyDeviceEvents((mod) => [
          mod.DeviceEvent.mouseMove(x, y),
          mod.DeviceEvent.mouseButtonReleased(e.button),
        ]);
        lockKeySync.syncIfPendingFromEvent(sessionRef.current, e, { viewOnly: propsRef.current.viewOnly });
      };
      window.addEventListener('mouseup', handleMouseUp, true);
      const onVisibility = () => { if (document.hidden) releaseLocalInputs(); };
      document.addEventListener('visibilitychange', onVisibility);
      window.addEventListener('blur', releaseLocalInputs);
      return () => {
        window.removeEventListener('mouseup', handleMouseUp, true);
        document.removeEventListener('visibilitychange', onVisibility);
        window.removeEventListener('blur', releaseLocalInputs);
      };
    }, [applyDeviceEvents, discardPointerMove, lockKeySync, mapPointerCoords, releaseAllInputs, releaseLocalInputs, releaseCapture]);

    const handleWheelNative = useCallback(
      (e: WheelEvent) => {
        if (propsRef.current.viewOnly || !propsRef.current.isVisible) return;
        e.preventDefault();
        const vertical = Math.abs(e.deltaY) >= Math.abs(e.deltaX);
        const rawDelta = vertical ? -e.deltaY : e.deltaX;
        if (rawDelta === 0) return;
        // Wheel PDUs use the last cursor position. A scroll or mode change can
        // move content under a stationary pointer without a new mousemove.
        discardPointerMove();
        const point = mapPointerCoords(e.clientX, e.clientY);
        if (!point) return;
        const { x, y } = point;
        lastSentPointerRef.current = { x, y };
        applyDeviceEvents((mod) => {
          const unit =
            e.deltaMode === 1
              ? mod.RotationUnit.Line
              : e.deltaMode === 2
                ? mod.RotationUnit.Page
                : mod.RotationUnit.Pixel;
          const amount =
            unit === mod.RotationUnit.Pixel
              ? Math.sign(rawDelta) * Math.max(1, Math.min(120, Math.round(Math.abs(rawDelta))))
              : Math.round(rawDelta);
          return [mod.DeviceEvent.mouseMove(x, y), mod.DeviceEvent.wheelRotations(vertical, amount, unit)];
        });
      },
      [applyDeviceEvents, discardPointerMove, mapPointerCoords],
    );

    const hasActiveMonitorSlice = Boolean(activeMonitorRect);
    useEffect(() => {
      const canvas = canvasRef.current;
      if (!canvas) return undefined;
      // Attach wheel listener with `{ passive: false }` so `preventDefault()` never logs
      // Chromium's "Unable to preventDefault inside passive event listener invocation".
      canvas.addEventListener('wheel', handleWheelNative, { passive: false });
      return () => {
        canvas.removeEventListener('wheel', handleWheelNative);
      };
    }, [handleWheelNative, hasActiveMonitorSlice]);

    const handleKeyDown = useCallback(
      (e: React.KeyboardEvent) => {
        if (!propsRef.current.isVisible || !propsRef.current.isFocused) return;
        if (isLocalAppSwitch(e)) {
          releaseLocalInputs();
          return;
        }
        automatedInput.current = false;
        if (propsRef.current.keyboardGrabActive && isRemoteDesktopGrabReleaseChord(e.nativeEvent)) {
          e.preventDefault();
          e.stopPropagation();
          releaseAllInputs();
          callbacksRef.current.onRequestReleaseGrab();
          return;
        }
        if (propsRef.current.viewOnly) return;
        const isLockKey = isRdpLockKeyEvent(e);
        if (shouldSkipImeKeyDown({
          keyboardGrabActive: propsRef.current.keyboardGrabActive,
          isComposing: e.nativeEvent.isComposing || imeInputRef.current?.dataset.composing === 'true',
          key: e.key,
          keyCode: e.nativeEvent.keyCode,
        })) {
          if (!e.nativeEvent.isComposing && isLockKey && !isRdpLockKeyShortcutEvent(e)) {
            lockKeySync.syncFromEvent(sessionRef.current, e, {
              viewOnly: propsRef.current.viewOnly,
              force: !e.repeat,
            });
          }
          return;
        }

        const code = rdpKeyboardCode(e.nativeEvent);
        if (e.repeat && !isLockKey && !pressedScancodes.current.has(code)) return;
        if (localText.current && code === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          releaseAllInputs();
          return;
        }
        const mapCmd = propsRef.current.mapCmdToCtrl;
        const isCmdMappedKey = mapCmd && (code === 'MetaLeft' || code === 'MetaRight' || e.metaKey);

        if (!propsRef.current.keyboardGrabActive && !isCmdMappedKey && (e.metaKey || (e.ctrlKey && e.shiftKey))) {
          return;
        }
        // When Cmd->Ctrl mapping is on (without keyboard grab), keep core app window/tab shortcuts local
        if (!propsRef.current.keyboardGrabActive && isCmdMappedKey && e.metaKey) {
          if (code === 'KeyW' || code === 'KeyQ' || code === 'KeyT' || code === 'KeyN' || code === 'Comma' || code === 'KeyK') {
            return;
          }
        }

        const effectiveCode = mapCmd && (code === 'MetaLeft' || code === 'MetaRight')
          ? 'ControlLeft'
          : code;
        const scancode = pressedScancodes.current.get(code) ?? domCodeToRdpScancode(effectiveCode);
        if (!isLockKey && scancode === null) return;
        e.preventDefault();
        if (propsRef.current.keyboardGrabActive) {
          e.stopPropagation();
        }
        const job = localText.current;
        if (job && scancode !== null && !isLockKey && !pressedScancodes.current.has(code)) {
          e.stopPropagation();
          if (!e.repeat) deferKey(job, code, scancode, true);
          return;
        }
        const result = dispatchRdpKeyboardInput(lockKeySync, sessionRef.current, e, {
          phase: 'keydown',
          viewOnly: propsRef.current.viewOnly,
          repeat: e.repeat,
          scancode,
          sendScancode: (code) => {
            applyDeviceEvents((mod) => [mod.DeviceEvent.keyPressed(code)]);
          },
        });
        if (result.sentScancode && scancode !== null && sessionRef.current) pressedScancodes.current.set(code, scancode);
      },
      [applyDeviceEvents, lockKeySync, releaseAllInputs, releaseLocalInputs],
    );

    const handleKeyUp = useCallback(
      (e: React.KeyboardEvent) => {
        if (!propsRef.current.isVisible) return;
        const code = rdpKeyboardCode(e.nativeEvent);
        if (propsRef.current.keyboardGrabActive && code === 'AltRight') {
          const now = Date.now();
          if (now - lastAltRightUpRef.current < 350) {
            lastAltRightUpRef.current = 0;
            releaseAllInputs();
            callbacksRef.current.onRequestReleaseGrab();
            return;
          }
          lastAltRightUpRef.current = now;
        }
        if (propsRef.current.viewOnly) return;
        const isLockKey = isRdpLockKeyEvent(e);
        const job = localText.current;
        if (job?.held.has(code)) {
          e.preventDefault();
          for (const key of pendingCommandKeys(code, job.held.keys())) {
            deferKey(job, key, job.held.get(key)!, false);
          }
          deferKey(job, code, job.held.get(code)!, false);
          return;
        }
        // Never release an input owned by another session or an MCP action.
        // Local shortcuts and IME events can suppress only the keydown, and
        // Cmd mapping can change while a physical key remains pressed.
        const scancode = pressedScancodes.current.get(code) ?? null;
        if (!isLockKey && scancode === null) return;
        e.preventDefault();
        for (const key of pendingCommandKeys(code, pressedScancodes.current.keys())) {
          const held = pressedScancodes.current.get(key);
          if (held === undefined) continue;
          pressedScancodes.current.delete(key);
          applyDeviceEvents(mod => [mod.DeviceEvent.keyReleased(held)]);
        }
        dispatchRdpKeyboardInput(lockKeySync, sessionRef.current, e, {
          phase: 'keyup',
          viewOnly: propsRef.current.viewOnly,
          scancode,
          sendScancode: (code) => {
            applyDeviceEvents((mod) => [mod.DeviceEvent.keyReleased(code)]);
          },
        });
        if (scancode !== null && pressedScancodes.current.delete(code)) {
          lockKeySync.syncIfPendingFromEvent(sessionRef.current, e);
        }
      },
      [applyDeviceEvents, lockKeySync, releaseAllInputs],
    );

    const resetDragOverlay = useCallback(() => {
      dragDepthRef.current = 0;
      setDragOverlayState((prev) => (prev.active ? { active: false, itemCount: 0 } : prev));
    }, []);

    // Global reset prevents stuck drag overlay if user drops outside window or hits Esc.
    // Window focus marks lock keys for re-sync in case Caps/Num/Scroll Lock changed in another app.
    useEffect(() => {
      if (typeof window === 'undefined') return undefined;
      const handleWindowFocus = () => {
        lockKeySync.markNeedsSync();
      };
      window.addEventListener('dragend', resetDragOverlay);
      window.addEventListener('drop', resetDragOverlay);
      window.addEventListener('blur', resetDragOverlay);
      window.addEventListener('focus', handleWindowFocus);
      return () => {
        window.removeEventListener('dragend', resetDragOverlay);
        window.removeEventListener('drop', resetDragOverlay);
        window.removeEventListener('blur', resetDragOverlay);
        window.removeEventListener('focus', handleWindowFocus);
      };
    }, [lockKeySync, resetDragOverlay]);

    const resolveDragOverlayMeta = useCallback(
      (dataTransfer: DataTransfer | null): { itemCount: number; blockedReason?: 'disabled' | 'view-only' } => {
        const items = dataTransfer?.items;
        let itemCount = 0;
        if (items && items.length > 0) {
          for (let i = 0; i < items.length; i += 1) {
            if (items[i].kind === 'file') itemCount += 1;
          }
        } else if (dataTransfer?.files?.length) {
          itemCount = dataTransfer.files.length;
        }
        const blockedReason: 'disabled' | 'view-only' | undefined = propsRef.current.viewOnly
          ? 'view-only'
          : !rdpConfig.clipboardFilesEnabled
            ? 'disabled'
            : undefined;
        return { itemCount, blockedReason };
      },
      [rdpConfig.clipboardFilesEnabled],
    );

    const handleDragEnter = useCallback(
      (e: React.DragEvent) => {
        if (!Array.from(e.dataTransfer.types).includes('Files')) return;
        e.preventDefault();
        dragDepthRef.current += 1;
        const { itemCount, blockedReason } = resolveDragOverlayMeta(e.dataTransfer);
        e.dataTransfer.dropEffect = blockedReason ? 'none' : 'copy';
        setDragOverlayState({ active: true, itemCount, blockedReason });
      },
      [resolveDragOverlayMeta],
    );

    const handleDragOver = useCallback(
      (e: React.DragEvent) => {
        if (!Array.from(e.dataTransfer.types).includes('Files')) return;
        e.preventDefault();
        const { itemCount, blockedReason } = resolveDragOverlayMeta(e.dataTransfer);
        e.dataTransfer.dropEffect = blockedReason ? 'none' : 'copy';
        setDragOverlayState((prev) => (
          prev.active && prev.itemCount === itemCount && prev.blockedReason === blockedReason
            ? prev
            : { active: true, itemCount, blockedReason }
        ));
      },
      [resolveDragOverlayMeta],
    );

    const handleDragLeave = useCallback((e: React.DragEvent) => {
      if (!Array.from(e.dataTransfer.types).includes('Files')) return;
      dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
      if (dragDepthRef.current === 0 || !e.currentTarget.contains(e.relatedTarget as Node | null)) {
        resetDragOverlay();
      }
    }, [resetDragOverlay]);

    const handleDrop = useCallback(
      (e: React.DragEvent) => {
        resetDragOverlay();
        if (!Array.from(e.dataTransfer.types).includes('Files')) return;
        e.preventDefault();
        if (!rdpConfig.clipboardFilesEnabled || propsRef.current.viewOnly) return;

        const validFiles: File[] = [];
        let skippedDirectory = false;
        const items = e.dataTransfer.items;
        if (items && items.length > 0) {
          for (let i = 0; i < items.length; i += 1) {
            const item = items[i];
            if (item.kind !== 'file') continue;
            const entry = getDataTransferItemEntry(item);
            if (entry?.isDirectory) {
              skippedDirectory = true;
              continue;
            }
            const file = item.getAsFile();
            if (file) validFiles.push(file);
          }
        } else if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
          for (let i = 0; i < e.dataTransfer.files.length; i += 1) {
            const file = e.dataTransfer.files[i];
            if (file) validFiles.push(file);
          }
        }

        if (skippedDirectory) {
          toast.warning(
            tr(
              t,
              'remoteDesktop.clipboard.dropFolderUnsupported',
              'Folders are not supported over RDP clipboard. Use SFTP or archive them as a .zip file.',
            ),
          );
        }
        if (validFiles.length > 0) {
          void uploadLocalClipboardFiles(validFiles);
        }
      },
      [rdpConfig.clipboardFilesEnabled, resetDragOverlay, t, uploadLocalClipboardFiles],
    );

    const nativeSize = rdpNativeCanvasSize(displayMode, activeMonitorRect ?? remoteSize, containerSize);
    const viewportStyle: React.CSSProperties = (() => {
      // Center only when there is spare room. Centering an oversized flex item
      // would put its top/left outside the scrollable region.
      if (displayMode === 'actual') {
        const size = nativeSize ?? activeMonitorRect ?? remoteSize;
        return {
          width: size.width,
          height: size.height,
          flexShrink: 0,
          margin: 'auto',
          overflow: 'hidden',
          position: 'relative',
        };
      }
      if (!activeMonitorRect) {
        return { width: '100%', height: '100%', display: 'flex', alignItems: 'center', justifyContent: 'center' };
      }
      if (nativeSize) {
        return { ...nativeSize, flexShrink: 0, overflow: 'hidden', position: 'relative' };
      }
      if (displayMode === 'stretch') {
        return { width: '100%', height: '100%', overflow: 'hidden', position: 'relative' };
      }
      const cW = containerSize.width > 0 ? containerSize.width : activeMonitorRect.width;
      const cH = containerSize.height > 0 ? containerSize.height : activeMonitorRect.height;
      const scale = Math.min(cW / activeMonitorRect.width, cH / activeMonitorRect.height);
      return {
        width: `${Math.max(1, Math.floor(activeMonitorRect.width * scale))}px`,
        height: `${Math.max(1, Math.floor(activeMonitorRect.height * scale))}px`,
        overflow: 'hidden',
        position: 'relative',
        flexShrink: 0,
      };
    })();

    const canvasStyle: React.CSSProperties = (() => {
      const base: React.CSSProperties = {
        cursor: cursorCss,
        visibility: activeMonitorIndex !== 'all' && !activeMonitorRect ? 'hidden' : undefined,
        imageRendering: nativeSize ? 'pixelated' : 'auto',
      };
      if (activeMonitorRect) {
        const widthPct = (remoteSize.width / activeMonitorRect.width) * 100;
        const heightPct = (remoteSize.height / activeMonitorRect.height) * 100;
        const translateXPct = -(activeMonitorRect.left / remoteSize.width) * 100;
        const translateYPct = -(activeMonitorRect.top / remoteSize.height) * 100;
        return {
          ...base,
          display: 'block',
          width: `${widthPct}%`,
          height: `${heightPct}%`,
          maxWidth: 'none',
          maxHeight: 'none',
          transform: `translate(${translateXPct}%, ${translateYPct}%)`,
          transformOrigin: 'top left',
        };
      }
      if (displayMode === 'stretch') {
        return { ...base, width: '100%', height: '100%' };
      }
      if (nativeSize) {
        return { ...base, ...nativeSize, flexShrink: 0, maxWidth: 'none', maxHeight: 'none' };
      }
      return {
        ...base,
        maxWidth: '100%',
        maxHeight: '100%',
        width: 'auto',
        height: 'auto',
        objectFit: 'contain',
      };
    })();

    const canvasElement = (
      <canvas
        {...canvasGesture}
        ref={canvasRef}
        data-remote-keyboard=""
        tabIndex={keyboardGrabActive ? 0 : -1}
        className="outline-none"
        style={canvasStyle}
        onFocus={() => {
          if (redirectRemoteDesktopFocus({
            source: 'canvas',
            keyboardGrabActive: propsRef.current.keyboardGrabActive,
            canvas: canvasRef.current,
            imeInput: imeInputRef.current,
          })) {
            return;
          }
          lockKeySync.markNeedsSync();
          void syncLocalClipboardToRdp();
        }}
        onBlur={releaseLocalInputs}
        onKeyDown={handleKeyDown}
        onKeyUp={handleKeyUp}
        onContextMenu={(e) => e.preventDefault()}
        onPointerDown={captureMouse}
        onPointerCancel={cancelMouse}
        onLostPointerCapture={cancelMouse}
        onMouseEnter={handleMouseEnter}
        onMouseMove={handleMouseMove}
        onMouseDown={handleMouseDown}
      />
    );

    return (
      <div
        ref={containerRef}
        className={cn(
          'relative flex h-full w-full min-w-0 flex-1 bg-black outline-none',
          displayMode === 'actual'
            ? 'items-start justify-start overflow-auto'
            : 'items-center justify-center overflow-hidden',
        )}
        onMouseDown={handleContainerMouseDown}
        onClick={focusInput}
        onDragEnter={handleDragEnter}
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
      >
        <textarea
          ref={imeInputRef}
          aria-label="RDP keyboard input"
          {...remoteImeProps(propsRef, containerRef, imeAnchor, typeText)}
          tabIndex={keyboardGrabActive ? -1 : undefined}
          readOnly={keyboardGrabActive}
          inputMode={keyboardGrabActive ? 'none' : undefined}
          autoCapitalize="off"
          autoComplete="off"
          autoCorrect="off"
          spellCheck={false}
          onFocus={() => {
            if (redirectRemoteDesktopFocus({
              source: 'ime',
              keyboardGrabActive: propsRef.current.keyboardGrabActive,
              canvas: canvasRef.current,
              imeInput: imeInputRef.current,
            })) {
              return;
            }
            lockKeySync.markNeedsSync();
            void syncLocalClipboardToRdp();
          }}
          onBlur={releaseLocalInputs}
          onKeyDown={handleKeyDown}
          onKeyUp={handleKeyUp}
        />
        {/* Keep <canvas> unconditionally wrapped in the same viewport div so switching
            activeMonitorIndex between 'all' and a single monitor NEVER unmounts <canvas>
            (IronRDP WASM binds renderCanvas to the original DOM element once at connect). */}
        <div
          ref={viewportRef}
          data-testid={activeMonitorRect ? 'rdp-monitor-slice-viewport' : undefined}
          style={viewportStyle}
        >
          {canvasElement}
        </div>
        {dragOverlayState.active && (
          <div
            data-testid="rdp-file-drop-overlay"
            data-drop-blocked={dragOverlayState.blockedReason ?? undefined}
            className={cn(
              'pointer-events-none absolute inset-0 z-30 flex items-center justify-center p-2 backdrop-blur-[2px]',
              dragOverlayState.blockedReason ? 'bg-amber-500/12' : 'bg-blue-500/12',
            )}
          >
            <div
              className={cn(
                'flex h-full w-full items-center justify-center rounded-lg border-2 border-dashed',
                dragOverlayState.blockedReason ? 'border-amber-500/80' : 'border-blue-500/80',
              )}
            >
              <div className="flex max-w-sm flex-col items-center gap-2 rounded-xl border border-border/80 bg-background/95 px-5 py-4 text-center shadow-2xl">
                {dragOverlayState.blockedReason ? (
                  <>
                    <div className="flex h-10 w-10 items-center justify-center rounded-full bg-amber-500/15 text-amber-500">
                      <AlertCircle size={20} />
                    </div>
                    <div className="text-xs font-semibold text-foreground">
                      {dragOverlayState.blockedReason === 'view-only'
                        ? tr(
                            t,
                            'remoteDesktop.clipboard.dropBlockedViewOnly',
                            'File drop is disabled in View-Only mode',
                          )
                        : tr(
                            t,
                            'remoteDesktop.clipboard.dropBlockedDisabled',
                            'Clipboard file transfer is disabled for this host',
                          )}
                    </div>
                  </>
                ) : (
                  <>
                    <div className="flex h-10 w-10 items-center justify-center rounded-full bg-blue-500/15 text-blue-500">
                      <UploadCloud size={20} />
                    </div>
                    <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                      <span>
                        {tr(
                          t,
                          'remoteDesktop.clipboard.dropTitle',
                          'Drop files to send to remote clipboard (CLIPRDR)',
                        )}
                      </span>
                      {dragOverlayState.itemCount > 0 && (
                        <span className="rounded-md bg-blue-500/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-blue-500">
                          {tr(
                            t,
                            'remoteDesktop.clipboard.dropFileCount',
                            '{count} file(s)',
                            { count: dragOverlayState.itemCount },
                          )}
                        </span>
                      )}
                    </div>
                    <div className="text-[11px] text-muted-foreground">
                      {tr(
                        t,
                        'remoteDesktop.clipboard.dropSubtitle',
                        'After dropping, press Ctrl+V inside the remote desktop to paste',
                      )}
                    </div>
                  </>
                )}
              </div>
            </div>
          </div>
        )}
      </div>
    );
  },
));
