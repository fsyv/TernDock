import { useEffect, useRef, type RefObject } from 'react';
import type { SunshineConfig } from '../../domain/sunshine';
import { signedDelta, sunshineKey, sunshinePad, sunshinePoint, type SunshineWebInput } from '../../domain/sunshineWebInput';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { sunshine } from '../../infrastructure/sunshine/bridge';

interface Options {
  surface: RefObject<HTMLDivElement | null>;
  sessionId: string;
  enabled: boolean;
  fullscreen: boolean;
  size: { width: number; height: number };
  config: Required<SunshineConfig>;
  notify: (message: string) => void;
  reveal: () => void;
  onFocus?: () => void;
}

/** macOS paints decoded frames above WebKit without intercepting hit tests.
 * Only this pane owns manual input. MCP continues through the native session. */
export function useSunshineWebInput(options: Options) {
  const { surface, sessionId, enabled, fullscreen, config: { viewOnly, lockMouse, gamepad } } = options;
  const latest = useRef(options);
  latest.current = options;
  useEffect(() => {
    const node = surface.current;
    if (!node || !enabled || !usesSunshineWebInput()) return;
    const listeners = new window.AbortController();
    const { signal } = listeners;
    const editor = document.createElement('textarea');
    editor.setAttribute('aria-label', 'Sunshine');
    editor.spellcheck = false;
    editor.autocapitalize = 'off';
    editor.tabIndex = -1;
    Object.assign(editor.style, { position: 'absolute', width: '1px', height: '1px', opacity: '0', pointerEvents: 'none' });
    node.appendChild(editor);
    let active = false;
    let frame = 0;
    let previous = '';
    let pressed = 0;
    let queue = Promise.resolve();
    const send = (event: SunshineWebInput) => {
      if (viewOnly) return;
      // Keep down/move/up ordered across async IPC. Coalesce pointer moves
      // independently from button, keyboard and gamepad transitions.
      queue = queue.then(async () => {
        if ((!signal.aborted && active) || event.type === 'blur') {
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
      if (!active) return;
      pressed = 0;
      move = undefined;
      active = false;
      previous = '';
      window.cancelAnimationFrame(frame);
      if (document.pointerLockElement === node) document.exitPointerLock();
      send({ type: 'blur' });
    };
    const poll = () => {
      if (!active) return;
      flush();
      if (gamepad && navigator.getGamepads) {
        const device = Array.from(navigator.getGamepads()).find(g => g?.connected && g.mapping === 'standard');
        const pad = device ? sunshinePad(device) : null;
        const serialized = pad ? JSON.stringify(pad) : '';
        if (previous !== serialized) {
          send({ type: 'gamepad', pad });
          previous = serialized;
        }
      }
      frame = window.requestAnimationFrame(poll);
    };
    const point = (event: MouseEvent, drag = false) => sunshinePoint(node.getBoundingClientRect(),
      latest.current.size, latest.current.config.scaling, window.devicePixelRatio, event.clientX, event.clientY, drag);
    const locked = () => document.pointerLockElement === node;
    const releaseLock = () => { if (lockMouse && !locked()) release(); };
    document.addEventListener('pointerlockchange', releaseLock, { signal });
    node.addEventListener('contextmenu', event => event.preventDefault(), { signal });
    node.addEventListener('pointerdown', event => {
      if (event.button < 0 || event.button > 2) return;
      const position = point(event);
      if (!locked() && !position) return;
      event.preventDefault();
      latest.current.onFocus?.();
      if (viewOnly) return;
      if (!active) {
        active = true;
        editor.focus({ preventScroll: true });
        send({ type: 'focus' });
        frame = window.requestAnimationFrame(poll);
      }
      if (lockMouse && !locked()) {
        if (!node.requestPointerLock) latest.current.notify('当前 WebKit 不支持鼠标锁定。');
        else void Promise.resolve(node.requestPointerLock()).catch(reason => latest.current.notify(String(reason)));
      }
      if (!locked() && position) send(position);
      node.setPointerCapture?.(event.pointerId);
      pressed |= 1 << event.button;
      send({ type: 'button', button: (event.button + 1) as 1 | 2 | 3, down: true });
    }, { signal });
    node.addEventListener('pointermove', event => {
      if (fullscreen && !locked()) latest.current.reveal();
      if (!active) return;
      if (!locked()) move = point(event, pressed !== 0);
      else {
        const [dx, dy] = move?.type === 'relative' ? move.delta : [0, 0];
        move = { type: 'relative', delta: [signedDelta(dx + event.movementX), signedDelta(dy + event.movementY)] };
      }
    }, { signal });
    node.addEventListener('pointerup', event => {
      if (!active || !(pressed & (1 << event.button))) return;
      pressed &= ~(1 << event.button);
      if (!locked()) move = point(event, true);
      flush();
      send({ type: 'button', button: (event.button + 1) as 1 | 2 | 3, down: false });
    }, { signal });
    node.addEventListener('pointercancel', release, { signal });
    node.addEventListener('wheel', event => {
      if (!active) return;
      event.preventDefault();
      if (!locked()) move = point(event);
      flush();
      const factor = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 120 : 1;
      send({ type: 'scroll', vertical: signedDelta(-event.deltaY * factor), horizontal: signedDelta(event.deltaX * factor) });
    }, { signal, passive: false });
    const key = (event: KeyboardEvent) => {
      if (!active || event.isComposing || event.keyCode === 229 || event.defaultPrevented) return;
      if ((event.metaKey || event.code.startsWith('Meta')) && !latest.current.config.remoteKeys) return;
      const action = sunshineKey(event, event.type === 'keydown');
      if (!action) return;
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) send(action);
    };
    editor.addEventListener('keydown', key, { signal });
    editor.addEventListener('keyup', key, { signal });
    editor.addEventListener('compositionend', event => {
      if (active && event.data) send({ type: 'text', text: event.data });
      editor.value = '';
    }, { signal });
    editor.addEventListener('blur', release, { signal });
    window.addEventListener('blur', release, { signal });
    const unsubscribe = sunshine.subscribe(sessionId, event => {
      if (event.type === 'release' || event.type === 'reconnecting') release();
    });
    return () => {
      release();
      listeners.abort();
      unsubscribe();
      editor.remove();
    };
  }, [surface, sessionId, enabled, fullscreen, viewOnly, lockMouse, gamepad]);
}
