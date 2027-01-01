import { pendingCommandKeys } from '../remoteDesktop/commandChord';
import { isRemoteDesktopGrabReleaseChord } from '../remoteDesktop/remoteDesktopHelpers';
import { useLayoutEffect, useRef, type RefObject } from 'react';
import type { SunshineConfig } from '../../domain/sunshine';
import { controllerSlots, nativeCommandStroke, padEngaged, signedDelta, sunshineKey, sunshineMouseButton, sunshinePad, sunshinePoint, sunshineVideoRect, type SunshineWebInput } from '../../domain/sunshineWebInput';
import { usesNativeMouseCapture, usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { positionRemoteImeInput, remoteImeClassName, resetRemoteIme, shouldSkipImeKeyDown, takeDirectText } from '../remoteDesktop/remoteDesktopImeInput';
import { useSunshineText } from './useSunshineText';

// Session events can reach the root and a detached player. An old grant
// must never re-arm a later gesture or a different pane.
let nextCapture = 0;

interface Options {
  surface: RefObject<HTMLDivElement | null>;
  sessionId: string;
  sourceKey?: string;
  native?: boolean;
  macHost?: boolean;
  applicationWindow?: boolean;
  gameWindow?: boolean;
  enabled: boolean;
  fullscreen: boolean;
  detached?: boolean;
  size: { width: number; height: number };
  config: Required<SunshineConfig>;
  notify: (message: string) => void;
  reveal: () => void;
  onCapture?: () => void;
  captureInput?: { current: (() => void) | null };
  onLockChange?: (locked: boolean) => void;
  onFocus?: () => void;
  releaseInput?: { current: (() => void) | null };
}

/** macOS paints decoded frames above WebKit without intercepting hit tests.
 * Only this pane owns manual input. MCP continues through the native session. */
export function useSunshineWebInput(options: Options) {
  const { surface, sessionId, sourceKey, native, enabled, fullscreen, releaseInput, captureInput } = options;
  const { viewOnly, lockMouse, gamepad, rumble, remoteKeys } = options.config;
  const macHost = !!native && options.macHost === true;
  // The Sunshine worker releases manual input when clipboard sharing changes.
  const clipboard = !native && options.config.clipboard;
  // Follow the native player's local_ime policy. A game inherits no settings
  // from its launcher and doesn't change the Mac's system input source.
  // Directly approved executables may have no launcher/game metadata.
  // Honor explicit keyboard forwarding without also requiring mouse lock.
  const physicalKeys = lockMouse || options.config.gameMode || (!!native && !!(options.gameWindow
    || (options.applicationWindow && remoteKeys)));
  // A captured Windows application cannot show a separate host IME window.
  // Let the Mac layout compose text once, including spaces and dead keys.
  const appText = !!native && (!!options.applicationWindow || (macHost && !remoteKeys)) && !physicalKeys;
  const latest = useRef(options);
  const queue = useRef(Promise.resolve());
  const generation = useRef<number | undefined>(undefined);
  const text = useSunshineText();
  latest.current = options;
  useLayoutEffect(() => { generation.current = undefined; }, [sessionId, native]);
  useLayoutEffect(() => {
    if (!usesSunshineWebInput()) return;
    const decoderChanged = (event: SunshineEvent) => {
      if (event.type === 'closed' || event.type === 'reconnecting') generation.current = undefined;
      const next = event.desktopGeneration;
      if (event.type !== 'ready' || next === undefined || !Number.isSafeInteger(next) || next <= 0) return false;
      const previous = generation.current;
      generation.current = next;
      return previous !== undefined && previous !== next;
    };
    const node = surface.current;
    // The first ready enables input on the next render. Remember it even
    // before an editor exists so we can detect the first in-place resize.
    if (!node || !enabled) return sunshine.subscribe(sessionId, decoderChanged);
    const listeners = new window.AbortController();
    const { signal } = listeners;
    const editor = document.createElement('textarea');
    editor.setAttribute('aria-label', text('远程输入', 'Remote input'));
    editor.spellcheck = false;
    editor.readOnly = physicalKeys;
    if (physicalKeys) editor.inputMode = 'none';
    editor.autocapitalize = 'off';
    editor.tabIndex = -1;
    editor.wrap = 'off';
    editor.setAttribute('autocorrect', 'off');
    // The stream provides pixels, not a text caret. Keep the end of the
    // last selection in video space so a resize can't leave the IME behind.
    let anchor: ReturnType<typeof sunshinePoint>;
    const positionIme = () => {
      const rect = node.getBoundingClientRect();
      const video = sunshineVideoRect(rect, latest.current.size, latest.current.config.scaling, window.devicePixelRatio);
      positionRemoteImeInput(editor, node, anchor && video ? {
        x: video.left - rect.left + video.width * anchor.x / 1000 + node.scrollLeft,
        y: video.top - rect.top + video.height * anchor.y / 1000 + node.scrollTop,
      } : null, true);
    };
    const heldKeys = new Set<string>();
    const textModifiers = new Set<string>();
    const pointerModifiers = new Set<string>();
    const textKeys = new Set<string>();
    let imeCommit: string | undefined;
    editor.rows = 1;
    editor.cols = 10;
    editor.className = remoteImeClassName;
    // The video is an AppKit layer above WKWebView. Its mask must expose
    // preedit text during composition and close again on commit or blur.
    editor.dataset.sunshineOverlay = '';
    node.appendChild(editor);
    positionRemoteImeInput(editor, node, null);
    // The user still owns this exact editor and pointer lock while a
    // decoder is being replaced. No input may cross that frame boundary.
    let active = false;
    let waitingForFrame = false;
    let paused = false;
    let granted = true;
    let readOnly = viewOnly;
    const available = () => !waitingForFrame && !paused && granted && !readOnly;
    const receiving = () => active && available() && (!lockMouse || ownsLock);
    let resumeOnInput = false;
    let editMenuArmed = false;
    let focusEpoch = 0;
    let frame = 0;
    const limit = 4;
    let padGranted = true;
    const previous = Array<string>(limit).fill('');
    let slots: (number | undefined)[] = [];
    const waitForNeutral = new Set<number>();
    const motors = new Map<number, GamepadHapticActuator>();
    const stopMotor = (slot: number) => {
      const actuator = motors.get(slot);
      motors.delete(slot);
      // WebKit can invalidate an actuator synchronously on hot-unplug.
      try { void actuator?.reset?.().catch(() => {}); } catch { /* disconnected */ }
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
    let capturedPointer: number | undefined;
    let scrollX = 0;
    let scrollY = 0;
    const systemInput = usesNativeMouseCapture();
    const systemCapture = lockMouse && systemInput;
    let pendingLock: { id: number } | undefined;
    let commandTap: string | undefined;
    const windowsDesktop = !macHost && !options.applicationWindow;
    let lockTimer: number | undefined;
    let ownsLock = false;
    // Sunshine already includes the host cursor in its frames. Hide only
    // this surface's pointer while controlling the video. Pointer lock owns
    // its own cursor and TD Remote has a separate cursor policy.
    const localCursor = node.style.cursor;
    let hidingCursor = false;
    const videoCursor = (inside: boolean) => {
      if (native) return;
      const hide = inside && receiving() && !lockMouse;
      if (hide === hidingCursor) return;
      hidingCursor = hide;
      node.style.cursor = hide ? 'none' : localCursor;
    };
    const overControls = (event: MouseEvent) => !!(event.target as Element).closest('[data-sunshine-overlay]');
    const send = (event: SunshineWebInput) => {
      if (viewOnly) return;
      const epoch = focusEpoch;
      // Keep down/move/up ordered across async IPC. Coalesce pointer moves
      // independently from button, keyboard and gamepad transitions.
      queue.current = queue.current.then(async () => {
        const menu = event.type === 'focus' && event.editOnly && editMenuArmed && focusedEditor();
        const requesting = event.type === 'focus' && event.capture !== undefined && active
          && available() && pendingLock?.id === event.capture && focusedEditor();
        if ((!signal.aborted && (receiving() || menu || requesting) && epoch === focusEpoch) || event.type === 'blur') {
          await sunshine.manualInput(sessionId, event);
        }
      }).catch(error => {
        if (signal.aborted || epoch !== focusEpoch) return;
        if (event.type === 'focus' && pendingLock && event.capture === pendingLock.id) {
          lockFailed(pendingLock, error);
          return;
        }
        if (!receiving()) return;
        // Do not continue half a chord or repeat after a rejected key-up.
        release();
        latest.current.notify(String(error));
      });
    };
    let move: ReturnType<typeof sunshinePoint>;
    let relativeX = 0;
    let relativeY = 0;
    const heldModifier = (name: string) => heldKeys.has(name + 'Left') || heldKeys.has(name + 'Right');
    const modifier = (code: string, down: boolean) => {
      if (heldKeys.has(code) === down) return;
      if (down) heldKeys.add(code);
      else heldKeys.delete(code);
      const action = sunshineKey({ code, shiftKey: heldModifier('Shift'), altKey: heldModifier('Alt'),
        ctrlKey: heldModifier('Control'), metaKey: heldModifier('Meta') }, down);
      if (action) send(action);
    };
    // Shift and Option can either produce a local character or modify a
    // remote shortcut / selection. Don't send a bare Alt or Shift tap to
    // the Windows menu or IME before the following gesture disambiguates it.
    const syncTextModifiers = (event: Pick<KeyboardEvent, 'altKey' | 'shiftKey'>, remote: boolean) => {
      for (const code of textModifiers) {
        const down = remote && (code.startsWith('Alt') ? event.altKey : event.shiftKey);
        modifier(code, down);
      }
    };
    // The first click can arrive with modifiers already down. For app
    // editing, translate Command-click only for Windows targets.
    // Only release keys introduced by this gesture, never a physical Ctrl.
    const pointerModifier = (name: 'Control' | 'Shift' | 'Meta' | 'Alt', down: boolean) => {
      const code = name + 'Left';
      if (down) {
        if (heldModifier(name)) return;
        pointerModifiers.add(code);
      } else if (!pointerModifiers.delete(code)) return;
      modifier(code, down);
    };
    const flush = () => {
      if (move) send(move);
      move = undefined;
      // WebKit can report subpixel movement. Preserve the remainder across
      // frames, and reserve [0,0] for TD Remote's explicit press marker.
      const x = Math.trunc(relativeX);
      const y = Math.trunc(relativeY);
      if (!x && !y) return;
      relativeX -= x;
      relativeY -= y;
      send({ type: 'relative', delta: [signedDelta(x) || 0, signedDelta(y) || 0] });
    };
    const stopInput = () => {
      for (const slot of motors.keys()) stopMotor(slot);
      heldKeys.clear();
      textModifiers.clear();
      pointerModifiers.clear();
      textKeys.clear();
      imeCommit = undefined;
      resetRemoteIme(editor);
      pressed = 0;
      if (capturedPointer !== undefined && node.hasPointerCapture?.(capturedPointer)) {
        node.releasePointerCapture(capturedPointer);
      }
      capturedPointer = undefined;
      scrollX = scrollY = 0;
      relativeX = relativeY = 0;
      move = undefined;
      ++focusEpoch;
      previous.fill('');
      window.cancelAnimationFrame(frame);
      send({ type: 'blur' });
    };
    const release = () => {
      commandTap = undefined;
      videoCursor(false);
      resumeOnInput = false;
      window.clearTimeout(lockTimer);
      pendingLock = undefined;
      if (ownsLock) latest.current.onLockChange?.(false);
      ownsLock = false;
      if (editMenuArmed) {
        editMenuArmed = false;
        send({ type: 'blur' });
      }
      if (!active) return;
      active = false;
      delete editor.dataset.remoteDesktopCapture;
      if (!waitingForFrame) stopInput();
      if (document.pointerLockElement === node) document.exitPointerLock();
    };
    const poll = () => {
      if (!receiving()) return;
      flush();
      if (gamepad && padGranted && navigator.getGamepads) {
        const next = controllers();
        next.devices.forEach((device, slot) => {
          const pad = device ? sunshinePad(device) : null;
          if (slots[slot] !== next.slots[slot]) {
            stopMotor(slot);
            waitForNeutral.delete(slot);
            if (previous[slot]) send({ type: 'gamepad', slot, pad: null });
            previous[slot] = '';
            if (pad && padEngaged(pad)) waitForNeutral.add(slot);
          }
          if (waitForNeutral.has(slot)) {
            if (pad && padEngaged(pad)) return;
            waitForNeutral.delete(slot);
          }
          const serialized = pad ? JSON.stringify(pad) : '';
          if (previous[slot] !== serialized) {
            send({ type: 'gamepad', slot, pad });
            previous[slot] = serialized;
          }
        });
        slots = next.slots;
      }
      frame = window.requestAnimationFrame(poll);
    };
    const startInput = (alreadyFocused = false) => {
      ++focusEpoch;
      if (gamepad && padGranted && navigator.getGamepads) {
        // Switching windows while holding a trigger must not fire a shot
        // into the newly focused game. Other controllers remain independent.
        const next = controllers();
        slots = next.slots;
        waitForNeutral.clear();
        next.devices.forEach((device, slot) => {
          if (device && padEngaged(sunshinePad(device))) waitForNeutral.add(slot);
        });
      }
      if (!alreadyFocused) send({ type: 'focus' });
      frame = window.requestAnimationFrame(poll);
    };
    const activate = () => {
      if (active || !available()) return;
      resumeOnInput = false;
      editor.focus({ preventScroll: true });
      if (document.activeElement !== editor) return;
      active = true;
      editMenuArmed = false;
      // Keep game chords such as Alt+M out of the app's global shortcuts,
      // without grabbing keyboard events from the toolbar or dialogs.
      if (physicalKeys || appText) editor.dataset.remoteDesktopCapture = 'true';
      if (!lockMouse) startInput();
    };
    // After Cmd+Tab, the editor often stays the Mac's first responder.
    // Only a *new* gesture can resume this exact pane. An explicit release,
    // a focus change inside TD or a locked pointer still requires a click.
    const windowBlur = () => {
      if (!active && !editMenuArmed) return;
      // WKWebView can report body during blur and deliver visibilitychange
      // before or after the window event. Verify the *same* editor on return.
      const resume = !waitingForFrame && !lockMouse
        && (document.activeElement === editor || (appText && document.activeElement === document.body));
      release();
      resumeOnInput = !!resume;
    };
    const focusedEditor = () => !viewOnly && document.activeElement === editor && !document.hidden
      && document.hasFocus() && !node.closest('[inert]');
    const resume = () => {
      if (resumeOnInput && focusedEditor()) activate();
    };
    // AppKit consumes Cmd+A/Z before a DOM keydown can resume the pane.
    // Restore just its Edit equivalents, never a held key, pointer or gamepad.
    const armEditMenu = () => {
      if (!appText || remoteKeys || editMenuArmed || !resumeOnInput || !available() || !focusedEditor()) return;
      editMenuArmed = true;
      send({ type: 'focus', editOnly: true });
    };
    const point = (event: MouseEvent, drag = false) => sunshinePoint(node.getBoundingClientRect(),
      latest.current.size, latest.current.config.scaling, window.devicePixelRatio, event.clientX, event.clientY, drag);
    const locked = () => systemCapture ? ownsLock : document.pointerLockElement === node;
    const sendButton = (button: NonNullable<ReturnType<typeof sunshineMouseButton>>, down: boolean) => {
      const relative = locked();
      if (relative) move = undefined;
      flush();
      // Match the native player. The host consumes a gesture point once and
      // expires idle motion after 250 ms. Mark each press after any real aim.
      if (native && relative && down) send({ type: 'relative', delta: [0, 0] });
      send({ type: 'button', button, down });
      if (!down && !pressed && pointerModifiers.size) {
        pointerModifier('Shift', false);
        pointerModifier('Alt', false);
        pointerModifier('Meta', false);
        pointerModifier('Control', false);
      }
    };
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
      // Never silently fire a click at an absolute coordinate in a game.
      release();
      latest.current.reveal();
      latest.current.notify(text('鼠标未锁定。点击画面重试，或在工具栏关闭锁定。',
        'Pointer unlocked. Click the video to retry or turn off capture in the toolbar.'));
    };
    const requestLock = () => {
      if (pendingLock) return;
      const request = { id: ++nextCapture };
      pendingLock = request;
      lockTimer = window.setTimeout(() => lockFailed(request), 1500);
      if (systemCapture) {
        send({ type: 'focus', capture: request.id });
        return;
      }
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
    let dwellX = 0;
    let dwellY = 0;
    const cancelDwell = () => {
      window.clearTimeout(dwell);
      dwell = undefined;
    };
    // The native player releases its keys when a menu covers the view,
    // even if WKWebView keeps this editor focused. Drop the local capture
    // too. Window occlusion still permits a fresh gesture in the same app.
    const releaseFromLayout = () => {
      cancelDwell();
      if (document.hidden) windowBlur();
      else release();
    };
    if (releaseInput) releaseInput.current = releaseFromLayout;
    // Must run in the original toolbar gesture, before WebKit expires user activation.
    const capture = () => {
      if (!lockMouse || !available() || !node.isConnected || document.hidden || node.closest('[inert]')) return;
      cancelDwell();
      activate();
      if (!active || !canLock()) {
        release();
        latest.current.reveal();
        latest.current.notify(text('点击远程画面以接管键鼠。', 'Click the remote screen to take control.'));
        return;
      }
      if (!locked()) requestLock();
    };
    if (captureInput) captureInput.current = capture;
    const sustainDwell = () => {
      const { config, detached } = latest.current;
      const pinned = fullscreen ? config.toolbarPinned : !detached || config.windowToolbarPinned;
      if (document.hidden || heldKeys.size || pressed || locked() || pendingLock || pinned) {
        cancelDwell();
        return;
      }
      latest.current.reveal();
      dwell = window.setTimeout(sustainDwell, 1000);
    };
    const leaveVideo = () => {
      cancelDwell();
      videoCursor(false);
      if (!pressed && !locked()) move = undefined;
    };
    node.addEventListener('pointerleave', leaveVideo, { signal });
    node.addEventListener('pointerover', event => {
      if (overControls(event)) leaveVideo();
      else if (!native && receiving()) videoCursor(!!point(event));
    }, { signal });
    node.addEventListener('pointerdown', cancelDwell, { signal });
    window.addEventListener('blur', cancelDwell, { signal });
    const acceptLock = () => {
      window.clearTimeout(lockTimer);
      pendingLock = undefined;
      ownsLock = true;
      startInput(systemCapture);
      latest.current.onLockChange?.(true);
      cancelDwell();
      latest.current.onCapture?.();
    };
    document.addEventListener('pointerlockchange', () => {
      if (!lockMouse || systemCapture) return;
      // The document broadcasts changes for every pane. Do not cancel
      // another pane's request, or accept a late grant after an explicit release.
      if (locked()) {
        if (ownsLock) return;
        if (!pendingLock || !active || !available() || !focusedEditor() || !canLock()) {
          document.exitPointerLock();
          return;
        }
        acceptLock();
      } else if (ownsLock) {
        release();
        if (canLock()) latest.current.reveal();
      }
    }, { signal });
    document.addEventListener('pointerlockerror', () => {
      if (!systemCapture && pendingLock) lockFailed(pendingLock);
    }, { signal });
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        cancelDwell();
        windowBlur();
      } else armEditMenu();
    }, { signal });
    node.addEventListener('contextmenu', event => event.preventDefault(), { signal });
    node.addEventListener('pointerdown', event => {
      commandTap = undefined;
      if (overControls(event)) return leaveVideo();
      const button = sunshineMouseButton(event.button);
      if (!button) return;
      const position = point(event);
      if (!locked() && !position) return leaveVideo();
      event.preventDefault();
      latest.current.onFocus?.();
      if (!available()) return;
      // WKWebView asks for caret bounds as soon as the editor takes focus.
      if (!locked() && event.button === 0) {
        anchor = position;
        positionIme();
      }
      if (lockMouse && !canLock()) {
        editor.focus({ preventScroll: true });
        if (!canLock()) {
          release();
          return;
        }
      }
      activate();
      if (!active) return;
      if (lockMouse && !locked()) {
        // The capture gesture must not fire a shot or warp the game cursor.
        requestLock();
        return;
      }
      if (!locked()) {
        latest.current.onCapture?.();
        videoCursor(true);
        // An older hover replayed on the next frame would drag the pressed button.
        move = position;
        node.setPointerCapture?.(event.pointerId);
        capturedPointer = event.pointerId;
      }
      if (appText) syncTextModifiers(event, true);
      if (appText && event.button === 0) {
        pointerModifier('Control', event.ctrlKey || (!macHost && event.metaKey));
        if (macHost) {
          pointerModifier('Meta', event.metaKey);
          pointerModifier('Alt', event.altKey);
        }
        pointerModifier('Shift', event.shiftKey);
      }
      pressed |= buttonBits[event.button];
      sendButton(button, true);
    }, { signal });
    node.addEventListener('pointermove', event => {
      // Match the native Windows hotspot. Moving in a game or dragging a
      // remote window across the edge should never reveal the toolbar.
      const { detached, config } = latest.current;
      const autoHide = fullscreen ? !config.toolbarPinned : detached && !config.windowToolbarPinned;
      const overlay = overControls(event);
      if (autoHide && !overlay && !heldKeys.size && !pressed && !locked() && !pendingLock && !event.buttons
        && event.clientY >= 0 && event.clientY <= 28 && Math.abs(event.clientX - window.innerWidth / 2) <= Math.min(360, window.innerWidth / 3)) {
        if (Math.hypot(event.clientX - dwellX, event.clientY - dwellY) > 16) cancelDwell();
        if (dwell === undefined) {
          dwellX = event.clientX;
          dwellY = event.clientY;
          dwell = window.setTimeout(sustainDwell, 250);
        }
      } else if (dwell !== undefined) cancelDwell();
      if (!receiving() || pendingLock) return;
      if (!pressed && (event.buttons || overlay)) {
        // Never adopt a drag started in another pane or replay stale hover.
        videoCursor(false);
        relativeX = relativeY = 0;
        move = undefined;
        return;
      }
      if (!locked()) {
        const position = point(event);
        videoCursor(!overlay && !!position);
        move = position ?? (pressed ? point(event, true) : undefined);
      } else {
        move = undefined;
        if (!systemCapture && Number.isFinite(event.movementX)) relativeX += event.movementX;
        if (!systemCapture && Number.isFinite(event.movementY)) relativeY += event.movementY;
      }
      // Chorded button changes arrive as pointermove until the last release.
      // Never replay a click that was only used to acquire pointer lock.
      if (!pressed || event.pointerType !== 'mouse' || event.button < 0) return;
      const button = sunshineMouseButton(event.button);
      const bit = buttonBits[event.button];
      if (!button || !((event.buttons ^ pressed) & bit)) return;
      const down = !!(event.buttons & bit);
      pressed = down ? pressed | bit : pressed & ~bit;
      sendButton(button, down);
    }, { signal });
    node.addEventListener('pointerup', event => {
      const button = sunshineMouseButton(event.button);
      if (!receiving() || !button || !(pressed & buttonBits[event.button])) return;
      if (button > 3) event.preventDefault();
      pressed &= ~buttonBits[event.button];
      if (!locked()) {
        const position = point(event);
        videoCursor(!overControls(event) && !!position);
        move = position ?? point(event, true);
        if (event.button === 0 && move) {
          anchor = move;
          positionIme();
        }
      }
      sendButton(button, false);
    }, { signal });
    node.addEventListener('pointercancel', release, { signal });
    node.addEventListener('lostpointercapture', () => { if (pressed) release(); }, { signal });
    node.addEventListener('wheel', event => {
      if (overControls(event)) return leaveVideo();
      const relative = locked();
      const position = relative ? undefined : point(event);
      if (!relative && !position) return leaveVideo();
      resume();
      if (!relative) videoCursor(true);
      if (!receiving()) return;
      event.preventDefault();
      const factor = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 120 : 1;
      // Retain fractional trackpad deltas, including horizontal scrolling.
      scrollX += event.deltaX * factor;
      scrollY -= event.deltaY * factor;
      const horizontal = signedDelta(scrollX);
      const vertical = signedDelta(scrollY);
      scrollX = Math.abs(scrollX) < 32767 ? scrollX - horizontal : 0;
      scrollY = Math.abs(scrollY) < 32767 ? scrollY - vertical : 0;
      if (!vertical && !horizontal) return;
      if (appText) syncTextModifiers(event, true);
      if (!relative) move = position;
      flush();
      send({ type: 'scroll', vertical, horizontal });
    }, { signal, passive: false });
    const editingShortcuts = native && !remoteKeys && !physicalKeys;
    const editingStroke = (event: Pick<KeyboardEvent, 'code' | 'shiftKey' | 'ctrlKey' | 'altKey'>, repeat = false, command = macHost) => {
      const actions = nativeCommandStroke(event, heldKeys, command);
      if (!actions) return false;
      if (!repeat) for (const action of actions) send(action);
      return true;
    };
    const key = (event: KeyboardEvent) => {
      const down = event.type === 'keydown';
      if (down) cancelDwell();
      // Command-Tab belongs to macOS even when forwarding the Windows key.
      // WebKit may deliver Tab before it reports the window losing focus.
      if (event.metaKey && event.code === 'Tab') {
        if (down) windowBlur();
        return;
      }
      if (down && !event.repeat && !event.defaultPrevented && (windowsDesktop || !event.code.startsWith('Meta'))) resume();
      if (!receiving()) return;
      if (windowsDesktop) {
        // Defer a bare Command until release. A Mac app switch, click or
        // local shortcut must not leave Start open on the remote desktop.
        if (event.code === 'MetaLeft' || event.code === 'MetaRight') {
          if (down) {
            if (!event.repeat) commandTap = !event.defaultPrevented && !event.shiftKey
              && !event.ctrlKey && !event.altKey && !heldKeys.size ? event.code : undefined;
            return;
          }
          if (commandTap === event.code) {
            // AppKit also sees chords consumed by the Edit menu. Only
            // that monitor can distinguish a tap from those shortcuts.
            if (!systemInput) {
              modifier(event.code, true);
              modifier(event.code, false);
            }
            commandTap = undefined;
            event.preventDefault();
            return;
          }
        } else if (down) {
          const command = commandTap;
          commandTap = undefined;
          if (event.metaKey && !event.defaultPrevented && !event.altKey
            && !event.shiftKey && !event.ctrlKey && /^Key[DER]$/.test(event.code)) {
            // WebKit may deliver only the letter, and omit its keyup.
            event.preventDefault();
            event.stopPropagation();
            if (event.repeat) return;
            const addWin = !heldModifier('Meta');
            if (addWin) modifier(command ?? 'MetaLeft', true);
            if (!heldKeys.has(event.code)) {
              modifier(event.code, true);
              modifier(event.code, false);
            }
            if (addWin) modifier(command ?? 'MetaLeft', false);
            return;
          }
          if (event.metaKey && (remoteKeys || physicalKeys) && command && !event.defaultPrevented) modifier(command, true);
        }
      }
      // A candidate key may lose its composing flag before keyup. Release
      // only keys we actually forwarded, even if the IME now owns focus.
      if (down) {
        if (event.defaultPrevented) return;
        if (!event.repeat) pointerModifiers.delete(event.code);
        // The capture marker skips global shortcuts. Keep the document's
        // plugin shortcut handler from cancelling WebKit's default typing.
        if (appText) event.stopPropagation();
        const composing = event.isComposing || editor.dataset.composing === 'true';
        const shortcut = appText && !composing && (event.ctrlKey || event.metaKey);
        if (!shortcut && shouldSkipImeKeyDown({
          keyboardGrabActive: physicalKeys,
          isComposing: composing,
          key: event.key, keyCode: event.keyCode,
        })) {
          if (imeCommit && !composing && event.code === 'Space') event.preventDefault();
          return;
        }
        imeCommit = undefined;
        const textModifier = appText && /^(Shift|Alt)(Left|Right)$/.test(event.code);
        if (textModifier) textModifiers.add(event.code);
        if (!(remoteKeys || (windowsDesktop && physicalKeys)) && (event.metaKey || event.code.startsWith('Meta'))) {
          if (editingShortcuts && event.metaKey && editingStroke(event, event.repeat)) {
            event.preventDefault();
            event.stopPropagation();
          }
          return;
        }
        // A modifier can already be down when this WebView regains focus.
        // Windows needs a real Ctrl press, not just a bit on the letter.
        // Keep ownership local to the stroke so a missing keyup cannot stick.
        if (appText && shortcut && event.ctrlKey && !event.altKey && !event.metaKey
            && !heldKeys.has('ControlLeft') && !heldKeys.has('ControlRight')
            && /^Key[A-Z]$/.test(event.code)
            && editingStroke({ code: event.code, ctrlKey: false, shiftKey: event.shiftKey, altKey: false }, false, false)) {
          event.preventDefault();
          return;
        }
        if (appText && !event.ctrlKey && !event.metaKey) {
          if (textModifier && !pressed) return;
          // An unchanged Alt+letter is a shortcut. An Option-produced
          // symbol (e.g. µ), accent or dead key belongs to the Mac layout.
          const altChord = event.altKey && (/^Key[A-Z]$/.test(event.code)
            ? event.code.slice(3) === event.key.toUpperCase()
            : event.code === 'Digit' + event.key || event.key === ' ');
          if (!altChord && (event.key === 'Dead' || /^\P{Cc}$/u.test(event.key) || event.code === 'Space')) {
            // A repeat from a previous window or frame cannot start an edit.
            if (event.repeat && !textKeys.has(event.code)) {
              event.preventDefault();
              return;
            }
            textKeys.add(event.code);
            syncTextModifiers(event, false);
            return; // WebKit delivers the final character via input or compositionend.
          }
        }
      } else {
        // Confirmation echoes belong to the just-finished keystroke. The
        // next insertion can come from an IME without a regular keydown.
        imeCommit = undefined;
        if (pointerModifiers.size) {
          if (!event.ctrlKey && (macHost || !event.metaKey)) pointerModifier('Control', false);
          if (!event.metaKey) pointerModifier('Meta', false);
          if (!event.altKey) pointerModifier('Alt', false);
          if (!event.shiftKey) pointerModifier('Shift', false);
        }
        textModifiers.delete(event.code);
        textKeys.delete(event.code);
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
      if (down && appText) syncTextModifiers(event, true);
      event.preventDefault();
      event.stopPropagation();
      if (down) {
        if (event.repeat) {
          if (heldKeys.has(event.code) && !/^(Shift|Control|Alt|Meta)(Left|Right)$/.test(event.code)) {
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
    window.addEventListener('keydown', event => {
      // Drop pointer lock before waiting for the renderer's release reply.
      // The pane still handles the chord and informs the session and user.
      if (active && event.target === editor && isRemoteDesktopGrabReleaseChord(event)) {
        release();
        latest.current.reveal();
      }
    }, { signal, capture: true });
    const canCommit = () => receiving() && !physicalKeys && editor.ownerDocument.activeElement === editor;
    // The macOS Edit menu can dispatch a clipboard event without keydown.
    // Leave clipboard contents and directional grants to the native session.
    if (editingShortcuts) {
      for (const [type, code] of [['copy', 'KeyC'], ['cut', 'KeyX'], ['paste', 'KeyV']] as const) {
        editor.addEventListener(type, event => {
          if (event.defaultPrevented || editor.dataset.composing === 'true' || !focusedEditor()) return;
          resume();
          if (!canCommit()) return;
          event.preventDefault();
          event.stopPropagation();
          editingStroke({ code, shiftKey: false, ctrlKey: false, altKey: false });
        }, { signal });
      }
    }
    editor.addEventListener('compositionstart', () => {
      resume();
      if (!canCommit()) return;
      imeCommit = undefined;
      if (appText) syncTextModifiers({ shiftKey: false, altKey: false }, false);
      positionIme();
      editor.dataset.composing = 'true';
    }, { signal });
    editor.addEventListener('compositionend', event => {
      if (canCommit() && editor.dataset.composing === 'true' && event.data) {
        // Desktop streams can compose locally even when ordinary characters
        // and spaces use physical keys.
        imeCommit = event.data;
        send({ type: 'text', text: event.data });
      }
      resetRemoteIme(editor);
    }, { signal });
    editor.addEventListener('input', event => {
      const value = takeDirectText(editor, event as InputEvent);
      // A trailing insertText can echo compositionend or its confirming
      // space. A key release or a different insertion ends that edit.
      if (imeCommit && (value === imeCommit || value === ' ')) return;
      if (value) imeCommit = undefined;
      if (value && canCommit()) send({ type: 'text', text: value });
    }, { signal });
    editor.addEventListener('blur', event => {
      if (!document.hasFocus() || (appText && !event.relatedTarget)) windowBlur();
      else release();
    }, { signal });
    window.addEventListener('blur', windowBlur, { signal });
    if (appText) window.addEventListener('focus', armEditMenu, { signal });
    document.addEventListener('focusin', event => {
      if (event.target === editor) armEditMenu();
      else if (resumeOnInput) release();
    }, { signal });
    const unsubscribe = sunshine.subscribe(sessionId, event => {
      if (systemCapture && event.type === 'captureResult') {
        if (!pendingLock || event.id !== pendingLock.id) return;
        if (!event.locked || !active || !available() || !focusedEditor()) lockFailed(pendingLock);
        else acceptLock();
        return;
      }
      if (appText && event.type === 'windowActivated') {
        // A DOM focus can precede AppKit ownership. Retry only this local
        // menu registration, never a user gesture or a remote command.
        if (resumeOnInput && available() && focusedEditor()) {
          editMenuArmed = false;
          armEditMenu();
        }
        return;
      }
      // Both workers release controls on an in-place resolution change.
      // Only TD Remote announces a decoder transition with a video header.
      if ((native && event.type === 'video') || decoderChanged(event)) {
        if (!waitingForFrame) {
          if (systemCapture && (ownsLock || pendingLock)) {
            // Changing video generation detaches the AppKit monitor.
            // Never present a stale lock or relock across a format change.
            release();
            latest.current.reveal();
          }
          if (editMenuArmed) release();
          waitingForFrame = true;
          resumeOnInput = false;
          if (active) {
            stopInput();
            if (!focusedEditor()) release();
          }
        }
        if (event.type === 'video') return;
      }
      if (event.type === 'ready' && waitingForFrame) {
        // Resume only the original owner. Do not call focus(), acquire a new
        // pointer lock, or replay a gesture made while no frame was available.
        const current = latest.current;
        if (active && (!focusedEditor() || !current.enabled || current.config.viewOnly
          || current.sessionId !== sessionId || current.sourceKey !== sourceKey
          || (lockMouse && !locked() && !pendingLock))) release();
        waitingForFrame = false;
        if (receiving()) startInput();
        return;
      }
      if (event.type === 'pause') paused = !!event.paused;
      if (event.type === 'grant') granted = !!event.permissions?.input;
      // Stop accepting clicks before React commits the confirmed config.
      const config = event.type === 'config' ? event.config : event.type === 'patch' ? event.patch : undefined;
      if (typeof config?.viewOnly === 'boolean') readOnly = viewOnly || config.viewOnly;
      if (config?.viewOnly || event.type === 'approval' || event.type === 'detached' || event.type === 'attached') release();
      // Both native players release held input when changing mouse mode. A
      // config acknowledgment may follow the WebKit lock grant. Re-arm only
      // this still focused lock, never replay keys, buttons or old gestures.
      if (systemCapture && pendingLock && active && event.type === 'config'
        && config?.lockMouse === true && event.patch?.lockMouse === true && focusedEditor()) {
        // A request racing configuration can arrive before the player
        // accepts relative input. Retry with the same gesture identity.
        send({ type: 'focus', capture: pendingLock.id });
      }
      if (!systemCapture && (event.type === 'windowActivated' ||
          (event.type === 'config' && config?.lockMouse === true && event.patch?.lockMouse === true))
        && receiving() && locked() && focusedEditor()) send({ type: 'focus' });
      if (event.type === 'release' || event.type === 'reconnecting' || event.type === 'error' ||
        event.type === 'closed' || (event.type === 'pause' && event.paused) ||
        (event.type === 'grant' && !event.permissions?.input)) release();
      if (event.type === 'grant' && native) {
        padGranted = !!event.permissions?.gamepad;
        if (!padGranted) {
          previous.fill('');
          slots = [];
          waitForNeutral.clear();
        }
      }
      if (!padGranted || config?.gamepad === false || config?.rumble === false) {
        for (const slot of motors.keys()) stopMotor(slot);
      }
      if (event.type !== 'rumble' || !receiving() || !gamepad || !padGranted || !rumble) return;
      const slot = event.slot;
      if (slot === undefined || !Number.isInteger(slot) || slot < 0 || slot >= limit) return;
      const { low = 0, high = 0 } = event;
      if (!low && !high) return stopMotor(slot);
      const pads = controllers();
      if (waitForNeutral.has(slot) || slots[slot] !== pads.slots[slot]) return stopMotor(slot);
      const actuator = pads.devices[slot]?.vibrationActuator;
      if (!actuator?.playEffect || ![low, high].every(n => Number.isInteger(n) && n >= 0 && n <= 65535)) return;
      motors.set(slot, actuator);
      // WebKit effects are time bounded even if the device or transport vanishes.
      try {
        void actuator.playEffect('dual-rumble', {
          duration: 1500, strongMagnitude: low / 65535, weakMagnitude: high / 65535,
        }).catch(() => {});
      } catch {
        stopMotor(slot);
      }
    });
    return () => {
      if (releaseInput?.current === releaseFromLayout) releaseInput.current = null;
      if (captureInput?.current === capture) captureInput.current = null;
      cancelDwell();
      release();
      listeners.abort();
      unsubscribe();
      editor.remove();
    };
  }, [surface, sessionId, sourceKey, native, macHost, options.applicationWindow, physicalKeys, appText, enabled, fullscreen, viewOnly, lockMouse, gamepad, rumble, remoteKeys, clipboard, releaseInput, captureInput, text]);
}
