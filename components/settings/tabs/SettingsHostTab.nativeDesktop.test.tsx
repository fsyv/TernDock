import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React, { act } from 'react';
import { approveHost, hostEvent, validHostEvent, viewOnly, type HostApproval, type HostCommand, type HostEvent, type HostSnapshot } from '../../../domain/nativeHost';
import { createDomRenderer, installDomEnvironment } from '../../test-support/renderReactDom';
import { extraGrant } from '../../../domain/nativeGrants';
import { hostNetworks } from '../../../domain/hostNetwork';

const plugin = {
  id: 'td.test-host', enabled: true,
  manifest: { name: 'Test Host', main: { native: { api: 2, kind: 'host', defaultPort: 45970, capabilities: ['standby', 'applications'] } } },
} as unknown as NetcattyInstalledPlugin;
const peerId = 'c'.repeat(64);
const request: HostApproval = {
  type: 'approval', peerId, code: '000123', known: false, address: '192.168.1.42',
  permissions: { ...viewOnly, input: true, assistant: true, gamepad: true },
};
const idle: HostSnapshot = {
  type: 'state', listening: false, connected: false, addresses: ['192.168.1.9'], port: 45970,
  interfaceNames: { '192.168.1.9': 'Ethernet' },
  networkCategories: { '192.168.1.9': 'private' },
  devices: [], standby: 'notInstalled',
};

test('loopback QA and normal Host choose different defaults without trusting a virtual adapter', () => {
  const interfaces = {
    '10.20.10.1': 'et_1_test', '172.21.10.1': 'vEthernet (Default Switch)',
    '172.28.20.1': 'vEthernet (WSL)', '192.168.1.20': '以太网',
  };
  const network = { addresses: Object.keys(interfaces), interfaceNames: interfaces,
    networkCategories: { '10.20.10.1': 'private', '192.168.1.20': 'public' } as const };
  assert.equal(hostNetworks(network, true).initial, '127.0.0.1');
  assert.equal(hostNetworks({addresses: []}, true).initial, '127.0.0.1');
  assert.equal(hostNetworks(network, false).initial, '192.168.1.20');
  assert.equal(hostNetworks({ ...network, addresses: network.addresses.slice(0,3) }, false).initial, '');
  assert.deepEqual(hostNetworks({ addresses: ['127.0.0.1'] }, false).addresses, []);
});

test('adapter labels are bounded and can name only an advertised LAN address', () => {
  assert.equal(validHostEvent(idle), true);
  assert.equal(validHostEvent({ ...idle, virtualDisplayStatus: 'rdp' }), true);
  assert.equal(validHostEvent({ ...idle, virtualDisplayStatus: 'unknown' }), false);
  assert.equal(validHostEvent({ ...idle, interfaceNames: undefined }), true);
  for (const networkCategories of [
    null, ['private'], { '10.0.0.1': 'domain' }, { '192.168.1.9': 'unknown' }, { '192.168.1.9': true },
  ]) assert.equal(validHostEvent({ ...idle, networkCategories }), false);
  assert.equal(validHostEvent({ ...idle, networkCategories: { '192.168.1.9': null } }), true);
  for (const interfaceNames of [
    null, ['Ethernet'], { '8.8.8.8': 'Wi-Fi' }, { '192.168.1.10': 'Other' },
    { '192.168.1.9': 1 }, { '192.168.1.9': 'a'.repeat(65) }, { '192.168.1.9': 'bad\nname' },
    { '192.168.1.9': 'Wi-Fi\u202e' },
  ]) assert.equal(validHostEvent({ ...idle, interfaceNames }), false);
});

test('Mac menu events keep the pending deadline and retire a disabled discovery ID', () => {
  assert.ok(validHostEvent({ type: 'openSettings' }));
  assert.ok(validHostEvent({ ...request, remainingMs: 0 }));
  for (const remainingMs of [-1, 88001, 1.1, '12']) assert.equal(validHostEvent({ ...request, remainingMs }), false);
  const discovery = { type: 'discovery', enabled: true, discoveryId: 'FEDCBA987654' } as const;
  assert.ok(validHostEvent(discovery));
  assert.equal(validHostEvent({ ...discovery, discoveryId: 'wrong' }), false);
  const enabled = hostEvent({ snapshot: { ...idle, listening: true } }, discovery);
  assert.equal(enabled.snapshot?.discoveryId, discovery.discoveryId);
  const disabled = hostEvent(enabled, { type: 'discovery', enabled: false });
  assert.equal(disabled.snapshot?.discoveryId, null);
  assert.equal(disabled.snapshot?.discovery, false);
});

test('a newly paired device can be revoked before its first session ends', () => {
  const sharing: HostEvent = { type: 'sharing', address: request.address, peerId, permissions: viewOnly,
    devices: [{ peer_id: peerId, label: 'Laptop', access: 'confirm_each_time', permissions: viewOnly }] };
  assert.equal(validHostEvent({ ...sharing, devices: [{ peer_id: 'broken' }] }), false);
  assert.ok(validHostEvent(sharing));
  const view = hostEvent({ snapshot: { ...idle, listening: true } }, sharing);
  assert.equal(view.snapshot?.connected, true);
  assert.equal(view.snapshot?.devices[0].peer_id, view.sharing?.peerId);
  assert.deepEqual(hostEvent(view, idle).snapshot?.devices, []);
});

test('Host history accepts only known actions, safe timestamps and well-formed grants', () => {
  const entry = { action: 'connected' as const, at: 1788888888, permissions: viewOnly };
  const event = { type: 'sharing' as const, address: request.address, permissions: viewOnly, audit: [entry] };
  assert.ok(validHostEvent(event));
  assert.deepEqual(hostEvent({ snapshot: idle }, event).snapshot?.audit, [entry]);
  for (const reason of ['timeout', 'cancelled']) {
    assert.ok(validHostEvent({ ...idle, audit: [{ at: entry.at, action: 'denied', reason }] }));
  }
  for (const audit of [[{ ...entry, action: 'unrecognized' }], [{ ...entry, at: -1 }],
    [{ ...entry, reason: 'timeout' }], [{ at: entry.at, action: 'denied', reason: 'arbitrary' }],
    [{ ...entry, permissions: { input: 1 } }], Array(33).fill(entry)]) {
    assert.ok(!validHostEvent({ ...idle, audit }));
    assert.ok(!validHostEvent({ ...event, audit }));
  }
});

test('approval is limited to this request and cannot upgrade prior trust', () => {
  assert.equal(validHostEvent({ ...request, unattendedAvailable: 'yes' }), false);
  assert.equal(validHostEvent({ ...request, identityChanged: 1 }), false);
  assert.equal(validHostEvent({ ...request, needsRepair: 'false' }), false);
  assert.equal(approveHost(request, viewOnly, 'unattended', 'Laptop').mode, 'once');
  assert.equal(approveHost({ ...request, unattendedAvailable: true }, viewOnly, 'unattended', 'Laptop').mode, 'unattended');
  for (const invalid of [{ code: '' }, { code: '12345' }, { peerId: 'broken' }, { permissions: {} }, { address: '8.8.8.8' }]) {
    assert.equal(validHostEvent({ ...request, ...invalid }), false);
  }
  assert.deepEqual(approveHost({ ...request, known: true }, { ...viewOnly, sound: true }, 'unattended', 'attempt'), {
    type: 'approve', mode: 'once', code: request.code, peerId, permissions: viewOnly,
  });
  assert.deepEqual(approveHost(request, { ...viewOnly, input: true }, 'remember', '  Laptop '), {
    type: 'approve', mode: 'remember', code: request.code, peerId, label: 'Laptop',
    permissions: { ...viewOnly, input: true },
  });
});

test('Host classifies peer cancellation by code and keeps unrelated failures visible', () => {
  const pending = hostEvent({ snapshot: { ...idle, listening: true } }, request);
  const error = hostEvent(pending, { type: 'error', message: '对方未允许连接' });
  assert.equal(error.error, '对方未允许连接');
  assert.equal(error.peerCancelled, false);
  const cancelled = hostEvent(pending, { type: 'error', code: 'peerCancelled', message: 'Cancelled at viewer' });
  assert.equal(cancelled.peerCancelled, true);
  assert.equal(cancelled.approval, undefined);
  assert.equal(cancelled.error, undefined);
});

