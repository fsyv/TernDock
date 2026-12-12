import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { installDomEnvironment } from '../test-support/renderReactDom';
import { normalizeSunshineConfig, VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { sunshine, type SunshineDisplays } from '../../infrastructure/sunshine/bridge';

const dom = installDomEnvironment();
for (const key of ['Element', 'DOMRect', 'DocumentFragment', 'NodeFilter', 'MutationObserver', 'localStorage'] as const) {
  Object.defineProperty(globalThis, key, { value: dom.window[key], configurable: true });
}
Object.assign(globalThis, {
  ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
  requestAnimationFrame: (fn: () => void) => setTimeout(fn, 1), cancelAnimationFrame: clearTimeout,
});
test.after(() => dom.cleanup());
const { createRoot } = await import('react-dom/client');
const { I18nProvider } = await import('../../application/i18n/I18nProvider');
const { SunshineDisplayStrip } = await import('./SunshineDisplayStrip');
const { SunshineDisplaysPanel } = await import('./SunshineDisplaysPanel');
const { useSunshineDisplays } = await import('./useSunshineDisplays');

const primary = { id: 'main', name: 'Main', active: true, primary: true };
const vdd = { id: 'vdd', name: 'Zako HDR', active: true, isVirtual: true };
const single: SunshineDisplays = { displays: [primary], currentId: primary.id, vddState: 'ready' };
const dual = { ...single, displays: [primary, vdd] };
const button = (label: string) => document.querySelector<HTMLButtonElement>('button[aria-label^="' + label + '"]');
const click = (label: string) => act(async () => button(label)!.click());

function mount(t: test.TestContext, read: () => Promise<SunshineDisplays>) {
  const root = createRoot(document.querySelector('#root')!);
  const fetch = t.mock.method(sunshine, 'displays', read);
  const updates: SunshineConfig[] = [];
  const configure = (patch: SunshineConfig) => { updates.push(patch); };
  const move = t.mock.fn();
  const manage = t.mock.fn();
  const menu = t.mock.fn();
  const config = normalizeSunshineConfig({});
  function Session({ playing, panel }: { playing: boolean; panel: boolean }) {
    const displayState = useSunshineDisplays('abc', playing, config.displayId, panel);
    return (
      <>
        <SunshineDisplayStrip displayState={displayState} playing={playing} configure={configure}
          detached={false} onOpenPanel={manage} onMove={move} onOpenChange={menu} />
        {panel && <SunshineDisplaysPanel displayState={displayState} config={config} configure={configure}
          paused={!playing} onClose={() => {}} />}
      </>
    );
  }
  t.after(async () => {
    await act(async () => root.unmount());
    await new Promise(resolve => setTimeout(resolve, 10));
  });
  const render = (playing = true, panel = false) => act(async () => {
    root.render(<I18nProvider locale="en"><Session playing={playing} panel={panel} /></I18nProvider>);
  });
  return { render, fetch, manage, menu, move, updates };
}

test('strip and panel share the current snapshot and never create a duplicate virtual screen', async t => {
  let data = dual;
  const { render, fetch, manage, updates } = mount(t, async () => data);
  await render();
  assert.equal(button('Screen 1')?.getAttribute('aria-pressed'), 'true');
  assert.equal(button('Add virtual'), null);
  await click('Screen 1');
  assert.equal(manage.mock.callCount(), 1);
  await render(true, true);
  assert.equal(fetch.mock.callCount(), 1);
  await click('Screen 2');
  assert.deepEqual(updates, [{ displayId: 'vdd' }]);
  await render(false);
  assert.equal(button('Manage displays')?.disabled, true);
  data = { ...dual, currentId: vdd.id };
  await render();
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(button('Screen 2')?.getAttribute('aria-pressed'), 'true');
  await click('Return to primary');
  assert.deepEqual(updates.at(-1), { displayId: 'main' });
});

test('the add control requests a virtual screen only when ready and never connects an unverified peer', async t => {
  let data = single;
  const { render, updates, manage } = mount(t, async () => data);
  await render();
  await click('Add virtual display');
  assert.deepEqual(updates, [{ displayId: VIRTUAL_SECONDARY_ID }]);
  await render(false);
  const legacy = { ...dual, captureOutputId: primary.id, peerPort: 48989 };
  data = legacy;
  await render();
  assert.equal(button('Add virtual display'), null);
  assert.equal(button('Screen 2'), null);
  assert.equal(button('Open extension'), null);
  assert.equal('openPeer' in sunshine, false);
  assert.equal(manage.mock.callCount(), 0);
  await render(true, true);
  assert.match(document.body.textContent!, /This port captures a fixed display/);
  assert.equal(updates.length, 1);
});

test('unstable active targets cannot be selected and do not renumber the current screen', async t => {
  const { render, updates } = mount(t, async () => ({
    ...single, displays: [
      { ...vdd, id: 'off', active: false, number: 1 },
      { ...primary, number: 2 },
      { id: 'unstable', name: 'Fallback', number: 3, active: true, selectable: false },
    ],
  }));
  await render(true, true);
  assert.equal(button('Screen 2')?.getAttribute('aria-pressed'), 'true');
  assert.equal(button('Screen 1'), null);
  assert.equal(button('Screen 3'), null);
  assert.equal(button('Add virtual display'), null);
  const fallback = [...document.querySelectorAll('button')].find(b => b.textContent?.includes('Fallback'));
  assert.equal(fallback?.disabled, true);
  await render(false, true);
  assert.doesNotMatch(document.body.textContent!, /Fallback/);
  assert.deepEqual(updates, []);
});

test('opening the display panel retries a failed background probe without requiring another refresh', async t => {
  let failed = true;
  const { render, fetch } = mount(t, async () => {
    if (failed) throw new Error('host is starting');
    return single;
  });
  await render();
  assert.equal(fetch.mock.callCount(), 1);
  assert.equal(button('Screen 1'), null);
  failed = false;
  await render(true, true);
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(document.querySelector('[role=alert]'), null);
  assert.equal(button('Screen 1')?.getAttribute('aria-pressed'), 'true');
});

test('conflicting live and cached output types never offer a duplicate virtual display', async t => {
  let data: SunshineDisplays = {
    ...single, displays: [{ ...primary, isVirtual: false }], currentName: 'Zako HDR', currentVirtual: true,
  };
  const { render, updates } = mount(t, async () => data);
  await render(true, true);
  assert.match(button('Manage displays')!.title, /Zako HDR/);
  assert.equal(button('Add virtual display'), null);
  assert.equal(button('Screen 1'), null);
  assert.match(document.body.textContent!, /Rechecking host displays/);
  await render(false);
  data = { ...data, displays: [{ ...primary, name: 'Zako HDR', isVirtual: true }] };
  await render();
  assert.match(button('Screen 1')!.title, /Zako HDR/);
  assert.equal(button('Add virtual display'), null);
  assert.deepEqual(updates, []);
});

test('stale results cannot replace a newer single virtual screen or offer removal', async t => {
  let resolve!: (result: SunshineDisplays) => void;
  const pending = new Promise<SunshineDisplays>(done => { resolve = done; });
  let data = pending;
  const { render, fetch, updates } = mount(t, () => data);
  await render();
  await render(false);
  data = Promise.resolve({ ...dual, displays: [{ ...primary, active: false }, vdd], currentId: vdd.id });
  await render();
  await act(async () => resolve(single));
  assert.equal(fetch.mock.callCount(), 2);
  assert.match(button('Screen 1')!.title, /Zako HDR/);
  assert.equal(button('Screen 2'), null);
  assert.equal(button('Add virtual display'), null);
  assert.equal(button('Return to primary'), null);
  assert.deepEqual(updates, []);
});

test('live-only capture exposes its name and window actions without enabling display changes', async t => {
  const { render, menu, move } = mount(t, async () => ({
    ...single, currentId: vdd.id, currentName: vdd.name, currentVirtual: true,
  }));
  await render();
  const compact = button('Manage displays')!;
  assert.match(compact.title, /Zako HDR/);
  assert.equal(button('Add virtual display'), null);
  assert.equal(button('Screen 1'), null);
  await act(async () => {
    compact.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 }));
  });
  const context = document.querySelector('[role="menu"][data-native-view-occluder][data-sunshine-display-menu]');
  assert.ok(context);
  assert.match(context.textContent!, /Zako HDR/);
  assert.deepEqual(menu.mock.calls[0].arguments, [true]);
  const item = [...context.querySelectorAll<HTMLElement>('[role="menuitem"]')]
    .find(node => node.textContent === 'Move to new window');
  await act(async () => item!.click());
  assert.equal(move.mock.callCount(), 1);
  assert.deepEqual(menu.mock.calls.at(-1)!.arguments, [false]);
});
