import { pendingCommandKeys } from '../remoteDesktop/commandChord';
import { useEffect, useRef, type RefObject } from 'react';
import type { SunshineConfig } from '../../domain/sunshine';
import { controllerSlots, signedDelta, sunshineKey, sunshineMouseButton, sunshinePad, sunshinePoint, type SunshineWebInput } from '../../domain/sunshineWebInput';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { anchorRemoteIme, positionRemoteImeInput, remoteImeClassName, resetRemoteIme, shouldSkipImeKeyDown, takeDirectText } from '../remoteDesktop/remoteDesktopImeInput';
import { useSunshineText } from './useSunshineText';

interface Options {
  surface: RefObject<HTMLDivElement | null>;
  sessionId: string;
  sourceKey?: string;
  native?: boolean;
  enabled: boolean;
  fullscreen: boolean;
  detached?: boolean;
  size: { width: number; height: number };
  config: Required<SunshineConfig>;
  notify: (message: string) => void;
  reveal: () => void;
  onFocus?: () => void;
}

/** macOS paints decoded frames above WebKit without intercepting hit tests.
 * Only this pane owns manual input. MCP continues through the native session. */
export function useSunshineWebInput(options: Options) {
  const { surface, sessionId, sourceKey, native, enabled, fullscreen, config: { viewOnly, lockMouse, gamepad, rumble, remoteKeys } } = options;
  const latest = useRef(options);
  const queue = useRef(Promise.resolve());
  const text = useSunshineText();
  latest.current = options;
  useEffect(() => {
    const node = surface.current;
    if (!node || !enabled || !usesSunshineWebInput()) return;
    const listeners = new window.AbortController();
    const { signal } = listeners;
    const editor = document.createElement('textarea');
    editor.setAttribute('aria-label', text('远程输入', 'Remote input'));
    editor.spellcheck = false;
    editor.autocapitalize = 'off';
    editor.tabIndex = -1;
    editor.wrap = 'off';
    editor.setAttribute('autocorrect', 'off');
    const anchor = { current: null as { x: number; y: number } | null };
    const heldKeys = new Set<string>();
    editor.rows = 1;
    editor.cols = 10;
    editor.className = remoteImeClassName;
    // The video is an AppKit layer above WKWebView. Its mask must expose
    // preedit text during composition and close again on commit or blur.
    editor.dataset.sunshineOverlay = '';
    node.appendChild(editor);
    positionRemoteImeInput(editor, node, null);
    let active = false;
    let focusEpoch = 0;
    let frame = 0;
    const limit = native ? 4 : 1;
    const previous = Array<string>(limit).fill('');
    let slots: (number | undefined)[] = [];
    const motors = new Map<number, GamepadHapticActuator>();
    const stopMotor = (slot: number) => {
      void motors.get(slot)?.reset?.().catch(() => {});
      motors.delete(slot);
    };
    const controllers = () => {
      try {
        return controllerSlots(slots, Array.from(navigator.getGamepads()), limit);
      } catch {
        return controllerSlots(slots, [], limit);
      }
    };
    // DOM buttons puts secondary before middle, unlike button.
    const buttonBits = [1, 4, 2, 8, 16];
    let pressed = 0;
    let pendingLock: object | undefined;
    let absoluteFallback = false;
    const send = (event: SunshineWebInput) => {
      if (viewOnly) return;
      const epoch = focusEpoch;
      // Keep down/move/up ordered across async IPC. Coalesce pointer moves
      // independently from button, keyboard and gamepad transitions.
      queue.current = queue.current.then(async () => {
        if ((!signal.aborted && active && epoch === focusEpoch) || event.type === 'blur') {
          await sunshine.manualInput(sessionId, event);
        }
      }).catch(error => {
        if (!signal.aborted && active) latest.current.notify(String(error));
      });
    };
    let move: SunshineWebInput | undefined;
    const flush = () => {
      if (move) send(move);
      move = undefined;
    };
    const release = () => {
      for (const slot of motors.keys()) stopMotor(slot);
      pendingLock = undefined;
      absoluteFallback = false;
      if (!active) return;
      heldKeys.clear();
      resetRemoteIme(editor);
      pressed = 0;
      move = undefined;
      active = false;
      ++focusEpoch;
      previous.fill('');
      window.cancelAnimationFrame(frame);
      if (document.pointerLockElement === node) document.exitPointerLock();
      send({ type: 'blur' });
    };
    const poll = () => {
      if (!active) return;
      flush();
      if (!viewOnly && gamepad && navigator.getGamepads) {
        const next = controllers();
        next.devices.forEach((device, slot) => {
          const address = native ? { slot } : {};
          if (slots[slot] !== next.slots[slot]) {
            stopMotor(slot);
            if (previous[slot]) send({ type: 'gamepad', pad: null, ...address });
            previous[slot] = '';
          }
          const pad = device ? sunshinePad(device) : null;
          const serialized = pad ? JSON.stringify(pad) : '';
          if (previous[slot] !== serialized) {
            send({ type: 'gamepad', pad, ...address });
            previous[slot] = serialized;
          }
        });
        slots = next.slots;
      }
      frame = window.requestAnimationFrame(poll);
    };
    const point = (event: MouseEvent, drag = false) => sunshinePoint(node.getBoundingClientRect(),
      latest.current.size, latest.current.config.scaling, window.devicePixelRatio, event.clientX, event.clientY, drag);
    const locked = () => document.pointerLockElement === node;
    const canLock = () => !signal.aborted && node.isConnected && !document.hidden && document.hasFocus();
    const lockFailed = (request: object, reason?: unknown) => {
      if (pendingLock !== request) return;
      pendingLock = undefined;
      // WebKit may activate the window after dispatching the first click.
      // Retry only on a fresh gesture, never from a timer or a focus handler.
      if (!canLock() || (reason as { name?: string })?.name === 'WrongDocumentError') {
        release();
        return;
      }
      absoluteFallback = true;
      latest.current.notify(text('暂时无法锁定鼠标，已切换为普通鼠标。切回窗口后可重新尝试。',
        'Mouse lock unavailable. Using the normal pointer until you refocus the window.'));
    };
    const requestLock = () => {
      if (pendingLock) return;
      const request = {};
      pendingLock = request;
      try {
        // Older WebKit versions return void and dispatch pointerlockerror.
        const result = node.requestPointerLock();
        result?.then(() => {
          if (locked() && (!active || !canLock())) document.exitPointerLock();
        }, reason => lockFailed(request, reason));
      } catch (reason) {
        lockFailed(request, reason);
      }
    };
    let dwell: number | undefined;
    const cancelDwell = () => {
      window.clearTimeout(dwell);
      dwell = undefined;
    };
    const sustainDwell = () => {
      const { config, detached } = latest.current;
      const pinned = fullscreen ? config.toolbarPinned : !detached || config.windowToolbarPinned;
      if (document.hidden || locked() || pendingLock || pinned) {
        cancelDwell();
        return;
      }
      latest.current.reveal();
      dwell = window.setTimeout(sustainDwell, 1000);
    };
    node.addEventListener('pointerleave', cancelDwell, { signal });
    node.addEventListener('pointerdown', cancelDwell, { signal });
    window.addEventListener('blur', cancelDwell, { signal });
    document.addEventListener('pointerlockchange', () => {
      if (!lockMouse) return;
      pendingLock = undefined;
      if (!locked()) release();
      else if (!active || !canLock()) document.exitPointerLock();
    }, { signal });
    document.addEventListener('pointerlockerror', () => {
      if (pendingLock) lockFailed(pendingLock);
    }, { signal });
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) release();
    }, { signal });
    node.addEventListener('contextmenu', event => event.preventDefault(), { signal });
    node.addEventListener('pointerdown', event => {
      if ((event.target as Element).closest('[data-sunshine-overlay]')) return;
      const button = sunshineMouseButton(event.button, native);
      if (!button) return;
      const position = point(event);
      if (!locked() && !position) return;
      event.preventDefault();
      latest.current.onFocus?.();
      if (viewOnly) return;
      // WKWebView asks for caret bounds as soon as the editor takes focus.
      if (!locked()) anchorRemoteIme(event, node, editor, anchor);
      if (lockMouse && !canLock()) {
        release();
        editor.focus({ preventScroll: true });
        return;
      }
      if (!active) {
        active = true;
        editor.focus({ preventScroll: true });
        send({ type: 'focus' });
        frame = window.requestAnimationFrame(poll);
      }
      if (lockMouse && !locked() && !absoluteFallback) {
        // The capture gesture must not fire a shot or warp the game cursor.
        requestLock();
        return;
      }
      if (!locked() && position) {
        // An older hover replayed on the next frame would drag the pressed button.
        move = undefined;
        send(position);
      } else if (move?.type === 'relative') {
        // Preserve the ordering of aiming and clicking between animation frames.
        flush();
      }
      if (!locked()) node.setPointerCapture?.(event.pointerId);
      pressed |= buttonBits[event.button];
      send({ type: 'button', button, down: true });
    }, { signal });
    node.addEventListener('pointermove', event => {
      // Match the native Windows hotspot. Moving in a game or dragging a
      // remote window across the edge should never reveal the toolbar.
      const { detached, config } = latest.current;
      const autoHide = fullscreen ? !config.toolbarPinned : detached && !config.windowToolbarPinned;
      if (autoHide && !locked() && !pendingLock && !event.buttons
        && event.clientY >= 0 && event.clientY <= 10 && Math.abs(event.clientX - window.innerWidth / 2) <= 120) {
        dwell ??= window.setTimeout(sustainDwell, 400);
      } else if (dwell !== undefined) cancelDwell();
      if (!active || pendingLock) return;
      if (!pressed && (event.target as Element).closest('[data-sunshine-overlay]')) return;
      if (!locked()) move = point(event, pressed !== 0);
      else {
        const [dx, dy] = move?.type === 'relative' ? move.delta : [0, 0];
        move = { type: 'relative', delta: [signedDelta(dx + event.movementX), signedDelta(dy + event.movementY)] };
      }
      // Chorded button changes arrive as pointermove until the last release.
      // Never replay a click that was only used to acquire pointer lock.
      if (!pressed || event.pointerType !== 'mouse' || event.button < 0) return;
      const button = sunshineMouseButton(event.button, native);
      const bit = buttonBits[event.button];
      if (!button || !((event.buttons ^ pressed) & bit)) return;
      const down = !!(event.buttons & bit);
      pressed = down ? pressed | bit : pressed & ~bit;
      flush();
      send({ type: 'button', button, down });
    }, { signal });
    node.addEventListener('pointerup', event => {
      const button = sunshineMouseButton(event.button, native);
      if (!active || !button || !(pressed & buttonBits[event.button])) return;
      if (button > 3) event.preventDefault();
      pressed &= ~buttonBits[event.button];
      if (!locked()) move = point(event, true);
      flush();
      send({ type: 'button', button, down: false });
    }, { signal });
    node.addEventListener('pointercancel', release, { signal });
    node.addEventListener('lostpointercapture', () => { if (pressed) release(); }, { signal });
    node.addEventListener('wheel', event => {
      if (!active || (event.target as Element).closest('[data-sunshine-overlay]')) return;
      event.preventDefault();
      if (!locked()) move = point(event);
      flush();
      const factor = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 120 : 1;
      send({ type: 'scroll', vertical: signedDelta(-event.deltaY * factor), horizontal: signedDelta(event.deltaX * factor) });
    }, { signal, passive: false });
    const key = (event: KeyboardEvent) => {
      if (!active) return;
      const down = event.type === 'keydown';
      // A candidate key may lose its composing flag before keyup. Release
      // only keys we actually forwarded, even if the IME now owns focus.
      if (down) {
        if (event.defaultPrevented || shouldSkipImeKeyDown({
          keyboardGrabActive: false,
          isComposing: event.isComposing || editor.dataset.composing === 'true',
          key: event.key, keyCode: event.keyCode,
        })) return;
        if ((event.metaKey || event.code.startsWith('Meta')) && !latest.current.config.remoteKeys) return;
      } else {
        for (const code of pendingCommandKeys(event.code, heldKeys)) {
          heldKeys.delete(code);
          const up = sunshineKey({ code, shiftKey: event.shiftKey, ctrlKey: event.ctrlKey,
            altKey: event.altKey, metaKey: true }, false);
          if (up) send(up);
        }
        if (!heldKeys.delete(event.code)) return;
      }
      const action = sunshineKey(event, down);
      if (!action) return;
      event.preventDefault();
      event.stopPropagation();
      if (down) {
        if (event.repeat) {
          if (native && heldKeys.has(event.code) && !/^(Shift|Control|Alt|Meta)(Left|Right)$/.test(event.code)) {
            send({ type: 'keyRepeat', vk: action.vk, modifiers: action.modifiers });
          }
          return;
        }
        if (heldKeys.has(event.code)) return;
        heldKeys.add(event.code);
      }
      send(action);
    };
    editor.addEventListener('keydown', key, { signal });
    editor.addEventListener('keyup', key, { signal });
    const canCommit = () => active && editor.ownerDocument.activeElement === editor;
    editor.addEventListener('compositionstart', () => {
      if (!canCommit()) return;
      positionRemoteImeInput(editor, node, anchor.current);
      editor.dataset.composing = 'true';
    }, { signal });
    editor.addEventListener('compositionend', event => {
      if (canCommit() && editor.dataset.composing === 'true' && event.data) {
        send({ type: 'text', text: event.data });
      }
      resetRemoteIme(editor);
    }, { signal });
    editor.addEventListener('input', event => {
      const value = takeDirectText(editor, event as InputEvent);
      if (value && canCommit()) send({ type: 'text', text: value });
    }, { signal });
    editor.addEventListener('blur', release, { signal });
    window.addEventListener('blur', release, { signal });
    const unsubscribe = sunshine.subscribe(sessionId, event => {
      if (event.type === 'release' || event.type === 'reconnecting' || event.type === 'error' ||
        event.type === 'closed' || (event.type === 'pause' && event.paused) ||
        (event.type === 'grant' && !event.permissions?.input)) release();
      if (event.type !== 'rumble' || !active || !gamepad || !rumble || viewOnly) return;
      const slot = event.slot;
      if (slot === undefined || !Number.isInteger(slot) || slot < 0 || slot >= limit) return;
      const { low = 0, high = 0 } = event;
      if (!low && !high) return stopMotor(slot);
      const pads = controllers();
      if (slots[slot] !== pads.slots[slot]) return stopMotor(slot);
      const actuator = pads.devices[slot]?.vibrationActuator;
      if (!actuator?.playEffect || ![low, high].every(n => Number.isInteger(n) && n >= 0 && n <= 65535)) return;
      motors.set(slot, actuator);
      // WebKit effects are time bounded even if the device or transport vanishes.
      void actuator.playEffect('dual-rumble', {
        duration: 1500, strongMagnitude: low / 65535, weakMagnitude: high / 65535,
      }).catch(() => {});
    });
    return () => {
      cancelDwell();
      release();
      listeners.abort();
      unsubscribe();
      editor.remove();
    };
  }, [surface, sessionId, sourceKey, native, enabled, fullscreen, viewOnly, lockMouse, gamepad, rumble, remoteKeys, text]);
}