test('waiting for login is distinct from a paused session or a pending service update', () => {
  const pending = { ...idle, standby: 'waitingForLogin' as const, restore: true, restorePending: true };
  assert.ok(validHostEvent(pending));
  for (const reason of ['login', 'network', 'service', 'port', 'retry', 'checking']) {
    assert.ok(validHostEvent({ ...pending, restoreReason: reason }));
  }
  assert.ok(!validHostEvent({ ...pending, restoreReason: 'other' }));
  assert.ok(validHostEvent({ ...idle, restoreFailed: true }));
  assert.ok(!validHostEvent({ ...pending, restoreFailed: true }));
  assert.ok(!validHostEvent({ ...idle, restoreFailed: 'false' }));
  assert.ok(!validHostEvent({ ...idle, restoreReason: 'login' }));
  assert.ok(!validHostEvent({ ...pending, connected: true }));
  assert.ok(!validHostEvent({ ...pending, listening: true }));
  assert.ok(!validHostEvent({ ...pending, restore: false }));
  assert.ok(!validHostEvent({ ...pending, standbyUpdate: 'yes' }));
  const active = hostEvent({ snapshot: idle }, { type: 'sharing', address: request.address,
    permissions: viewOnly, peerId, paused: true });
  const waiting = hostEvent(active, pending);
  assert.equal(waiting.sharing, undefined);
  assert.equal(waiting.paused, false);
  assert.equal(waiting.snapshot?.standby, 'waitingForLogin');
  const ready = hostEvent(waiting, { ...idle, standby: 'available', standbyUpdate: true });
  assert.equal(ready.snapshot?.standbyUpdate, true);
  assert.equal(ready.snapshot?.restorePending, undefined);
});

test('host exit clears the stale peer and controls, ordinary errors preserve the session', () => {
  const active = hostEvent({ snapshot: idle }, { type: 'sharing', address: request.address,
    permissions: viewOnly, peerId, paused: true });
  const error = { type: 'error', message: 'Refresh' } as const;
  assert.equal(hostEvent(active, error).sharing?.peerId, peerId);
  const exited = { ...error, code: 'hostExited' };
  assert.ok(validHostEvent(exited));
  assert.deepEqual(hostEvent(active, exited), { error: 'Refresh' });
});

async function hostSettings(t: TestContext, expectedPluginId = plugin.id) {
  const dom = installDomEnvironment();
  const overrides = new Map<string, PropertyDescriptor | undefined>();
  for (const key of ['NodeFilter', 'FormData', 'HTMLInputElement', 'MutationObserver', 'Element', 'DocumentFragment', 'requestAnimationFrame', 'cancelAnimationFrame']) {
    overrides.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    const value = key === 'requestAnimationFrame' ? (callback: () => void) => setTimeout(callback, 0)
      : key === 'cancelAnimationFrame' ? clearTimeout : dom.window[key as keyof Window];
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { I18nProvider } = await import('../../../application/i18n/I18nProvider');
  const { Tabs } = await import('../../ui/tabs');
  const { default: SettingsHostTab } = await import('./SettingsHostTab');
  const renderer = await createDomRenderer(document);
  type Listener = (message: { payload: { pluginId: string; event: HostEvent } }) => void;
  let listener: Listener | undefined;
  const commands: HostCommand[] = [];
  Object.assign(dom.window, { __TAURI__: {
    webviewWindow: { getCurrentWebviewWindow: () => ({
      label: 'settings',
      async listen(name: string, handler: Listener) {
        assert.equal(name, 'td-native-host');
        listener = handler;
        return () => { listener = undefined; };
      },
    }) },
    core: { async invoke(method: string, args: { pluginId: string; command: HostCommand }) {
      assert.equal(method, 'native_host');
      assert.equal(args.pluginId, expectedPluginId);
      assert.ok(listener);
      commands.push(args.command);
    } },
  } });
  t.after(async () => {
    await renderer.unmount();
    // Radix defers focus restoration to the next task. Keep the same DOM
    // realm installed until the last standalone confirmation has unmounted.
    await new Promise<void>(resolve => setTimeout(resolve, 0));
    dom.cleanup();
    for (const [key, descriptor] of overrides) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    assert.equal(listener, undefined);
  });
  const emit = (event: HostEvent, pluginId = expectedPluginId) => act(async () => { listener!({ payload: { pluginId, event } }); });
  const click = (label: string) => act(async () => {
    const button = [...document.querySelectorAll('button')].find(b => b.textContent === label);
    assert.ok(button && !button.disabled, label);
    button.click();
  });
  return { dom, renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands, getListener: () => listener };
}

test('Host history never attributes a timeout or cancellation to an explicit refusal', async t => {
  const { renderer, I18nProvider } = await hostSettings(t);
  const { HostSharingHistory } = await import('./HostSharingHistory');
  const at = 1788888888;
  await renderer.render(<I18nProvider locale="zh-CN">
    <HostSharingHistory entries={[
      { at, action: 'denied', reason: 'timeout' },
      { at, action: 'denied', reason: 'cancelled' },
      { at, action: 'denied' },
    ]} />
  </I18nProvider>);
  assert.deepEqual([...document.querySelectorAll('ol li span')].map(el => el.textContent),
    ['等待确认超时', '已取消连接请求', '连接未获授权']);
});

test('TD Host keeps the last device action scrollable above its floating notice while listening', async t => {
  const host = { ...plugin, id: 'terndock.host' };
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const devices = [{ peer_id: peerId, label: 'Laptop', access: 'confirm_each_time' as const, permissions: viewOnly }];
  for (const listening of [false, true, false]) {
    await emit({ ...idle, listening, address: listening ? idle.addresses[0] : undefined, devices, audit: [] });
    const section = document.getElementById('settings-anchor-host-devices')!;
    assert.ok(section.textContent?.includes('Revoke'));
    assert.equal(section.querySelector('details')?.open, false);
    assert.equal(section.classList.contains('pb-32'), listening);
  }
});

test('device setup requires an explicit local choice and never suggests adding a driver in RDP', async t => {
  const { renderer, click } = await hostSettings(t);
  const { HostDeviceSetup } = await import('./HostDeviceSetup');
  const { deviceChecks } = await import('../../../infrastructure/services/nativeDeviceChecks');
  const refresh = t.mock.fn(() => {});
  const add = t.mock.method(deviceChecks, 'addDisplayDriver', async () => 'staged' as const);
  const show = (status: HostSnapshot['virtualDisplayStatus'], connected = false, tdHost = true) =>
    renderer.render(<HostDeviceSetup anchorId="devices" zh={false} connected={connected} tdHost={tdHost}
      capabilities={['gamepad', 'microphone', 'virtualDisplays']} busy={false} refresh={refresh}
      snapshot={{ ...idle, virtualDisplayStatus: status, gamepadAvailable: false }}
      microphone={{ type: 'micOutput', endpoint: 'unplugged', outputs: ['CABLE Input'] }}
      onMicrophone={() => assert.fail('a missing endpoint must not select another device')} />);
  await show('rdp');
  assert.match(document.body.textContent!, /RDP session/);
  assert.match(document.body.textContent!, /Forwarding paused/);
  assert.doesNotMatch(document.body.textContent!, /Add driver/);
  await show('unavailable', false, false);
  assert.doesNotMatch(document.body.textContent!, /RustDeskIddDriver/);
  await show('unavailable', true);
  assert.ok(![...document.querySelectorAll('button')].some(b => b.textContent === 'Add driver'));
  assert.equal(document.querySelector<HTMLButtonElement>('[role=combobox]')?.disabled, true);
  await show('unavailable');
  assert.equal(add.mock.callCount(), 0);
  await click('Add driver');
  assert.equal(add.mock.callCount(), 1);
  assert.equal(refresh.mock.callCount(), 1);
  await show('ready');
  assert.match(document.body.textContent!, /Ready/);
  assert.doesNotMatch(document.body.textContent!, /RustDeskIddDriver/);
});

test('host can cancel a pending restart while a status refresh is waiting', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs value="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit({ ...idle, listening: true, connected: true });
  await emit({ type: 'sharing', address: request.address, peerId,
    permissions: { ...viewOnly, input: true, extra: extraGrant({ power: true }) } });
  await click('Refresh');
  const pending = { type: 'power', state: 'pending', requestId: 13,
    action: 'restart', seconds: 15, deadline: Date.now() + 15000 } as const;
  await emit(pending);
  await click('Cancel restart');
  assert.deepEqual(commands.at(-1), { type: 'power', action: 'cancel', requestId: 13 });
  const cancelled = { type: 'power', action: 'restart', requestId: 13, state: 'cancelled', seconds: 0 } as const;
  await emit({ ...cancelled, requestId: 12 });
  assert.match(document.body.textContent!, /Cancel restart/);
  await emit(cancelled);
  assert.doesNotMatch(document.body.textContent!, /Cancel restart/);
});

