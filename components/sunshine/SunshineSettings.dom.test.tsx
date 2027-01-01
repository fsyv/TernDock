import assert from 'node:assert/strict';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import React, { act, useState } from 'react';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { extraGrant } from '../../domain/nativeGrants';
import { normalizeStreamPreferences, normalizeSunshineConfig, type SunshineConfig } from '../../domain/sunshine';
import type { SunshinePanel } from './SunshineToolbar';
import type { SunshineEvent } from '../../infrastructure/sunshine/bridge';
import type { Host, TerminalSession } from '../../domain/models';
import type { AppSessionRuntime, AppVaultRuntime } from '../../application/state/appRuntimeBridge';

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

test('a rejected pairing offers one recovery action, without starting another PIN or stream', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  t.mock.method(sunshine, 'subscribe', () => () => {});
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(sunshine, 'probe', async () => ({
    name: 'PC', paired: false, pairingRejected: true, displays: [],
  }));
  const start = t.mock.method(sunshine, 'start', async () => {});
  const pair = t.mock.method(sunshine, 'pair', async () => {});
  await render(<SunshinePane sessionId="expired" isVisible isFocused onCloseSession={() => {}}
    host={{ id: 'pc', label: 'PC', hostname: 'pc.invalid', username: '', protocol: 'sunshine', os: 'windows', tags: [] }} />);
  assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /Sunshine is online/);
  assert.ok(byText('Pair again'));
  assert.equal(byText('Reconnect'), undefined);
  assert.equal(byText('Remote apps'), undefined);
  assert.equal(start.mock.callCount(), 0);
  assert.equal(pair.mock.callCount(), 0);
});
const clipboardDirection = (label: 'To host' | 'To viewer') =>
  document.querySelector<HTMLInputElement>('input[type="checkbox"][aria-label="Clipboard text · ' + label + '"]');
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

test('native desktop reports the received size without overwriting the host limit', async t => {
  const render = mount(t);
  const updates: SunshineConfig[] = [];
  const show = (receivedSize?: string) => render(<SunshineSettings section="display" inSession
    native={{ input: false, sound: false, assistant: false, gamepad: false }}
    config={{ resolution: 'fixed', width: 1920, height: 1080 }} receivedSize={receivedSize}
    onChange={patch => updates.push(patch)} />);
  await show();
  assert.equal(combo('Resolution').textContent, '1920×1080');
  await show('1396×826');
  assert.equal(combo('Resolution').textContent, '1396×826');
  assert.match(combo('Resolution').title, /selected limit is 1920×1080/);
  assert.deepEqual(updates, []);
  await choose('Resolution', '1280×720');
  assert.deepEqual(updates, [{ resolution: 'fixed', width: 1280, height: 720 }]);
  await show('1920×1080');
  assert.equal(combo('Resolution').textContent, '1920×1080');
  assert.equal(combo('Resolution').title, '');
});

test('native custom modes never submit a profile which could terminate a sibling view', async t => {
  const render = mount(t);
  const updates: SunshineConfig[] = [];
  await render(<SunshineSettings section="display" inSession
    native={{ input: true, sound: true, assistant: false, gamepad: false }}
    config={{ resolution: 'remote', followRefresh: true }} receivedSize="3840×2160" requestedFps={144}
    onChange={patch => updates.push(patch)} />);
  assert.equal(combo('Resolution').textContent, '3840×2160');
  assert.match(combo('Resolution').title, /Remote screen/);
  assert.equal(combo('Frame rate').textContent, '144 FPS');
  await choose('Resolution', 'Custom…');
  const width = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="width"]')!;
  const height = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="height"]')!;
  width.value = height.value = '8192';
  await click(byText('Apply'));
  assert.match(document.querySelector('[data-sunshine-custom] [role="alert"]')!.textContent!, /pixel limit/);
  assert.deepEqual(updates, []);
  height.value = '4096';
  await click(byText('Apply'));
  await tick();
  assert.deepEqual(updates, [{ resolution: 'fixed', width: 8192, height: 4096 }]);
  await choose('Frame rate', 'Custom…');
  const rate = document.querySelector<HTMLInputElement>('[data-sunshine-custom] input[name="rate"]')!;
  assert.equal(rate.max, '240');
  rate.value = '241';
  assert.equal(rate.validity.rangeOverflow, true);
});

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

test('native picture settings separate the requested codec and color from the latest decoded format', async t => {
  const render = mount(t);
  const edits = t.mock.fn();
  const show = (config: SunshineConfig, activeFormat?: Partial<SunshineEvent>) => render(
    <SunshineSettings inSession section="advanced" group="video" config={config} activeFormat={activeFormat}
      native={{ input: true, sound: true, assistant: false, gamepad: false }}
      onChange={edits} />);
  const sample = { codec: 'HEVC', hardware: true, hdr: false, chroma444: false };
  const requested = { codec: 'av1', hdr: true, hardware: true } as const;
  const format = () => document.querySelector('[role="status"]')!.textContent!;
  await show(requested);
  assert.match(format(), /Checking/);
  await show(requested, sample);
  assert.equal(combo('Codec').textContent, 'AV1');
  assert.match(format(), /Preferred AV1 · HDR/);
  assert.match(document.body.textContent!, /Turning one on turns the other off/);
  assert.match(format(), /Current HEVC · GPU · SDR · 4:2:0/);
  assert.match(format(), /host encoder/);
  await show({ codec: 'hevc', chroma444: true }, sample);
  assert.match(format(), /Preferred HEVC · SDR · 4:4:4/);
  assert.match(format(), /compatible format/);
  await show(requested, { ...sample, codec: 'H.264', decoderFallback: true });
  assert.match(format(), /local decoder/);
  assert.doesNotMatch(format(), /host encoder/);
  await show({ codec: 'auto' }, sample);
  assert.doesNotMatch(format(), /compatible format/);
  await show({ codec: 'auto' }, { codec: 'HEVC' });
  assert.doesNotMatch(format().split('Current')[1], /GPU|CPU|4:2:0|SDR/);
  assert.equal(edits.mock.callCount(), 0);
});

test('macOS Sunshine exposes vibration only with actuator support and respects view only', async t => {
  const render = mount(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'Gamepad');
  t.after(() => {
    Reflect.deleteProperty(window, 'netcatty');
    if (previous) Object.defineProperty(globalThis, 'Gamepad', previous);
    else Reflect.deleteProperty(globalThis, 'Gamepad');
  });
  class Controller {}
  Object.defineProperty(globalThis, 'Gamepad', { value: Controller, configurable: true });
  const changes: SunshineConfig[] = [];
  const show = (viewOnly: boolean) => render(<SunshineSettings inSession section="advanced" group="input"
    config={{ gamepad: true, viewOnly }} onChange={patch => changes.push(patch)} />);
  const vibration = () => document.querySelector<HTMLElement>('[aria-label="Vibration"]');
  await show(false);
  assert.equal(vibration(), null);
  assert.match(document.body.textContent!, /vibration is unavailable/);
  Object.defineProperty(Controller.prototype, 'vibrationActuator', { value: null });
  await show(false);
  await click(vibration()!);
  assert.deepEqual(changes, [{ rumble: false }]);
  await show(true);
  assert.equal(vibration()?.getAttribute('aria-disabled'), 'true');
});

