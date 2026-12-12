import { parseKeyChord, type RemoteDesktopAction, type RemoteDesktopModifierKey } from './remoteDesktopActionCodec';

export type SunshineDesktopInput =
  | { type: 'move'; x: number; y: number }
  | { type: 'button'; button: 1 | 2 | 3; down: boolean }
  | { type: 'key'; vk: number; down: boolean; modifiers: number }
  | { type: 'text'; text: string }
  | { type: 'scroll'; vertical: number; horizontal: number };

type Step = SunshineDesktopInput | { type: 'wait'; ms: number };

// Keep virtual keys and extended flags aligned with the native player.
const modifiers: Record<RemoteDesktopModifierKey, number> = { shift: 0xa0, ctrl: 0xa2, alt: 0xa4, meta: 0x5b };
const mask = new Map([[0xa0, 1], [0xa2, 2], [0xa4, 4], [0x5b, 8]]);
const keys: Record<string, number> = {
  Shift: 0xa0, Ctrl: 0xa2, Alt: 0xa4, Meta: 0x5b, Backspace: 8, Tab: 9, Enter: 13, Pause: 19,
  CapsLock: 20, Escape: 27, Space: 32, PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37,
  ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, PrintScreen: 44, Insert: 45, Delete: 46,
  ContextMenu: 93, NumLock: 144, ScrollLock: 145, ';': 0xba, '=': 0xbb, ',': 0xbc, '-': 0xbd,
  '.': 0xbe, '/': 0xbf, '\x60': 0xc0, '[': 0xdb, '\\': 0xdc, ']': 0xdd, "'": 0xde,
};
const shifted = '~!@#$%^&*()_+{}|:"<>?';
const unshifted = "\x601234567890-=[]\\;',./";

function keyEvent(vk: number, down: boolean, active: number): SunshineDesktopInput {
  const extended = (vk >= 33 && vk <= 40) || (vk >= 44 && vk <= 46) || vk === 91 || vk === 93;
  return { type: 'key', vk, down, modifiers: active | (extended ? 16 : 0) };
}

function* chord(codes: number[], body: Step[]): Generator<Step> {
  let active = 0;
  for (const code of codes) {
    active |= mask.get(code) ?? 0;
    yield keyEvent(code, true, active);
  }
  yield* body;
  for (const code of codes.reverse()) {
    active &= ~(mask.get(code) ?? 0);
    yield keyEvent(code, false, active);
  }
}

/** The shared codec has already normalized coordinates and checked action bounds. */
export function* sunshineInputSteps(action: RemoteDesktopAction): Generator<Step> {
  switch (action.type) {
    case 'wait':
    case 'move':
      yield action;
      return;
    case 'type':
      for (const part of action.text.replace(/\r\n?/g, '\n').split(/([\n\t])/)) {
        if (!part) continue;
        if (part === '\n' || part === '\t') {
          yield* chord([part === '\n' ? 13 : 9], []);
        } else {
          yield { type: 'text', text: part };
        }
      }
      return;
    case 'key': {
      const parsed = parseKeyChord(action.key);
      if (!parsed) throw new Error('Invalid Sunshine keyboard shortcut.');
      const codes = parsed.modifiers.map(m => modifiers[m]);
      const index = shifted.indexOf(parsed.mainKey);
      if (index >= 0 && !codes.includes(modifiers.shift)) codes.push(modifiers.shift);
      const key = index >= 0 ? unshifted[index] : parsed.mainKey;
      const vk = /^[a-z0-9]$/.test(key) ? key.toUpperCase().charCodeAt(0)
        : /^F([1-9]|1[0-2])$/.test(key) ? 111 + Number(key.slice(1)) : keys[key];
      if (!Number.isInteger(vk)) throw new Error('Unsupported Sunshine key. Use a text action for Unicode.');
      yield* chord([...codes, vk], [{ type: 'wait', ms: 20 }]);
      return;
    }
    case 'scroll':
      yield { type: 'move', x: action.x, y: action.y };
      yield { type: 'scroll', vertical: action.deltaY ? -action.deltaY : 0, horizontal: action.deltaX ?? 0 };
      return;
    case 'click': {
      const button = action.button === 'right' ? 3 : action.button === 'middle' ? 2 : 1;
      yield { type: 'move', x: action.x, y: action.y };
      const body: Step[] = [];
      for (let i = 0; i < (action.clickCount ?? 1); i++) {
        if (i) body.push({ type: 'wait', ms: 45 });
        body.push({ type: 'button', button, down: true }, { type: 'wait', ms: 24 }, { type: 'button', button, down: false });
      }
      yield* chord((action.modifiers ?? []).map(m => modifiers[m]), body);
      return;
    }
    case 'drag': {
      const button = action.button === 'right' ? 3 : 1;
      const steps = action.steps ?? 10;
      yield { type: 'move', x: action.fromX, y: action.fromY };
      yield { type: 'button', button, down: true };
      for (let step = 1; step <= steps; step++) {
        yield { type: 'wait', ms: 16 };
        yield { type: 'move', x: Math.round(action.fromX + (action.toX - action.fromX) * step / steps),
          y: Math.round(action.fromY + (action.toY - action.fromY) * step / steps) };
      }
      yield { type: 'button', button, down: false };
    }
  }
}