test('a notified offer opens its mounted row on cold replay and from another focused tab', async t => {
  const { dom, renderer, I18nProvider, Tabs, SettingsHostTab, emit, commands } = await hostSettings(t);
  const { TabsList, TabsTrigger } = await import('../../ui/tabs');
  const scrolls: HTMLElement[] = [];
  dom.window.HTMLElement.prototype.scrollTo = function () { scrolls.push(this); };
  function Settings() {
    const [tab, setTab] = React.useState('application');
    return <Tabs value={tab} onValueChange={setTab}>
      <TabsList>
        <TabsTrigger value="application">Application</TabsTrigger>
        <TabsTrigger value="appearance">Appearance</TabsTrigger>
        <TabsTrigger value="host">Host</TabsTrigger>
      </TabsList>
      <SettingsHostTab plugin={plugin} value="host" onReviewTransfers={setTab} />
    </Tabs>;
  }
  await renderer.render(<I18nProvider locale="en"><Settings /></I18nProvider>);
  const selected = () => document.querySelector('[role=tab][aria-selected=true]')?.textContent;
  await emit({ ...idle, listening: true, connected: true });
  await emit({ type: 'sharing', address: request.address, peerId,
    permissions: { ...viewOnly, extra: extraGrant({ files: { toHost: true } }) } });
  const first = { type: 'transfer', id: 1, state: 'offered', incoming: true, kind: 'file',
    name: 'first.txt', size: 16, done: 0, reviewId: 'cold' } as const;
  await emit(first);
  assert.equal(selected(), 'Host');
  assert.equal(document.activeElement?.getAttribute('aria-label'), first.name);
  const appearance = document.querySelectorAll<HTMLElement>('[role=tab]')[1];
  await act(async () => appearance.focus());
  await emit(first);
  assert.equal(selected(), 'Appearance', 'replayed status must not steal focus');
  await emit({ ...first, state: 'cancelled', result: 'peerWithdrew' });
  const next = { ...first, id: 3, name: 'second.txt', reviewId: undefined };
  await emit(next);
  assert.equal(selected(), 'Appearance', 'a new offer needs a new local click');
  await emit({ ...next, reviewId: 'warm' });
  assert.equal(selected(), 'Host');
  assert.equal(document.activeElement?.getAttribute('aria-label'), next.name);
  assert.equal(document.activeElement?.getAttribute('role'), 'group');
  assert.equal(scrolls.length, 2);
  assert.ok(scrolls.every(el => el.hasAttribute('data-settings-scroll-pane')));
  assert.deepEqual(commands, [{ type: 'status' }], 'review does not accept or reject a file');
});

test('Manage apps finds running apps by familiar names and keeps selection separate from access', async t => {
  const { dom, renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  const scrolls: HTMLElement[] = [];
  dom.window.HTMLElement.prototype.scrollTo = function () { scrolls.push(this); };
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  await click('Manage apps');
  assert.equal(document.activeElement?.textContent, 'Add applications…');
  assert.equal(scrolls.length, 1);
  await click('Add applications…');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'browse' });
  const rows = [
    { id: 'one', title: 'Code', path: 'D:\\Apps\\Code.exe', running: false },
    { id: 'two', title: 'Notepad', path: 'C:\\Apps\\Notepad.exe', running: true },
    { id: 'three', title: 'Other', path: 'C:\\Apps\\Other.exe', running: true },
  ];
  await emit({type: 'applications', items: [], candidates: rows});
  const section = document.getElementById('settings-anchor-host-applications')!;
  const search = async (term: string) => {
    const input = section.querySelector<HTMLInputElement>('input[type=search]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, 'value')!.set!.call(input, term);
      input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
    });
  };
  await search('vs code');
  assert.match(section.textContent!, /Code.exe/);
  assert.doesNotMatch(section.textContent!, /Notepad.exe/);
  await click('Select all');
  await search('记事本');
  assert.match(section.textContent!, /Notepad.exe/);
  await click('Select all');
  assert.match(section.textContent!, /Pending approval · Code, Notepad/);
  assert.equal(commands.length, 2);
  await search('missing');
  assert.match(section.textContent!, /Open the app on this PC/);
  await click('Allow selected');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'allow', ids: ['one', 'two'] });
});

test('Steam game access is optional, strictly boolean and bound to one allowed ID', () => {
  const app = { id: 'launcher', title: 'Launcher' };
  const valid = (items: unknown[]) => validHostEvent({ type: 'applications', items });
  assert.ok(valid([app]));
  assert.ok(!validHostEvent({ type: 'applications', items: [app], supportsSteamGames: 'true' }));
  for (const steamGames of [false, true]) assert.ok(valid([{ ...app, steamGames }]));
  for (const steamGames of [null, 1, 'false', {}]) assert.ok(!valid([{ ...app, steamGames }]));
  assert.ok(!valid([app, { ...app, steamGames: true }]));
  assert.ok(!valid([{ ...app, id: ' ', steamGames: true }]));
});

test('only the Host can offer Steam games, separately from app selection, with confirmed saves', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  const section = document.getElementById('settings-anchor-host-applications')!;
  const selector = 'input[aria-label="Allow games launched through Steam"]';
  const control = () => section.querySelector<HTMLInputElement>(selector)!;
  const ordinary = { id: 'ordinary', title: 'Steam' };
  const app = { id: 'pinned', title: 'Launcher' };
  await emit({ type: 'applications', items: [ordinary] });
  assert.doesNotMatch(section.textContent!, /Steam \(game library\)/);
  assert.equal(control(), null);
  await emit({ type: 'applications', items: [ordinary], supportsSteamGames: true });
  assert.match(section.textContent!, /Steam\.exe adds only the Steam client/);
  assert.equal(control(), null);
  await click('Add applications…');
  await emit({ type: 'applications', items: [ordinary], supportsSteamGames: true, candidates: [{ ...app, path: 'C:\\steam.exe', running: true }] });
  assert.match(section.textContent!, /Add applications → Steam \(game library\)/);
  assert.equal(control(), null);
  await click('Select all');
  await click('Allow selected');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'allow', ids: ['pinned'] });
  const list = (steamGames: boolean) => ({ type: 'applications' as const, items: [ordinary, { ...app, steamGames }] });
  await emit(list(false));
  assert.equal(section.querySelectorAll(selector).length, 1);
  await click('Select all (2)');
  assert.equal(control().checked, false);
  assert.equal(commands.filter(cmd => cmd.type === 'applications' && cmd.action === 'steamGames').length, 0);
  await act(async () => control().click());
  const change = { type: 'applications', action: 'steamGames', id: 'pinned', enabled: true };
  assert.deepEqual(commands.at(-1), change);
  await emit(idle);
  assert.equal(control().disabled, true);
  assert.equal(control().checked, false);
  assert.match(section.textContent!, /Saving…/);
  await emit({ ...list(false), error: 'Game library unavailable' });
  assert.equal(control().disabled, false);
  assert.equal(control().checked, false);
  assert.equal(section.querySelector('[role=alert]')?.textContent, 'Game library unavailable');
  await act(async () => control().click());
  assert.equal(section.querySelector('[role=alert]'), null);
  await emit(list(true));
  assert.equal(control().checked, true);
  assert.match(section.textContent!, /keep the existing entry/);
  await emit({ type: 'sharing', address: request.address, permissions: viewOnly, peerId });
  assert.match(section.textContent!, /turn off Steam game sharing now/);
  assert.equal(control().disabled, false);
  const buttons = [...section.querySelectorAll('button')];
  for (const label of ['Add applications…', 'Choose .exe file…', 'Remove']) {
    assert.equal(buttons.find(b => b.textContent === label)?.disabled, true);
  }
  await act(async () => control().click());
  assert.deepEqual(commands.at(-1), { ...change, enabled: false });
  await emit({ ...idle, connected: true, listening: true });
  await emit({ type: 'pause', paused: true });
  assert.equal(control().disabled, true);
  assert.equal(control().checked, true);
  await emit({ ...list(true), error: 'Could not save' });
  assert.equal(control().checked, true);
  assert.equal(control().disabled, false);
  await act(async () => control().click());
  assert.deepEqual(commands.at(-1), { ...change, enabled: false });
  await emit(list(false));
  assert.equal(control().checked, false);
  assert.equal(control().disabled, true);
  await emit({ type: 'pause', paused: false });
  assert.equal(control().disabled, true);
  const count = commands.length;
  await act(async () => control().click());
  assert.equal(commands.length, count);
  await emit(list(true));
  await act(async () => control().click());
  assert.equal(control().disabled, true);
  await click('Stop sharing');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
});

test('bulk app approval reviews exact paths and cancellation keeps the selection private', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  const rows = ['One', 'Two', 'Three'].map(id => ({ id, title: 'Editor', path: id + '/Editor.exe', running: true }));
  await emit({ type: 'applications', items: [], candidates: rows });
  await click('Select all (3)');
  await click('Review 3 apps…');
  const review = document.querySelector('[role=dialog]')!;
  for (const row of rows) assert.ok(review.textContent?.includes(row.path));
  await click('Cancel');
  assert.ok(!commands.some(command => command.type === 'applications' && command.action === 'allow'));
  const section = document.getElementById('settings-anchor-host-applications')!;
  const boxes = section.querySelectorAll<HTMLInputElement>('input[type=checkbox]:checked');
  assert.equal(boxes.length, 3);
  await act(async () => { boxes[2].click(); });
  await click('Review 2 apps…');
  const dialog = document.querySelector('[role=dialog]')!;
  assert.ok(!dialog.textContent?.includes(rows[2].path));
  await click('Allow 2 apps');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'allow', ids: ['One', 'Two'] });
});

