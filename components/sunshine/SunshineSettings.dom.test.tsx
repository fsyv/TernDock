import assert from 'node:assert/strict';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import React, { act, useState } from 'react';
import { normalizeSunshineConfig, type SunshineConfig } from '../../domain/sunshine';
import type { SunshinePanel } from './SunshineToolbar';
import type { SunshineEvent } from '../../infrastructure/sunshine/bridge';

const dom = new JSDOM('<div id="root"></div><div id="portal"></div>', {
  url: 'http://localhost/', pretendToBeVisual: true,
});
for (const key of [
  'window', 'document', 'navigator', 'Element', 'HTMLElement', 'HTMLInputElement', 'HTMLSelectElement',
  'DocumentFragment', 'Node', 'NodeFilter', 'MutationObserver', 'CustomEvent', 'Event', 'KeyboardEvent',
  'MouseEvent', 'FocusEvent', 'getComputedStyle', 'localStorage', 'FormData',
] as const) {
  Object.defineProperty(globalThis, key, { value: dom.window[key], configurable: true });
}
Object.assign(globalThis, {
  IS_REACT_ACT_ENVIRONMENT: true,
  ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
  requestAnimationFrame: (fn: () => void) => setTimeout(fn, 1), cancelAnimationFrame: clearTimeout,
});
dom.window.HTMLElement.prototype.scrollIntoView = () => {};
const { createRoot } = await import('react-dom/client');
const { I18nProvider } = await import('../../application/i18n/I18nProvider');
const { PortalContainerProvider } = await import('../ui/portal-container');
const { SunshineSettings } = await import('./SunshineSettings');
const { SunshineToolbar } = await import('./SunshineToolbar');
const { sunshine } = await import('../../infrastructure/sunshine/bridge');
const portal = document.querySelector<HTMLElement>('#portal')!;

function mount(t: test.TestContext) {
  const root = createRoot(document.querySelector('#root')!);
  t.after(async () => { await act(async () => root.unmount()); });
  return async (content: React.ReactNode) => {
    await act(async () => root.render(
      <I18nProvider locale="en">
        <PortalContainerProvider container={portal}>{content}</PortalContainerProvider>
      </I18nProvider>,
    ));
  };
}

const click = async (node: HTMLElement) => { await act(async () => node.click()); };
const press = async (node: Element) => {
  await act(async () => {
    node.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, cancelable: true }));
  });
};
const tick = async () => { await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); }); };
const combo = (label: string) => document.querySelector<HTMLButtonElement>('button[role="combobox"][aria-label="' + label + '"]')!;
const byText = (name: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find(node => node.textContent?.trim() === name)!;
const toolbarButton = (name: string) => {
  const control = document.querySelector<HTMLButtonElement>('[data-section="sunshine-toolbar"] button[aria-label="' + name + '"]');
  assert.ok(control, 'missing ' + name);
  return control;
};
async function key(target: HTMLElement, key: string) {
  await act(async () => { target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })); });
}
async function openPicker(label: string) {
  const trigger = combo(label);
  assert.ok(trigger, 'missing ' + label);
  trigger.focus();
  await key(trigger, 'ArrowDown');
  await tick();
  const list = portal.querySelector<HTMLElement>('[role="listbox"][data-sunshine-select][data-native-view-occluder]');
  assert.ok(list, 'menu should open in the configured portal and exclude the native video');
  assert.match(list.className, /bg-popover/);
  assert.match(list.className, /radix-select-content-available-height/);
  return list;
}
async function choose(label: string, option: string) {
  const list = await openPicker(label);
  const item = [...list.querySelectorAll<HTMLElement>('[role="option"]')].find(node => node.textContent === option);
  assert.ok(item, 'missing ' + option);
  await click(item);
  await tick();
  assert.equal(portal.querySelector('[role="listbox"]'), null);
}

