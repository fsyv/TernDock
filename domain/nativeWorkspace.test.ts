import assert from 'node:assert/strict';
import test from 'node:test';
import { extraGrant, manifestExtra, removesAccess, restrictGrant, validExtra } from './nativeGrants';
import { approveHost, hostEvent, validHostEvent, viewOnly, type HostApproval } from './nativeHost';
import { bootDelay, mayAutoWake } from './nativeBoot';
import { validPowerEvent } from './nativePower';
import { nearbyDesktops, wakeAddress } from './nativeLan';
import { canTransfer, compatibleLayout, loadLayoutPreset, mergeTransfers, validWorkspaceEvent, type Screen, type Transfer } from './nativeWorkspace';
import { desktopCapabilities } from './protocols/desktopCapabilities';

test('one way transfers and optional grants never expand after selection', () => {
  const offered = { ...viewOnly, extra: extraGrant({
    clipboard: { toHost: true }, files: { toViewer: true }, microphone: true, privacy: true,
  }) };
  const selected = { ...viewOnly, input: true, extra: manifestExtra([
    'clipboard', 'images', 'files', 'virtualDisplays', 'privacy', 'applications',
  ]) };
  const grant = restrictGrant(offered, selected);
  assert.equal(grant.input, false);
  assert.equal(Object.hasOwn(grant, 'clipboard'), false);
  assert.deepEqual(grant.extra?.clipboard, { toHost: true, toViewer: false });
  assert.deepEqual(extraGrant(grant.extra).clipboard, grant.extra?.clipboard);
  assert.equal(grant.extra?.privacy, false);
  assert.ok(canTransfer(grant, true, false, 'file'));
  assert.ok(canTransfer(grant, false, true, 'file'));
  assert.ok(!canTransfer(grant, false, false, 'file'));
  assert.ok(!canTransfer(grant, false, false, 'image'));
  assert.ok(validExtra(grant.extra));
  const request: HostApproval = { type: 'approval', peerId: 'a'.repeat(64), address: '192.168.1.1',
    known: true, code: '123456', permissions: offered };
  assert.ok(validHostEvent(request));
  assert.equal(approveHost(request, selected, 'unattended', 'name').mode, 'once');
  assert.deepEqual(approveHost(request, selected, 'remember', '').permissions, grant);
  assert.ok(!validHostEvent({ ...request, permissions: { ...offered, extra: { files: true } } }));
  const caps = desktopCapabilities('native', { grant, features: ['microphone', 'transfers', 'displayManager'] });
  assert.ok(caps.nativeTransfers && !caps.microphone && !caps.nativeDisplays);
  assert.ok(caps.clipboard && !caps.paste);
});

test('nearby computers collapse multiple responses but never merge arbitrary display labels', () => {
  const first = { address: '192.168.1.2', port: 45970, discoveryId: '0123456789AB', latencyMs: 24 };
  const second = { ...first, address: '10.0.0.2', latencyMs: 4 };
  const named = { ...second, deviceName: '工作站-1' };
  assert.deepEqual(nearbyDesktops([first, named]), [named]);
  assert.deepEqual(nearbyDesktops([{ ...second, deviceName: 'PC\u202e-1' }]), [second]);
  assert.deepEqual(nearbyDesktops([first, second]), [second]);
  assert.deepEqual(nearbyDesktops([second, first]), [second]);
  assert.equal(nearbyDesktops([first, { ...second, discoveryId: 'hello' }]).length, 2);
});

test('only manual LAN candidates, device addresses and bounded transfer updates are accepted', () => {
  const endpoint = { address: '192.168.1.8', port: 1234, latencyMs: 5 };
  assert.deepEqual(nearbyDesktops([endpoint, endpoint, { ...endpoint, address: '127.0.0.1' },
    { ...endpoint, address: ' 127.0.0.1' }, { ...endpoint, address: '169.254.12.34' },
    { ...endpoint, address: '192.168.1.2/path' }, { ...endpoint, port: -1 }]), [endpoint]);
  assert.equal(wakeAddress('aa-bb-cc-dd-ee-ff'), 'AABBCCDDEEFF');
  for (const bad of ['ff:ff:ff:ff:ff:ff', '010203040506', 'aa-bb:cc-dd-ee-ff', '000000000000']) {
    assert.equal(wakeAddress(bad), undefined);
  }
  assert.ok(hostEvent({}, { type: 'discovery', enabled: true }).discovery);
  const update: Transfer = { type: 'transfer', id: 1, state: 'offered', name: 'file', size: 65, done: 0, incoming: true, kind: 'file' };
  assert.ok(validWorkspaceEvent(update));
  assert.ok(!validWorkspaceEvent({ ...update, name: 'file\u202e.exe' }));
  assert.ok(!validWorkspaceEvent({ ...update, done: 66 }));
  assert.ok(!validWorkspaceEvent({ ...update, id: 0 }));
  assert.equal(mergeTransfers([update], { ...update, state: 'complete', done: 65 }).length, 1);
  const sending = { ...update, incoming: false, state: 'sending' as const };
  assert.ok(validWorkspaceEvent({ ...sending, remaining: 2 }));
  assert.ok(!validWorkspaceEvent({ ...sending, remaining: 2049 }));
  assert.ok(!validWorkspaceEvent({ ...update, remaining: 1 }));
  assert.ok(!validWorkspaceEvent({ ...update, copied: true }));
  assert.ok(validWorkspaceEvent({ ...update, state: 'complete', done: 65, result: 'received', copied: true }));
  const next = { ...update, id: 2 };
  assert.deepEqual(mergeTransfers([{ ...update, state: 'failed' }, sending], next), [next, sending]);
});