test('review and approve the full selection across 32 apps', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  const rows = Array.from({ length: 40 }, (_, i) => ({
    id: 'app' + i, title: 'Editor ' + i, path: 'C:/Editor' + i + '.exe', running: true,
  }));
  await emit({ type: 'applications', items: [], candidates: rows });
  await click('Select all (40)');
  assert.doesNotMatch(document.getElementById('settings-anchor-host-applications')!.textContent!, /\/\s*32\b/);
  await click('Review 40 apps…');
  assert.ok(document.querySelector('[role=dialog]')?.textContent?.includes(rows[39].path));
  await click('Allow 40 apps');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'allow', ids: rows.map(r => r.id) });
});

test('cached expired app choices cannot be approved and a rescan requires fresh selection', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  const rows = [{ id: 'old', title: 'Code', path: 'D:/Apps/Code.exe', running: true }];
  const expired = { type: 'applications' as const, items: [], candidates: rows, candidatesExpireAt: Date.now() - 1 };
  await emit(expired);
  const section = document.getElementById('settings-anchor-host-applications')!;
  const disabled = () => Array.from(section.querySelectorAll('button')).find(b => b.textContent === 'Allow selected')?.disabled;
  assert.match(section.textContent!, /This list expired/);
  assert.equal(disabled(), true);
  await click('Rescan');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'browse' });
  await emit({ ...expired, candidates: [{ ...rows[0], id: 'fresh' }], candidatesExpireAt: Date.now() + 600000 });
  assert.doesNotMatch(section.textContent!, /This list expired/);
  assert.equal(disabled(), true);
  await click('Select all');
  assert.equal(disabled(), false);
  await click('Allow selected');
  assert.deepEqual(commands.at(-1), { type: 'applications', action: 'allow', ids: ['fresh'] });
});

test('TD Host login startup is opt-in, separate from desktop startup and verified against Windows', async t => {
  const host = { ...plugin, id: 'terndock.host' };
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" appLockEnabled autoLaunch
      setAutoLaunch={() => assert.fail('must not change desktop startup')}
      setCloseToTray={() => assert.fail('must not change tray preferences')} />
  </Tabs></I18nProvider>);
  const network = { ...idle, automaticAddresses: idle.addresses, standby: 'available' as const, standbyOwned: true };
  const start = () => Array.from(document.querySelectorAll('button')).find(b => b.textContent === 'Start automatic sharing')!;
  assert.equal(validHostEvent({ ...network, startAtLogin: 'true' }), false);
  await emit({ ...network, standbyOwned: false });
  assert.ok(start().disabled);
  await emit({ ...network, restoreFailed: true });
  assert.match(document.body.textContent!, /Sharing did not resume/);
  assert.ok(!start().disabled);
  await emit(network);
  assert.doesNotMatch(document.body.textContent!, /Sharing did not resume/);
  assert.ok(!start().disabled);
  assert.doesNotMatch(document.body.textContent!, /Launch TernDock at Windows sign-in|Keep running in the tray/);
  assert.match(document.body.textContent!, /TD Host cannot show the Windows sign-in screen/);
  assert.match(document.body.textContent!, /Connections still need approval/);
  assert.match(document.body.textContent!, /Unlock TernDock after sign-in/);
  await click('Start automatic sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970,
    restore: true, startAtLogin: true, automaticAddresses: idle.addresses });
  const live = { ...network, listening: true, address: idle.addresses[0], restore: true };
  await emit({ ...live, startAtLogin: false });
  assert.match(document.body.textContent!, /Check Windows Startup apps/);
  await emit({ ...live, startAtLogin: true, devices: [
    { peer_id: peerId, label: 'Laptop', access: 'unattended', permissions: viewOnly },
  ] });
  assert.doesNotMatch(document.body.textContent!, /Connections still need approval|Check Windows Startup apps/);
  assert.match(document.body.textContent!, /Stop sharing to turn off automatic startup/);
  await click('Stop sharing');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
  await emit({ ...network, startAtLogin: false });
  assert.ok(!start().disabled);
  await click('Share this time');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970,
    restore: false, automaticAddresses: idle.addresses });
});

test('TD Host starts directly across eligible routes and keeps addresses in details only', async t => {
  const host = { ...plugin, id: 'terndock.host' };
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const addresses = ['10.0.0.2', '192.168.1.9'];
  const network = { ...idle, addresses, automaticAddresses: addresses,
    networkCategories: { '10.0.0.2': 'private', '192.168.1.9': 'private' } as const };
  assert.equal(validHostEvent({ ...network, automaticAddresses: ['10.1.1.1'] }), false);
  await emit(network);
  assert.doesNotMatch(document.body.textContent!, /10\.0\.0\.2|45970|Choose a network|Sharing network/);
  assert.equal(document.querySelector('input[type=radio]'), null);
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: addresses[0], port: 45970,
    restore: false, automaticAddresses: addresses });
  await emit({ ...network, listening: true, address: addresses[0], listeningAddresses: addresses });
  const info = [...document.querySelectorAll('details')].find(d => d.textContent?.includes('Manual connection details'));
  assert.ok(info && !info.open);
  assert.match(info.textContent!, /192\.168\.1\.9:45970/);
  await click('Stop sharing');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
  await emit({ ...network, automaticAddresses: [] });
  assert.match(document.body.textContent!, /trusted home or work/);
  await emit({ ...idle, addresses: [], automaticAddresses: [], interfaceNames: {}, networkCategories: {} });
  assert.match(document.body.textContent!, /Connect to Wi-Fi/);
});

test('TD Host shows discovery only during trusted sharing and keeps it opt-in', async t => {
  const host = { ...plugin, id: 'terndock.host', manifest: { name: 'TD Host', main: {
    native: { ...plugin.manifest!.main.native!, capabilities: ['discovery'] },
  } } } as unknown as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const listening = { ...idle, automaticAddresses: idle.addresses, listening: true, address: idle.addresses[0] };
  const toggle = () => document.querySelector<HTMLElement>('[aria-label="Visible to nearby computers"]');
  await emit({ ...listening, networkCategories: { [idle.addresses[0]]: 'public' } });
  assert.equal(toggle(), null);
  await emit(listening);
  assert.ok(toggle());
  assert.deepEqual(commands, [{ type: 'status' }]);
  await act(async () => { toggle()!.click(); });
  assert.deepEqual(commands.at(-1), { type: 'discovery', enabled: true });
  await emit({ ...listening, discovery: true, discoveryId: '0123456789AB' });
  assert.match(document.body.textContent!, /TernDock · 6789AB/);
  await emit(idle);
  assert.equal(toggle(), null);
  assert.doesNotMatch(document.body.textContent!, /6789AB/);
});

test('one network needs only Start sharing, and advanced settings never start a listener automatically', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit(idle);
  const fieldset = () => document.querySelector<HTMLInputElement>('input[type=radio]')!.closest('fieldset')!;
  assert.ok(fieldset().hidden);
  assert.match(document.body.textContent!, /192\.168\.1\.9:45970/);
  await click('Advanced settings');
  assert.equal(fieldset().hidden, false);
  await click('Advanced settings');
  assert.ok(fieldset().hidden);
  assert.deepEqual(commands, [{ type: 'status' }]);
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970, restore: false });
});

test('manual address and port survive collapsing options, and an invalid port cannot be hidden', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands, dom } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  const other = '10.1.2.3';
  await emit({ ...idle, addresses: [...idle.addresses, other],
    interfaceNames: { ...idle.interfaceNames, [other]: 'VirtualBox' },
    networkCategories: { ...idle.networkCategories, [other]: 'private' }, standby: 'available' });
  await click('Advanced settings');
  const port = document.querySelector<HTMLInputElement>('input[aria-label="Port"]')!;
  const setPort = (value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, 'value')!.set!.call(port, value);
    port.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
  });
  await act(async () => document.querySelector<HTMLInputElement>(`input[type=radio][value="${other}"]`)!.click());
  await setPort('65536');
  assert.equal(port.closest('fieldset')!.hidden, false);
  assert.equal(port.getAttribute('aria-invalid'), 'true');
  assert.ok([...document.querySelectorAll('button')].find(b => b.textContent === 'Start sharing')!.disabled);
  await setPort('45888');
  await click('Advanced settings');
  assert.equal(port.closest('fieldset')!.hidden, true);
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: other, port: 45888, restore: false });
});