test('host settings use themed selectors, round-trip automatic display and edit custom values without saving the host', async t => {
  const render = mount(t);
  const saves = t.mock.fn();
  const updates: SunshineConfig[] = [];
  function Host() {
    const [config, setConfig] = useState<SunshineConfig>({ width: 2222, height: 1110, fps: 87, displayId: 'v:' });
    return (
      <form onSubmit={saves}>
        <SunshineSettings config={config} onChange={patch => {
          updates.push(patch);
          setConfig(old => ({ ...old, ...patch }));
        }} displays={[{ id: 'v:', name: 'Panel A' }, { id: 'other', name: 'Panel B' }]} />
      </form>
    );
  }
  await render(<Host />);
  assert.equal(combo('Resolution').textContent, '2222×1110');
  assert.equal(combo('Frame rate').textContent, '87 FPS');
  await click(byText('More settings'));
  assert.equal(combo('Remote display').textContent, 'Panel A');
  await choose('Remote display', 'Auto');
  assert.deepEqual(updates.at(-1), { displayId: '' });
  await choose('Remote display', 'Panel A');
  assert.deepEqual(updates.at(-1), { displayId: 'v:' });
  await choose('Resolution', '2560×1440');
  assert.deepEqual(updates.at(-1), { resolution: 'fixed', width: 2560, height: 1440 });
  await choose('Frame rate', 'Custom…');
  const rate = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="rate"]')!;
  assert.equal(document.activeElement, rate);
  rate.value = '75';
  await click(byText('Apply'));
  await tick();
  assert.deepEqual(updates.at(-1), { fps: 75, followRefresh: false });
  assert.equal(document.activeElement, combo('Frame rate'));
  assert.equal(combo('Frame rate').textContent, '75 FPS');
  assert.equal(saves.mock.callCount(), 0);
  await choose('Resolution', 'Custom…');
  const width = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="width"]')!;
  const height = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="height"]')!;
  assert.equal(document.activeElement, width);
  width.value = '2304';
  height.value = '1296';
  await click(byText('Apply'));
  await tick();
  assert.deepEqual(updates.at(-1), { resolution: 'fixed', width: 2304, height: 1296 });
  assert.equal(combo('Resolution').textContent, '2304×1296');
  assert.equal(saves.mock.callCount(), 0);
  await choose('Codec', 'HEVC');
  assert.deepEqual(updates.at(-1), { codec: 'hevc' });
});

test('host display selection preserves an inactive saved screen but cannot newly select it', async t => {
  const render = mount(t);
  const updates: SunshineConfig[] = [];
  function Host() {
    const [config, setConfig] = useState<SunshineConfig>({ displayId: 'inactive' });
    return <SunshineSettings config={config} onChange={patch => {
      updates.push(patch);
      setConfig(old => ({ ...old, ...patch }));
    }} vddState="ready" displays={[
      { id: 'inactive', name: 'Dock', active: false },
      { id: 'active-fallback', name: 'Fallback', active: true, selectable: false },
      { id: 'virtual', name: 'Zako HDR', isVirtual: true, active: true },
      { id: 'current', name: 'Desktop', active: true },
    ]} />;
  }
  await render(<Host />);
  await click(byText('More settings'));
  assert.equal(combo('Remote display').textContent, 'Dock (inactive)');
  assert.deepEqual(updates, []);
  await choose('Remote display', 'Auto');
  assert.deepEqual(updates, [{ displayId: '' }]);
  const list = await openPicker('Remote display');
  assert.match(list.textContent!, /Desktop/);
  assert.match(list.textContent!, /Zako HDR/);
  assert.doesNotMatch(list.textContent!, /Dock|Fallback|Virtual secondary display/);
  await key(list, 'Escape');
  await tick();
});

