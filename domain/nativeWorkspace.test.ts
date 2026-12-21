import assert from 'node:assert/strict';
import test from 'node:test';
import { extraGrant, manifestExtra, restrictGrant, validExtra } from './nativeGrants';
import { approveHost, hostEvent, validHostEvent, viewOnly, type HostApproval } from './nativeHost';
import { nearbyDesktops, wakeAddress } from './nativeLan';
import { canTransfer, compatibleLayout, loadLayoutPreset, mergeTransfers, validWorkspaceEvent, type Screen, type Transfer } from './nativeWorkspace';
import { desktopCapabilities } from './protocols/desktopCapabilities';

test('one way transfers and optional grants never expand after selection', () => {
  const offered = { ...viewOnly, extra: extraGrant({
    clipboard: { toHost: true }, files: { toViewer: true }, microphone: true, privacy: true,
  }) };
  const selected = { ...viewOnly, input: true, clipboard: true, extra: manifestExtra([
    'clipboard', 'images', 'files', 'virtualDisplays', 'privacy', 'applications',
  ]) };
  const grant = restrictGrant(offered, selected);
  assert.equal(grant.input, false);
  assert.equal(grant.clipboard, false);
  assert.deepEqual(grant.extra?.clipboard, { toHost: true, toViewer: false });
  assert.deepEqual(extraGrant(grant.extra, true).clipboard, grant.extra?.clipboard);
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
  const layout = { type: 'displayLayout' as const, screens: [old], canCreate: true };
  assert.ok(validWorkspaceEvent(layout));
  assert.ok(!compatibleLayout([virtual], layout, true));
  assert.ok(!compatibleLayout([old, virtual], layout, false));
  assert.ok(!compatibleLayout([old, virtual], { ...layout, canCreate: false }, true));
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
  assert.ok(!compatibleLayout(requested, { ...layout, canCreate: false }, true));
});