test('settings subscribes before requesting status, shares explicitly, and scopes grants to a single request', async t => {
  const { dom, renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands, getListener } = await hostSettings(t);
  const notices: boolean[] = [];
  const jumps: string[] = [];
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" onIncoming={(_, ready) => notices.push(ready)}
      onReviewTransfers={value => jumps.push(value)} />
  </Tabs></I18nProvider>);
  assert.deepEqual(commands, [{ type: 'status' }]);
  const start = () => [...document.querySelectorAll('button')].find(b => b.textContent?.startsWith('Start sharing'))!;
  const choices = () => [...document.querySelectorAll<HTMLInputElement>('input[type=radio]')];
  await emit({ ...idle, addresses: ['192.168.1.9', '10.0.0.2'],
    networkCategories: { ...idle.networkCategories, '10.0.0.2': 'private' },
    interfaceNames: { ...idle.interfaceNames, '10.0.0.2': 'Wi-Fi' } });
  assert.equal(choices().length, 2);
  assert.ok(document.getElementById('settings-anchor-host-applications')?.textContent?.includes('Allowed applications'));
  assert.ok(start().disabled && choices().every(r => !r.checked));
  assert.match(document.body.textContent!, /Ethernet/);
  assert.match(document.body.textContent!, /Wi-Fi/);
  assert.match(document.body.textContent!, /Choose a network to share on/);
  assert.equal(choices()[0].closest('fieldset')!.hidden, false);
  await act(async () => choices()[0].click());
  assert.ok(!start().disabled);
  assert.equal(start().textContent, 'Start sharing');
  await emit({ ...idle, networkCategories: { '192.168.1.9': null } });
  assert.ok(start().disabled);
  await act(async () => choices()[0].click());
  assert.match(document.body.textContent!, /network type is unknown/);
  assert.equal(start().textContent, 'Start sharing (ask every time)');
  await emit({ ...idle, standby: 'available', networkCategories: { '192.168.1.9': 'public' } });
  assert.ok(start().disabled, 'network type changed without an IP change');
  await act(async () => choices()[0].click());
  assert.match(document.body.textContent!, /firewall may block/);
  assert.match(document.body.textContent!, /share only on a trusted LAN/);
  assert.match(document.body.textContent!, /This network requires verification for each connection/);
  assert.ok(document.querySelector<HTMLButtonElement>('[role=switch][aria-label="Resume sharing when TernDock starts"]')!.disabled);
  assert.ok(!start().disabled, 'attended sharing remains a local decision');
  assert.equal(start().textContent, 'Start sharing (ask every time)');
  await click('Start sharing (ask every time)');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970, restore: false });
  await emit({ ...idle, listening: true, address: idle.addresses[0], standby: 'available',
    networkCategories: { '192.168.1.9': 'public' },
    devices: [{ peer_id: peerId, label: 'Laptop', access: 'unattended', permissions: viewOnly }] });
  assert.match(document.body.textContent!, /Each connection needs your approval/);
  assert.match(document.body.textContent!, /If no request arrives/);
  assert.doesNotMatch(document.body.textContent!, /Only devices with unattended access/);
  await emit({ ...idle, listening: true, address: idle.addresses[0], standby: 'available',
    networkCategories: { '192.168.1.9': 'private' },
    devices: [{ peer_id: peerId, label: 'Laptop', access: 'unattended', permissions: viewOnly }] });
  assert.match(document.body.textContent!, /Only devices with unattended access/);
  await emit({ ...idle, standby: 'waitingForLogin' });
  assert.match(document.body.textContent!, /Service running/);
  assert.match(document.body.textContent!, /Sign in and unlock Windows locally or via RDP/);
  assert.ok(document.querySelector<HTMLButtonElement>('[role=switch][aria-label="Resume sharing when TernDock starts"]')!.disabled);
  assert.doesNotMatch(document.body.textContent!, /Enable the service and sign in/);
  await emit({ ...idle, interfaceNames: { '192.168.1.9': 'Replacement VPN' } });
  assert.ok(start().disabled, 'a replacement adapter must be chosen explicitly even if the IP is unchanged');
  await emit({ ...idle, gamepadAvailable: false });
  assert.ok(start().disabled && choices().length === 1);
  await act(async () => choices()[0].click());
  assert.match(document.body.textContent!, /virtual gamepad driver/);
  await click('Start sharing');
  assert.match(document.body.textContent!, /Starting sharing/);
  assert.doesNotMatch(document.body.textContent!, /Sharing enabled/);
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970, restore: false });
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  assert.match(document.body.textContent!, /Sharing enabled/);
  assert.match(document.body.textContent!, /192\.168\.1\.9:45970/);
  assert.match(document.body.textContent!, /Ethernet/);
  assert.match(document.body.textContent!, /separate confirmation window when Settings is closed or minimized/);
  await emit(request, 'td.wrong');
  assert.equal(document.querySelector('[role=dialog]'), null);
  // A viewer backing out of the code check does not stop the Host listener.
  await emit(request);
  await emit({ type: 'error', code: 'peerCancelled', message: 'Viewer withdrew the request' });
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  assert.equal(document.querySelectorAll('[role=dialog]').length, 0);
  assert.equal(document.querySelector('[role=alert]')?.textContent, undefined);
  assert.match(document.body.textContent!, /The other device cancelled the request/);
  assert.match(document.body.textContent!, /Waiting for connection/);
  await emit(request);
  assert.doesNotMatch(document.body.textContent!, /cancelled the request/);
  await emit({ type: 'error', message: 'Connection failed' });
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  assert.equal(document.querySelector('[role=alert]')?.textContent, 'Connection failed');
  await emit(request);
  assert.match(document.querySelector('[role=dialog]')!.textContent!, /000123/);
  assert.match(document.querySelector('[role=dialog]')!.textContent!, /Request from 192\.168\.1\.42/);
  const origin = document.querySelector('[role=dialog] p bdi[title]');
  assert.equal(origin?.getAttribute('title'), request.address);
  assert.equal(origin?.textContent, request.address);
  const unavailable = document.querySelectorAll<HTMLInputElement>('[role=dialog] input[type=radio]')[2];
  assert.ok(unavailable.disabled);
  const reason = document.getElementById(unavailable.getAttribute('aria-describedby')!);
  assert.match(reason?.textContent ?? '', /Unattended access is unavailable/);
  assert.match(reason?.textContent ?? '', /standby service/i);
  const grants = [...document.querySelectorAll<HTMLInputElement>('[role=dialog] input[type=checkbox]')];
  assert.equal(grants.length, 3);
  assert.ok(grants.every(grant => !grant.checked));
  assert.equal(grants[1].disabled, true);
  await act(async () => grants[0].click());
  await act(async () => grants[1].click());
  await act(async () => grants[2].click());
  assert.match(document.querySelector('[role=dialog]')!.textContent!, /Allow selected access/);
  assert.equal(grants[1].checked, true);
  assert.equal(grants[2].checked, true);
  await act(async () => grants[0].click());
  assert.equal(grants[1].checked, false);
  assert.equal(grants[2].checked, false);
  await click('Allow viewing only');
  assert.deepEqual(commands.at(-1), { type: 'approve', peerId, code: request.code, permissions: viewOnly, mode: 'once' });
  await emit({ type: 'sharing', address: request.address, permissions: viewOnly });
  const offered = { type: 'transfer', id: 45, state: 'offered', incoming: true, kind: 'file',
    name: 'readme.txt', size: 16, done: 0 } as const;
  await emit(offered);
  assert.equal(notices.at(-1), true);
  assert.deepEqual(jumps, []);
  await emit({ ...offered, reviewId: 'local-click' });
  assert.deepEqual(jumps, ['host']);
  assert.equal(commands.some(command => command.type === 'transfer'), false);
  await emit({ ...offered, state: 'cancelled' });
  assert.equal(notices.at(-1), false);
  await click('Pause');
  assert.deepEqual(commands.at(-1), { type: 'pause', paused: true });
  await emit({ type: 'pause', paused: true });
  await click('Resume');
  assert.deepEqual(commands.at(-1), { type: 'pause', paused: false });
  await emit({ type: 'pause', paused: false });
  await click('Disconnect');
  assert.deepEqual(commands.at(-1), { type: 'disconnect' });
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await emit({ ...request, unattendedAvailable: true });
  assert.ok(!document.querySelectorAll<HTMLInputElement>('[role=dialog] input[type=radio]')[2].disabled);
  assert.doesNotMatch(document.querySelector('[role=dialog]')!.textContent!, /Unattended access is unavailable/);
  await click('Allow viewing only');
  assert.match(document.body.textContent!, /Waiting for the other device/);
  assert.doesNotMatch(document.body.textContent!, /Waiting for connection|If no request arrives/);
  await click('Cancel request');
  assert.deepEqual(commands.at(-1), { type: 'disconnect' });
  assert.doesNotMatch(document.body.textContent!, /Cancel request/);
  await emit({ ...idle, listening: true, address: idle.addresses[0], standby: 'waitingForLogin' });
  await emit(request);
  assert.match(document.querySelector('[role=dialog]')!.textContent!, /unlocked local or RDP session.*Once or Remember device/);
  await click('Deny');
  assert.deepEqual(commands.at(-1), { type: 'deny' });
  await emit({ ...idle, listening: true, address: idle.addresses[0], restore: true, standby: 'available' });
  assert.match(document.body.textContent!, /Waiting for connection/);
  await emit(request);
  await click('Allow viewing only');
  await click('Stop sharing');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
  await emit(idle);
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await emit({ ...request, permissions: { ...request.permissions, gamepad: false } });
  assert.doesNotMatch(document.querySelector('[role=dialog]')!.textContent!, /gamepad|driver/i);
  assert.equal(document.querySelectorAll('[role=dialog] input[type=checkbox]').length, 2);
  await click('Deny');
  assert.deepEqual(commands.at(-1), { type: 'deny' });
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await emit({ ...request, permissions: viewOnly });
  const viewDialog = document.querySelector('[role=dialog]')!;
  assert.match(viewDialog.textContent!, /Keyboard and mouse control is unavailable/);
  assert.doesNotMatch(viewDialog.textContent!, /gamepad|driver|Grant additional access below/i);
  assert.equal(viewDialog.querySelectorAll('input[type=checkbox]').length, 0);
  assert.doesNotMatch(viewDialog.textContent!, /Paired devices/);
  await click('Deny');
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await emit({ ...request, known: true, label: 'QA', permissions: viewOnly });
  const pairedDialog = document.querySelector('[role=dialog]')!;
  assert.match(pairedDialog.textContent!, /Settings → Host → Paired devices/);
  assert.equal(pairedDialog.querySelectorAll('input').length, 0);
  await click('Deny');
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await click('Stop sharing');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
  await emit(idle);
  await click('Enable standby');
  assert.equal(commands.at(-1)?.type, 'stopSharing');
  await click('Continue');
  assert.deepEqual(commands.at(-1), { type: 'standby', enabled: true });
  await emit({ ...idle, standby: 'available', standbyUpdate: true });
  const before = commands.length;
  await click('Update service');
  assert.match(document.body.textContent!, /Update and start the service/);
  await emit({ ...idle, listening: true, connected: true, standby: 'available', standbyUpdate: true });
  assert.doesNotMatch(document.body.textContent!, /Update and start the service/);
  assert.equal(commands.length, before, 'a service update must not interrupt an incoming session');
  await emit({ ...idle, standby: 'available', standbyUpdate: true });
  await click('Update service');
  await click('Continue');
  assert.deepEqual(commands.at(-1), { type: 'standby', enabled: true });
  await emit({ ...idle, standby: 'available', devices: [{ peer_id: peerId, label: 'Laptop', access: 'unattended', permissions: viewOnly }] });
  await click('Revoke');
  assert.equal(commands.at(-1)?.type, 'standby');
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[role=dialog] button')].find(b => b.textContent === 'Revoke')!.click());
  assert.deepEqual(commands.at(-1), { type: 'revoke', peerId });
  await emit({ ...idle, standby: 'available', listening: true, address: idle.addresses[0] });
  await emit({ type: 'sharing', address: request.address, peerId, permissions: viewOnly,
    devices: [{ peer_id: peerId, label: 'Laptop', access: 'unattended', permissions: viewOnly }] });
  await click('Limit access');
  assert.match(document.body.textContent!, /Saving ends the current connection/);
  const saveAccess = [...document.querySelectorAll<HTMLButtonElement>('[role=dialog] button')]
    .find(button => button.textContent === 'Save permissions');
  assert.ok(saveAccess?.disabled, 'an unchanged policy must not end sharing');
  await act(async () => document.querySelector<HTMLInputElement>('[role=dialog] input[type=checkbox]')!.click());
  await click('Save permissions');
  assert.deepEqual(commands.at(-1), { type: 'restrict', peerId, permissions: viewOnly, requireConfirmation: true });
  await emit({ ...idle, standby: 'available' });
  const resume = () => document.querySelector<HTMLButtonElement>('[role=switch][aria-label="Resume sharing when TernDock starts"]')!;
  await act(async () => resume().click());
  assert.match(document.body.textContent!, /Launch at login is off/);
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970, restore: true });
  await emit({ ...idle, standby: 'available', listening: true, restore: true });
  await click('Stop sharing');
  await emit({ ...idle, standby: 'available', restore: false });
  assert.equal(resume().getAttribute('aria-checked'), 'false');
  await emit({ ...idle, standby: 'waitingForLogin', restore: true, restorePending: true });
  assert.match(document.body.textContent!, /Waiting to resume standby/);
  assert.match(document.body.textContent!, /Sign in and unlock Windows locally or over RDP/);
  assert.doesNotMatch(document.body.textContent!, /Sharing enabled/);
  await click('Cancel resumption');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });
  await emit({ ...idle, standby: 'available', restore: false });
  assert.equal(resume().getAttribute('aria-checked'), 'false');
  await renderer.render(<I18nProvider locale="zh-CN"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  await emit({ ...idle, networkCategories: { '192.168.1.9': 'public' } });
  await act(async () => choices()[0].click());
  assert.match(document.body.textContent!, /请逐次核对连接请求/);
  assert.match(document.body.textContent!, /自动待命需要专用网络或域网络/);
  await click('开启共享（每次确认）');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: idle.addresses[0], port: 45970, restore: false });
  await emit({ ...idle, listening: true, address: idle.addresses[0], networkCategories: { '192.168.1.9': 'public' } });
  await emit({ ...request, permissions: { ...request.permissions, sound: true } });
  const publicDialog = document.querySelector('[role=dialog]')!;
  assert.match(publicDialog.textContent!, /请求来自 192\.168\.1\.42/);
  assert.match(publicDialog.textContent!, /公用网络.*逐次确认/);
  assert.doesNotMatch(publicDialog.textContent!, /启用待命服务/);
  const beforeSelection = commands.length;
  const boxes = [...publicDialog.querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
  await click('全选');
  assert.match(publicDialog.textContent!, /已选 4\/4/);
  assert.ok(boxes.every(box => box.checked));
  await click('清空');
  assert.ok(boxes.every(box => !box.checked));
  assert.match(publicDialog.textContent!, /已选 0\/4/);
  await click('勾选键鼠和声音');
  assert.deepEqual(boxes.map(box => box.checked), [true, true, false, false]);
  assert.equal(commands.length, beforeSelection);
  assert.match(publicDialog.textContent!, /验证码一致，允许所选权限/);
  await act(async () => { boxes[0].click(); });
  await act(async () => { boxes[1].click(); });
  await click('验证码一致，仅允许观看');
  assert.match(document.body.textContent!, /等待对方确认/);
  assert.doesNotMatch(document.body.textContent!, /等待连接|如果没有收到请求/);
  await click('取消本次连接');
  assert.deepEqual(commands.at(-1), { type: 'disconnect' });
  await emit({ ...idle, listening: true, address: idle.addresses[0], networkCategories: { '192.168.1.9': 'public' } });
  await emit(request);
  await emit({ type: 'error', code: 'peerCancelled', message: 'Viewer withdrew the request' });
  assert.match(document.body.textContent!, /对方已取消本次连接/);
  await emit(idle); // Stop via the separate indicator, not the settings button.
  assert.doesNotMatch(document.body.textContent!, /对方已取消本次连接|Viewer withdrew the request/);
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await click('停止共享');
  assert.deepEqual(commands.at(-1), { type: 'stopSharing' });

  // Re-open the same UX without a settings listener. The native slot, not
  // the renderer, chooses which extension and peer may receive the decision.
  const { default: HostConsentWindow } = await import('./HostConsentWindow');
  const decisions: Array<{ type: string }> = [];
  Object.assign(dom.window, { __TAURI__: { core: {
    async invoke(name: string, { command }: { command: { type: string } }) {
      assert.equal(name, 'native_host_consent');
      decisions.push(command);
      return command.type === 'review' ? { event: request, remainingMs: 18000 } : null;
    },
  } } });
  await renderer.render(<I18nProvider locale="en"><HostConsentWindow /></I18nProvider>);
  assert.match(document.body.textContent!, /18s left/);
  assert.equal(getListener(), undefined);
  const allow = [...document.querySelectorAll('button')].find(b => b.textContent === 'Allow viewing only')!;
  assert.ok(allow && !allow.closest('.overflow-y-auto'));
  await act(async () => { allow.click(); allow.click(); });
  assert.deepEqual(decisions, [{ type: 'review' }, { type: 'approve', code: request.code, peerId, permissions: viewOnly, mode: 'once' }]);
  await renderer.render(<I18nProvider locale="en"><HostConsentWindow key="expired" /></I18nProvider>);
  await click('Deny');
  assert.deepEqual(decisions.at(-1), { type: 'deny' });
});