test('macOS offers AV1 only for a hardware-capable native player', async t => {
  const render = mount(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true, nativeAv1: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  const edits: SunshineConfig[] = [];
  const show = (hardware: boolean) => render(<SunshineSettings inSession section="advanced" group="video"
    config={{ codec: 'auto', hardware }} native={{ input: true, sound: true, assistant: false, gamepad: false }}
    onChange={patch => edits.push(patch)} />);
  await show(true);
  await choose('Codec', 'AV1');
  assert.deepEqual(edits, [{ codec: 'av1' }]);
  await show(false);
  assert.doesNotMatch((await openPicker('Codec')).textContent!, /AV1/);
});

test('macOS without hardware AV1 exposes HEVC and keeps incompatible formats unavailable', async t => {
  const render = mount(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  const edits: SunshineConfig[] = [];
  await render(<SunshineSettings inSession section="advanced" group="video" config={{ codec: 'auto' }}
    native={{ input: true, sound: true, assistant: false, gamepad: false }}
    onChange={patch => edits.push(patch)} />);
  const list = await openPicker('Codec');
  assert.doesNotMatch(list.textContent!, /AV1/);
  const hevc = [...list.querySelectorAll<HTMLElement>('[role="option"]')].find(node => node.textContent === 'HEVC');
  assert.ok(hevc);
  await click(hevc);
  await tick();
  assert.deepEqual(edits, [{ codec: 'hevc' }]);
  assert.equal(document.querySelector('[aria-label="HDR"], [aria-label="4:4:4 color"]'), null);
});

test('Mac Sunshine offers hardware codecs and reports the actual host format after fallback', async t => {
  const render = mount(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true, nativeAv1: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  const edits: SunshineConfig[] = [];
  const show = (hardware: boolean) => render(<SunshineSettings inSession section="advanced" group="video"
    config={{ hardware, codec: 'av1', hdr: true }} activeFormat={{ codec: 'H.264', hdr: false, decoderFallback: true }}
    onChange={patch => edits.push(patch)} />);
  await show(true);
  assert.match(document.body.textContent!, /Current H.264.*compatible format/);
  await choose('Codec', 'HEVC');
  assert.deepEqual(edits, [{ codec: 'hevc' }]);
  await show(false);
  assert.match(document.body.textContent!, /AV1 preference is saved/);
  assert.doesNotMatch((await openPicker('Codec')).textContent!, /AV1/);
  assert.equal(edits.length, 1);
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

test('TD Remote offers only saved matching RDP endpoints, and the user chooses both sign-in and return', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const { RdpPairingHint } = await import('./RdpPairingHint');
  const { registerAppHandlers } = await import('../../application/app/appHandlersBridge');
  const { resolveTerminalSessionHost } = await import('../../domain/terminalHostResolution');
  const { resolveRemoteDesktopConnectionSpec, initialRemoteDesktopAction } = await import('../../domain/remoteDesktop');
  const { registerAppSessionRuntime, registerAppVaultRuntime } = await import('../../application/state/appRuntimeBridge');
  const { activeTabStore } = await import('../../application/state/activeTabStore');
  const { createRemoteDesktopSession } = await import('../../application/state/sessionFactories');
  const render = mount(t);
  const previous = activeTabStore.getActiveTabId();
  const saved: Host = { id: 'one', label: 'Work PC', hostname: '192.168.0.20', username: '', port: 3389,
    protocol: 'rdp', os: 'windows', tags: [] };
  const second = { ...saved, id: 'two', port: 3390 };
  const connect = t.mock.fn((_host: Host, _effective: boolean) => 'rdp');
  registerAppHandlers({ handleConnectToHost: connect });
  const sessions = (...list: TerminalSession[]) =>
    registerAppSessionRuntime({ sessions: list } as AppSessionRuntime);
  const vault = (...hosts: Host[]) => registerAppVaultRuntime({ hosts } as AppVaultRuntime);
  t.after(() => {
    registerAppHandlers(null);
    registerAppVaultRuntime(null);
    registerAppSessionRuntime(null);
    activeTabStore.setActiveTabId(previous);
  });
  let emit: (event: SunshineEvent) => void;
  t.mock.method(sunshine, 'subscribe', (_: string, listener: typeof emit) => { emit = listener; return () => {}; });
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(sunshine, 'start', async () => {});
  const show = async (adapter: string, code: string, hostname = saved.hostname) => {
    const host = withNativeDesktop({ ...saved, id: 'pc', hostname }, adapter, 45970);
    await render(<>
      <SunshinePane key={adapter + code + hostname} sessionId="td" host={host} isVisible isFocused onCloseSession={() => {}} />
      <RdpPairingHint sessionId="rdp" />
    </>);
    await act(async () => emit({ type: 'error', sessionId: 'td', hostId: 'pc', code }));
  };
  const actions = () => [...document.querySelectorAll('button')].filter(b => b.textContent?.includes('Windows Remote Desktop'));
  activeTabStore.setActiveTabId('td');
  sessions();
  vault(saved);
  await show('td.client', 'network_timeout');
  assert.equal(actions().length, 0);
  await act(async () => vault({ ...saved, hostname: '127.0.0.1' }));
  await show('terndock.remote', 'network_timeout', '127.0.0.1');
  assert.equal(actions().length, 0);
  await act(async () => vault(saved));
  await show('terndock.remote', 'host_busy');
  assert.equal(actions().length, 0);
  await show('terndock.remote', 'network_timeout');
  const ssh: Host = { ...saved, protocol: 'ssh', port: 22, rdpConfig: { enabled: true, tunnelTargetHost: 'other' } };
  await act(async () => vault({ ...saved, hostname: '192.168.0.2' }, { ...second, ephemeral: true }, ssh));
  assert.equal(actions().length, 0);
  await act(async () => vault({ ...ssh, rdpConfig: { enabled: true, tunnelViaHostSsh: false } }));
  assert.equal(actions().length, 1);
  await act(async () => vault(saved, { ...saved, id: 'duplicate' }));
  assert.equal(actions().length, 0);
  const stored = { ...second, username: 'private', password: 'test-only', identityId: 'identity' };
  await act(async () => vault(saved, stored));
  assert.equal(actions().length, 2);
  assert.equal(connect.mock.callCount(), 0);
  await click(actions().find(b => b.textContent?.includes('3390'))!);
  const [temporary, effective] = connect.mock.calls[0].arguments;
  assert.equal(effective, true);
  assert.equal(temporary.ephemeral, true);
  assert.equal(temporary.savePassword, false);
  assert.notEqual(temporary.id, stored.id);
  const live: TerminalSession = { ...createRemoteDesktopSession('rdp', temporary, 'rdp'), status: 'connected' };
  const resolved = resolveTerminalSessionHost({
    session: live, hosts: [saved, stored, temporary], groupConfigs: [], proxyProfiles: [], localOs: 'windows',
  });
  const spec = resolveRemoteDesktopConnectionSpec(resolved, 'rdp');
  assert.equal(spec.hostname, stored.hostname);
  assert.equal(spec.port, 3390);
  assert.equal(spec.username, '');
  assert.equal(spec.password, undefined);
  assert.equal(resolved.identityId, undefined);
  assert.equal(initialRemoteDesktopAction(spec, false), 'prompt');
  await act(async () => { activeTabStore.setActiveTabId('rdp'); sessions({ ...live, hostId: 'unsaved' }); });
  assert.equal(actions().length, 0);
  assert.equal(byText('Back to TD Remote'), undefined);
  await act(async () => sessions({ ...live, port: 3389 }));
  assert.equal(byText('Back to TD Remote'), undefined);
  await act(async () => sessions({ ...live, id: 'other-rdp' }));
  assert.equal(actions().length, 0);
  assert.equal(byText('Back to TD Remote'), undefined);
  await act(async () => sessions(live));
  assert.equal(activeTabStore.getActiveTabId(), 'rdp');
  await click(byText('Back to TD Remote'));
  assert.equal(activeTabStore.getActiveTabId(), 'td');
  assert.equal(actions().length, 0, 'do not interrupt the post-login retry with another login prompt');
  await act(async () => emit({ type: 'error', sessionId: 'td', hostId: 'pc', code: 'connection_refused' }));
  assert.match(actions()[0].textContent!, /Switch to Windows Remote Desktop/);
  await click(actions()[0]);
  assert.equal(activeTabStore.getActiveTabId(), 'rdp');
  assert.equal(connect.mock.callCount(), 1);
});

test('cancelling Windows sign-in and choosing Reconnect reopens credentials without starting RDP', async t => {
  const { RemoteDesktopPane } = await import('../remoteDesktop/RemoteDesktopPane');
  const { TooltipProvider } = await import('../ui/tooltip');
  const { buildStandaloneRdpHost } = await import('../../domain/remoteDesktop');
  const host = buildStandaloneRdpHost({ hostname: '192.168.0.20', port: 3390, ephemeral: true, savePassword: false });
  const status = t.mock.fn();
  await mount(t)(<TooltipProvider>
    <RemoteDesktopPane sessionId="signin" protocol="rdp" host={host} identities={[]} keys={[]}
      isVisible isFocused onStatusChange={status} />
  </TooltipProvider>);
  assert.ok(document.querySelector('#rd-auth-password'));
  await click(byText('Cancel'));
  assert.equal(document.querySelector('#rd-auth-password'), null);
  await click(byText('Reconnect'));
  assert.ok(document.querySelector('#rd-auth-password'));
  assert.equal(status.mock.calls.some(call => call.arguments[1] === 'connecting'), false);
});

test('a native desktop requests only the selected permissions and attaches video before the first frame', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
    sunshineApp: { id: 2, name: 'Stale app' },
  }, 'td.client', 45970);
  const calls: { action: string; input: Record<string, unknown> }[] = [];
  let dispatch: (event: { payload: SunshineEvent }) => void;
  const api = {
    core: { invoke: async (_command: string, call: typeof calls[number]) => { calls.push(call); } },
    webviewWindow: { getCurrentWebviewWindow: () => ({
      listen: async (_name: string, handler: typeof dispatch) => { dispatch = handler; return () => {}; },
    }) },
  };
  Object.defineProperty(window, '__TAURI__', { configurable: true, value: api });
  t.after(() => { Reflect.deleteProperty(window, '__TAURI__'); });
  const emit = async (event: Pick<SunshineEvent, 'type'> & Partial<SunshineEvent>) => act(async () => {
    dispatch({ payload: { sessionId: 'native', hostId: 'pc', ...event } });
  });
  const latestLayout = () => calls.filter(c => c.action === 'layout').at(-1)?.input.layout as { visible: boolean; focused: boolean };
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  await render(<SunshinePane host={host} sessionId="native" isVisible isFocused onCloseSession={() => {}} />);
  const start = calls.find(c => c.action === 'start')?.input;
  assert.ok(start);
  assert.equal(start.nativePluginId, 'td.client');
  assert.equal(start.address, host.hostname);
  assert.equal(start.port, 45970);
  assert.ok(!('appId' in start));
  const preferences = start.config as SunshineConfig;
  assert.equal(preferences.viewOnly, false);
  assert.equal(preferences.clipboard, false);
  assert.equal(preferences.audio, true);
  const peer = { code: '002 318', peerId: 'peer01', known: false, address: host.hostname, label: 'Desktop' };
  const permissions = { input: true, sound: true, assistant: true, gamepad: true,
    extra: extraGrant({ clipboard: { toViewer: true } }) };
  await emit({ type: 'approval', ...peer, permissions, unattendedAvailable: true });
  assert.ok(!document.querySelectorAll<HTMLInputElement>('input[type=radio]')[2].disabled);
  const checkboxes = () => [...document.querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
  const [input, audio, assistant, gamepad] = checkboxes();
  assert.equal(checkboxes().length, 5);
  assert.ok(checkboxes().every(box => !box.checked));
  assert.ok(assistant.disabled && gamepad.disabled);
  assert.match(document.body.textContent!, /002 318/);
  assert.ok(byText('Connect to view'));
  const modes = document.querySelectorAll<HTMLInputElement>('input[type=radio]');
  await click(modes[1]);
  assert.match(document.body.textContent!, /save view-only access/);
  assert.equal(calls.some(c => c.action === 'nativeDecision'), false);
  await click(byText('Select keyboard, mouse and audio'));
  assert.doesNotMatch(document.body.textContent!, /save view-only access/);
  assert.match(document.body.textContent!, /Manage permissions under Paired devices/);
  await click(modes[0]);
  assert.deepEqual(checkboxes().map(box => box.checked), [true, true, false, false, false]);
  assert.equal(calls.some(c => c.action === 'nativeDecision'), false);
  assert.ok(document.querySelectorAll<HTMLInputElement>('input[type=radio]')[0].checked);
  await click(audio);
  await click(input);
  assert.ok(byText('Connect to view'));
  const clipboard = clipboardDirection('To viewer');
  assert.ok(clipboard);
  assert.equal(clipboardDirection('To host'), null);
  await click(clipboard);
  assert.ok(byText('Connect and request selected access'));
  await click(audio);
  assert.ok(audio.checked && clipboard.checked);
  await click(clipboard);
  await click(audio);
  assert.ok(byText('Connect to view'));
  await click(input);
  await click(assistant);
  await click(gamepad);
  assert.ok(assistant.checked && gamepad.checked);
  await click(input);
  assert.ok(!assistant.checked && assistant.disabled);
  assert.ok(!gamepad.checked && gamepad.disabled);
  await click(input);
  await click(clipboard);
  await click(document.querySelectorAll<HTMLInputElement>('input[type=radio]')[1]);
  await click(byText('Request control'));
  assert.deepEqual(calls.filter(c => c.action === 'nativeDecision').map(c => c.input), [{
    sessionId: 'native', decision: {
      type: 'approve', peerId: peer.peerId, code: peer.code, label: peer.label, mode: 'remember',
      permissions: { input: true, sound: false, assistant: false, gamepad: false,
        extra: extraGrant({ clipboard: { toViewer: true } }) },
    },
  }]);
  assert.ok(!latestLayout()?.visible);
  const granted = { input: false, sound: false, assistant: false, gamepad: false };
  await emit({ type: 'grant', permissions: granted });
  assert.equal(checkboxes().length, 0);
  assert.ok(!latestLayout()?.visible);
  await emit({ type: 'video' });
  assert.equal(latestLayout().visible, true);
  assert.equal(latestLayout().focused, false);
  await emit({ type: 'ready' });
  assert.equal(latestLayout().focused, true);
  assert.equal(document.querySelector('button[aria-label="Volume"]'), null);
  assert.equal(document.querySelector('button[aria-label="View only"]'), null);
  assert.match(document.body.textContent!, /View only/);
  await click(toolbarButton('View only details'));
  assert.match(document.body.textContent!, /Keyboard, mouse and audio access not granted/);
  assert.match(document.body.textContent!, /Ask the host to allow keyboard, mouse and audio/);
  assert.match(document.body.textContent!, /Paired devices/);
  assert.equal(calls.filter(c => c.action === 'nativeDecision').length, 1);
  await click(toolbarButton('View only details'));
  await click(toolbarButton('More'));
  assert.doesNotMatch(document.body.textContent!, /Remote apps|USB|AI activity|Release input|Ctrl\+Alt\+Del|Paste text|Sunshine|Reconnect/);
  assert.match(document.body.textContent!, /Disconnect/);
  await emit({ type: 'pause', paused: true });
  assert.equal(latestLayout().visible, false);
  assert.match(document.body.textContent!, /Sharing paused/);
  await emit({ type: 'pause', paused: false });
  assert.equal(latestLayout().visible, true);
  await emit({ type: 'error', message: 'Host disconnected' });
  assert.equal(latestLayout().visible, false);
  await click(byText('Reconnect'));
  assert.equal(calls.filter(c => c.action === 'start').length, 2);
  assert.ok(!calls.some(c => c.action === 'reconnect'));
  await emit({ type: 'approval', ...peer, permissions });
  assert.ok(document.querySelectorAll<HTMLInputElement>('input[type=radio]')[2].disabled);
  assert.ok(checkboxes().every(box => !box.checked));
  assert.ok(byText('Connect to view'));
  assert.ok(!calls.some(c => ['probe', 'pair', 'displays', 'desktopRequest'].includes(c.action)));
  // An extension can supply malformed JSON even when the bridge is typed.
  await emit({ type: 'approval', ...peer, known: true, label: {} as string, permissions });
  assert.equal(document.querySelector('header h2')?.textContent, peer.address);
  assert.equal(document.querySelector('header bdi'), null);
  await emit({ type: 'approval', ...peer, address: '   ', permissions });
  assert.equal(checkboxes().length, 0);
  assert.match(document.body.textContent!, /无法核对远程设备信息/);
});

test('a detached app explains how to reopen a closed parent without starting a desktop', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
  }, 'terndock.remote', 45970);
  const target = { nativeParentSessionId: 'closed', nativeSurfaceId: 'app:editor' };
  t.mock.method(sunshine, 'subscribe', () => () => {});
  t.mock.method(sunshine, 'layout', async () => {});
  const start = t.mock.method(sunshine, 'start', async () => { throw new Error('Original view expired'); });
  const close = t.mock.fn();
  await render(<SunshinePane host={host} sessionId="child" nativeTarget={target}
    isVisible isFocused detached onCloseSession={close} />);
  assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /Original view expired/);
  assert.match(document.body.textContent ?? '', /Remote apps/);
  await click(byText('Reconnect'));
  assert.deepEqual(start.mock.calls.map(call => call.arguments[2]), [target, target]);
  await click(byText('Close'));
  assert.deepEqual(close.mock.calls.map(call => call.arguments), [['child']]);
});