test('Windows player clicks return input to the video after closing a session panel', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const listeners = new Set<(event: SunshineEvent) => void>();
  t.mock.method(sunshine, 'subscribe', (_id: string, cb: (event: SunshineEvent) => void) => {
    listeners.add(cb);
    return () => listeners.delete(cb);
  });
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'displays', async () => ({ displays: [] }));
  const layouts = t.mock.method(sunshine, 'layout', async () => {});
  const fullscreen = t.mock.method(sunshine, 'fullscreen', async () => {});
  const latestLayout = () => layouts.mock.calls.at(-1)?.arguments[1];
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  const emit = async (type: SunshineEvent['type']) => act(async () => {
    for (const cb of listeners) cb({ type, sessionId: 'video', hostId: 'pc' });
  });
  await render(<SunshinePane sessionId="video" isVisible isFocused resumeExisting onCloseSession={() => {}}
    host={{ id: 'pc', label: 'PC', hostname: 'pc.invalid', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [] }} />);
  await emit('ready');
  assert.equal(latestLayout()?.focused, true);
  for (const label of ['Volume', 'Clipboard', 'More']) {
    await click(toolbarButton(label));
    assert.equal(latestLayout()?.visible, true);
    assert.equal(latestLayout()?.focused, false);
    assert.equal(toolbarButton(label).getAttribute('aria-expanded'), 'true');
    await emit('focus');
    assert.equal(toolbarButton(label).getAttribute('aria-expanded'), 'false');
    assert.equal(latestLayout()?.focused, true);
  }
  await click(toolbarButton('More'));
  await key(document.activeElement as HTMLElement, 'Escape');
  assert.equal(latestLayout()?.focused, true);
  await click(toolbarButton('Volume'));
  t.mock.method(document, 'hasFocus', () => false);
  window.dispatchEvent(new Event('blur'));
  await tick();
  assert.equal(toolbarButton('Volume').getAttribute('aria-expanded'), 'false');
  assert.equal(latestLayout()?.focused, true);
  await click(toolbarButton('Fullscreen'));
  await click(toolbarButton('Volume'));
  await key(document.activeElement as HTMLElement, 'Escape');
  assert.equal(toolbarButton('Volume').getAttribute('aria-expanded'), 'false');
  for (const code of ['Escape', 'F8', 'F11']) {
    const event = new KeyboardEvent('keydown', { key: code, code, bubbles: true, cancelable: true });
    await act(async () => { document.body.dispatchEvent(event); });
    assert.equal(event.defaultPrevented, false);
    assert.equal(toolbarButton('More').getAttribute('aria-expanded'), 'false');
  }
  assert.deepEqual(fullscreen.mock.calls.map(c => c.arguments[1]), [true]);
  await click(toolbarButton('Exit fullscreen'));
  assert.deepEqual(fullscreen.mock.calls.map(c => c.arguments[1]), [true, false]);
});

test('macOS cannot refocus the remote desktop behind a rebuild confirmation', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  const render = mount(t);
  const listeners = new Set<(event: SunshineEvent) => void>();
  t.mock.method(sunshine, 'subscribe', (_id: string, cb: (event: SunshineEvent) => void) => {
    listeners.add(cb);
    return () => listeners.delete(cb);
  });
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'displays', async () => ({ displays: [] }));
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  const input = t.mock.method(sunshine, 'manualInput', async () => {});
  const command = t.mock.method(sunshine, 'command', async () => {});
  await render(<SunshinePane sessionId="repair" isVisible isFocused resumeExisting onCloseSession={() => {}}
    host={{ id: 'pc', label: 'PC', hostname: 'pc.invalid', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [] }} />);
  await act(async () => {
    for (const cb of listeners) {
      cb({ type: 'ready', sessionId: 'repair', hostId: 'pc' });
      cb({ type: 'stats', sessionId: 'repair', hostId: 'pc', blackDesktop: true });
    }
  });
  const surface = document.querySelector('[data-section="sunshine-video"]')!;
  assert.ok(surface.querySelector('textarea'));
  await click(byText('Rebuild desktop stream'));
  assert.ok(byText('Confirm rebuild'));
  await press(surface);
  assert.equal(input.mock.callCount(), 0);
  assert.equal(surface.querySelector('textarea'), null);
  await key(document.body, 'Escape');
  assert.equal(command.mock.callCount(), 0);
  assert.ok(surface.querySelector('textarea'));
  assert.ok(byText('Rebuild desktop stream'));
});

test('a detached player follows native fullscreen and exits it before returning to the tab', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  let nativeChange: (active: boolean) => void = () => assert.fail('missing native window listener');
  Object.defineProperty(dom.window, 'netcatty', { configurable: true, value: {
    onWindowFullScreenChanged: (cb: typeof nativeChange) => { nativeChange = cb; return () => {}; },
  } });
  t.after(() => { Reflect.deleteProperty(dom.window, 'netcatty'); });
  const render = mount(t);
  const listeners = new Set<(event: SunshineEvent) => void>();
  t.mock.method(sunshine, 'subscribe', (_id: string, cb: (event: SunshineEvent) => void) => {
    listeners.add(cb);
    return () => listeners.delete(cb);
  });
  const calls: string[] = [];
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'displays', async () => ({ displays: [] }));
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(sunshine, 'fullscreen', async (_id: string, enabled: boolean) => { calls.push(String(enabled)); });
  t.mock.method(sunshine, 'reattach', async (id: string) => { calls.push(id); });
  await render(<SunshinePane sessionId="popup" isVisible isFocused detached onCloseSession={() => {}}
    host={{ id: 'pc', label: 'PC', hostname: 'pc.invalid', username: '', port: 22, protocol: 'sunshine', os: 'windows', tags: [] }} />);
  await act(async () => { for (const cb of listeners) cb({ type: 'ready', sessionId: 'popup', hostId: 'pc' }); });
  await act(async () => nativeChange(true));
  toolbarButton('Exit fullscreen');
  await act(async () => nativeChange(false));
  toolbarButton('Fullscreen');
  assert.deepEqual(calls, [], 'do not echo native transitions back to AppKit');
  await act(async () => nativeChange(true));
  await click(toolbarButton('More'));
  await click(byText('Return to main window'));
  assert.deepEqual(calls, ['false', 'popup']);
});

