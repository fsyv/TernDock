import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React, { act } from 'react';
import { approveHost, hostEvent, validHostEvent, viewOnly, type HostApproval, type HostCommand, type HostEvent, type HostSnapshot } from '../../../domain/nativeHost';
import { createDomRenderer, installDomEnvironment } from '../../test-support/renderReactDom';
import { extraGrant } from '../../../domain/nativeGrants';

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
    interfaceNames: { ...idle.interfaceNames, '10.0.0.2': 'Wi-Fi' } });
  assert.equal(choices().length, 2);
  assert.ok(document.getElementById('settings-anchor-host-applications')?.textContent?.includes('Allowed applications'));
  assert.ok(start().disabled && choices().every(r => !r.checked));
  assert.match(document.body.textContent!, /Ethernet/);
  assert.match(document.body.textContent!, /Wi-Fi/);
  assert.match(document.body.textContent!, /trusted private networks/);
  assert.match(document.body.textContent!, /expose this port/);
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
  assert.match(document.body.textContent!, /After changing networks, click Refresh status/);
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
  assert.equal(document.querySelector('[role=dialog] bdi[dir=ltr]')?.textContent, request.address);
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
  await act(async () => boxes()[0].click());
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