test('a reconnected minimized app restores through focused layout without enabling input or MCP before a fresh frame', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const { getRemoteDesktopControllerState } = await import('../../infrastructure/remoteDesktop/remoteDesktopControlRegistry');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
  }, 'terndock.remote', 45970);
  const extra = extraGrant({ applications: true });
  host.sunshineConfig = { extra, remoteKeys: true, gamepad: false, windowToolbarPinned: false };
  const nativeTarget = { nativeParentSessionId: 'parent', nativeSurfaceId: 'app:editor' };
  const id = 'minimized-app';
  const status: string[] = [];
  const listeners = new Set<(event: SunshineEvent) => void>();
  t.mock.method(sunshine, 'subscribe', (_: string, cb: (event: SunshineEvent) => void) => {
    listeners.add(cb);
    return () => { listeners.delete(cb); };
  });
  const emit = (type: SunshineEvent['type'], data: Partial<SunshineEvent> = {}) => act(async () => {
    for (const cb of [...listeners]) cb({ type, sessionId: id, hostId: host.id, ...data });
  });
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'manualInput', async () => {});
  t.mock.method(sunshine, 'desktopRequest', async () => ({ ok: true }));
  const operation = t.mock.method(sunshine, 'nativeWindow', async () => {});
  const screen = t.mock.method(sunshine, 'fullscreen', async () => {});
  const close = t.mock.fn();
  let hold: Promise<void> | undefined;
  const layout = t.mock.method(sunshine, 'layout', async (_: string, box: { visible: boolean; focused: boolean }) => {
    if (box.focused) await hold;
  });
  const assertWaiting = () => {
    assert.equal(status.at(-1), 'connecting');
    assert.equal(document.querySelector('[data-remote-desktop-capture]'), null);
    assert.equal(document.querySelector('[aria-label="Remote input"]'), null);
    assert.equal(getRemoteDesktopControllerState(id), null);
  };
  const permissions = { input: true, sound: false, assistant: true, gamepad: false, extra };
  const surfaces = [{ id: nativeTarget.nativeSurfaceId, kind: 'app' as const, title: 'Editor' }];
  const windowState = { display: 'display:1', x: 0, y: 0, width: 960, height: 540, dpi: 96,
    foreground: false, minimized: true, maximized: false, popup: false };
  const open = (detached: boolean) => render(<SunshinePane host={host} sessionId={id} nativeTarget={nativeTarget}
    isVisible isFocused detached={detached} onStatusChange={state => status.push(state)} onCloseSession={close} />);
  await open(false);
  await emit('windowState', { windowState });
  await emit('grant', { permissions });
  await emit('surfaces', { surfaces, capabilities: ['window'] });
  await emit('ready', { width: 960, height: 540 });
  assert.equal(byText('Restore window'), undefined);
  assertWaiting();
  await emit('video', { width: 960, height: 540 });
  await emit('ready');
  await open(true);
  assert.ok(getRemoteDesktopControllerState(id));
  assert.ok(document.querySelector('[aria-label="Remote input"]'));
  await emit('windowState', { windowState });
  assert.ok(byText('Restore window'));
  const bar = () => document.querySelector<HTMLElement>('[data-section="sunshine-toolbar"]');
  assert.notEqual(bar()?.style.display, 'none', 'a minimized app has no Mac pointer hotspot to reveal the toolbar');
  toolbarButton('Close window and disconnect');
  assert.equal(document.querySelector('[aria-label="Remote input"]'), null);
  await click(toolbarButton('More'));
  assert.equal(byText('Send shortcut'), undefined);
  assert.equal(byText('Screenshot').disabled, true, 'the minimized app has no current frame');
  await click(toolbarButton('More'));
  await emit('patch', { patch: { viewOnly: true } });
  assert.equal(byText('Restore window'), undefined);
  assert.match(document.body.textContent ?? '', /Restore the window on Windows/);
  await click(toolbarButton('Fullscreen'));
  assert.deepEqual(screen.mock.calls.at(-1)?.arguments, [id, true]);
  await emit('pause', { paused: true, recovering: true });
  await emit('surfaces', { surfaces, capabilities: ['window'] });
  await emit('pause', { paused: false });
  await emit('ready', { width: 960, height: 540 });
  assert.equal(byText('Restore window'), undefined);
  assertWaiting();
  await emit('pause', { paused: true, recovering: true });
  await emit('windowState', { windowState });
  assert.equal(byText('Restore window'), undefined);
  await emit('pause', { paused: false });
  assertWaiting();
  await emit('surfaces', { surfaces: [], capabilities: ['window'] });
  assert.equal(byText('Restore window'), undefined);
  await emit('surfaces', { surfaces, capabilities: ['window'] });
  await emit('patch', { patch: { viewOnly: true } });
  assert.equal(byText('Restore window'), undefined);
  await click(byText('Exit fullscreen'));
  assert.deepEqual(screen.mock.calls.at(-1)?.arguments, [id, false]);
  assert.equal(operation.mock.callCount(), 0, 'leaving fullscreen should not restore a remote window');
  assertWaiting();
  await emit('patch', { patch: { viewOnly: false } });
  operation.mock.mockImplementationOnce(async () => { throw new Error('Restore unavailable'); });
  await click(byText('Restore window'));
  assert.match(document.querySelector('[data-section="sunshine-video"] [role="status"]')?.textContent ?? '', /Restore unavailable/);
  assertWaiting();
  let resume!: () => void;
  hold = new Promise<void>(resolve => { resume = resolve; });
  await click(byText('Restore window'));
  const focused = layout.mock.calls.at(-1)?.arguments[1];
  assert.ok(focused?.visible && focused.focused);
  assert.equal(operation.mock.callCount(), 1, 'retry waits for focused layout');
  await act(async () => { resume(); });
  assert.deepEqual(operation.mock.calls.map(call => call.arguments), [[id, { action: 'restore' }], [id, { action: 'restore' }]]);
  assertWaiting();
  await emit('video', { width: 1280, height: 736 });
  await emit('windowState', { windowState: { ...windowState, minimized: false } });
  assertWaiting();
  await emit('ready', { width: 1280, height: 720 });
  assert.equal(status.at(-1), 'connected');
  assert.equal(getRemoteDesktopControllerState(id)?.desktopHeight, 720);
  assert.ok(document.querySelector('[aria-label="Remote input"]'));
  await emit('grant', { permissions: { ...permissions, input: false, assistant: false } });
  await emit('windowState', { windowState });
  assert.equal(byText('Restore window'), undefined);
  assert.equal(document.querySelector('[aria-label="Remote input"]'), null);
  assert.notEqual(bar()?.style.display, 'none');
  await click(toolbarButton('Close window and disconnect'));
  assert.deepEqual(close.mock.calls.map(call => call.arguments), [[id]]);
  assert.equal(operation.mock.callCount(), 2, 'only the explicit authorized restore attempts should reach Windows');
});

