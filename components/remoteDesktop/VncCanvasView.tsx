import { isLocalAppSwitch, pendingCommandKeys } from './commandChord';
import { useCanvasGesture } from './canvasGesture';
import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { useClipboardBackend, usesNativeClipboard } from '../../application/state/useClipboardBackend';
import {
  permilleToFramebufferCoord,
  resolveChordToVncKeysyms,
  resolveKeyToVncKeysym,
  type RemoteDesktopAction,
} from '../../domain/remoteDesktopActionCodec';
import type { VncScreen, VncViewport } from '../../domain/vncDisplays';
import { waitForRemoteInput } from '../../infrastructure/remoteDesktop/remoteInputTiming';
import { isRemoteDesktopAiControlling } from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import {
  captureFrameFromCanvas,
  type RemoteDesktopCaptureRequest,
  type RemoteDesktopProviderFrame,
} from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';
import { cn } from '../../lib/utils';
import {
  domCodeToQemuKeycode,
  domCodeToVncKeysym,
  domEventToVncKeysym,
  textToVncKeysymSequence,
  VNC_SPECIAL_CHORDS,
  type RemoteDesktopSpecialKeyId,
} from './vncKeymap';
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
import {
  isRemoteDesktopGrabReleaseChord,
  type ClipboardPushResult,
  type RemoteDesktopCanvasHandle,
  type RemoteDesktopDisplayMode,
  type RemoteDesktopQualityPreset,
  type RemoteDesktopRecordingCaptureHandle,
} from './remoteDesktopHelpers';
import {
  captureCanvasThumbnailJpeg,
  createStableCanvasCaptureStream,
} from './remoteDesktopVideoCapture';
import { decodeVncScreens, VncFramebuffer, VncRefreshCoverage } from './VncCanvasViewFramebuffer';

// VNC binary WebSocket opcodes must match rust/app/src/remote_desktop/vnc.rs.
const S2C = {
  READY: 0x01,
  RAW_RGBA: 0x02,
  COPY_RECT: 0x03,
  JPEG: 0x04,
  CURSOR: 0x05,
  DESKTOP_SIZE: 0x06,
  CLIPBOARD: 0x07,
  BELL: 0x08,
  DESKTOP_NAME: 0x09,
  ERROR: 0x0a,
  FRAME_SYNC: 0x0b,
  CAPABILITIES: 0x0c,
  SCREEN_LAYOUT: 0x0d,
} as const;

const C2S = {
  POINTER: 0x10,
  KEY: 0x11,
  QEMU_KEY: 0x12,
  RESIZE: 0x13,
  CLIPBOARD: 0x14,
  REFRESH: 0x15,
  PAUSE: 0x16,
  SET_ENCODINGS: 0x17,
  SET_READ_ONLY: 0x18,
  XVP: 0x19,
  VIEWPORT: 0x1a,
} as const;

export interface VncCapabilities {
  extendedDesktopSize?: boolean;
  unicodeClipboard?: boolean;
  extendedClipboard?: boolean;
  qemuExtendedKeyEvent?: boolean;
  continuousUpdates?: boolean;
  fence?: boolean;
  xvp?: boolean;
}

export interface VncCanvasViewProps {
  wsUrl: string;
  sessionId?: string;
  isFocused?: boolean;
  isVisible: boolean;
  displayMode: RemoteDesktopDisplayMode;
  viewport?: VncViewport | null;
  onScreensChange?: (screens: VncScreen[]) => void;
  disableRemoteResize?: boolean;
  viewOnly: boolean;
  clipboardSyncEnabled: boolean;
  showRemoteCursor: boolean;
  mapCmdToCtrl?: boolean;
  officeKeys?: string;
  keyboardGrabActive: boolean;
  onRequestReleaseGrab: () => void;
  onConnected: (info: {
    width: number;
    height: number;
    name?: string;
    securityName?: string;
    encrypted?: boolean;
    supportsDynamicResize?: boolean;
    supportsXvp?: boolean;
  }) => void;
  onCapabilitiesChange?: (supports: VncCapabilities) => void;
  onDesktopResize: (size: { width: number; height: number }) => void;
  onDesktopName?: (name: string) => void;
  onBell?: () => void;
  onFpsChange?: (fps: number) => void;
  onError: (error: { code?: string; message: string; isAuthError?: boolean }) => void;
  onDisconnected: (reason?: string) => void;
}

const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();

function buildPointerFrame(x: number, y: number, buttons: number): Uint8Array {
  const buf = new Uint8Array(6);
  const view = new DataView(buf.buffer);
  buf[0] = C2S.POINTER;
  view.setUint16(1, Math.max(0, Math.min(65535, Math.round(x))), false);
  view.setUint16(3, Math.max(0, Math.min(65535, Math.round(y))), false);
  buf[5] = buttons & 0xff;
  return buf;
}

function buildKeyFrame(keysym: number, down: boolean): Uint8Array {
  const buf = new Uint8Array(6);
  const view = new DataView(buf.buffer);
  buf[0] = C2S.KEY;
  view.setUint32(1, keysym >>> 0, false);
  buf[5] = down ? 1 : 0;
  return buf;
}

function buildQemuKeyFrame(keysym: number, keycode: number, down: boolean): Uint8Array {
  const buf = new Uint8Array(10);
  const view = new DataView(buf.buffer);
  buf[0] = C2S.QEMU_KEY;
  view.setUint32(1, keysym >>> 0, false);
  view.setUint32(5, keycode >>> 0, false);
  buf[9] = down ? 1 : 0;
  return buf;
}

function buildResizeFrame(width: number, height: number): Uint8Array {
  const buf = new Uint8Array(5);
  const view = new DataView(buf.buffer);
  buf[0] = C2S.RESIZE;
  view.setUint16(1, Math.max(1, Math.min(8192, Math.round(width))), false);
  view.setUint16(3, Math.max(1, Math.min(8192, Math.round(height))), false);
  return buf;
}

function buildClipboardFrame(text: string): Uint8Array {
  const bytes = textEncoder.encode(text);
  const buf = new Uint8Array(1 + bytes.byteLength);
  buf[0] = C2S.CLIPBOARD;
  buf.set(bytes, 1);
  return buf;
}

function buildPauseFrame(paused: boolean): Uint8Array {
  return new Uint8Array([C2S.PAUSE, paused ? 1 : 0]);
}

function buildViewportFrame(rect: VncViewport) {
  const packet = new Uint8Array(9);
  packet[0] = C2S.VIEWPORT;
  const view = new DataView(packet.buffer);
  [rect.x, rect.y, rect.width, rect.height].forEach((value, index) => view.setUint16(1 + index * 2, value));
  return packet;
}

function buildRefreshFrame(incremental: boolean): Uint8Array {
  return new Uint8Array([C2S.REFRESH, incremental ? 1 : 0]);
}

function buildSetEncodingsFrame(quality: RemoteDesktopQualityPreset): Uint8Array {
  const bytes = textEncoder.encode(quality);
  const buf = new Uint8Array(1 + bytes.byteLength);
  buf[0] = C2S.SET_ENCODINGS;
  buf.set(bytes, 1);
  return buf;
}

function buildSetReadOnlyFrame(readOnly: boolean): Uint8Array {
  return new Uint8Array([C2S.SET_READ_ONLY, readOnly ? 1 : 0]);
}

function buildXvpFrame(action: 'shutdown' | 'reboot' | 'reset'): Uint8Array {
  const bytes = textEncoder.encode(action);
  const buf = new Uint8Array(1 + bytes.byteLength);
  buf[0] = C2S.XVP;
  buf.set(bytes, 1);
  return buf;
}

const MAX_CURSOR_CACHE_ENTRIES = 24;
const MAX_CSS_CURSOR_DIM = 128;