test('a fullscreen toolbar stays open during selection and preserves More while reconnecting', async t => {
  const render = mount(t);
  const noop = () => {};
  t.mock.method(sunshine, 'displays', async () => ({
    displays: [{ id: 'screen', name: 'Panel' }], scales: [100, 125], currentId: 'screen', scale: 100,
  }));
  const scale = t.mock.method(sunshine, 'displayScale', async () => ({ effective: true, restartRequired: false }));
  function Toolbar({ playing, revealed }: { playing: boolean; revealed: boolean }) {
    const [panel, setPanel] = useState<SunshinePanel>(null);
    const [prefs, setPrefs] = useState<SunshineConfig>({});
    return <SunshineToolbar
      sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
      config={normalizeSunshineConfig(prefs)} onAudit={noop} configure={setPrefs} displays={[]} playing={playing}
      reconfiguring={!playing} fullscreen detached={false} revealed={revealed} notice="" panel={panel}
      setPanel={setPanel} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
      onReconnect={noop} onCommand={noop} />;
  }
  await render(<Toolbar playing revealed />);
  const bar = document.querySelector<HTMLElement>('[data-section="sunshine-toolbar"]')!;
  await click(toolbarButton('Pin toolbar'));
  await render(<Toolbar playing revealed={false} />);
  assert.notEqual(bar.style.display, 'none');
  await click(toolbarButton('Auto-hide toolbar'));
  assert.equal(bar.style.display, 'none');
  await render(<Toolbar playing revealed />);
  Object.defineProperties(bar, { offsetTop: { value: 8 }, offsetHeight: { value: 74 } });
  const list = await openPicker('Resolution');
  await render(<Toolbar playing revealed={false} />);
  assert.notEqual(bar.style.display, 'none');
  await render(<Toolbar playing revealed />);
  await key(list, 'Escape');
  await tick();
  assert.equal(portal.querySelector('[role="listbox"]'), null);
  assert.equal(document.activeElement, combo('Resolution'));
  await click(byText('More'));
  const more = document.querySelector<HTMLElement>('section[aria-label="More"]')!;
  assert.equal(more.style.top, '88px');
  assert.ok(byText('Advanced settings'));
  more.scrollTop = 168;
  await render(<Toolbar playing={false} revealed={false} />);
  assert.equal(document.querySelector('section[aria-label="More"]'), more);
  assert.equal(more.scrollTop, 168);
  assert.equal(byText('Screenshot').disabled, true);
  assert.equal(combo('Resolution').disabled, true);
  assert.equal(combo('Frame rate').disabled, true);
  assert.equal(toolbarButton('View only').disabled, true);
  assert.equal(byText('Disconnect').disabled, false);
  await render(<Toolbar playing revealed />);
  assert.equal(more.scrollTop, 168);
  assert.equal(byText('Screenshot').disabled, false);
  await click(byText('Displays and scaling'));
  const scalingMenu = await openPicker('Remote Windows scaling');
  await press(scalingMenu);
  assert.ok(document.querySelector('section[aria-label="Displays and scaling"]'));
  await render(<Toolbar playing={false} revealed />);
  assert.equal(portal.querySelector('[role="listbox"]'), null);
  assert.equal(document.querySelector('[aria-label="Remote Windows scaling"]'), null);
  await render(<Toolbar playing revealed />);
  await choose('Remote Windows scaling', '125%');
  assert.deepEqual(scale.mock.calls[0].arguments, ['test', 'screen', 125]);
  await click(document.querySelector('button[aria-label="Back to session options"]')!);
  assert.equal(document.querySelector('section[aria-label="More"]')?.scrollTop, 0);
  await click(byText('Advanced settings'));
  assert.ok(combo('Open next time in'));
  assert.ok(document.querySelector('section[aria-label="Advanced settings"] [aria-label="Scaling"]'));
  await openPicker('Open next time in');
  assert.ok(portal.querySelector('[role="listbox"]'));
  await render(<Toolbar playing={false} revealed />);
  assert.equal(!!portal.querySelector('[role="listbox"]'), false, 'advanced popups must close on reconnect');
  assert.ok(document.querySelector('section[aria-label="Advanced settings"]'));
  await render(<Toolbar playing revealed />);
  const reopened = await openPicker('Open next time in');
  await key(reopened, 'Escape');
  await tick();
  await press(document.body);
  assert.equal(document.querySelector('section[aria-label="Advanced settings"]'), null);
});

