import assert from 'node:assert/strict';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import React, { act, useState } from 'react';
import { normalizeSunshineConfig, type SunshineConfig } from '../../domain/sunshine';
import type { SunshinePanel } from './SunshineToolbar';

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

test('a fullscreen toolbar stays open during selection and preserves More while reconnecting', async t => {
  const render = mount(t);
  const noop = () => {};
  t.mock.method(sunshine, 'displays', async () => ({
    displays: [{ id: 'screen', name: 'Panel' }], scales: [100, 125], currentId: 'screen', scale: 100,
  }));
  const scale = t.mock.method(sunshine, 'displayScale', async () => ({ effective: true, restartRequired: false }));
  function Toolbar({ playing, revealed }: { playing: boolean; revealed: boolean }) {
    const [panel, setPanel] = useState<SunshinePanel>(null);
    return <SunshineToolbar
      sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
      config={normalizeSunshineConfig({})} onAudit={noop} configure={noop} displays={[]} playing={playing}
      reconfiguring={!playing} fullscreen detached={false} revealed={revealed} notice="" panel={panel}
      setPanel={setPanel} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
      onReconnect={noop} onCommand={noop} />;
  }
  await render(<Toolbar playing revealed />);
  const bar = document.querySelector<HTMLElement>('[data-section="sunshine-toolbar"]')!;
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
  await openPicker('Remote Windows scaling');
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
});

test('toolbar shortcuts update session preferences and view only preserves the original controls', async t => {
  const render = mount(t);
  const noop = () => {};
  const updates: SunshineConfig[] = [];
  const actions: string[] = [];
  t.mock.method(sunshine, 'displays', async () => ({ displays: [{ id: 'v1', name: 'Test' }], currentId: 'v1' }));
  function Toolbar({ playing }: { playing: boolean }) {
    const [panel, setPanel] = useState<SunshinePanel>(null);
    const [config, setConfig] = useState(() => normalizeSunshineConfig({}));
    return <SunshineToolbar
      sessionId="test" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: () => actions.push('lock') }}
      config={config} onAudit={noop} configure={patch => {
        updates.push(patch);
        setConfig(current => ({ ...current, ...patch }));
      }} displays={[]} playing={playing} reconfiguring={!playing} reconnectSeconds={8} onCancelReconnect={() => actions.push('cancel')}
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
  await click(toolbarButton('Screenshot'));
  await click(toolbarButton('Block AI screen reading and control'));
  await click(toolbarButton('Volume'));
  await click(document.querySelector('button[aria-label="Mute"]')!);
  assert.deepEqual(updates.at(-1), { audio: false, volume: 100 });
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="Volume"]')!.value, '0');
  await click(document.querySelector('button[aria-label="Unmute"]')!);
  assert.deepEqual(updates.at(-1), { audio: true, volume: 100 });
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="Volume"]')!.value, '100');
  await click(toolbarButton('More'));
  assert.equal(byText('Type clipboard text').disabled, true);
  assert.equal(byText('Send Ctrl+Alt+Del').disabled, true);
  assert.equal(byText('Screenshot').disabled, false);
  await click(byText('Audio settings'));
  assert.equal(document.querySelector('[aria-label="Microphone"]')?.getAttribute('aria-disabled'), 'true');
  await click(document.querySelector('button[aria-label="Back to session options"]')!);
  await click(byText('Video settings'));
  assert.ok(combo('Codec'));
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
  await toggle('Automatic bitrate', { bitrate: 25 });
  assert.equal(document.querySelector<HTMLInputElement>('input[type=number]')?.value, '25');
  await oneChange(() => click(byText('Sharp')), { quality: 'high', bitrate: 0 });
  assert.equal(document.querySelector('input[type=number]'), null);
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
    const disconnect = toolbarButton('Disconnect');
    assert.equal(disconnect.title, 'Disconnect');
    assert.equal(disconnect.previousElementSibling, toolbarButton('More'));
    await click(disconnect);
  }
  assert.deepEqual(calls, ['tab', 'detached', 'fullscreen']);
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
});