test('a clipboard-only desktop offers two independent directions, initially off', async t => {
  const { NativeDesktopPreferences } = await import('../host/NativeDesktopPreferences');
  const render = mount(t);
  const changes: SunshineConfig[] = [];
  function Preferences() {
    const [preferences, set] = useState(() => normalizeStreamPreferences(undefined, true));
    return <NativeDesktopPreferences capabilities={['clipboard']} preferences={preferences} onChange={patch => {
      changes.push(patch);
      set(previous => normalizeStreamPreferences({ ...previous, ...patch }, true));
    }} />;
  }
  await render(<Preferences />);
  await click(document.querySelector<HTMLElement>('summary')!);
  assert.equal(document.querySelectorAll('input[type="checkbox"]').length, 2);
  assert.equal(document.querySelector('[role="switch"]'), null);
  const toHost = clipboardDirection('To host');
  const toViewer = clipboardDirection('To viewer');
  assert.ok(toHost && toViewer);
  assert.ok(!toHost.checked && !toViewer.checked);
  for (const [box, host, viewer] of [
    [toHost, true, false], [toViewer, true, true], [toHost, false, true], [toViewer, false, false],
  ] as const) {
    await click(box);
    assert.equal(toHost.checked, host);
    assert.equal(toViewer.checked, viewer);
    assert.deepEqual(changes.at(-1), {
      extra: extraGrant({ clipboard: { toHost: host, toViewer: viewer } }), clipboard: host || viewer,
    });
  }
});