test('toolbar shortcuts update session preferences and view only preserves the original controls', async t => {
  const render = mount(t);
  const noop = () => {};
  const updates: SunshineConfig[] = [];
  const actions: string[] = [];
  t.mock.method(sunshine, 'displays', async () => ({ displays: [{ id: 'v1', name: 'Test' }], currentId: 'v1' }));
  function Toolbar({ playing, mac = false }: { playing: boolean; mac?: boolean }) {
    const [panel, setPanel] = useState<SunshinePanel>(null);
    const [config, setConfig] = useState(() => normalizeSunshineConfig({}));
    return <SunshineToolbar
      sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: () => actions.push('lock') }}
      config={config} onAudit={noop} configure={patch => {
        updates.push(patch);
        setConfig(current => ({ ...current, ...patch }));
      }} displays={[]} playing={playing} reconfiguring={!playing} reconnectSeconds={8} onCancelReconnect={() => actions.push('cancel')}
      stats={{ sessionId: 'test', hostId: 'host', type: 'stats', audioOutput: { device: 'USB Headset', state: 'playing' },
        ...(mac ? { decodedFps: 26.2, submittedFps: 0 } : { receivedFps: 60, fps: 59 }),
        bitrate: 30, targetBitrate: 45, hostMaxBitrate: 60, requestedBitrate: 125 }}
      fullscreen detached={false} revealed={playing} notice="" panel={panel}
      setPanel={setPanel} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
      onReconnect={noop} onCommand={name => actions.push(name)} />;
  }
  await render(<Toolbar playing />);
  await choose('Scaling', 'Actual size');
  await click(toolbarButton('Game controls'));
  await click(toolbarButton('Clipboard'));
  await click(document.querySelector<HTMLElement>('[role="switch"][aria-label="Sync clipboard"]')!);
  await click(byText('Type clipboard text'));
  await click(toolbarButton('View only'));
  assert.deepEqual(updates, [
    { scaling: 'original' }, { gameMode: true, lockMouse: true, remoteKeys: true },
    { clipboard: false }, { viewOnly: true },
  ]);
  assert.equal(toolbarButton('View only').getAttribute('aria-pressed'), 'true');
  assert.equal(toolbarButton('Clipboard').disabled, true);
  assert.equal(toolbarButton('Game controls').disabled, true);
  await click(toolbarButton('Statistics'));
  const numbers = document.querySelector('[aria-label="Hide statistics"]')!.textContent!;
  assert.match(numbers, /Actual 30.0 Mbps/);
  assert.match(numbers, /Target 45.0 Mbps/);
  assert.match(numbers, /Host cap 60.0 Mbps/);
  assert.match(numbers, /Received 60\.0 FPSDisplayed 59\.0 FPS/);
  await render(<Toolbar playing mac />);
  const macStats = document.querySelector('[aria-label="Hide statistics"]')!.textContent!;
  assert.match(macStats, /Decoded 26\.2 FPSSubmitted 0\.0 FPS/);
  assert.doesNotMatch(macStats, /Displayed/);
  await click(toolbarButton('Screenshot'));
  await click(toolbarButton('Block AI screen reading and control'));
  await click(toolbarButton('Volume'));
  const video = document.createElement('div');
  video.dataset.section = 'sunshine-video';
  document.body.append(video);
  t.after(() => video.remove());
  const remoteClick = t.mock.fn();
  video.addEventListener('pointerdown', remoteClick);
  await press(document.querySelector('input[aria-label="Volume"]')!);
  assert.match(document.querySelector('section[aria-label="Volume"]')!.textContent!, /USB Headset.*Playing audio/);
  await press(video);
  assert.equal(document.querySelector('section[aria-label="Volume"]'), null);
  assert.equal(remoteClick.mock.callCount(), 0);
  await press(video);
  assert.equal(remoteClick.mock.callCount(), 1);
  await click(toolbarButton('Volume'));
  await press(toolbarButton('Volume'));
  await click(toolbarButton('Volume'));
  assert.equal(toolbarButton('Volume').getAttribute('aria-expanded'), 'false');
  await click(toolbarButton('Volume'));
  await click(document.querySelector('button[aria-label="Mute"]')!);
  assert.match(document.querySelector('section[aria-label="Volume"]')!.textContent!, /Muted/);
  assert.deepEqual(updates.at(-1), { audio: false, volume: 100 });
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="Volume"]')!.value, '0');
  await click(document.querySelector('button[aria-label="Unmute"]')!);
  assert.deepEqual(updates.at(-1), { audio: true, volume: 100 });
  const volume = document.querySelector<HTMLInputElement>('input[aria-label="Volume"]')!;
  assert.equal(volume.value, '100');
  for (const level of ['17', '0']) {
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(volume, level);
      volume.dispatchEvent(new Event('input', { bubbles: true }));
    });
  }
  await click(document.querySelector('button[aria-label="Unmute"]')!);
  assert.equal(volume.value, '17', 'unmute should not jump to 50% after sliding to zero');
  await click(toolbarButton('More'));
  assert.equal(byText('Type clipboard text').disabled, true);
  assert.equal(byText('Send Ctrl+Alt+Del').disabled, true);
  assert.equal(byText('Screenshot').disabled, false);
  await click(byText('Audio settings'));
  assert.equal(document.querySelector('[aria-label="Microphone"]')?.getAttribute('aria-disabled'), 'true');
  await click(document.querySelector('button[aria-label="Back to session options"]')!);
  await click(byText('Video settings'));
  assert.ok(combo('Codec'));
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="Bitrate (Mbps)"]')?.value, '125');
  assert.match(document.body.textContent!, /Host bitrate limit 60 Mbps/);
  await click(document.querySelector('button[aria-label="Back to session options"]')!);
  await click(byText('Input settings'));
  for (const label of ['Game controls', 'Lock mouse', 'Forward system shortcuts', 'Gamepad', 'Sync clipboard']) {
    assert.equal(document.querySelector('[role="switch"][aria-label="' + label + '"]')?.getAttribute('aria-disabled'), 'true');
  }
  await click(toolbarButton('View only'));
  assert.equal(toolbarButton('Game controls').getAttribute('aria-pressed'), 'true');
  assert.equal(toolbarButton('Clipboard').disabled, false);
  await click(toolbarButton('More'));
  await render(<Toolbar playing={false} />);
  const bar = document.querySelector<HTMLElement>('[data-section="sunshine-toolbar"]')!;
  assert.notEqual(bar.style.display, 'none');
  assert.match(bar.textContent ?? '', /Reconnecting.*8 s/);
  assert.equal(bar.querySelector('button[aria-label="Disconnect"]'), null);
  await click(toolbarButton('Cancel reconnect'));
  assert.deepEqual(actions, ['paste', 'screenshot', 'lock', 'cancel']);
});