test('session handoff preserves eight recent receipts and both live tasks without restoring decisions', () => {
  const pending: Transfer = { id: 80, type: 'transfer', incoming: true, state: 'offered',
    kind: 'file', name: 'batch', done: 0, size: 1 };
  const outgoing: Transfer = { ...pending, id: 81, incoming: false, state: 'sending' };
  const receipt: Transfer = { ...pending, id: 4, state: 'cancelled', result: 'declined' };
  assert.equal(validWorkspaceEvent(receipt), true);
  assert.equal(validWorkspaceEvent({ ...receipt, result: 'unknown' }), false);
  assert.equal(validWorkspaceEvent({ ...pending, result: 'withdrawn' }), false);
  let rows = [pending, outgoing];
  for (let id = 1; id <= 10; id++) rows = mergeTransfers(rows, { ...receipt, id });
  assert.deepEqual(rows.map(item => item.id), [80,81,10,9,8,7,6,5,4,3]);
  const restored = [...rows.slice(2).reverse(), outgoing, pending].reduce<Transfer[]>(
    (previous, event) => mergeTransfers(previous, event), []);
  assert.deepEqual(restored, rows);
  const duplicate = mergeTransfers(restored, { ...receipt, id: 10 });
  assert.deepEqual(duplicate, rows);
  assert.equal(mergeTransfers(rows, { ...pending, state:'cancelled', result:'peerWithdrew' }).length, 9);
});

test('a local screen preset cannot remove a physical display, elevate privacy or recreate screens without permission', () => {
  const old: Screen = { id: 'display:1', primary: true, virtual: false, private: false,
    width: 1920, height: 1080, dpi: 100, x: 0, y: 0, fps: 60, rotation: 0 };
  const virtual = { ...old, id: 'new:1', x: 1920, private: true, virtual: true, primary: false };
  const layout = { type: 'displayLayout' as const, screens: [old], revision: 1, available: 1, curtain: false };
  assert.ok(validWorkspaceEvent(layout));
  assert.ok(!validWorkspaceEvent({ ...layout, revision: undefined }));
  assert.ok(!validWorkspaceEvent({ ...layout, revision: 0 }));
  assert.ok(!validWorkspaceEvent({ ...layout, available: undefined }));
  assert.ok(!validWorkspaceEvent({ ...layout, curtain: undefined }));
  assert.ok(!compatibleLayout([virtual], layout, true));
  assert.ok(!compatibleLayout([old, virtual], layout, false));
  assert.ok(!compatibleLayout([old, virtual], { ...layout, available: 0 }, true));
  assert.ok(compatibleLayout([old, virtual], layout, true));
  const screens = [old, ...[1, 2, 3, 4].map(i => ({ ...virtual, id: 'new:' + i, x: i * 1920 }))];
  assert.ok(!compatibleLayout(screens, { ...layout, available: 3 }, true));
  assert.ok(compatibleLayout(screens.slice(0, 4), { ...layout, available: 3 }, true));
  assert.ok(!validWorkspaceEvent({ ...layout, curtain:'true' }));
  assert.ok(!validWorkspaceEvent({ ...layout, available: -1 }));
  assert.ok(!compatibleLayout([old, { ...virtual, x: 1919 }], layout, true));
  assert.ok(!compatibleLayout([{ ...old, dpi: 150 }, virtual], layout, true, false));
  assert.ok(!compatibleLayout([old, { ...virtual, fps: 300 }], layout, true));
  const previousLayout = [old, { ...virtual, id: 'display:2' }];
  assert.ok(!compatibleLayout(previousLayout, layout, true));
  const requested = loadLayoutPreset(previousLayout, layout);
  assert.equal(requested[1].id, 'new:1');
  assert.ok(compatibleLayout(requested, layout, true));
  assert.ok(!compatibleLayout(requested, { ...layout, available: 0 }, true));
});