export const VncCanvasView = React.memo(forwardRef<RemoteDesktopCanvasHandle, VncCanvasViewProps>(
  function VncCanvasView(
    {
      wsUrl,
      sessionId,
      isFocused = true,
      isVisible,
      displayMode,
      viewport,
      onScreensChange,
      disableRemoteResize = false,
      viewOnly,
      clipboardSyncEnabled,
      showRemoteCursor,
      mapCmdToCtrl = false,
      officeKeys = '',
      keyboardGrabActive,
      onRequestReleaseGrab,
      onConnected,
      onCapabilitiesChange,
      onDesktopResize,
      onDesktopName,
      onBell,
      onFpsChange,
      onError,
      onDisconnected,
    },
    ref,
  ) {
    const { readClipboardTextForSync, writeClipboardText } = useClipboardBackend();
    const containerRef = useRef<HTMLDivElement | null>(null);
    const canvasRef = useRef<HTMLCanvasElement | null>(null);
    const framebufferRef = useRef<VncFramebuffer | null>(null);
    const multiScreenRef = useRef(false);
    const cursorCanvasRef = useRef<HTMLCanvasElement | null>(null);
    const cursorCacheRef = useRef<Map<string, string>>(new Map());
    const lastRemoteCursorCssRef = useRef<string>('default');
    const pendingPointerRef = useRef<{ x: number; y: number } | { clientX: number; clientY: number } | null>(null);
    const pointerRafRef = useRef<number | null>(null);
    const lastSentPointerRef = useRef<{ x: number; y: number; buttons: number } | null>(null);
    const wheelAccumRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
    const imeInputRef = useRef<HTMLTextAreaElement | null>(null);
    const imeAnchor = useRef<{ x: number; y: number } | null>(null);
    const wsRef = useRef<WebSocket | null>(null);
    const regionUpdates = useRef(false);
    const refreshRef = useRef<{
      ready: Promise<boolean>;
      finish: (ok: boolean) => void;
      coverage: VncRefreshCoverage;
    } | null>(null);
    const supportsRef = useRef<VncCapabilities>({});
    const [dynamicResizeReadySeq, setDynamicResizeReadySeq] = useState(0);
    const pressedKeysRef = useRef<Map<string, { keysym: number; keycode: number | null }>>(new Map());
    const buttonsMaskRef = useRef(0);
    const lastPointerPosRef = useRef({ x: 0, y: 0 });
    // A clipboard read may finish after a newer copy, or after the user
    // switches away and back to the same session. A focus check alone cannot
    // distinguish either case.
    const clipboardRevision = useRef(0);
    useLayoutEffect(() => {
      clipboardRevision.current++;
    }, [sessionId, wsUrl, isVisible, isFocused, viewOnly, clipboardSyncEnabled]);
    const lastRemoteClipboardRef = useRef('');
    const automatedInput = useRef(false);
    const cancelAiAction = useRef<(() => void) | null>(null);
    const lastAltRightUpRef = useRef(0);
    const paintChainRef = useRef<Promise<void>>(Promise.resolve());
    const frameCountRef = useRef(0);
    const lastReportedFpsRef = useRef<number | null>(null);
    const remoteSizeRef = useRef({ width: 1280, height: 800 });
    const [visibleRect, setVisibleRect] = useState<VncViewport>({ x: 0, y: 0, ...remoteSizeRef.current });
    const [cursorCss, setCursorCss] = useState<string>('default');

    // Keep latest callbacks in refs so WS effect never tears down on re-renders.
    const callbacksRef = useRef({
      onConnected,
      onScreensChange,
      onCapabilitiesChange,
      onDesktopResize,
      onDesktopName,
      onBell,
      onFpsChange,
      onError,
      onDisconnected,
      onRequestReleaseGrab,
    });
    callbacksRef.current = {
      onConnected,
      onScreensChange,
      onCapabilitiesChange,
      onDesktopResize,
      onDesktopName,
      onBell,
      onFpsChange,
      onError,
      onDisconnected,
      onRequestReleaseGrab,
    };

    const propsRef = useRef({
      sessionId,
      isFocused,
      viewOnly,
      viewport,
      disableRemoteResize,
      clipboardSyncEnabled,
      showRemoteCursor,
      mapCmdToCtrl,
      isVisible,
      keyboardGrabActive,
    });
    propsRef.current = {
      sessionId,
      isFocused,
      viewOnly,
      viewport,
      disableRemoteResize,
      clipboardSyncEnabled,
      showRemoteCursor,
      mapCmdToCtrl,
      isVisible,
      keyboardGrabActive,
    };

    const sendBinary = useCallback((frame: Uint8Array) => {
      const ws = wsRef.current;
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(frame);
      }
    }, []);

    const sendKeyRaw = useCallback(
      (keysym: number, keycode: number | null, down: boolean, bypassViewOnly = false) => {
        if (!bypassViewOnly && propsRef.current.viewOnly) return;
        if (supportsRef.current.qemuExtendedKeyEvent && keycode !== null) {
          sendBinary(buildQemuKeyFrame(keysym, keycode, down));
        } else {
          sendBinary(buildKeyFrame(keysym, down));
        }
      },
      [sendBinary],
    );

    useLayoutEffect(() => {
      resetRemoteIme(imeInputRef.current);
    }, [sessionId, wsUrl, keyboardGrabActive, isVisible, isFocused, viewOnly, visibleRect, displayMode]);

    useLayoutEffect(() => {
      imeAnchor.current = null;
      if (containerRef.current && imeInputRef.current) {
        positionRemoteImeInput(imeInputRef.current, containerRef.current, null);
      }
    }, [visibleRect, displayMode]);

    const discardPointerMove = useCallback(() => {
      if (pointerRafRef.current !== null) {
        window.cancelAnimationFrame(pointerRafRef.current);
        pointerRafRef.current = null;
      }
      pendingPointerRef.current = null;
      lastSentPointerRef.current = null;
    }, []);

    // A tab switch or window blur releases physical input, but a background
    // action still owns its own keys and pointer until the controller stops it.
    const releaseLocalInputs = useCallback(() => {
      resetRemoteIme(imeInputRef.current);
      clipboardRevision.current++;
      discardPointerMove();
      wheelAccumRef.current = { x: 0, y: 0 };
      for (const entry of pressedKeysRef.current.values()) {
        // Always bypass viewOnly when releasing keys that were already pressed.
        sendKeyRaw(entry.keysym, entry.keycode, false, true);
      }
      pressedKeysRef.current.clear();
      if (buttonsMaskRef.current !== 0) {
        buttonsMaskRef.current = 0;
        const { x, y } = lastPointerPosRef.current;
        sendBinary(buildPointerFrame(x, y, 0));
      }
    }, [discardPointerMove, sendBinary, sendKeyRaw]);

    const releaseAllInputs = useCallback(() => {
      cancelAiAction.current?.();
      releaseLocalInputs();
    }, [releaseLocalInputs]);

    useLayoutEffect(() => releaseAllInputs, [sessionId, wsUrl, releaseAllInputs]);

    const sendSpecialKey = useCallback(
      (id: RemoteDesktopSpecialKeyId) => {
        if (propsRef.current.viewOnly) return;
        const chord = VNC_SPECIAL_CHORDS[id];
        if (!chord || chord.length === 0) return;
        cancelAiAction.current?.();
        for (const sym of chord) {
          sendBinary(buildKeyFrame(sym, true));
        }
        for (let i = chord.length - 1; i >= 0; i -= 1) {
          sendBinary(buildKeyFrame(chord[i], false));
        }
      },
      [sendBinary],
    );

    const typeText = useCallback(
      (text: string) => {
        if (propsRef.current.viewOnly || !text) return;
        cancelAiAction.current?.();
        const keysyms = textToVncKeysymSequence(text);
        for (const sym of keysyms) {
          sendBinary(buildKeyFrame(sym, true));
          sendBinary(buildKeyFrame(sym, false));
        }
      },
      [sendBinary],
    );

    const captureScreenshot = useCallback(async (): Promise<Blob | null> => {
      const canvas = canvasRef.current;
      if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
      return new Promise((resolve) => {
        canvas.toBlob((blob) => resolve(blob), 'image/png');
      });
    }, []);

    // A hidden tab stops requesting incremental RFB frames. Refresh only on
    // demand, sharing one request until the viewport is fully repainted.
    const refreshPausedFrame = useCallback((socket: WebSocket, region?: VncViewport) => {
      if (refreshRef.current) return refreshRef.current.ready;
      const framebuffer = framebufferRef.current;
      if (!framebuffer) return Promise.resolve(false);
      let resolve!: (ok: boolean) => void;
      const ready = new Promise<boolean>((done) => { resolve = done; });
      const finish = (ok: boolean) => {
        if (refreshRef.current?.ready !== ready) return;
        window.clearTimeout(timer);
        refreshRef.current = null;
        resolve(ok);
      };
      const timer = window.setTimeout(() => {
        finish(false);
        // Some servers accept partial requests but never repaint the whole region.
        if (region && socket === wsRef.current && socket.readyState === WebSocket.OPEN) {
          regionUpdates.current = false;
          socket.send(buildViewportFrame({ x: 0, y: 0, ...remoteSizeRef.current }));
        }
      }, 4000);
      refreshRef.current = { ready, finish, coverage: new VncRefreshCoverage(framebuffer.viewport) };
      try {
        socket.send(region ? buildViewportFrame(region) : buildRefreshFrame(false));
      } catch {
        finish(false);
      }
      return ready;
    }, []);

    const captureFrame = useCallback(
      (
        options?: RemoteDesktopCaptureRequest & {
          maxWidth?: number;
          protocol?: 'vnc' | 'rdp';
          hostLabel?: string;
          hostname?: string;
          includePreview?: boolean;
        },
      ): RemoteDesktopProviderFrame | Promise<RemoteDesktopProviderFrame | null> | null => {
        const canvas = canvasRef.current;
        if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
        const capture = () => captureFrameFromCanvas(canvas, {
          ...options,
          protocol: 'vnc',
        });
        if (propsRef.current.isVisible && !refreshRef.current) return capture();
        const socket = wsRef.current;
        if (socket?.readyState !== WebSocket.OPEN) return null;
        return refreshPausedFrame(socket).then((ok) =>
          ok && socket === wsRef.current && canvas === canvasRef.current ? capture() : null,
        );
      },
      [refreshPausedFrame],
    );

    const getCanvasRect = useCallback((): DOMRect | null => {
      return canvasRef.current?.getBoundingClientRect() ?? null;
    }, []);

    const captureThumbnailJpeg = useCallback(async (): Promise<Uint8Array | null> => {
      const canvas = canvasRef.current;
      if (!canvas) return null;
      return captureCanvasThumbnailJpeg(canvas);
    }, []);

    const getCaptureStream = useCallback((fps: number): MediaStream | null => {
      const canvas = canvasRef.current;
      if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
      if (typeof canvas.captureStream !== 'function') return null;
      try {
        return canvas.captureStream(fps);
      } catch {
        return null;
      }
    }, []);

    const createRecordingCapture = useCallback(
      (fps: number): RemoteDesktopRecordingCaptureHandle | null => {
        const canvas = canvasRef.current;
        if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
        return createStableCanvasCaptureStream(canvas, fps);
      },
      [],
    );

    const focusInput = useCallback(() => {
      focusRemoteDesktopInput({
        keyboardGrabActive: propsRef.current.keyboardGrabActive,
        canvas: canvasRef.current,
        imeInput: imeInputRef.current,
      });
    }, []);

    // Sync local clipboard to VNC server on focus or manual request
    const syncLocalClipboardToServer = useCallback(async (force = false): Promise<ClipboardPushResult> => {
      const socket = wsRef.current;
      const canPush = () => {
        const current = propsRef.current;
        if (socket !== wsRef.current || socket?.readyState !== WebSocket.OPEN
          || (!force && (!current.clipboardSyncEnabled || automatedInput.current)) || current.viewOnly) return false;
        if (!current.isVisible || !current.isFocused
          || (current.sessionId && isRemoteDesktopAiControlling(current.sessionId))) return false;
        if (!usesNativeClipboard()) return true;
        // Native clipboard reads have no browser focus guard. A window focus
        // event can also reach other visible panes, including split sessions.
        const doc = canvasRef.current?.ownerDocument;
        if (!current.isVisible || !current.isFocused || !doc || doc.hidden || !doc.hasFocus()
          || (current.sessionId && isRemoteDesktopAiControlling(current.sessionId))) return false;
        return force || doc.activeElement === canvasRef.current || doc.activeElement === imeInputRef.current;
      };
      if (!canPush()) return 'cancelled';
      const revision = ++clipboardRevision.current;
      try {
        const text = await readClipboardTextForSync();
        if (revision !== clipboardRevision.current || !canPush()) return 'cancelled';
        if (!text) return 'empty';
        if (!force && text === lastRemoteClipboardRef.current) return 'cancelled';
        sendBinary(buildClipboardFrame(text.replace(/\r\n?/g, '\n')));
        lastRemoteClipboardRef.current = text;
        return 'sent';
      } catch {
        return 'failed';
      }
    }, [readClipboardTextForSync, sendBinary]);

    const syncClipboardNow = useCallback(() => syncLocalClipboardToServer(true), [syncLocalClipboardToServer]);

    const requestRefresh = useCallback(() => {
      sendBinary(buildRefreshFrame(false));
    }, [sendBinary]);

    const resizeToPreset = useCallback(
      (width: number, height: number) => {
        if (!supportsRef.current.extendedDesktopSize || propsRef.current.viewOnly
          || propsRef.current.disableRemoteResize || propsRef.current.viewport || multiScreenRef.current) return;
        const targetW = Math.max(320, Math.min(8192, Math.round(width)));
        const targetH = Math.max(240, Math.min(8192, Math.round(height)));
        sendBinary(buildResizeFrame(targetW, targetH));
      },
      [sendBinary],
    );

    const setQuality = useCallback(
      (quality: RemoteDesktopQualityPreset) => {
        sendBinary(buildSetEncodingsFrame(quality));
      },
      [sendBinary],
    );

    const sendXvpAction = useCallback(
      (action: 'shutdown' | 'reboot' | 'reset') => {
        if (propsRef.current.viewOnly) return;
        if (!supportsRef.current.xvp) return;
        sendBinary(buildXvpFrame(action));
      },
      [sendBinary],
    );

    const performAiAction = useCallback(
      async (action: RemoteDesktopAction, options?: { signal?: AbortSignal }): Promise<void> => {
        const signal = options?.signal;
        if (signal?.aborted) return;
        if (propsRef.current.viewOnly) {
          throw new Error('VNC session is in view-only mode.');
        }
        const ws = wsRef.current;
        if (!ws || ws.readyState !== WebSocket.OPEN) {
          throw new Error('VNC session is not connected.');
        }
        if (buttonsMaskRef.current || pressedKeysRef.current.size) {
          throw new Error('Local input is active on this VNC session.');
        }
        cancelAiAction.current?.();
        discardPointerMove();
        if (action.type !== 'wait') {
          clipboardRevision.current++;
          automatedInput.current = true;
        }
        const area = framebufferRef.current?.viewport;
        const clock = new AbortController();
        const heldKeys: number[] = [];
        let heldPointer: { x: number; y: number } | null = null;

        // Takeover is synchronous. The next owner may press the same key on
        // this socket before the old gesture's timer or finally runs.
        const release = () => {
          if (cancelAiAction.current !== release) return;
          cancelAiAction.current = null;
          signal?.removeEventListener('abort', release);
          clock.abort();
          if (ws.readyState !== WebSocket.OPEN) return;
          if (heldPointer) ws.send(buildPointerFrame(heldPointer.x, heldPointer.y, 0));
          for (let i = heldKeys.length - 1; i >= 0; i--) ws.send(buildKeyFrame(heldKeys[i], false));
        };
        cancelAiAction.current = release;
        signal?.addEventListener('abort', release, { once: true });
        const isCancelled = () => Boolean(
          clock.signal.aborted
          || framebufferRef.current?.viewport !== area
          || propsRef.current.viewOnly
          || wsRef.current !== ws
          || ws.readyState !== WebSocket.OPEN,
        );
        const sleep = (ms: number) => isCancelled() ? Promise.resolve() : waitForRemoteInput(ms, clock.signal);
        const press = (sym: number) => {
          if (isCancelled()) return;
          heldKeys.push(sym);
          ws.send(buildKeyFrame(sym, true));
        };
        const pointer = (x: number, y: number, mask: number) => {
          if (isCancelled()) return;
          lastPointerPosRef.current = { x, y };
          heldPointer = mask ? { x, y } : null;
          ws.send(buildPointerFrame(x, y, mask));
        };
        const toX = (x: number) => (area?.x ?? 0) + permilleToFramebufferCoord(x, area?.width ?? remoteSizeRef.current.width);
        const toY = (y: number) => (area?.y ?? 0) + permilleToFramebufferCoord(y, area?.height ?? remoteSizeRef.current.height);

        const glidePointerTo = async (targetX: number, targetY: number) => {
          if (isCancelled()) return;
          const last = lastPointerPosRef.current;
          const prev = area && (last.x < area.x || last.y < area.y
            || last.x >= area.x + area.width || last.y >= area.y + area.height)
            ? { x: targetX, y: targetY } : last;
          const dx = targetX - prev.x;
          const dy = targetY - prev.y;
          const dist = Math.hypot(dx, dy);
          if (dist < 6) {
            pointer(targetX, targetY, 0);
            return;
          }
          const steps = Math.max(6, Math.min(14, Math.round(dist / 85) + 5));
          const stepDelay = 14;
          for (let step = 1; step <= steps; step += 1) {
            if (isCancelled()) return;
            const t = step / steps;
            const eased = 1 - Math.pow(1 - t, 3);
            const ix = Math.round(prev.x + dx * eased);
            const iy = Math.round(prev.y + dy * eased);
            pointer(ix, iy, 0);
            if (step < steps) {
              await sleep(stepDelay);
            }
          }
        };

        try {
          switch (action.type) {
            case 'wait':
              await sleep(action.ms);
              return;

            case 'move': {
              const x = toX(action.x);
              const y = toY(action.y);
              await glidePointerTo(x, y);
              return;
            }

            case 'click': {
              const x = toX(action.x);
              const y = toY(action.y);
              const btnBit = action.button === 'right' ? 4 : action.button === 'middle' ? 2 : 1;
              const clickCount = action.clickCount ?? 1;
              await glidePointerTo(x, y);
              if (isCancelled()) return;
              for (const mod of action.modifiers ?? []) {
                const sym = resolveKeyToVncKeysym(mod);
                if (sym !== null) press(sym);
              }
              for (let i = 0; i < clickCount; i += 1) {
                if (i > 0) await sleep(45);
                if (isCancelled()) return;
                pointer(x, y, btnBit);
                await sleep(24);
                pointer(x, y, 0);
              }
              return;
            }

            case 'drag': {
              const startX = toX(action.fromX);
              const startY = toY(action.fromY);
              const endX = toX(action.toX);
              const endY = toY(action.toY);
              const btnBit = action.button === 'right' ? 4 : 1;
              const steps = Math.max(6, Math.min(40, Math.round(action.steps ?? 12)));
              await glidePointerTo(startX, startY);
              if (isCancelled()) return;
              await sleep(20);
              if (isCancelled()) return;
              pointer(startX, startY, btnBit);
              for (let step = 1; step <= steps; step += 1) {
                await sleep(16);
                if (isCancelled()) return;
                const t = step / steps;
                const eased = t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
                const ix = Math.round(startX + (endX - startX) * eased);
                const iy = Math.round(startY + (endY - startY) * eased);
                pointer(ix, iy, btnBit);
              }
              await sleep(18);
              return;
            }

            case 'scroll': {
              const x = toX(action.x);
              const y = toY(action.y);
              await glidePointerTo(x, y);
              if (isCancelled()) return;
              const dy = action.deltaY ?? 0;
              const dx = action.deltaX ?? 0;
              if (dy !== 0) {
                const bit = dy < 0 ? 8 : 16;
                const ticks = Math.max(1, Math.min(20, Math.round(Math.abs(dy) / 100) || 1));
                for (let i = 0; i < ticks; i += 1) {
                  if (isCancelled()) break;
                  if (i > 0) await sleep(18);
                  if (isCancelled()) break;
                  pointer(x, y, bit);
                  pointer(x, y, 0);
                }
              }
              if (dx !== 0) {
                const bit = dx < 0 ? 32 : 64;
                const ticks = Math.max(1, Math.min(20, Math.round(Math.abs(dx) / 100) || 1));
                for (let i = 0; i < ticks; i += 1) {
                  if (isCancelled()) break;
                  if (i > 0) await sleep(18);
                  if (isCancelled()) break;
                  pointer(x, y, bit);
                  pointer(x, y, 0);
                }
              }
              return;
            }

            case 'type': {
              if (isCancelled()) return;
              const keysyms = textToVncKeysymSequence(action.text);
              for (const sym of keysyms) {
                if (isCancelled()) break;
                press(sym);
                if (isCancelled()) return;
                heldKeys.pop();
                ws.send(buildKeyFrame(sym, false));
              }
              return;
            }

            case 'key': {
              if (isCancelled()) return;
              const chord = resolveChordToVncKeysyms(action.key);
              if (!chord || chord.length === 0) {
                throw new Error(`Unsupported VNC key chord: ${action.key}`);
              }
              for (const sym of chord) press(sym);
              await sleep(20);
              return;
            }
          }
        } finally {
          release();
        }
      },
      [discardPointerMove],
    );

    useImperativeHandle(
      ref,
      () => ({
        sendSpecialKey,
        typeText,
        releaseAllInputs,
        isLocalInputHeld: () => buttonsMaskRef.current !== 0 || pressedKeysRef.current.size > 0,
        captureScreenshot,
        captureThumbnailJpeg,
        captureFrame,
        getCanvasRect,
        getCaptureStream,
        createRecordingCapture,
        focusInput,
        syncClipboardNow,
        requestRefresh,
        resizeToPreset,
        setQuality,
        sendXvpAction,
        performAiAction,
      }),
      [
        captureFrame,
        captureScreenshot,
        captureThumbnailJpeg,
        createRecordingCapture,
        focusInput,
        getCanvasRect,
        getCaptureStream,
        performAiAction,
        releaseAllInputs,
        requestRefresh,
        resizeToPreset,
        sendSpecialKey,
        sendXvpAction,
        setQuality,
        syncClipboardNow,
        typeText,
      ],
    );

    // FPS telemetry ticker (skips hidden tabs and deduplicates unchanged values)
    useEffect(() => {
      const timer = window.setInterval(() => {
        const frames = frameCountRef.current;
        frameCountRef.current = 0;
        if (!propsRef.current.isVisible) return;
        if (lastReportedFpsRef.current === frames) return;
        lastReportedFpsRef.current = frames;
        callbacksRef.current.onFpsChange?.(frames);
      }, 1000);
      return () => window.clearInterval(timer);
    }, []);

    // Pause / resume server updates when tab visibility toggles
    useEffect(() => {
      sendBinary(buildPauseFrame(!isVisible));
    }, [isVisible, sendBinary]);

    useLayoutEffect(() => {
      // A split can remain visible after another view takes the keyboard.
      if (!isVisible || !isFocused) releaseLocalInputs();
    }, [isVisible, isFocused, releaseLocalInputs]);

    // Sync viewOnly live to backend and release any held inputs when entering view-only mode
    useEffect(() => {
      if (viewOnly) {
        releaseAllInputs();
      }
      sendBinary(buildSetReadOnlyFrame(viewOnly));
    }, [releaseAllInputs, sendBinary, viewOnly]);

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

    // Sync remote cursor CSS immediately when showRemoteCursor toggles
    useEffect(() => {
      setCursorCss(showRemoteCursor ? lastRemoteCursorCssRef.current : 'default');
    }, [showRemoteCursor]);

    // Sync local clipboard when returning from another OS app while this tab is visible
    useEffect(() => {
      if (!isVisible) return undefined;
      const onWinFocus = () => {
        syncLocalClipboardToServer(false);
      };
      window.addEventListener('focus', onWinFocus);
      return () => window.removeEventListener('focus', onWinFocus);
    }, [isVisible, syncLocalClipboardToServer]);

    // A local viewport change keeps the socket and decoded desktop intact.
    const applyViewport = useCallback(() => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const framebuffer = framebufferRef.current ??= new VncFramebuffer(canvas);
      const { width, height } = remoteSizeRef.current;
      const previous = framebuffer.viewport;
      if (!framebuffer.select(width, height, propsRef.current.viewport)) return;
      refreshRef.current?.finish(false);
      releaseAllInputs();
      if (containerRef.current) {
        containerRef.current.scrollLeft = 0;
        containerRef.current.scrollTop = 0;
      }
      setVisibleRect(framebuffer.viewport);
      const socket = wsRef.current;
      if (regionUpdates.current && socket?.readyState === WebSocket.OPEN &&
        (previous.width || framebuffer.viewport.width !== width || framebuffer.viewport.height !== height)) {
        void refreshPausedFrame(socket, framebuffer.viewport);
      }
    }, [refreshPausedFrame, releaseAllInputs]);

    useLayoutEffect(() => {
      if (framebufferRef.current) applyViewport();
    }, [applyViewport, viewport]);

    const resizeBackingCanvas = useCallback((width: number, height: number) => {
      const current = remoteSizeRef.current;
      if (framebufferRef.current && current.width === width && current.height === height) return;
      remoteSizeRef.current = { width, height };
      multiScreenRef.current = false;
      applyViewport();
      callbacksRef.current.onScreensChange?.([]);
      callbacksRef.current.onDesktopResize({ width, height });
    }, [applyViewport]);

    // Main WebSocket connection lifecycle
    useEffect(() => {
      let disposed = false;
      let reportedError = false;
      let ws: WebSocket | null = null;
      paintChainRef.current = Promise.resolve();

      // Defer WebSocket creation by a macrotask so React StrictMode's synthetic
      // unmount cancels cleanly without consuming the one-time loopback token.
      const connectTimer = window.setTimeout(() => {
        if (disposed) return;
        const socket = new WebSocket(wsUrl);
        socket.binaryType = 'arraybuffer';
        ws = socket;
        wsRef.current = socket;
        automatedInput.current = false;
        lastRemoteClipboardRef.current = '';
        attachSocketHandlers(socket);
      }, 0);

      const attachSocketHandlers = (ws: WebSocket) => {
      let pendingAsyncPaints = 0;

      // Fast path: paint synchronous rects (RAW_RGBA / COPY_RECT) directly with zero Promise
      // allocation whenever no async createImageBitmap decode is in flight, while preserving
      // strict RFB painter's order whenever a JPEG decode is queued ahead of them.
      const enqueueSyncPaint = (fn: () => void) => {
        if (pendingAsyncPaints === 0) {
          try {
            fn();
          } catch {
            // ignore transient canvas errors
          }
          return;
        }
        paintChainRef.current = paintChainRef.current
          .then(() => fn())
          .catch(() => {});
      };

      const enqueueAsyncPaint = (fn: () => Promise<void>) => {
        pendingAsyncPaints += 1;
        paintChainRef.current = paintChainRef.current
          .then(() => fn())
          .catch(() => {})
          .finally(() => {
            pendingAsyncPaints = Math.max(0, pendingAsyncPaints - 1);
          });
      };

      ws.onmessage = (event) => {
        if (disposed || !(event.data instanceof ArrayBuffer)) return;
        const bytes = new Uint8Array(event.data);
        if (bytes.byteLength < 1) return;
        const view = new DataView(event.data);
        const opcode = bytes[0];

        switch (opcode) {
          case S2C.SCREEN_LAYOUT: {
            enqueueSyncPaint(() => {
              if (disposed) return;
              const { width, height } = remoteSizeRef.current;
              const screens = decodeVncScreens(JSON.parse(textDecoder.decode(bytes.subarray(1))), width, height);
              if (!screens) return;
              multiScreenRef.current = screens.length > 1;
              callbacksRef.current.onScreensChange?.(screens);
            });
            break;
          }
          case S2C.READY: {
            try {
              const info = JSON.parse(textDecoder.decode(bytes.subarray(1))) as {
                width?: number;
                height?: number;
                name?: string;
                securityName?: string;
                viewportUpdates?: boolean;
                supports?: VncCapabilities;
              };
              regionUpdates.current = info.viewportUpdates === true;
              const caps = info.supports ?? {};
              supportsRef.current = caps;
              const w = Math.max(1, Number(info.width) || 1280);
              const h = Math.max(1, Number(info.height) || 800);
              enqueueSyncPaint(() => {
                if (disposed) return;
                resizeBackingCanvas(w, h);
              });
              const secName = info.securityName || '';
              const encrypted = /tls|x509|vencrypt|ra2|ard/i.test(secName);
              callbacksRef.current.onConnected({
                width: w,
                height: h,
                name: info.name,
                securityName: secName,
                encrypted,
                supportsDynamicResize: Boolean(caps.extendedDesktopSize),
                supportsXvp: Boolean(caps.xvp),
              });
              if (caps.extendedDesktopSize) {
                setDynamicResizeReadySeq((n) => n + 1);
              }
              ws.send(buildSetReadOnlyFrame(propsRef.current.viewOnly));
              if (!propsRef.current.isVisible) {
                ws.send(buildPauseFrame(true));
              }
            } catch {
              // ignore malformed READY
            }
            break;
          }

          case S2C.CAPABILITIES: {
            try {
              const msg = JSON.parse(textDecoder.decode(bytes.subarray(1))) as {
                supports?: VncCapabilities;
              };
              if (msg.supports) {
                const hadDynamic = Boolean(supportsRef.current.extendedDesktopSize);
                supportsRef.current = { ...supportsRef.current, ...msg.supports };
                callbacksRef.current.onCapabilitiesChange?.(supportsRef.current);
                if (!hadDynamic && supportsRef.current.extendedDesktopSize) {
                  setDynamicResizeReadySeq((n) => n + 1);
                }
              }
            } catch {
              // ignore malformed CAPABILITIES
            }
            break;
          }

          case S2C.RAW_RGBA: {
            if (bytes.byteLength < 9) break;
            const x = view.getUint16(1, false);
            const y = view.getUint16(3, false);
            const w = view.getUint16(5, false);
            const h = view.getUint16(7, false);
            const expectedLen = w * h * 4;
            if (w === 0 || h === 0 || bytes.byteLength < 9 + expectedLen) break;
            // Zero-copy view over the owned WebSocket ArrayBuffer
            const pixelView = new Uint8ClampedArray(event.data, 9, expectedLen);
            const pending = refreshRef.current;
            enqueueSyncPaint(() => {
              if (disposed) return;
              if (framebufferRef.current?.raw(new ImageData(pixelView, w, h), x, y)) {
                pending?.coverage.paint(x, y, w, h);
              }
            });
            break;
          }

          case S2C.COPY_RECT: {
            if (bytes.byteLength < 13) break;
            const x = view.getUint16(1, false);
            const y = view.getUint16(3, false);
            const w = view.getUint16(5, false);
            const h = view.getUint16(7, false);
            const srcX = view.getUint16(9, false);
            const srcY = view.getUint16(11, false);
            if (w === 0 || h === 0) break;
            enqueueSyncPaint(() => {
              if (disposed) return;
              framebufferRef.current?.copy(srcX, srcY, x, y, w, h);
            });
            break;
          }

          case S2C.JPEG: {
            if (bytes.byteLength < 9) break;
            const x = view.getUint16(1, false);
            const y = view.getUint16(3, false);
            const w = view.getUint16(5, false);
            const h = view.getUint16(7, false);
            if (w === 0 || h === 0) break;
            const jpegBlob = new Blob([bytes.subarray(9)], { type: 'image/jpeg' });
            const bitmapPromise = createImageBitmap(jpegBlob).catch(() => null);
            // Attribute a delayed decode to the request at receipt time only.
            const pending = refreshRef.current;
            // Always run callback so `bitmap.close()` is guaranteed even if disposed mid-decode!
            enqueueAsyncPaint(async () => {
              const bitmap = await bitmapPromise;
              if (!bitmap) return;
              try {
                if (disposed) return;
                if (framebufferRef.current?.jpeg(bitmap, x, y, w, h)) {
                  pending?.coverage.paint(x, y, w, h);
                }
              } finally {
                bitmap.close();
              }
            });
            break;
          }

          case S2C.CURSOR: {
            if (bytes.byteLength < 9) break;
            const rawHotX = view.getUint16(1, false);
            const rawHotY = view.getUint16(3, false);
            const w = view.getUint16(5, false);
            const h = view.getUint16(7, false);
            if (w === 0 || h === 0) {
              lastRemoteCursorCssRef.current = 'none';
              if (propsRef.current.showRemoteCursor) {
                setCursorCss((prev) => (prev === 'none' ? prev : 'none'));
              }
              break;
            }
            const expectedLen = w * h * 4;
            if (bytes.byteLength < 9 + expectedLen) break;
            // Fast FNV-1a fingerprint + 24-entry LRU cache avoids PNG re-encoding churn
            let hash = 0x811c9dc5;
            for (let i = 9; i < 9 + expectedLen; i += 4) {
              hash ^= bytes[i] ^ (bytes[i + 1] << 8) ^ (bytes[i + 2] << 16) ^ (bytes[i + 3] << 24);
              hash = Math.imul(hash, 0x01000193);
            }
            const cursorKey = `${w}x${h}:${rawHotX},${rawHotY}:${hash >>> 0}`;
            const cachedCss = cursorCacheRef.current.get(cursorKey);
            if (cachedCss) {
              // Refresh LRU recency
              cursorCacheRef.current.delete(cursorKey);
              cursorCacheRef.current.set(cursorKey, cachedCss);
              lastRemoteCursorCssRef.current = cachedCss;
              if (propsRef.current.showRemoteCursor) {
                setCursorCss((prev) => (prev === cachedCss ? prev : cachedCss));
              }
              break;
            }
            const scale = Math.max(w, h) > MAX_CSS_CURSOR_DIM
              ? MAX_CSS_CURSOR_DIM / Math.max(w, h)
              : 1;
            const outW = Math.max(1, Math.round(w * scale));
            const outH = Math.max(1, Math.round(h * scale));
            const hotX = Math.max(0, Math.min(outW - 1, Math.round(rawHotX * scale)));
            const hotY = Math.max(0, Math.min(outH - 1, Math.round(rawHotY * scale)));

            const offscreen = cursorCanvasRef.current ?? document.createElement('canvas');
            cursorCanvasRef.current = offscreen;
            if (offscreen.width !== outW) offscreen.width = outW;
            if (offscreen.height !== outH) offscreen.height = outH;
            const offCtx = offscreen.getContext('2d');
            if (offCtx) {
              const imgData = new ImageData(new Uint8ClampedArray(event.data, 9, expectedLen), w, h);
              if (scale === 1) {
                offCtx.putImageData(imgData, 0, 0);
              } else {
                const tmp = document.createElement('canvas');
                tmp.width = w;
                tmp.height = h;
                tmp.getContext('2d')?.putImageData(imgData, 0, 0);
                offCtx.clearRect(0, 0, outW, outH);
                offCtx.drawImage(tmp, 0, 0, outW, outH);
              }
              const url = offscreen.toDataURL('image/png');
              const css = `url("${url}") ${hotX} ${hotY}, auto`;
              if (cursorCacheRef.current.size >= MAX_CURSOR_CACHE_ENTRIES) {
                const oldestKey = cursorCacheRef.current.keys().next().value;
                if (oldestKey !== undefined) cursorCacheRef.current.delete(oldestKey);
              }
              cursorCacheRef.current.set(cursorKey, css);
              lastRemoteCursorCssRef.current = css;
              if (propsRef.current.showRemoteCursor) {
                setCursorCss((prev) => (prev === css ? prev : css));
              }
            }
            break;
          }

          case S2C.DESKTOP_SIZE: {
            if (bytes.byteLength < 5) break;
            const w = view.getUint16(1, false);
            const h = view.getUint16(3, false);
            if (w > 0 && h > 0) {
              enqueueSyncPaint(() => {
                if (disposed) return;
                resizeBackingCanvas(w, h);
              });
            }
            break;
          }

          case S2C.CLIPBOARD: {
            if (automatedInput.current || !propsRef.current.clipboardSyncEnabled || !propsRef.current.isVisible || !propsRef.current.isFocused
              || (propsRef.current.sessionId && isRemoteDesktopAiControlling(propsRef.current.sessionId))) break;
            const doc = canvasRef.current?.ownerDocument;
            if (usesNativeClipboard() && (!doc || doc.hidden || !doc.hasFocus())) break;
            clipboardRevision.current++;
            const text = textDecoder.decode(bytes.subarray(1));
            lastRemoteClipboardRef.current = text;
            void writeClipboardText(text).catch(() => {});
            break;
          }

          case S2C.BELL: {
            callbacksRef.current.onBell?.();
            break;
          }

          case S2C.DESKTOP_NAME: {
            const name = textDecoder.decode(bytes.subarray(1));
            callbacksRef.current.onDesktopName?.(name);
            break;
          }

          case S2C.ERROR: {
            try {
              const err = JSON.parse(textDecoder.decode(bytes.subarray(1))) as {
                code?: string;
                message?: string;
              };
              const msg = err.message || 'VNC session error';
              const isAuthError = /auth|password|credential|denied|rejected|security/i.test(
                `${err.code || ''} ${msg}`,
              );
              reportedError = true;
              callbacksRef.current.onError({ code: err.code, message: msg, isAuthError });
            } catch {
              reportedError = true;
              callbacksRef.current.onError({ message: 'VNC protocol error' });
            }
            break;
          }

          case S2C.FRAME_SYNC: {
            frameCountRef.current += 1;
            const pending = refreshRef.current;
            // LibVNCServer may send ExtendedDesktopSize alone before the
            // requested pixels. CopyRect also only reuses existing pixels.
            if (pending) enqueueSyncPaint(() => {
              if (!disposed && pending.coverage.complete()) pending.finish(true);
            });
            break;
          }

          default:
            break;
        }
      };

      ws.onerror = () => {
        if (disposed || reportedError) return;
        reportedError = true;
        callbacksRef.current.onError({ message: 'VNC WebSocket connection failed' });
      };

      ws.onclose = (ev) => {
        if (disposed || wsRef.current !== ws) return;
        releaseAllInputs();
        refreshRef.current?.finish(false);
        wsRef.current = null;
        callbacksRef.current.onDisconnected(ev.reason || undefined);
      };
      };

      const cursorCache = cursorCacheRef.current;
      return () => {
        disposed = true;
        window.clearTimeout(connectTimer);
        paintChainRef.current = Promise.resolve();
        cursorCache.clear();
        cursorCanvasRef.current = null;
        framebufferRef.current?.dispose();
        framebufferRef.current = null;
        multiScreenRef.current = false;
        supportsRef.current = {};
        if (wsRef.current === ws) {
          refreshRef.current?.finish(false);
          wsRef.current = null;
        }
        if (ws) {
          try {
            ws.close();
          } catch { /* ignore */ }
        }
      };
    }, [releaseAllInputs, resizeBackingCanvas, wsUrl, writeClipboardText]);

    useEffect(() => () => {
      if (pointerRafRef.current !== null) {
        window.cancelAnimationFrame(pointerRafRef.current);
        pointerRafRef.current = null;
      }
      pendingPointerRef.current = null;
    }, [displayMode, isVisible, visibleRect]);

    // Debounced dynamic resize when container size changes (uses remoteSizeRef to prevent resize loops)
    useEffect(() => {
      if (displayMode !== 'dynamic' || disableRemoteResize || viewport) return undefined;
      const container = containerRef.current;
      if (!container || typeof ResizeObserver === 'undefined') return undefined;
      let timerId: number | null = null;

      const scheduleResize = () => {
        if (timerId !== null) window.clearTimeout(timerId);
        timerId = window.setTimeout(() => {
          timerId = null;
          if (!propsRef.current.isVisible || propsRef.current.viewOnly) return;
          if (!supportsRef.current.extendedDesktopSize || multiScreenRef.current
            || propsRef.current.disableRemoteResize || propsRef.current.viewport) return;
          const rect = container.getBoundingClientRect();
          if (rect.width <= 0 || rect.height <= 0) return;
          const targetW = Math.max(320, Math.floor(rect.width));
          const targetH = Math.max(240, Math.floor(rect.height));
          const cur = remoteSizeRef.current;
          if (Math.abs(targetW - cur.width) > 8 || Math.abs(targetH - cur.height) > 8) {
            sendBinary(buildResizeFrame(targetW, targetH));
          }
        }, 250);
      };

      const observer = new ResizeObserver(scheduleResize);
      observer.observe(container);
      scheduleResize();
      return () => {
        observer.disconnect();
        if (timerId !== null) window.clearTimeout(timerId);
      };
    }, [disableRemoteResize, displayMode, dynamicResizeReadySeq, sendBinary, viewport]);

    const mapPointerCoords = useCallback((clientX: number, clientY: number) => {
      const canvas = canvasRef.current;
      if (!canvas) return lastPointerPosRef.current;
      const rect = canvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return lastPointerPosRef.current;
      const x = Math.max(0, Math.min(canvas.width - 1, Math.round(((clientX - rect.left) / rect.width) * canvas.width)));
      const y = Math.max(0, Math.min(canvas.height - 1, Math.round(((clientY - rect.top) / rect.height) * canvas.height)));
      const area = framebufferRef.current?.viewport;
      return { x: x + (area?.x ?? 0), y: y + (area?.y ?? 0) };
    }, []);

    const flushPendingPointerMove = useCallback(() => {
      if (pointerRafRef.current !== null) {
        window.cancelAnimationFrame(pointerRafRef.current);
        pointerRafRef.current = null;
      }
      const move = pendingPointerRef.current;
      if (!move || cancelAiAction.current) return;
      const pending = 'clientX' in move ? mapPointerCoords(move.clientX, move.clientY) : move;
      lastPointerPosRef.current = pending;
      pendingPointerRef.current = null;
      const buttons = buttonsMaskRef.current;
      const lastSent = lastSentPointerRef.current;
      if (lastSent && lastSent.x === pending.x && lastSent.y === pending.y && lastSent.buttons === buttons) {
        return;
      }
      lastSentPointerRef.current = { x: pending.x, y: pending.y, buttons };
      sendBinary(buildPointerFrame(pending.x, pending.y, buttons));
    }, [mapPointerCoords, sendBinary]);

    const sendButtonChange = useCallback((buttons: number, pos: { x: number; y: number }) => {
      if (buttonsMaskRef.current === buttons) return;
      if (pointerRafRef.current !== null) {
        window.cancelAnimationFrame(pointerRafRef.current);
        pointerRafRef.current = null;
      }
      pendingPointerRef.current = null;
      buttonsMaskRef.current = buttons;
      lastPointerPosRef.current = pos;
      lastSentPointerRef.current = { ...pos, buttons };
      sendBinary(buildPointerFrame(pos.x, pos.y, buttons));
    }, [sendBinary]);

    const handleMouseMove = useCallback(
      (e: React.MouseEvent<HTMLCanvasElement>) => {
        if (propsRef.current.viewOnly) return;
        // A passive local hover with mask zero must not end a remote drag.
        if (cancelAiAction.current) return;
        // Reconcile button mask against actual DOM `e.buttons` in case release occurred outside canvas
        const domMask =
          ((e.buttons & 1) ? 1 : 0)
          | ((e.buttons & 4) ? 2 : 0)
          | ((e.buttons & 2) ? 4 : 0);
        // A physical button held while switching screens must not start a
        // second drag on the new desktop until another local press.
        const held = buttonsMaskRef.current & domMask;
        if (held !== buttonsMaskRef.current) {
          // A missed release must reach the server even if blur cancels the next animation frame.
          sendButtonChange(held, mapPointerCoords(e.clientX, e.clientY));
          return;
        }
        // Fullscreen transitions can move the canvas before ResizeObserver runs.
        // Map drags at event time (including a release outside before the next
        // frame). Coalesce hover events before measuring layout.
        if (held) {
          const pos = mapPointerCoords(e.clientX, e.clientY);
          lastPointerPosRef.current = pos;
          pendingPointerRef.current = pos;
        } else {
          pendingPointerRef.current = { clientX: e.clientX, clientY: e.clientY };
        }
        if (pointerRafRef.current === null) {
          pointerRafRef.current = window.requestAnimationFrame(flushPendingPointerMove);
        }
      },
      [flushPendingPointerMove, mapPointerCoords, sendButtonChange],
    );

    // One capture listener handles both canvas and outside releases. DOM
    // button indices 0/1/2 correspond to RFB bits 1/2/4 (left/middle/right).
    useEffect(() => {
      const onWindowMouseUp = (e: MouseEvent) => {
        if (e.button < 0 || e.button > 2) return;
        const bit = 1 << e.button;
        if (!(buttonsMaskRef.current & bit)) return;
        const inside = e.target === canvasRef.current;
        if (inside) e.preventDefault();
        const pos = inside ? mapPointerCoords(e.clientX, e.clientY) : lastPointerPosRef.current;
        sendButtonChange(buttonsMaskRef.current & ~bit, pos);
      };
      window.addEventListener('mouseup', onWindowMouseUp, true);
      const onVisibility = () => { if (document.hidden) releaseLocalInputs(); };
      document.addEventListener('visibilitychange', onVisibility);
      window.addEventListener('blur', releaseLocalInputs);
      return () => {
        window.removeEventListener('mouseup', onWindowMouseUp, true);
        document.removeEventListener('visibilitychange', onVisibility);
        window.removeEventListener('blur', releaseLocalInputs);
      };
    }, [mapPointerCoords, releaseLocalInputs, sendButtonChange]);

    const canvasGesture = useCanvasGesture();
    const handleMouseDown = useCallback(
      (e: React.MouseEvent<HTMLCanvasElement>) => {
        cancelAiAction.current?.();
        automatedInput.current = false;
        anchorRemoteIme(e, containerRef.current, imeInputRef.current, imeAnchor);
        focusInput();
        if (propsRef.current.viewOnly || e.button < 0 || e.button > 2) return;
        e.preventDefault();
        const pos = mapPointerCoords(e.clientX, e.clientY);
        sendButtonChange(buttonsMaskRef.current | (1 << e.button), pos);
      },
      [focusInput, mapPointerCoords, sendButtonChange],
    );

    const handleWheelNative = useCallback(
      (e: WheelEvent) => {
        if (propsRef.current.viewOnly) return;
        e.preventDefault();
        cancelAiAction.current?.();
        flushPendingPointerMove();
        const pos = mapPointerCoords(e.clientX, e.clientY);
        lastPointerPosRef.current = pos;
        // Accumulate high-resolution pixel deltas (e.g. macOS trackpads) so 1px inertia events
        // do not fire full discrete RFB wheel button clicks on every frame.
        const THRESHOLD_PX = 40;
        const emitAxisTicks = (delta: number, axis: 'x' | 'y', negBit: number, posBit: number) => {
          if (delta === 0) return;
          if (e.deltaMode !== 0) {
            // Line or page wheel mouse: emit discrete tick directly
            const bit = delta < 0 ? negBit : posBit;
            sendBinary(buildPointerFrame(pos.x, pos.y, buttonsMaskRef.current | bit));
            sendBinary(buildPointerFrame(pos.x, pos.y, buttonsMaskRef.current));
            return;
          }
          const next = wheelAccumRef.current[axis] + delta;
          const ticks = Math.trunc(next / THRESHOLD_PX);
          wheelAccumRef.current[axis] = next - ticks * THRESHOLD_PX;
          if (ticks === 0) return;
          const bit = ticks < 0 ? negBit : posBit;
          const count = Math.min(5, Math.abs(ticks));
          for (let i = 0; i < count; i += 1) {
            sendBinary(buildPointerFrame(pos.x, pos.y, buttonsMaskRef.current | bit));
            sendBinary(buildPointerFrame(pos.x, pos.y, buttonsMaskRef.current));
          }
        };
        if (Math.abs(e.deltaY) >= Math.abs(e.deltaX)) {
          emitAxisTicks(e.deltaY, 'y', 8, 16);
        } else {
          emitAxisTicks(e.deltaX, 'x', 32, 64);
        }
      },
      [flushPendingPointerMove, mapPointerCoords, sendBinary],
    );

    useEffect(() => {
      const canvas = canvasRef.current;
      if (!canvas) return undefined;
      canvas.addEventListener('wheel', handleWheelNative, { passive: false });
      return () => {
        canvas.removeEventListener('wheel', handleWheelNative);
      };
    }, [handleWheelNative]);

    const handleKeyDown = useCallback(
      (e: React.KeyboardEvent) => {
        if (!propsRef.current.isVisible || !propsRef.current.isFocused) return;
        if (isLocalAppSwitch(e)) {
          releaseLocalInputs();
          return;
        }
        if (propsRef.current.keyboardGrabActive && isRemoteDesktopGrabReleaseChord(e.nativeEvent)) {
          e.preventDefault();
          e.stopPropagation();
          releaseAllInputs();
          callbacksRef.current.onRequestReleaseGrab();
          return;
        }
        if (propsRef.current.viewOnly) return;
        if (e.repeat && !pressedKeysRef.current.has(e.code || e.key)) return;
        cancelAiAction.current?.();
        automatedInput.current = false;
        if (shouldSkipImeKeyDown({
          keyboardGrabActive: propsRef.current.keyboardGrabActive,
          isComposing: e.nativeEvent.isComposing || imeInputRef.current?.dataset.composing === 'true',
          keyCode: e.nativeEvent.keyCode,
          key: e.key,
        })) {
          return;
        }

        // Right Ctrl and chords with other modifiers always retain native terminal semantics.
        const letter = e.code.startsWith('Key') ? e.code.slice(3) : '';
        const ctrl = pressedKeysRef.current.get('ControlLeft');
        if (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && !pressedKeysRef.current.has('ControlRight')
          && letter.length === 1 && officeKeys.includes(letter)) {
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          if (ctrl) sendKeyRaw(ctrl.keysym, ctrl.keycode, false);
          sendKeyRaw(0xffeb, domCodeToQemuKeycode('MetaLeft'), true);
          const sym = letter.toLowerCase().charCodeAt(0);
          sendKeyRaw(sym, domCodeToQemuKeycode(e.code), true);
          sendKeyRaw(sym, domCodeToQemuKeycode(e.code), false);
          sendKeyRaw(0xffeb, domCodeToQemuKeycode('MetaLeft'), false);
          if (ctrl) sendKeyRaw(ctrl.keysym, ctrl.keycode, true);
          return;
        }
        const mapCmd = propsRef.current.mapCmdToCtrl;
        const isCmdMappedKey = mapCmd && (e.code === 'MetaLeft' || e.code === 'MetaRight' || e.metaKey);

        // When keyboard grab is inactive, let standard app shortcuts (Cmd/Ctrl+W/T/K/1-9, etc.) pass through.
        if (!propsRef.current.keyboardGrabActive && !isCmdMappedKey && (e.metaKey || (e.ctrlKey && e.shiftKey))) {
          return;
        }
        if (!propsRef.current.keyboardGrabActive && isCmdMappedKey && e.metaKey) {
          const code = e.code;
          if (code === 'KeyW' || code === 'KeyQ' || code === 'KeyT' || code === 'KeyN' || code === 'Comma' || code === 'KeyK') {
            return;
          }
        }

        const isMetaKey = mapCmd && (e.code === 'MetaLeft' || e.code === 'MetaRight');
        const keysym = isMetaKey
          ? 0xffe3
          : domEventToVncKeysym(e.nativeEvent)
            ?? (propsRef.current.keyboardGrabActive ? domCodeToVncKeysym(e.code, e.shiftKey) : null);
        if (keysym === null) return;
        e.preventDefault();
        if (propsRef.current.keyboardGrabActive) {
          e.stopPropagation();
        }
        const keycode = domCodeToQemuKeycode(isMetaKey ? 'ControlLeft' : e.code);
        pressedKeysRef.current.set(e.code || e.key, { keysym, keycode });
        sendKeyRaw(keysym, keycode, true);
      },
      [officeKeys, releaseAllInputs, releaseLocalInputs, sendKeyRaw],
    );

    const handleKeyUp = useCallback(
      (e: React.KeyboardEvent) => {
        // Double-tap Right Alt / Option releases Keyboard Grab
        if (propsRef.current.keyboardGrabActive && e.code === 'AltRight') {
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
        const trackedKey = e.code || e.key;
        const tracked = pressedKeysRef.current.get(trackedKey);
        if (tracked) {
          for (const key of pendingCommandKeys(trackedKey, pressedKeysRef.current.keys())) {
            const held = pressedKeysRef.current.get(key);
            if (!held) continue;
            pressedKeysRef.current.delete(key);
            sendKeyRaw(held.keysym, held.keycode, false);
          }
          pressedKeysRef.current.delete(trackedKey);
          e.preventDefault();
          sendKeyRaw(tracked.keysym, tracked.keycode, false);
          return;
        }
        // Only send key-up for keys that were actually pressed while focused on this canvas
      },
      [releaseAllInputs, sendKeyRaw],
    );

    const canvasStyle: React.CSSProperties = (() => {
      const base: React.CSSProperties = {
        flexShrink: 0,
        cursor: showRemoteCursor ? cursorCss : 'default',
        imageRendering: displayMode === 'actual' ? 'pixelated' : 'auto',
        transform: 'translateZ(0)',
      };
      if (displayMode === 'stretch') {
        return { ...base, width: '100%', height: '100%' };
      }
      if (displayMode === 'actual') {
        return { ...base, maxWidth: 'none', maxHeight: 'none', width: visibleRect.width, height: visibleRect.height, margin: 'auto' };
      }
      // fit or dynamic
      return {
        ...base,
        maxWidth: '100%',
        maxHeight: '100%',
        width: `min(100cqw, ${100 * visibleRect.width / visibleRect.height}cqh)`,
        height: 'auto',
        objectFit: 'contain',
      };
    })();

    return (
      <div
        ref={containerRef}
        style={{ containerType: 'size' }}
        className={cn(
          'relative flex h-full w-full min-h-0 min-w-0 flex-1 bg-black outline-none',
          displayMode === 'actual' ? 'items-start justify-start overflow-auto' : 'items-center justify-center overflow-hidden',
        )}
        onMouseDown={focusInput}
        onClick={focusInput}
      >
        <textarea
          ref={imeInputRef}
          aria-label="VNC keyboard input"
          {...remoteImeProps(propsRef, containerRef, imeAnchor, (text) => {
            automatedInput.current = false;
            typeText(text);
          })}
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
            syncLocalClipboardToServer(false);
          }}
          onBlur={releaseLocalInputs}
          onKeyDown={handleKeyDown}
          onKeyUp={handleKeyUp}
        />
        <canvas
          {...canvasGesture}
          ref={canvasRef}
          data-vnc-viewport={`${visibleRect.x},${visibleRect.y},${visibleRect.width},${visibleRect.height}`}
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
            syncLocalClipboardToServer(false);
          }}
          onBlur={releaseLocalInputs}
          onKeyDown={handleKeyDown}
          onKeyUp={handleKeyUp}
          onContextMenu={(e) => e.preventDefault()}
          onMouseMove={handleMouseMove}
          onMouseDown={handleMouseDown}
        />
      </div>
    );
  },
));