test('an in-place reconnect discards a USB confirmation and refreshes folder permissions', async t => {
  const render = mount(t);
  const noop = () => {};
  const calls: string[] = [];
  let generation = 1;
  t.mock.method(sunshine, 'displays', async () => ({ displays: [{ id: 'v1', name: 'Test' }], currentId: 'v1' }));
  Object.assign(dom.window, { __TAURI__: { core: { invoke: async (_: string, { action }: { action: string }) => {
    calls.push(action);
    if (action === 'usbStatus') return { local: 'ready', host: 'ready', links: [], devices: [
      { busId: '1-2', deviceId: String(generation), name: 'Printer ' + generation, state: 'ready' },
    ] };
    if (action === 'folderList') return { entries: [{ kind: 'mapping', name: 'Share ' + generation, id: String(generation) }] };
    throw new Error('Unexpected action ' + action);
  } } } });
  t.after(() => { Reflect.deleteProperty(dom.window, '__TAURI__'); });
  const show = (panel: SunshinePanel, playing: boolean) => render(<SunshineToolbar
    sessionId="same" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    config={normalizeSunshineConfig({})} onAudit={noop} configure={noop} displays={[]} playing={playing}
    reconfiguring={!playing} fullscreen={false} detached={false} revealed notice="" panel={panel}
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
    onReconnect={noop} onCommand={noop} />);
  await show('usb', true);
  await click(byText('Map'));
  assert.ok(byText('Confirm mapping'));
  await show('usb', false);
  assert.equal(byText('Confirm mapping'), undefined);
  generation++;
  await show('usb', true);
  assert.equal(byText('Confirm mapping'), undefined);
  assert.match(document.body.textContent!, /Printer 2/);
  await show('folders', true);
  assert.ok(byText('Share 2'));
  await show('folders', false);
  assert.equal(byText('Share 2'), undefined);
  generation++;
  await show('folders', true);
  assert.ok(byText('Share 3'));
  assert.deepEqual(calls, ['usbStatus', 'usbStatus', 'folderList', 'folderList']);
});