test('a paused clipboard can be restored after reconnect without reselecting its directions', async t => {
  const { NativeDesktopPreferences } = await import('../host/NativeDesktopPreferences');
  const render = mount(t);
  const changes: SunshineConfig[] = [];
  function Preferences() {
    const [preferences, set] = useState(() => normalizeStreamPreferences({
      clipboard: false, extra: extraGrant({ clipboard: { toHost: true } }),
    }, true));
    return <NativeDesktopPreferences capabilities={['clipboard', 'microphone']} preferences={preferences}
      grant={{ input: false, sound: false, gamepad: false, assistant: false }}
      onChange={patch => {
        changes.push(patch);
        set(previous => normalizeStreamPreferences({ ...previous, ...patch }, true));
      }} />;
  }
  await render(<Preferences />);
  await click(document.querySelector<HTMLElement>('summary')!);
  const sync = document.querySelector<HTMLElement>('[role="switch"][aria-label="Sync clipboard on connect"]')!;
  assert.equal(sync.getAttribute('aria-checked'), 'false');
  assert.equal(clipboardDirection('To host')?.checked, true);
  await click(clipboardDirection('To viewer')!);
  assert.equal(sync.getAttribute('aria-checked'), 'false');
  await click(sync);
  assert.deepEqual(changes.at(-1), { clipboard: true });
  assert.equal(sync.getAttribute('aria-checked'), 'true');
  assert.equal(clipboardDirection('To host')?.checked, true);
  assert.equal(clipboardDirection('To viewer')?.checked, true);
});

test('disabled desktop preferences can be restored for the next connection without changing a live grant', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
  }, 'td.client', 45970);
  host.sunshineConfig = { viewOnly: true, clipboard: false, audio: false, gamepad: false, volume: 48 };
  let listener: (event: SunshineEvent) => void;
  t.mock.method(sunshine, 'subscribe', (_: string, cb: typeof listener) => { listener = cb; return () => {}; });
  t.mock.method(sunshine, 'layout', async () => {});
  const start = t.mock.method(sunshine, 'start', async () => {});
  const configure = t.mock.method(sunshine, 'configure', async () => {});
  const decision = t.mock.method(sunshine, 'nativeDecision', async () => {});
  const emit = (event: Pick<SunshineEvent, 'type'> & Partial<SunshineEvent>) => act(async () => {
    listener({ sessionId: 'native', hostId: 'pc', ...event });
  });
  const grant = { input: false, sound: false, gamepad: false, assistant: false };
  await render(<SunshinePane host={host} sessionId="native" isVisible isFocused onCloseSession={() => {}} />);
  const peer = { code: '123456', address: host.hostname, known: false, peerId: 'peer01' };
  await emit({ type: 'approval', ...peer, permissions: grant });
  assert.match(document.body.textContent!, /More → Next connection/);
  await emit({ type: 'grant', permissions: grant });
  await emit({ type: 'video' });
  await emit({ type: 'ready' });
  await click(toolbarButton('More'));
  const summary = [...document.querySelectorAll('summary')].find(node => node.textContent?.includes('Next connection'));
  assert.ok(summary);
  await click(summary);
  const option = (label: string) => document.querySelector<HTMLElement>('[role="switch"][aria-label="' + label + '"]')!;
  assert.equal(option('Allow gamepad').getAttribute('aria-disabled'), 'true');
  assert.equal(option('Allow clipboard'), null);
  for (const label of ['Allow keyboard and mouse', 'Allow remote audio', 'Allow gamepad']) {
    assert.equal(option(label).getAttribute('aria-checked'), 'false');
    await click(option(label));
    assert.equal(option(label).getAttribute('aria-checked'), 'true');
  }
  assert.deepEqual(configure.mock.calls.map(call => call.arguments[2]), [
    { viewOnly: false }, { audio: true }, { gamepad: true },
  ]);
  assert.equal(decision.mock.callCount(), 0);
  assert.equal(start.mock.callCount(), 1);
  for (const name of ['Volume', 'View only', 'Clipboard']) {
    assert.equal(document.querySelector('button[aria-label="' + name + '"]'), null);
  }
  await emit({ type: 'error', message: 'Host disconnected' });
  await click(byText('Reconnect'));
  const next = start.mock.calls[1].arguments[1].sunshineConfig!;
  assert.equal(next.viewOnly, false);
  assert.equal(next.clipboard, false);
  assert.equal(next.audio, true);
  assert.equal(next.gamepad, true);
  assert.equal(next.volume, 48);
  await emit({ type: 'approval', ...peer, permissions: { ...grant, input: true, sound: true, gamepad: true } });
  assert.equal(clipboardDirection('To host'), null);
  assert.equal(clipboardDirection('To viewer'), null);
  assert.ok([...document.querySelectorAll<HTMLInputElement>('input[type=checkbox]')].every(box => !box.checked));
  assert.equal(decision.mock.callCount(), 0);
});