test('one-way clipboard grants neither imply their reverse nor permit typing without the correct direction', () => {
  const allow = { ...viewOnly, input: true, extra: manifestExtra(['clipboard']) };
  for (const toHost of [true, false]) {
    const clipboard = { toHost, toViewer: !toHost };
    const oneWay = { ...allow, extra: extraGrant({ clipboard }) };
    const opposite = { ...allow, extra: extraGrant({ clipboard: { toHost: !toHost, toViewer: toHost } }) };
    assert.ok(removesAccess(allow, oneWay));
    assert.ok(!removesAccess(oneWay, restrictGrant(allow, oneWay)));
    assert.ok(removesAccess(oneWay, viewOnly));
    for (const grant of [restrictGrant(oneWay, allow), restrictGrant(allow, oneWay)]) {
      assert.deepEqual(grant.extra?.clipboard, clipboard);
      const caps = desktopCapabilities('native', { grant });
      assert.equal(caps.clipboard, true);
      assert.equal(caps.paste, toHost);
    }
    for (const grant of [restrictGrant(oneWay, opposite), restrictGrant(oneWay, viewOnly), restrictGrant(viewOnly, oneWay)]) {
      const caps = desktopCapabilities('native', { grant });
      assert.equal(caps.clipboard, false);
      assert.equal(caps.paste, false);
    }
  }
});

test('incomplete native grants are rejected at approval, sharing and saved-device boundaries', () => {
  const permissions = { ...viewOnly, input: true, extra: extraGrant() };
  const request = { type: 'approval', peerId: 'a'.repeat(64), address: '192.168.1.1',
    known: true, code: '123456', permissions };
  assert.ok(validHostEvent(request));
  assert.equal(permissions.extra.curtain, false);
  assert.equal(permissions.extra.power, false);
  const snapshot = { type: 'state', listening: false, connected: false, standby: 'notInstalled',
    addresses: [], port: 45970, devices: [{ peer_id: request.peerId, access: 'confirm_each_time', label: 'PC', permissions }] };
  assert.ok(validHostEvent(snapshot));
  for (const malformed of [
    { ...permissions, gamepad: undefined },
    { ...permissions, extra: { ...permissions.extra, curtain: undefined } },
    { ...permissions, extra: { ...permissions.extra, power: undefined } },
    { ...permissions, extra: { ...permissions.extra, clipboard: { toHost: false } } },
    { ...permissions, extra: { ...permissions.extra, clipboard: { toViewer: true } } },
    { ...permissions, input: false, extra: { ...permissions.extra, curtain: true } },
    { ...permissions, input: false, extra: { ...permissions.extra, power: true } },
  ]) {
    const invalid = JSON.parse(JSON.stringify(malformed));
    assert.equal(validHostEvent({ ...request, permissions: invalid }), false);
    assert.equal(validHostEvent({ type: 'sharing', address: request.address, permissions: invalid }), false);
    assert.equal(validHostEvent({ ...snapshot, devices: [{ ...snapshot.devices[0], permissions: invalid }] }), false);
  }
});

test('power and curtain require bilateral grants and are revoked with control', () => {
  const limited = { ...viewOnly, input: true, extra: extraGrant({ applications: true }) };
  const request = { ...limited, extra: manifestExtra(['applications', 'power', 'curtain']) };
  const granted = restrictGrant(request, request);
  assert.equal(granted.extra?.power, true);
  assert.equal(granted.extra?.curtain, true);
  for (const result of [restrictGrant(limited, request), restrictGrant(request, limited),
    restrictGrant(request, { ...request, input: false })]) {
    assert.equal(result.extra?.applications, true);
    assert.equal(result.extra?.power, false);
    assert.equal(result.extra?.curtain, false);
    assert.ok(validExtra(result.extra));
  }
  assert.equal(validExtra({ ...request.extra, power: 'true' }), false);
});

test('an action cannot be invented by a malformed or stale countdown', () => {
  const event = { type: 'power', state: 'pending', action: 'restart', seconds: 15, requestId: 4, deadline: Date.now() + 15000 };
  assert.ok(validPowerEvent(event));
  assert.ok(validPowerEvent({ ...event, state: 'confirming', seconds: 0, deadline: undefined }));
  for (const patch of [{ seconds: 16 }, { seconds: -1 }, { state: 'requested' },
    { action: 'logoff' }, { requestId: 0 }, { requestId: 2 ** 32 }, { deadline: NaN }, { deadline: 0 }, { deadline: undefined }]) {
    assert.equal(validPowerEvent({ ...event, ...patch }), false);
  }
});

test('automatic wake is bounded and only applies to a manually opened, unreachable desktop', () => {
  assert.ok(mayAutoWake('network_timeout', true, true, 'connecting', true));
  assert.ok(mayAutoWake('network_unreachable', true, true, 'connecting', true));
  for (const code of ['host_busy', 'local_network_denied', 'connection_refused', 'network_disconnected', 'peerCancelled', 'approval_timeout', 'denied', 'unpaired', undefined]) {
    assert.ok(!mayAutoWake(code, true, true, 'connecting', true));
  }
  assert.ok(!mayAutoWake('network_timeout', false, true, 'connecting', true));
  assert.ok(!mayAutoWake('network_timeout', true, false, 'connecting', true));
  assert.ok(!mayAutoWake('network_timeout', true, true, 'connecting', false));
  assert.ok(!mayAutoWake('network_timeout', true, true, 'recovering', true));
  assert.equal(bootDelay('restart', 0, 120000), 15000);
  assert.equal(bootDelay('login', 0, 120000), 1500);
  assert.equal(bootDelay('wake', 9, 12000), undefined);
  assert.equal(bootDelay('wake', 12, 120000), undefined);
});