test('Host can restore keyboard access to a saved view-only device without revoking it', async t => {
  const host = { ...plugin, id: 'terndock.host',
    manifest: { name: 'TD Host', main: { native: { capabilities: ['input', 'audio'] } } } } as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const accessPolicy = { revision: 13, configured: false, remember: false, permissions: viewOnly };
  const devices = [{ peer_id: peerId, label: 'Laptop', access: 'confirm_each_time' as const, permissions: viewOnly }];
  await emit({ ...idle, accessPolicy, devices });
  await click('Set password');
  assert.equal(document.querySelectorAll('input[type=password]').length, 2);
  await click('Cancel');
  await click('Edit access');
  const box = document.querySelector<HTMLInputElement>('[role=dialog] input[type=checkbox]')!;
  assert.ok(box && !box.checked);
  const dialog = document.querySelector('[role=dialog]')!;
  const save = [...dialog.querySelectorAll('button')].find(button => button.textContent === 'Save permissions')!;
  assert.ok(box.closest('.overflow-y-auto') && !save.closest('.overflow-y-auto'), 'save stays visible on a short RDP desktop');
  assert.equal(save.disabled, true);
  const sound = [...dialog.querySelectorAll('label')].find(label => label.textContent?.includes('Stream computer audio'))!;
  await act(async () => { box.click(); sound.click(); });
  assert.equal(save.disabled, false);
  assert.match(dialog.textContent!, /Unsaved changes/);
  await click('Save permissions');
  assert.deepEqual(commands.at(-1), { type: 'deviceAccess', peerId, revision: 13, access: 'confirm_each_time',
    permissions: { ...viewOnly, input: true, sound: true } });
  await emit({ ...idle, accessPolicy: { ...accessPolicy, revision: 14 },
    devices: [{ ...devices[0], permissions: { ...viewOnly, input: true, sound: true } }] });
  assert.match(document.body.textContent!, /Control keyboard and mouse · Stream computer audio/);
  assert.doesNotMatch(document.body.textContent!, /Unsaved changes/);
});

