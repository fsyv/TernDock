import type { SunshineConfig } from './sunshine';
import type { SunshineDesktopInput } from './sunshineDesktopInput';

export type SunshineWebInput = Exclude<SunshineDesktopInput, { type: 'button' }>
  | { type: 'button'; button: 1 | 2 | 3 | 4 | 5; down: boolean }
  | { type: 'keyRepeat'; vk: number; modifiers: number }
  | { type: 'focus'; editOnly?: true; capture?: number }
  | { type: 'blur' }
  | { type: 'relative'; delta: [number, number] }
  | { type: 'gamepad'; slot?: number; pad: ReturnType<typeof sunshinePad> | null };

// Both Mac manual input transports accept left, middle, right, back and forward.
export function sunshineMouseButton(button: number) {
  if (!Number.isInteger(button) || button < 0 || button > 4) return;
  return ([1, 2, 3, 4, 5] as const)[button];
}

/** Keep each controller assigned to its original player across hot-plug.
 * WebKit may expose an array with holes and refresh the Gamepad objects. */
export function controllerSlots(previous: readonly (number | undefined)[], devices: readonly (Gamepad | null)[], limit: 1 | 4) {
  const connected = new Map<number, Gamepad>();
  devices.forEach((gamepad, index) => {
    if (gamepad?.connected && gamepad.mapping === 'standard') connected.set(gamepad.index ?? index, gamepad);
  });
  const slots = Array.from({ length: limit }, (_, i) => {
    const id = previous[i];
    return id !== undefined && connected.has(id) ? id : undefined;
  });
  for (const id of connected.keys()) {
    if (slots.includes(id)) continue;
    const available = slots.indexOf(undefined);
    if (available < 0) break;
    slots[available] = id;
  }
  return { slots, devices: slots.map(id => id === undefined ? undefined : connected.get(id)) };
}

// The CALayer displays the remote pixels in backing-store units. Map CSS
// coordinates through the exact same centering and letterboxing rules.
export function sunshineVideoRect(
  rect: Pick<DOMRect, 'width' | 'height' | 'left' | 'top'>,
  source: { width: number; height: number },
  scaling: SunshineConfig['scaling'], pixelRatio: number,
) {
  if (!(rect.width > 0 && rect.height > 0 && source.width > 0 && source.height > 0)) return;
  const scale = scaling === 'original' ? 1 / (pixelRatio || 1)
    : Math.min(rect.width / source.width, rect.height / source.height);
  const width = scaling === 'stretch' ? rect.width : source.width * scale;
  const height = scaling === 'stretch' ? rect.height : source.height * scale;
  return { width, height, left: rect.left + (rect.width - width) / 2, top: rect.top + (rect.height - height) / 2 };
}

export function sunshinePoint(
  rect: Pick<DOMRect, 'width' | 'height' | 'left' | 'top'>,
  source: { width: number; height: number },
  scaling: SunshineConfig['scaling'], pixelRatio: number,
  x: number, y: number, dragging = false,
) {
  const video = sunshineVideoRect(rect, source, scaling, pixelRatio);
  if (!video) return;
  const { width, height } = video;
  x -= video.left;
  y -= video.top;
  if (!dragging && (x < 0 || y < 0 || x > width || y > height)) return;
  const axis = (value: number, extent: number) => Math.min(1000, Math.max(0, value / extent * 1000));
  return { type: 'move' as const, x: axis(x, width), y: axis(y, height) };
}

const codes: Record<string, number> = {
  ShiftLeft: 0xa0, ShiftRight: 0xa1, ControlLeft: 0xa2, ControlRight: 0xa3, AltLeft: 0xa4, AltRight: 0xa5,
  MetaLeft: 0x5b, MetaRight: 0x5c, Backspace: 8, Tab: 9, Enter: 13, NumpadEnter: 13, Pause: 19,
  CapsLock: 20, Escape: 27, Space: 32, PageUp: 33, PageDown: 34, End: 35, Home: 36,
  ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Insert: 45, Delete: 46,
  Semicolon: 186, Equal: 187, Comma: 188, Minus: 189, Period: 190, Slash: 191, Backquote: 192,
  BracketLeft: 219, Backslash: 220, BracketRight: 221, Quote: 222, NumLock: 144, NumpadMultiply: 106,
  NumpadAdd: 107, NumpadSubtract: 109, NumpadDecimal: 110, NumpadDivide: 111,
};
export function sunshineKey(event: Pick<KeyboardEvent, 'code' | 'shiftKey' | 'ctrlKey' | 'altKey' | 'metaKey'>, down: boolean) {
  const { code, shiftKey, ctrlKey, altKey, metaKey } = event;
  const vk = /^(Key[A-Z]|Digit\d)$/.test(code) ? code.charCodeAt(code.length - 1)
    : /^F([1-9]|1\d|2[0-4])$/.test(code) ? Number(code.slice(1)) + 111
    : /^Numpad\d$/.test(code) ? Number(code.slice(-1)) + 96 : codes[code];
  if (!vk) return;
  const extended = (vk >= 33 && vk <= 46) || vk === 0xa3 || vk === 0xa5 || code === 'NumpadEnter'
    || code === 'NumpadDivide' || code.startsWith('Meta');
  const modifiers = (shiftKey ? 1 : 0) | (ctrlKey ? 2 : 0) | (altKey ? 4 : 0)
    | (metaKey ? 8 : 0) | (extended ? 16 : 0);
  return { type: 'key' as const, vk, down, modifiers };
}

