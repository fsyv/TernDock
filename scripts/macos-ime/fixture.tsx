import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { useSunshineWebInput } from '../../components/sunshine/useSunshineWebInput';
import { normalizeSunshineConfig } from '../../domain/sunshine';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';

const sessionId = 'local-ime';
const gameStream = location.search === '?sunshine';
const applicationWindow = !location.search;
const surface = () => document.getElementById('surface')!;
const editor = () => surface()?.querySelector('textarea');
const sent: string[] = [];
const commits: string[] = [];
const errors: string[] = [];
let receive: ((event: SunshineEvent) => void) | undefined;
Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true } });
sunshine.subscribe = (id, callback) => {
  if (id !== sessionId) throw new Error('Unexpected subscription');
  receive = callback;
  return () => { if (receive === callback) receive = undefined; };
};
sunshine.manualInput = async (id, event) => {
  if (id !== sessionId) throw new Error('Unexpected session');
  if (event.type === 'text') sent.push(event.text);
  if (event.type === 'key') errors.push('Unexpected physical key during composition');
};
document.addEventListener('compositionend', event => {
  if (event.target === editor() && event.isTrusted) commits.push(event.data);
}, true);
window.addEventListener('error', event => errors.push(event.message));
window.addEventListener('unhandledrejection', event => errors.push(String(event.reason)));

function Probe() {
  const ref = useRef<HTMLDivElement>(null);
  const config = normalizeSunshineConfig({ scaling: 'fit', lockMouse: false, gamepad: false, remoteKeys: false, viewOnly: false });
  useSunshineWebInput({
    surface: ref, native: !gameStream, sessionId, applicationWindow, detached: true,
    enabled: true, fullscreen: false, config, notify: message => errors.push(message), reveal: () => {},
    size: gameStream ? { width: 1920, height: 1080 } : { width: (innerWidth - 48) * 2, height: (innerHeight - 48) * 2 },
  });
  useEffect(() => {
    receive?.({ sessionId, hostId: 'local', type: 'ready', desktopGeneration: 1 });
    // A synthetic pointer does not have a WebKit-owned pointer ID.
    Object.defineProperty(surface(), 'setPointerCapture', { value: undefined });
  }, []);
  return <div id="surface" ref={ref}>
    <button type="button" data-sunshine-overlay="" style={{ position: 'absolute', top: 92, left: 40 }}>Menu</button>
  </div>;
}

Object.assign(window, {
  ready: () => !!receive && !!editor(),
  focusAt(x: number, y: number) {
    sent.length = commits.length = 0;
    for (const type of ['pointerdown', 'pointerup']) {
      surface().dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true,
        pointerId: 42, pointerType: 'mouse', isPrimary: true, button: 0, buttons: type === 'pointerdown' ? 1 : 0,
        clientX: x, clientY: y }));
    }
    return document.activeElement === editor();
  },
  checkMarked(x: number, y: number) {
    const field = editor()!;
    const box = field.getBoundingClientRect();
    const pane = surface().getBoundingClientRect();
    const inBounds = box.left >= pane.left && box.right <= pane.right && box.top >= pane.top && box.bottom <= pane.bottom;
    const nearClick = Math.min(Math.abs(box.left - x), Math.abs(box.right - x)) <= 12
      && Math.min(Math.abs(box.top - y), Math.abs(box.bottom - y)) <= 18;
    if (!inBounds || !nearClick || !field.dataset.composing || field.value !== 'zhongwen')
      throw new Error(JSON.stringify({ x, y, box, value: field.value }));
    return true;
  },
  checkResult() {
    if (errors.length || sent.join('') !== '中文中文。' || commits.join('|') !== '中文|中文|' || editor()?.dataset.composing)
      throw new Error(JSON.stringify({ errors, sent, commits }));
    return true;
  },
  checkCursor() {
    // Use WebKit hit testing and the shipped CSS. The test does not move
    // the system pointer or assert what an encoded frame contains.
    const pane = surface();
    const check = (name: string, x: number, y: number, hidden: boolean) => {
      const target = document.elementFromPoint(x, y);
      if (!target || !pane.contains(target)) throw new Error('Missed surface: ' + name);
      target.dispatchEvent(new PointerEvent('pointermove', {
        bubbles: true, clientX: x, clientY: y, pointerType: 'mouse', pointerId: 42,
      }));
      if ((getComputedStyle(target).cursor === 'none') !== hidden)
        throw new Error('Unexpected pointer visibility: ' + name);
    };
    check('video after IME', 400, 300, gameStream);
    const menu = pane.querySelector('button')!.getBoundingClientRect();
    check('toolbar', menu.left + menu.width / 2, menu.top + menu.height / 2, false);
    check('return to video', 400, 300, gameStream);
    check('top margin', 400, 36, false);
    check('return from margin', 400, 300, gameStream);
    pane.dispatchEvent(new PointerEvent('pointerleave'));
    if (getComputedStyle(pane).cursor === 'none') throw new Error('Cursor stayed hidden on leave');
    check('re-enter', 400, 300, gameStream);
    window.dispatchEvent(new Event('blur'));
    check('inactive', 400, 300, false);
    if (errors.length) throw new Error(JSON.stringify(errors));
    return true;
  },
});
createRoot(document.getElementById('root')!).render(<Probe/>);