test('select all respects the grant ceiling and dependencies, and does not trust or save the device', async t => {
  const capabilities = ['input', 'audio', 'gamepad', 'assistant', 'clipboard', 'files', 'images', 'microphone',
    'virtualDisplays', 'privacy', 'applications', 'curtain', 'power'];
  const host = { ...plugin, id: 'terndock.host',
    manifest: { name: 'TD Host', main: { native: { capabilities } } } } as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="zh-CN"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const accessPolicy = { revision: 8, configured: false, remember: false, permissions: viewOnly };
  const device = { peer_id: peerId, label: 'Workstation', access: 'confirm_each_time' as const, permissions: viewOnly };
  await emit({ ...idle, accessPolicy, devices: [device] });
  await click('编辑权限');
  const dialog = document.querySelector('[role=dialog]')!;
  const boxes = () => [...dialog.querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
  const before = commands.length;
  await click('全选');
  assert.match(dialog.textContent!, /已选 16[/]16/);
  assert.equal(boxes().length, 16);
  assert.ok(boxes().every(box => box.checked));
  assert.equal(dialog.querySelector('[role=switch]')?.getAttribute('aria-checked'), 'false');
  assert.match(boxes()[0].closest('label')!.textContent!, /查看和打开应用窗口/);
  const keyboard = boxes().find(box => box.closest('label')?.textContent?.includes('控制键盘和鼠标'));
  assert.ok(keyboard);
  await act(async () => keyboard.click());
  assert.match(dialog.textContent!, /已选 11[/]16/);
  assert.equal(boxes().filter(box => box.checked).length, 11);
  await click('清空');
  assert.match(dialog.textContent!, /已选 0[/]16/);
  assert.ok(boxes().every(box => !box.checked));
  assert.equal(commands.length, before);
  await click('全选');
  await click('保存权限');
  const saved = commands.at(-1);
  assert.equal(saved?.type, 'deviceAccess');
  assert.ok(saved?.type === 'deviceAccess' && saved.access === 'confirm_each_time' && saved.revision === 8);
  assert.ok(saved.permissions.input && saved.permissions.extra?.power && saved.permissions.extra.privacy);
  await emit({ ...idle, accessPolicy: { ...accessPolicy, revision: 9 }, devices: [{ ...device, permissions: saved.permissions }] });
  assert.match(document.body.textContent!, /共 16 项权限/);
  const limited = { ...viewOnly, sound: true, extra: extraGrant({ files: { toHost: true } }) };
  await emit({ ...request, hostDecides: true, known: true, permissions: limited });
  await click('清空');
  await click('全选');
  assert.match(document.querySelector('[role=dialog]')!.textContent!, /已选 2[/]2/);
  assert.equal(document.querySelectorAll('[role=dialog] input[type=checkbox]').length, 2);
  await click('验证码一致，允许所选权限');
  assert.deepEqual(commands.at(-1), { type: 'approve', code: request.code, peerId, permissions: limited, mode: 'once' });
});

test('the host password form checks both entries and sends only when saved', async t => {
  const host = { ...plugin, id: 'terndock.host',
    manifest: { name: 'TD Host', main: { native: { capabilities: ['input', 'audio'] } } } } as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const policy = { revision: 4, configured: false, remember: false, permissions: viewOnly };
  await emit({ ...idle, accessPolicy: policy });
  await click('Set password');
  const [password, repeat] = document.querySelectorAll<HTMLInputElement>('input[type=password]');
  assert.ok(password.closest('.overflow-y-auto'));
  const dialog = password.closest('[role=dialog]')!;
  assert.doesNotMatch(dialog.textContent!, /private network|public network|domain network/i);
  const access = dialog.querySelector('details')!;
  assert.equal(access.open, false);
  assert.match(access.querySelector('summary')!.textContent!, /Default access for new devices/);
  await act(async () => access.querySelector('summary')!.click());
  assert.equal(access.open, true);
  const submit = document.querySelector('[role=dialog] button[type=submit]')!;
  assert.ok(submit && !submit.closest('.overflow-y-auto'));
  await click('Clear all');
  assert.equal(document.querySelectorAll('[role=dialog] input[type=checkbox]:checked').length, 0);
  await click('Select all');
  assert.equal(document.querySelectorAll('[role=dialog] input[type=checkbox]:checked').length, 2);
  assert.equal(document.querySelector('[role=dialog] [role=switch]')?.getAttribute('aria-checked'), 'false');
  password.value = 'sample password';
  repeat.value = 'different entry';
  await click('Save');
  assert.match(document.body.textContent!, /passwords do not match/);
  assert.equal(commands.at(-1)?.type, 'status');
  repeat.value = password.value;
  await click('Save');
  assert.deepEqual(commands.at(-1), { type: 'accessPolicy', revision: 4, enabled: true, remember: false,
    password: 'sample password', permissions: { ...viewOnly, input: true, sound: true } });
  assert.equal(document.querySelectorAll('input[type=password]').length, 0);
});

test('a lost initial Host status is retried once without replaying later actions', async t => {
  const { dom, renderer, I18nProvider, Tabs, SettingsHostTab, emit, commands } = await hostSettings(t);
  const original = dom.window.setTimeout.bind(dom.window);
  let retry: (() => void) | undefined;
  dom.window.setTimeout = ((handler: TimerHandler, delay?: number, ...args: unknown[]) => {
    if (delay === 5000 && typeof handler === 'function') retry = () => handler(...args);
    return original(handler, delay, ...args);
  }) as typeof dom.window.setTimeout;
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  assert.deepEqual(commands, [{ type: 'status' }]);
  assert.ok(retry);
  await act(async () => retry!());
  assert.deepEqual(commands, [{ type: 'status' }, { type: 'status' }]);
  await emit(idle);
  await act(async () => retry!());
  assert.equal(commands.length, 2);
});

test('local approval and sharing identify this PC without claiming the desktop is streaming', async t => {
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit } = await hostSettings(t);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={plugin} value="host" />
  </Tabs></I18nProvider>);
  const address = '127.0.0.1';
  await emit({ ...idle, listening: true, address: idle.addresses[0] });
  await emit({ ...request, known: true, label: 'Studio' });
  const known = document.querySelector('[role=dialog] p bdi[title]')!;
  assert.equal(known.textContent, 'Studio');
  assert.equal(known.getAttribute('title'), request.address);
  await emit({ ...idle, listening: true, address });
  await emit({ ...request, address });
  const prompt = document.querySelector('[role=dialog]')!;
  assert.match(prompt.textContent!, /Request from This PC/);
  assert.doesNotMatch(prompt.textContent!, /127\.0\.0\.1/);
  await emit({ type: 'sharing', address, peerId, permissions: viewOnly });
  assert.match(document.body.textContent!, /Sharing in progress/);
  assert.doesNotMatch(document.body.textContent!, /Sharing desktop/);
});