test('a Mac host describes native keyboard forwarding without promising a Windows key', async t => {
  const render = mount(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.after(() => { Reflect.deleteProperty(window, 'netcatty'); });
  const show = (macHost: boolean, application: boolean) => render(
    <SunshineSettings inSession section="advanced" group="input" config={{}} application={application}
      macHost={macHost} native={{ input: true, sound: false, gamepad: false, assistant: false }} onChange={() => {}} />);
  for (const app of [false, true]) {
    await show(false, app);
    assert.match(document.body.textContent!, /Windows/);
    await show(true, app);
    assert.doesNotMatch(document.body.textContent!, /Windows/);
    assert.match(document.body.textContent!, app ? /physical keys including ⌘/ : /Forward ⌘ shortcuts directly/);
  }
});

test('the remote shortcut menu follows the granted host OS and keeps app switching on desktops', async t => {
  const render = mount(t);
  const noop = () => {};
  const grant = { input: true, sound: false, assistant: false, gamepad: false };
  const shortcut = t.mock.fn();
  const show = (macHost: boolean, id?: string) => render(<SunshineToolbar
    sessionId="keys" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    native={grant} macHost={macHost} nativeCapabilities={['input']} currentSurfaceId={id} onShortcut={shortcut}
    config={normalizeStreamPreferences({}, true)} onAudit={noop} configure={noop} displays={[]} playing
    reconfiguring={false} fullscreen={false} detached revealed notice="" panel="shortcuts"
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
    onReconnect={noop} onCommand={noop} />);
  await show(false);
  assert.match(document.body.textContent!, /Ctrl\+C/);
  assert.match(document.body.textContent!, /Task Manager/);
  await show(true);
  assert.doesNotMatch(document.body.textContent!, /Ctrl\+|Task Manager|Explorer|Win\+/);
  assert.match(document.body.textContent!, /⌘\+Tab/);
  assert.match(document.body.textContent!, /⌘\+C/);
  await show(true, 'window:editor');
  assert.doesNotMatch(document.body.textContent!, /⌘\+Tab/);
  await click([...document.querySelectorAll('button')].find(b => b.textContent?.includes('⌘+V'))!);
  assert.deepEqual(shortcut.mock.calls.at(-1)?.arguments, ['paste']);
});

test('native games expose a direct mouse lock independently of editing shortcuts', async t => {
  const render = mount(t);
  const noop = () => {};
  const configure = t.mock.fn();
  const grant = { input: true, sound: false, assistant: false, gamepad: false };
  const show = (id: string) => render(<SunshineToolbar
    sessionId="game" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    native={grant} application nativeCapabilities={['input']} currentSurfaceId={id}
    config={normalizeStreamPreferences({}, true)} onAudit={noop} configure={configure} displays={[]} playing
    reconfiguring={false} fullscreen detached revealed notice="" panel={null}
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
    onReconnect={noop} onCommand={noop} />);
  await show('window:g-test');
  const lock = document.querySelector<HTMLButtonElement>('button[aria-label="Lock mouse"]')!;
  assert.ok(lock);
  assert.equal(lock.getAttribute('aria-pressed'), 'false');
  await click(lock);
  assert.deepEqual(configure.mock.calls[0].arguments, [{ lockMouse: true }]);
  assert.ok(!document.querySelector('button[aria-label="Game controls"]'));
  await show('window:editor');
  assert.ok(!document.querySelector('button[aria-label="Lock mouse"]'));
  await render(<SunshineSettings section="advanced" group="input" inSession native={grant}
    config={{}} onChange={noop} />);
  assert.doesNotMatch(document.body.textContent!, /Game controls/);
  assert.match(document.body.textContent!, /Lock mouse/);
});

test('the access notice describes only missing permissions and available controls', async t => {
  const render = mount(t);
  const noop = () => {};
  const show = async (input: boolean, sound: boolean, prefs: SunshineConfig | null = {},
    locale = 'en', capabilities = ['input', 'audio']) => {
    await render(<I18nProvider locale={locale}><SunshineToolbar
      sessionId="access" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
      native={{ input, sound, assistant: false, gamepad: false }} nativeCapabilities={capabilities}
      nativePreferences={prefs ? normalizeStreamPreferences(prefs, true) : undefined}
      config={normalizeSunshineConfig({ audio: false, viewOnly: true })} configure={noop} displays={[]} playing
      fullscreen={false} detached={false} revealed notice="" panel="settings" onAudit={noop}
      setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
      onReconnect={noop} onCommand={noop} /></I18nProvider>);
    return [...document.querySelectorAll('p')].find(node =>
      /access not granted|本次未授权/.test(node.textContent ?? ''))?.parentElement?.textContent ?? '';
  };
  const audio = await show(true, false, {}, 'zh-CN');
  assert.match(audio, /本次未授权声音.*请对方允许声音/);
  assert.doesNotMatch(audio, /键鼠|仅观看|下次连接/);
  const input = await show(false, true);
  assert.match(input, /Keyboard and mouse access not granted.*allow keyboard and mouse/);
  assert.doesNotMatch(input, /audio|Next connection/i);
  assert.match(await show(true, false, { audio: false }), /Allow remote audio.*Next connection/);
  assert.match(await show(false, true, { viewOnly: true }), /Allow keyboard and mouse.*Next connection/);
  assert.match(await show(false, false, { viewOnly: true, audio: false }, 'zh-CN'), /下次连接.*键鼠控制和远端声音/);
  assert.match(await show(false, false, { viewOnly: true }), /Allow keyboard and mouse.*Next connection.*also allow audio/);
  assert.match(await show(false, false, { audio: false }, 'zh-CN'), /开启「允许播放远端声音」.*同时允许键鼠/);
  assert.match(await show(true, false, null), /Check audio in Connection preferences/);
  assert.equal(await show(true, true), '');
  assert.equal(await show(true, false, {}, 'en', ['input']), '');
});

test('app access guidance distinguishes disabled viewer preferences from a missing host grant', async t => {
  const render = mount(t);
  const noop = () => {};
  const config = normalizeStreamPreferences({}, true);
  const show = (requested: boolean, granted: boolean) => render(<SunshineToolbar
    sessionId="apps" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    native={{ input: true, sound: false, assistant: false, gamepad: false, extra: extraGrant({ applications: granted }) }}
    nativeCapabilities={['applications']} nativePreferences={requested ? { ...config, extra: extraGrant({ applications: true }) } : config}
    surfaces={[{ kind: 'window', id: 'window:editor', title: 'Document' }]} surfaceFeatures={['window']}
    onRefreshSurfaces={async () => {}} onOpenSurface={async () => {}} onAudit={noop}
    config={config} configure={() => assert.fail('opening the picker must not change permissions')} displays={[]} playing
    fullscreen={false} detached={false} revealed notice="" panel="surfaces"
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
    onReconnect={noop} onCommand={noop} />);
  await show(false, false);
  assert.match(document.body.textContent!, /List and open app windows.*More → Next connection.*host/);
  assert.doesNotMatch(document.body.textContent!, /Document/);
  await show(true, false);
  assert.match(document.body.textContent!, /Reconnect.*host.*List and open app windows/);
  assert.doesNotMatch(document.body.textContent!, /Next connection|Document/);
  await show(false, true);
  assert.match(document.body.textContent!, /Document/);
  assert.doesNotMatch(document.body.textContent!, /Next connection|not granted/);
});

test('Remote apps reusing a desktop without app access explains how to make a fresh request', async t => {
  const render = mount(t);
  const { ApplicationPickerDialog } = await import('../host/ApplicationPickerDialog');
  const { browseApplications, forgetQuickLaunch, updateQuickLaunch } = await import('../../application/state/nativeQuickLaunch');
  const { createHostTerminalSession } = await import('../../application/state/sessionFactories');
  const plugin = 'terndock.remote';
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', os: 'windows', tags: [],
  }, plugin, 45970);
  const session = createHostTerminalSession('live-desktop', host);
  t.after(() => forgetQuickLaunch(session.id));
  const target = { sessionId: session.id, hostId: host.id };
  updateQuickLaunch(session, { ...target, type: 'grant', permissions: { input: true, sound: false, assistant: false, gamepad: false } });
  updateQuickLaunch(session, { ...target, type: 'ready' });
  await browseApplications(host, plugin, 45970);
  await render(<ApplicationPickerDialog hosts={[host]} initialized={false} />);
  assert.match(document.querySelector('[role=dialog]')?.textContent ?? '', /Disconnect.*Remote apps.*host.*List and open app windows/);
  assert.doesNotMatch(document.body.textContent!, /Next connection|No apps are shared/);
});