// The Mac reserves Command+Q/W/H/M, switching apps, input sources and
// fullscreen. Translate editing shortcuts only, never Command by itself.
// WebKit may omit keyup for a letter while Command is down. Send a complete
// stroke, releasing only the modifiers that this stroke introduced.
export function nativeCommandStroke(
  event: Pick<KeyboardEvent, 'code' | 'shiftKey' | 'ctrlKey' | 'altKey'>,
  held: ReadonlySet<string>,
  macHost = false,
) {
  if ((!macHost && event.altKey) || event.ctrlKey) return;
  let code = event.code;
  let control = !macHost;
  if (macHost) {
    // Keep native navigation, selection, and Option-modified editing
    // shortcuts. Command+Q/W/H/M and system gestures stay on this Mac.
    if (!/^(Key[ABCDEFGIJKLNOPRSTUVXYZ]|Digit\d|Slash|Backslash|Equal|Minus|Enter|Backspace|BracketLeft|BracketRight|Arrow(Left|Right|Up|Down))$/.test(code)) return;
  } else if (code === 'ArrowLeft' || code === 'ArrowRight' || code === 'ArrowUp' || code === 'ArrowDown') {
    control = code === 'ArrowUp' || code === 'ArrowDown';
    code = code === 'ArrowLeft' || code === 'ArrowUp' ? 'Home' : 'End';
  } else if (!/^(Key[ABCDEFGIKLNOPRSUVXYZ]|Digit\d|Slash|Backslash|Equal|Minus|Enter)$/.test(code)) {
    return;
  }
  const actions: NonNullable<ReturnType<typeof sunshineKey>>[] = [];
  if (held.has(code)) return actions;
  const flags = {
    shiftKey: held.has('ShiftLeft') || held.has('ShiftRight'),
    ctrlKey: held.has('ControlLeft') || held.has('ControlRight'),
    altKey: held.has('AltLeft') || held.has('AltRight'),
    metaKey: held.has('MetaLeft') || held.has('MetaRight'),
  };
  const send = (code: string, down: boolean) => {
    const action = sunshineKey({ code, ...flags }, down);
    if (action) actions.push(action);
  };
  const addShift = event.shiftKey && !flags.shiftKey;
  const addControl = control && !flags.ctrlKey;
  const addCommand = macHost && !flags.metaKey;
  const addOption = macHost && event.altKey && !flags.altKey;
  if (addControl) { flags.ctrlKey = true; send('ControlLeft', true); }
  if (addCommand) { flags.metaKey = true; send('MetaLeft', true); }
  if (addOption) { flags.altKey = true; send('AltLeft', true); }
  if (addShift) { flags.shiftKey = true; send('ShiftLeft', true); }
  send(code, true);
  send(code, false);
  if (addShift) { flags.shiftKey = false; send('ShiftLeft', false); }
  if (addOption) { flags.altKey = false; send('AltLeft', false); }
  if (addCommand) { flags.metaKey = false; send('MetaLeft', false); }
  if (addControl) { flags.ctrlKey = false; send('ControlLeft', false); }
  return actions;
}

export function signedDelta(value: number) {
  return Math.max(-32768, Math.min(32767, Math.round(value)));
}

export function sunshinePad(gamepad: Pick<Gamepad, 'buttons' | 'axes'>) {
  const buttonBits = [0x1000, 0x2000, 0x4000, 0x8000, 0x100, 0x200, 0, 0, 32, 16, 64, 128, 1, 2, 4, 8, 1024];
  const axis = (index: number, sign: number) => {
    const value = Number.isFinite(gamepad.axes[index]) ? Math.max(-1, Math.min(1, gamepad.axes[index])) : 0;
    return Math.abs(value) < 0.08 ? 0 : signedDelta(value * 32767 * sign);
  };
  const trigger = (index: number) => {
    const value = gamepad.buttons[index]?.value ?? 0;
    return Number.isFinite(value) ? Math.round(Math.max(0, Math.min(1, value)) * 255) : 0;
  };
  return {
    buttons: buttonBits.reduce((mask, bit, index) => gamepad.buttons[index]?.pressed ? mask | bit : mask, 0),
    leftTrigger: trigger(6), rightTrigger: trigger(7),
    leftX: axis(0, 1), leftY: axis(1, -1), rightX: axis(2, 1), rightY: axis(3, -1),
  };
}

// Match the native player's manual-input thresholds. Small resting stick
// or trigger offsets must not prevent a controller from becoming available.
export function padEngaged(pad: ReturnType<typeof sunshinePad>) {
  return !!pad.buttons || pad.leftTrigger > 30 || pad.rightTrigger > 30
    || [pad.leftX, pad.leftY, pad.rightX, pad.rightY].some(axis => Math.abs(axis) > 7800);
}