test('Mac display controls never substitute the primary screen for a withdrawn display', async t => {
  const host = { ...plugin, id: 'terndock.host', manifest: { name: 'TD Host', main: {
    native: { api: 2, kind: 'host', platform: 'macos-aarch64', defaultPort: 45970, capabilities: ['lan', 'input', 'audio', 'applications', 'discovery', 'files', 'images', 'clipboard'] },
  } } } as unknown as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, commands } = await hostSettings(t, host.id);
  const login: boolean[] = [];
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" setAutoLaunch={enabled => login.push(enabled)} />
  </Tabs></I18nProvider>);
  const ready = { ...idle, standby: null, networkCategories: undefined, interfaceNames: undefined, inputAvailable: false,
    screenRecordingGranted: true };
  const main = { id: '11111111-1111-4111-8111-111111111111', name: 'LCD', width: 1920, height: 1080, primary: true };
  const second = { ...main, id: '22222222-2222-4222-8222-222222222222', primary: false };
  assert.equal(validHostEvent({ ...ready, displays: [main, main] }), false);
  assert.equal(validHostEvent({ ...ready, displays: [main], listening: true, displayId: second.id }), false);
  await emit({ ...ready, displays: [main, second], localStop: true });
  const select = () => document.querySelector<HTMLSelectElement>('select[aria-label="Display to share"]')!;
  const start = () => [...document.querySelectorAll('button')].find(b => b.textContent?.startsWith('Start sharing'))!;
  assert.match(document.body.textContent!, /Control \+ Option \+ Shift/);
  assert.equal(select().value, main.id);
  assert.equal(start().disabled, false);
  const previous = commands.length;
  await act(async () => document.querySelector<HTMLElement>('[aria-label="Launch TernDock at Mac sign-in"]')!.click());
  assert.deepEqual(login, [true]);
  assert.equal(commands.length, previous, 'login preference cannot start a share');
  await act(async () => {
    select().value = second.id;
    select().dispatchEvent(new window.Event('change', { bubbles: true }));
  });
  await act(async () => start().click());
  assert.deepEqual(commands.at(-1), {
    type: 'listen', address: '192.168.1.9', port: 45970, restore: false, displayId: second.id,
  });
  await emit({ ...ready, listening: true, address: '192.168.1.9', displays: [main, second], displayId: second.id });
  assert.match(document.body.textContent!, /Sharing LCD/);
  const interrupted = { ...ready, displays: [main, second], networkInterrupted: true, retryAddress: null };
  const before = commands.length;
  await emit(interrupted);
  const restart = () => [...document.querySelectorAll('button')].find(b => b.textContent?.includes('Confirm network'))!;
  assert.equal(restart().disabled, true, 'same address alone does not establish network identity');
  assert.equal(validHostEvent({ ...interrupted, allowTrustedDevices: true }), false);
  await emit({ ...interrupted, retryAddress: '192.168.1.9' });
  assert.equal(restart().disabled, false);
  assert.equal(commands.length, before, 'network recovery never starts sharing automatically');
  await act(async () => restart().click());
  assert.deepEqual(commands.at(-1), {
    type: 'listen', address: '192.168.1.9', port: 45970, restore: false, displayId: second.id,
  });
  await emit({ ...ready, displays: [main] });
  assert.equal(select().value, '');
  assert.equal(start().disabled, true);
  assert.match(document.body.textContent!, /Displays changed/);
});

test('Mac Host starts on both local networks with one click and never silently restarts', async t => {
  const host = { ...plugin, id: 'terndock.host', manifest: { name: 'TD Host', main: {
    native: { api: 2, kind: 'host', platform: 'macos-aarch64', defaultPort: 45970, capabilities: ['lan', 'input', 'discovery'] },
  } } } as unknown as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const addresses = ['192.168.1.9', '192.168.2.8'];
  const main = { id: '11111111-1111-4111-8111-111111111111', name: 'Panel', width: 1920, height: 1080, primary: true };
  const networkGeneration = '44444444-4444-4444-8444-444444444444';
  const ready = { ...idle, standby: null, networkCategories: undefined, addresses, automaticAddresses: addresses, networkGeneration,
    interfaceNames: { [addresses[0]]: 'Ethernet', [addresses[1]]: 'Wi-Fi' }, screenRecordingGranted: true,
    displays: [{ ...main, primary: false, id: '22222222-2222-4222-8222-222222222222' }, main] };
  await emit(ready);
  assert.doesNotMatch(document.body.textContent!, /Sharing network|Choose a network|192\.168|45970|Windows sign-in/);
  assert.equal(document.querySelector('input[type=radio]'), null);
  assert.equal(document.querySelector('input[type=number]')?.closest('details')?.open, false);
  const trust = () => [...document.querySelectorAll('label')].find(l => l.textContent?.includes('approved for unattended'))!
    .querySelector('input')!;
  await act(async () => trust().click());
  assert.equal(trust().checked, true);
  await emit({ ...ready, networkGeneration: main.id });
  assert.equal(trust().checked, false);
  await emit({ ...ready });
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: addresses[0], automaticAddresses: addresses,
    networkGeneration, port: 45970, restore: false, displayId: main.id });
  await emit({ ...ready, listening: true, address: addresses[0], displayId: main.id, listeningAddresses: addresses });
  const manual = [...document.querySelectorAll('details')].find(d => d.textContent?.includes('Manual connection details'))!;
  assert.equal(manual.open, false);
  for (const ip of addresses) assert.ok(manual.textContent?.includes(ip + ':45970'));
  assert.ok(document.querySelector('[aria-label="Visible to nearby computers"]'));
  await emit({ type: 'sharing', address: request.address, peerId, permissions: request.permissions });
  assert.doesNotMatch(document.body.textContent!, /This connection is view only/);
  await emit({ type: 'sharing', address: request.address, peerId, permissions: viewOnly });
  assert.match(document.body.textContent!, /This connection is view only/);
  const previous = commands.length;
  await emit({ ...ready, networkInterrupted: true, automaticAddresses: [addresses[1]] });
  assert.equal(commands.length, previous);
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: addresses[1], automaticAddresses: [addresses[1]],
    networkGeneration, port: 45970, restore: false, displayId: main.id });
  const offline = { ...ready, addresses: [], automaticAddresses: [], networkGeneration: undefined, interfaceNames: {} };
  await emit({ ...offline, networkConflict: true });
  assert.match(document.body.textContent!, /address conflict/);
  await emit({ ...offline, networkWatchUnavailable: true });
  assert.match(document.body.textContent!, /Cannot check network/);
  await emit(offline);
  assert.ok([...document.querySelectorAll('button')].find(b => b.textContent === 'Start sharing')?.disabled);
});

test('Mac sharing selects one local address and forgets unattended consent on stop', async t => {
  const host = { ...plugin, id: 'terndock.host', manifest: { name: 'TD Host', main: {
    native: { api: 2, kind: 'host', platform: 'macos-aarch64', defaultPort: 45970, capabilities: ['lan', 'input', 'audio', 'applications', 'discovery', 'files', 'images', 'clipboard'] },
  } } } as unknown as NetcattyInstalledPlugin;
  const { renderer, I18nProvider, Tabs, SettingsHostTab, emit, click, commands } = await hostSettings(t, host.id);
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="host">
    <SettingsHostTab plugin={host} value="host" />
  </Tabs></I18nProvider>);
  const ready = { ...idle, standby: null, networkCategories: undefined, interfaceNames: undefined, inputAvailable: false,
    screenRecordingGranted: true };
  await emit({ ...ready, screenRecordingGranted: false });
  assert.match(document.body.textContent!, /Allow Screen Recording/);
  assert.equal(validHostEvent({ ...ready, screenRecordingGranted: 1 }), false);
  await emit(ready);
  assert.match(document.body.textContent!, /Screen Recording is allowed/);
  assert.match(document.body.textContent!, /Accessibility/);
  await click('Request keyboard and mouse access');
  assert.deepEqual(commands.at(-1), { type: 'requestInputAccess' });
  await emit(ready);
  assert.doesNotMatch(document.body.textContent!, /Windows Firewall|Windows administrator/);
  const trusted = () => [...document.querySelectorAll('label')].find(l => l.textContent?.includes('approved for unattended'))!
    .querySelector('input')!;
  assert.equal(trusted().checked, false);
  const temporary = () => [...document.querySelectorAll('label')].find(l => l.textContent?.includes('temporary virtual display'))!
    .querySelector('input')!;
  assert.equal(temporary().checked, false);
  assert.doesNotMatch(document.body.textContent!, /Manage apps|Windows driver/);
  const openWindows = () => [...document.querySelectorAll('label')].find(l => l.textContent?.includes('Allow sharing open windows'))?.querySelector('input');
  assert.equal(openWindows()?.checked, false);
  await act(async () => openWindows()!.click());
  assert.match(document.body.textContent!, /list apps/);
  await act(async () => temporary().click());
  assert.match(document.body.textContent!, /entire Mac/);
  assert.equal(openWindows(), undefined);
  await act(async () => trusted().click());
  await click('Start sharing');
  assert.deepEqual(commands.at(-1), {
    type: 'listen', address: '192.168.1.9', port: 45970, restore: false, virtualScreen: true, allowTrustedDevices: true,
  });
  await emit({ ...ready, listening: true, address: '192.168.1.9', virtualScreen: true, allowTrustedDevices: true });
  assert.match(document.body.textContent!, /Sharing the temporary virtual display/);
  assert.doesNotMatch(document.body.textContent!, /Windows Firewall|separate confirmation/);
  await emit(ready);
  assert.equal(trusted().checked, false);
  assert.equal(temporary().checked, true);
  assert.doesNotMatch(document.body.textContent!, /Allow LAN discovery/);
  await act(async () => temporary().click());
  assert.equal(openWindows()?.checked, false);
  await click('Start sharing (ask every time)');
  assert.deepEqual(commands.at(-1), { type: 'listen', address: '192.168.1.9', port: 45970, restore: false });
});