test('clipboard controls distinguish sync directions from the permission to type text once', async t => {
  const render = mount(t);
  const noop = () => {};
  const preferences = normalizeStreamPreferences({
    clipboard: true, extra: extraGrant({ clipboard: { toViewer: true } }),
  }, true);
  const show = (panel: SunshinePanel, toViewer: boolean) => render(<SunshineToolbar
    sessionId="directions" desktop={{ blocked: false, viewing: false, controlling: false, stop: () => false, toggle: noop }}
    native={{ input: true, sound: false, assistant: false, gamepad: false,
      extra: extraGrant({ clipboard: { toHost: true, toViewer } }) }}
    nativeCapabilities={['clipboard', 'input']} nativePreferences={preferences}
    config={{ ...preferences, clipboard: toViewer }} onAudit={noop} configure={noop} displays={[]} playing
    reconfiguring={false} fullscreen={false} detached={false} revealed notice="" panel={panel}
    setPanel={noop} onHover={noop} onFullscreen={noop} onMove={noop} onClose={noop}
    onReconnect={noop} onCommand={noop} />);
  const sync = () => document.querySelector('[role="switch"][aria-label="Sync clipboard"]');
  await show('clipboard', false);
  assert.equal(sync(), null);
  assert.ok(byText('Type clipboard text'));
  assert.match(document.body.textContent!, /No clipboard direction matches/);
  await show('input', false);
  assert.equal(sync(), null);
  await show('settings', false);
  assert.equal(document.querySelector('[aria-label="Sync clipboard on connect"]')?.getAttribute('aria-checked'), 'true');
  await show('clipboard', true);
  assert.equal(sync()?.getAttribute('aria-checked'), 'true');
  assert.match(document.body.textContent!, /Remote to local only/);
  assert.ok(byText('Type clipboard text'));
});

test('a transfer from a sibling window cannot clear the local paste confirmation', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
  }, 'td.client', 45970);
  const extra = extraGrant({ files: { toHost: true }, images: { toHost: true } });
  host.sunshineConfig = { extra };
  let listener: (event: SunshineEvent) => void;
  t.mock.method(sunshine, 'subscribe', (_: string, cb: typeof listener) => { listener = cb; return () => {}; });
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  const transfer = t.mock.method(sunshine, 'nativeTransfer', async () => { throw new Error('剪贴板已变化，请重新粘贴。'); });
  const emit = (event: Pick<SunshineEvent, 'type'> & Record<string, unknown>) => act(async () => {
    listener({ sessionId: 'native', hostId: 'pc', ...event });
  });
  await render(<SunshinePane host={host} sessionId="native" isVisible isFocused resumeExisting onCloseSession={() => {}} />);
  await emit({ type: 'grant', permissions: { input: true, assistant: false, sound: false, gamepad: false, extra } });
  await emit({ type: 'surfaces', surfaces: [], capabilities: ['transfers'] });
  await emit({ type: 'video' });
  await emit({ type: 'ready' });
  const offer = { type: 'pasteOffer', pasteKind: 'file', pasteStamp: 'original' } as const;
  await emit(offer);
  assert.match(document.body.textContent!, /Send the files on your clipboard/);
  assert.ok(byText('Send clipboard image')?.matches(':disabled'));
  const other = { type: 'transfer', incoming: false, id: 7, kind: 'file', name: 'sample', size: 1, done: 1 } as const;
  await emit({ ...other, state: 'sending' });
  await emit({ ...other, state: 'complete' });
  await click(byText('Send clipboard files'));
  assert.deepEqual(transfer.mock.calls[0]?.arguments, [
    'native', { type: 'transfer', action: 'sendClipboardFiles', id: undefined, pasteStamp: 'original' },
  ]);
  await click(byText('Return to session to paste again'));
  assert.equal(byText('Send clipboard files'), undefined);
  await emit({ ...offer, pasteStamp: 'new', pasteKind: 'image' });
  assert.match(document.body.textContent!, /Send the image on your clipboard/);
  assert.ok(byText('Send clipboard files')?.matches(':disabled'));
  assert.equal(byText('Return to session to paste again'), undefined);
});

test('typing local text requires both permissions and the restored foreground surface', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  const render = mount(t);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.20', username: '', port: 22, protocol: 'ssh', os: 'windows', tags: [],
  }, 'td.client', 45970);
  host.sunshineConfig = { clipboard: true, extra: extraGrant({ clipboard: { toHost: true, toViewer: true } }) };
  let listener: (event: SunshineEvent) => void;
  t.mock.method(sunshine, 'subscribe', (_: string, cb: typeof listener) => { listener = cb; return () => {}; });
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  let hold: Promise<void> | undefined;
  t.mock.method(sunshine, 'layout', async (_: string, layout: { focused: boolean }) => {
    if (layout.focused) await hold;
  });
  const command = t.mock.method(sunshine, 'command', async () => {});
  const emit = (type: SunshineEvent['type'], input = false, toHost = false, toViewer = false) => act(async () => {
    listener({ type, sessionId: 'native', hostId: 'pc',
      permissions: { input, assistant: false, sound: false, gamepad: false, extra: extraGrant({ clipboard: { toHost, toViewer } }) } });
  });
  const pane = (visible: boolean) => <SunshinePane host={host} sessionId="native" isVisible={visible}
    isFocused={visible} resumeExisting onCloseSession={() => {}} />;
  await render(pane(true));
  await emit('grant', false, true);
  await emit('video');
  await emit('ready');
  await click(toolbarButton('Clipboard'));
  assert.equal(byText('Type clipboard text'), undefined);
  await click(toolbarButton('Clipboard'));
  await emit('grant', true, false);
  assert.equal(document.querySelector('button[aria-label="Clipboard"]'), null);
  await emit('grant', true, false, true);
  await click(toolbarButton('Clipboard'));
  assert.match(document.body.textContent!, /Remote to local only/);
  assert.equal(byText('Type clipboard text'), undefined);
  await click(toolbarButton('Clipboard'));
  await emit('grant', true, true);
  for (const switchTab of [true, false]) {
    await click(toolbarButton('Clipboard'));
    let finish!: () => void;
    hold = new Promise<void>(resolve => { finish = resolve; });
    await click(byText('Type clipboard text'));
    assert.equal(command.mock.callCount(), 0);
    if (switchTab) await render(pane(false));
    await act(async () => finish());
    if (switchTab) {
      await render(pane(true));
      assert.equal(command.mock.callCount(), 0);
    }
  }
  assert.deepEqual(command.mock.calls.map(c => c.arguments), [['native', 'paste']]);
});

test('a keyboard-only request does not imply a missing gamepad driver', async t => {
  const { NativeApprovalCard } = await import('./NativeApprovalCard');
  const render = mount(t);
  const permissions = { input: true, sound: false, assistant: false, gamepad: false };
  const peer = { peerId: 'test', code: '123456', known: false, address: '192.168.0.20', permissions };
  await render(<NativeApprovalCard sessionId="native" peer={peer} onClose={() => {}} />);
  assert.equal(document.querySelector('header p')?.textContent, 'New device');
  await render(<NativeApprovalCard sessionId="native" peer={peer} limitedLocally onClose={() => {}} />);
  assert.match(document.body.textContent!, /More → Next connection/);
  assert.doesNotMatch(document.body.textContent!, /Paired devices/);
  assert.equal(document.querySelector('header h2')?.textContent, peer.address);
  assert.match(document.body.textContent!, /Control keyboard and mouse/);
  assert.doesNotMatch(document.body.textContent!, /Select keyboard, mouse and audio/);
  const unattended = document.querySelectorAll<HTMLInputElement>('input[type=radio]')[2];
  assert.ok(unattended.disabled);
  const reason = document.getElementById(unattended.getAttribute('aria-describedby')!);
  assert.match(reason?.textContent ?? '', /RDP/);
  assert.doesNotMatch(document.body.textContent!, /gamepad|driver/i);
  await render(<SunshineSettings inSession section="advanced" group="input" native={permissions} config={{}} onChange={() => {}} />);
  assert.match(document.body.textContent!, /Gamepad input is not enabled for this connection/);
  assert.doesNotMatch(document.body.textContent!, /hardware and driver/i);
});