test('each in-session setting issues one update, including dependent controls and explicit reset', async t => {
  const render = mount(t);
  const changes: SunshineConfig[] = [];
  function Session() {
    const [config, setConfig] = useState<SunshineConfig>({
      enabled: true, port: 48789, defaultConnect: true, resolution: 'fixed', width: 1920, height: 1080,
    });
    return <SunshineSettings section="advanced" inSession config={config} onChange={patch => {
      changes.push(patch);
      setConfig(previous => ({ ...previous, ...patch }));
    }} />;
  }
  await render(<Session />);
  const oneChange = async (action: () => Promise<void>, expected: SunshineConfig) => {
    const before = changes.length;
    await action();
    assert.deepEqual(changes.slice(before), [expected]);
  };
  const toggle = (label: string, expected: SunshineConfig) => oneChange(async () => {
    const field = [...document.querySelectorAll('label')].find(el => el.textContent?.trim() === label);
    const control = field?.querySelector<HTMLElement>('[role=switch]');
    assert.ok(control, label);
    await click(control);
  }, expected);
  await toggle('Game controls', { gameMode: true, lockMouse: true, remoteKeys: true });
  await toggle('Lock mouse', { lockMouse: false });
  await toggle('Forward system shortcuts', { remoteKeys: false });
  await toggle('Vibration', { rumble: false });
  await toggle('Gamepad', { gamepad: false });
  assert.equal(document.querySelector('[aria-label="Vibration"]'), null);
  await toggle('Sync clipboard', { clipboard: false });
  await oneChange(() => choose('Open next time in', 'Window'), { openMode: 'window' });
  await oneChange(() => choose('Scaling', 'Stretch'), { scaling: 'stretch' });
  await toggle('Remember window position', { rememberWindow: false });
  await toggle('Pin toolbar in detached window', { windowToolbarPinned: true });
  await toggle('Pin toolbar in fullscreen', { toolbarPinned: true });
  await toggle('Automatic bitrate', { bitrate: 20 });
  const rate = document.querySelector<HTMLInputElement>('input[aria-label="Bitrate (Mbps)"]')!;
  assert.equal(rate.value, '20');
  await oneChange(() => click(byText('Sharp')), { quality: 'high', bitrate: 0 });
  assert.equal(rate.value, '30');
  await oneChange(async () => {
    rate.focus();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(rate, '150');
      rate.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await key(rate, 'Enter');
  }, { bitrate: 150 });
  assert.equal(document.querySelector('[aria-label="Automatic bitrate"]')?.getAttribute('aria-checked'), 'false');
  await oneChange(() => choose('Codec', 'HEVC'), { codec: 'hevc' });
  await toggle('HDR', { hdr: true, chroma444: false });
  await toggle('4:4:4 color', { chroma444: true, hdr: false });
  await toggle('Hardware decoding', { hardware: false });
  assert.equal(document.querySelector('[aria-label="HDR"]')?.getAttribute('aria-disabled'), 'true');
  await toggle('Play remote audio', { audio: false });
  assert.equal(document.querySelector('input[type=range]'), null);
  await toggle('Also play on host', { hostAudio: true });
  await toggle('Microphone', { microphone: true });
  await toggle('Auto reconnect', { autoReconnect: false });
  await toggle('Show statistics', { statistics: true });
  await oneChange(() => click(byText('Reset streaming settings for this host')),
    normalizeSunshineConfig({ enabled: true, port: 48789, defaultConnect: true }));
});

test('Sunshine disconnects directly from the toolbar in a tab, detached window and fullscreen', async t => {
  const render = mount(t);
  const noop = () => {};
  const calls: string[] = [];
  for (const mode of ['tab', 'detached', 'fullscreen']) {
    await render(<SunshineToolbar
      sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
      config={normalizeSunshineConfig({})} onAudit={noop} configure={noop} displays={[]} playing
      fullscreen={mode === 'fullscreen'} detached={mode === 'detached'} revealed notice="" panel={null}
      setPanel={() => calls.push('panel')} onHover={noop} onFullscreen={noop} onMove={noop}
      onClose={() => calls.push(mode)} onReconnect={noop} onCommand={noop} />);
    const label = mode === 'detached' ? 'Close window and disconnect' : 'Disconnect';
    const disconnect = toolbarButton(label);
    assert.equal(disconnect.title, label);
    if (mode !== 'detached') assert.equal(disconnect.previousElementSibling, toolbarButton('More'));
    await click(disconnect);
  }
  assert.deepEqual(calls, ['tab', 'detached', 'fullscreen']);
});