test('declining a native desktop never persists or grants requested access', async t => {
  const { NativeApprovalCard } = await import('./NativeApprovalCard');
  const render = mount(t);
  const decision = t.mock.method(sunshine, 'nativeDecision', async () => {});
  const close = t.mock.fn();
  const peer = {
    peerId: 'known', code: '123 456', known: true, address: '192.168.0.20', label: 'Gaming PC',
    permissions: { input: false, sound: true, assistant: false, gamepad: false },
  };
  await render(<NativeApprovalCard sessionId="native" peer={peer} limitedLocally onClose={close} />);
  assert.doesNotMatch(document.body.textContent!, /More → Next connection/);
  assert.match(document.body.textContent!, /connection preferences/i);
  assert.equal(document.querySelector('header h2')?.textContent, 'Gaming PC');
  assert.match(document.body.textContent!, /Settings → Host → Paired devices/);
  assert.equal(document.querySelector('header bdi')?.textContent, peer.address);
  assert.equal(document.querySelectorAll('input[type=checkbox]').length, 1);
  assert.match(document.body.textContent!, /Keyboard and mouse control is unavailable/);
  assert.doesNotMatch(document.body.textContent!, /gamepad|hardware and driver|Request additional access/i);
  await click(document.querySelector<HTMLInputElement>('input[type=checkbox]')!);
  assert.doesNotMatch(document.body.textContent!, /View only|Connect to view/i);
  assert.ok(byText('Connect with audio'));
  assert.equal(document.querySelectorAll('input[type=radio]').length, 0);
  await click(byText('Cancel'));
  assert.equal(close.mock.callCount(), 1);
  assert.deepEqual(decision.mock.calls[0].arguments, ['native', {
    type: 'deny', peerId: 'known', code: peer.code, mode: 'once', label: peer.label,
    permissions: { input: false, sound: false, assistant: false, gamepad: false },
  }]);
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

test('Mac game button captures on the original click and re-arms only a still-owned lock', async t => {
  const { default: SunshinePane } = await import('./SunshinePane');
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  let locked: Element | null = null;
  Object.defineProperties(document, {
    pointerLockElement: { get: () => locked, configurable: true },
    exitPointerLock: { value: () => { locked = null; }, configurable: true },
  });
  t.after(() => {
    Reflect.deleteProperty(window, 'netcatty');
    Reflect.deleteProperty(document, 'pointerLockElement');
    Reflect.deleteProperty(document, 'exitPointerLock');
  });
  const render = mount(t);
  const listeners = new Set<(event: SunshineEvent) => void>();
  const emit = (event: Partial<SunshineEvent>) => {
    for (const cb of listeners) cb({ sessionId: 'play', hostId: 'pc', type: 'ready', ...event });
  };
  t.mock.method(sunshine, 'subscribe', (_id: string, cb: (event: SunshineEvent) => void) => {
    listeners.add(cb);
    return () => listeners.delete(cb);
  });
  t.mock.method(sunshine, 'start', async () => {});
  t.mock.method(sunshine, 'displays', async () => ({ displays: [] }));
  t.mock.method(sunshine, 'layout', async () => {});
  t.mock.method(sunshine, 'configure', async () => {});
  t.mock.method(sunshine, 'command', async () => {});
  t.mock.method(HTMLElement.prototype, 'getBoundingClientRect', () => new window.DOMRect(0, 0, 960, 540));
  const input = t.mock.method(sunshine, 'manualInput', async () => {});
  await render(<SunshinePane sessionId="play" isVisible isFocused resumeExisting onCloseSession={() => {}}
    host={{ id: 'pc', label: 'PC', hostname: 'pc.invalid', username: '', protocol: 'sunshine', os: 'windows', tags: [] }} />);
  await act(async () => emit({}));
  const surface = document.querySelector<HTMLElement>('[data-section="sunshine-video"]')!;
  let requests = 0;
  surface.requestPointerLock = async () => {
    requests++;
    locked = surface;
    document.dispatchEvent(new Event('pointerlockchange'));
  };
  await act(async () => {
    toolbarButton('Game controls').click();
    assert.equal(requests, 1, 'must not wait for another video click or an IPC reply');
  });
  const editor = surface.querySelector('textarea')!;
  assert.equal(document.activeElement, editor);
  assert.equal(editor.readOnly, true);
  assert.equal(locked, surface);
  assert.equal(toolbarButton('Game controls').getAttribute('aria-pressed'), 'true');
  const configured = () => emit({ type: 'config', config: { gameMode: true, lockMouse: true, remoteKeys: true }, patch: { lockMouse: true } });
  await act(async () => configured());
  const events = () => input.mock.calls.map(call => call.arguments[1].type);
  assert.deepEqual(events(), ['focus', 'focus']);
  await act(async () => {
    for (const type of ['keydown', 'keyup']) editor.dispatchEvent(new KeyboardEvent(type, {
      code: 'KeyS', key: 'Process', keyCode: 229, bubbles: true, cancelable: true,
    }));
  });
  assert.deepEqual(events().slice(-2), ['key', 'key']);
  await act(async () => {
    editor.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyG', ctrlKey: true, altKey: true, bubbles: true }));
  });
  assert.equal(locked, null);
  assert.ok(!document.querySelector('button[aria-label="Game controls"]'));
  assert.ok(byText('Desktop controls'));
  await act(async () => configured());
  assert.equal(events().at(-1), 'blur');
  await click(byText('Resume control'));
  assert.equal(locked, surface);
  assert.equal(requests, 2);
  assert.ok(!events().includes('button'));
  await act(async () => {
    editor.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyG', ctrlKey: true, altKey: true, bubbles: true }));
  });
  await click(byText('Desktop controls'));
  assert.equal(locked, null);
  assert.equal(requests, 2);
  assert.equal(toolbarButton('Game controls').getAttribute('aria-pressed'), 'false');
  assert.equal(surface.querySelector('textarea')!.readOnly, false);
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
  assert.match(document.body.textContent!, /Ctrl\+Option\+G/);
});

test('TD Remote waits without a second consent form and requests only a transient password', async t => {
  const { NativeApprovalCard } = await import('./NativeApprovalCard');
  const render = mount(t);
  const decision = t.mock.method(sunshine, 'nativeDecision', async () => {});
  const close = t.mock.fn();
  const peer = {
    peerId: 'host', code: '123456', known: false, address: '192.168.0.20', hostDecides: true,
    permissions: { input: true, sound: false, assistant: false, gamepad: false },
  };
  await render(<NativeApprovalCard sessionId="native" peer={{ ...peer, waitingForHost: true }} onClose={close} />);
  assert.equal(document.querySelectorAll('input').length, 0);
  assert.match(document.body.textContent!, /Waiting for approval/);
  assert.match(document.body.textContent!, /123456/);
  await click(byText('Cancel'));
  assert.equal(close.mock.callCount(), 1);
  assert.equal(decision.mock.callCount(), 0);
  await render(<NativeApprovalCard key="password" sessionId="native" peer={{ ...peer, passwordRequired: true }} onClose={close} />);
  assert.equal(document.querySelectorAll('input').length, 1);
  assert.doesNotMatch(document.body.textContent!, /123456/);
  const field = document.querySelector<HTMLInputElement>('input[type=password]')!;
  field.value = 'example QA value';
  await click(byText('Connect'));
  assert.equal(decision.mock.callCount(), 1);
  assert.equal(decision.mock.calls[0].arguments[1].password, 'example QA value');
  assert.deepEqual(decision.mock.calls[0].arguments[1].permissions, peer.permissions);
  assert.equal(field.value, '');
});