test('borderless player keeps its window controls during recovery and pins each mode independently', async t => {
  const render = mount(t);
  const noop = () => {};
  const actions: string[] = [];
  let changed = (_maximized: boolean) => {};
  const bridge = {
    sunshineWebInput: false,
    windowMinimize: () => actions.push('min'),
    windowMaximize: () => actions.push('max'),
    onWindowMaximizeChanged: (cb: typeof changed) => { changed = cb; return noop; },
  };
  Object.defineProperty(dom.window, 'netcatty', { value: bridge, configurable: true });
  t.after(() => { Reflect.deleteProperty(dom.window, 'netcatty'); });
  const prefs: SunshineConfig = {};
  const show = (playing: boolean, fullscreen: boolean, revealed: boolean) => render(<SunshineToolbar
    sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    config={normalizeSunshineConfig(prefs)} onAudit={noop} configure={patch => Object.assign(prefs, patch)}
    displays={[]} playing={playing} fullscreen={fullscreen} detached revealed={revealed} notice="" panel={null}
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={() => actions.push('close')}
    onReconnect={noop} onCommand={noop} />);
  const controls = () => [...document.querySelectorAll<HTMLButtonElement>('[data-sunshine-window-controls] button')];
  await show(false, false, false);
  assert.deepEqual(controls().map(b => b.title), ['Minimize', 'Maximize', 'Close window and disconnect']);
  await click(controls()[0]);
  await click(controls()[1]);
  await act(async () => changed(true));
  assert.equal(controls()[1].title, 'Restore window');
  await click(controls()[2]);
  assert.deepEqual(actions, ['min', 'max', 'close']);
  await show(true, false, true);
  const bar = document.querySelector<HTMLElement>('[data-section="sunshine-toolbar"]')!;
  assert.ok(bar.classList.contains('app-drag') && bar.classList.contains('absolute'));
  await click(toolbarButton('Pin toolbar'));
  assert.deepEqual(prefs, { windowToolbarPinned: true });
  await show(true, false, false);
  assert.notEqual(bar.style.display, 'none');
  await show(true, true, false);
  assert.equal(bar.style.display, 'none');
  assert.equal(controls().length, 0);
  bridge.sunshineWebInput = true;
  await show(true, false, true);
  assert.deepEqual(controls().map(b => b.title), ['Close window and disconnect', 'Minimize', 'Maximize']);
  await click(toolbarButton('Auto-hide toolbar'));
  await show(true, false, false);
  assert.equal(bar.style.display, 'none');
});

test('More routes each action once without invoking real clipboard, secure desktop or file operations', async t => {
  const render = mount(t);
  const calls: string[] = [];
  const record = (name: string) => () => { calls.push(name); };
  const toolbar = () => <SunshineToolbar
    sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: record('lock') }}
    config={normalizeSunshineConfig({})} onAudit={record('audit')} configure={record('configure')} displays={[]} playing
    reconfiguring={false} fullscreen={false} detached={false} revealed notice="" panel="settings"
    setPanel={panel => { calls.push(String(panel)); }} onHover={() => {}} onFullscreen={record('fullscreen')}
    onMove={record('move')} onClose={record('close')} onReconnect={record('reconnect')} onCommand={name => { calls.push(name); }} />;
  await render(toolbar());
  for (const label of ['Move to new window', 'Displays and scaling', 'Folder mapping', 'USB devices', 'AI activity',
    'Release input', 'Send Ctrl+Alt+Del', 'Type clipboard text', 'Screenshot', 'Reconnect', 'Disconnect']) {
    const button = [...document.querySelectorAll('button')].find(node => node.textContent?.trim().startsWith(label));
    assert.ok(button, label);
    await click(button);
  }
  assert.deepEqual(calls, ['move', 'displays', 'folders', 'usb', 'audit', 'release', 'ctrlAltDel', 'paste', 'screenshot', 'reconnect', 'close']);

  Object.defineProperty(dom.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(dom.window, 'netcatty'); });
  await render(toolbar());
  assert.doesNotMatch(document.body.textContent!, /USB devices/);
  assert.match(document.body.textContent!, /Folder mapping/);
  assert.match(document.body.textContent!, /Ctrl\+Option\+Shift/);
});
