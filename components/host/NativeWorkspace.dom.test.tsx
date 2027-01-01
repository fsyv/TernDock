import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { extraGrant } from '../../domain/nativeGrants';
import { viewOnly } from '../../domain/nativeHost';
import type { Transfer, TransferRequest } from '../../domain/nativeWorkspace';
import { createDomRenderer, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';

async function renderWorkspace(t: test.TestContext) {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
  });
  const { I18nProvider } = await import('../../application/i18n/I18nProvider');
  return {
    render: (node: React.ReactNode) => renderer.render(<I18nProvider locale="en">{node}</I18nProvider>),
    container: renderer.container,
    buttons: () => Array.from(renderer.container.querySelectorAll<HTMLButtonElement>('button')),
  };
}

test('the app button opens only the catalog on first use and disappears when Remote is disabled', async t => {
  const { render, buttons } = await renderWorkspace(t);
  const { HostAppButton } = await import('./HostAppButton');
  const { registerAppSessionRuntime } = await import('../../application/state/appRuntimeBridge');
  const { withNativeDesktop } = await import('../../domain/nativeDesktop');
  const { netcattyBridge } = await import('../../infrastructure/services/netcattyBridge');
  const plugin = 'terndock.remote';
  let enabled = false;
  t.mock.method(netcattyBridge, 'get', () => ({
    nativeDesktop: true, listPlugins: async () => [{ id: plugin, enabled,
      manifest: { main: { native: { kind: 'desktop', api: 2, capabilities: ['applications'] } } } }],
  }));
  const host = withNativeDesktop({ id: 'test', label: 'PC', hostname: '192.168.1.10',
    username: '', os: 'windows', tags: [] }, plugin, 45970);
  const calls: unknown[] = [];
  const desktop = () => calls.push('desktop');
  registerAppSessionRuntime({
    connectToHost: (target, options) => { calls.push([target.id, options]); return 'catalog'; },
  } as Parameters<typeof registerAppSessionRuntime>[0]);
  t.after(() => registerAppSessionRuntime(null));
  const toggle = () => runWithAct(() => {
    enabled = !enabled;
    window.dispatchEvent(new window.Event('netcatty:plugin-packages-changed'));
  });
  await render(<div onClick={desktop} onDoubleClick={desktop}><HostAppButton host={host} /></div>);
  assert.equal(buttons().length, 0);
  await toggle();
  const button = buttons()[0];
  assert.equal(button.getAttribute('aria-label'), 'Remote apps · PC');
  await runWithAct(async () => {
    button.click();
    button.dispatchEvent(new window.MouseEvent('click', { bubbles: true, detail: 2 }));
    button.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true }));
    await import('../../application/state/appRuntimeBridge');
  });
  assert.deepEqual(calls, [['test', { catalog: true }]]);
  await toggle();
  assert.equal(buttons().length, 0);
});

test('privacy snapshots from another window cannot erase layout drafts or unblock a pending change', async t => {
  const { render, buttons, container } = await renderWorkspace(t);
  // Radix Select mounts its option list into a detached fragment.
  const old = Object.getOwnPropertyDescriptor(globalThis, 'DocumentFragment');
  Object.defineProperty(globalThis, 'DocumentFragment', {configurable: true, value: window.DocumentFragment});
  t.after(() => {
    if (old) Object.defineProperty(globalThis, 'DocumentFragment', old);
    else Reflect.deleteProperty(globalThis, 'DocumentFragment');
  });
  const { NativeDisplayLayout } = await import('./NativeDisplayLayout');
  const calls: string[] = [];
  const show = (revision: number, curtain: boolean, peerId?: string) => render(<NativeDisplayLayout
    layoutKey="shared" peerId={peerId} privateAllowed physicalAllowed
    layout={{ type: 'displayLayout', revision, curtain, available: 1,
      screens: [{ id:'display:1', primary:true, virtual:false, private:false,
        width:1920, height:1080, x:0, y:0, rotation:0, dpi:100, fps:60 }] }}
    onRequest={async cmd => {
      calls.push(cmd.action);
      if (cmd.action === 'apply') calls.push(String(cmd.revision));
    }} />);
  const button = (label: string) => buttons().find(b => b.textContent === label)!;
  await show(4, false);
  await show(4, false);
  await runWithAct(() => button('Add virtual display').click());
  await show(4, true);
  assert.equal(button('Apply layout').disabled, false);
  await runWithAct(() => button('Apply layout').click());
  await show(4, false);
  assert.equal(button('Restore original layout').disabled, true);
  await show(5, false);
  assert.equal(button('Restore original layout').disabled, false);
  assert.equal(button('Apply layout').disabled, true);
  assert.deepEqual(calls, ['read', 'apply', '4']);
  assert.doesNotMatch(container.textContent!, /Local presets/);
  await show(5, false, 'a'.repeat(64));
  assert.match(container.textContent!, /Local presets/);
  await show(5, false, 'a'.repeat(64));
  await runWithAct(() => button('Add virtual display').click());
  assert.equal(button('Apply layout').disabled, false);
  await show(5, false, 'b'.repeat(64));
  await show(5, false, 'b'.repeat(64));
  assert.equal(button('Apply layout').disabled, true);
  assert.deepEqual(calls.slice(-2), ['read', 'read']);
  const crowded = () => render(<NativeDisplayLayout layoutKey="shared" peerId={'b'.repeat(64)}
    privateAllowed physicalAllowed onRequest={async () => {}}
    layout={{ type: 'displayLayout', revision: 6, curtain: false, available: 3,
      screens: Array.from({ length: 16 }, (_, i) => ({ id:'display:' + (i + 1), primary:i === 0,
        virtual:false, private:false, width:1280, height:720, x:i * 1280, y:0, rotation:0 as const, dpi:100, fps:60 })) }} />);
  await crowded();
  assert.match(container.textContent!, /Available slots 0/);
  assert.ok(button('Add virtual display').disabled);
});

test('cover never claims local success before the host confirms, and view-only can release it', async t => {
  const { render, container } = await renderWorkspace(t);
  const { HostCover } = await import('./HostCover');
  const calls: unknown[] = [];
  const show = (curtain?: boolean, viewOnly = false, error?: string) => render(<HostCover
    layout={curtain === undefined ? undefined : { type: 'displayLayout', revision: 1, available: 0, screens: [], curtain, error }}
    send={async cmd => { calls.push(cmd); }} viewOnly={viewOnly} />);
  const toggle = () => container.querySelector<HTMLInputElement>('input[type=checkbox]')!;
  await show();
  assert.deepEqual(calls, [{action:'read'}]);
  assert.ok(toggle().disabled);
  await show(false, true);
  assert.ok(toggle().disabled);
  await show(false, false, 'Old layout error');
  await runWithAct(() => toggle().click());
  assert.ok(toggle().disabled);
  assert.equal(toggle().checked, false);
  assert.match(container.textContent!, /Waiting for host/);
  await show(true, true);
  assert.ok(toggle().checked);
  assert.ok(!toggle().disabled);
  await runWithAct(() => toggle().click());
  assert.deepEqual(calls.slice(1), [{action:'curtain',enabled:true},{action:'curtain',enabled:false}]);
  await show(false);
  assert.equal(toggle().checked,false);
});

test('peer pause cannot be undone locally and copy always requires consent', async t => {
  const { render, buttons } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const calls: TransferRequest[] = [];
  const item: Transfer = { type:'transfer', id:6, incoming:true, state:'paused', kind:'file',
    peerHold:true, localHold:false, size:500, done:123, name:'Folder', folder:true };
  const grant = { ...viewOnly, extra:extraGrant({files:{toViewer:true}}) };
  const show = (row: Transfer) => render(<NativeTransfers grant={grant} transfers={[row]}
    onRequest={async cmd => {calls.push(cmd);}} />);
  const byText = (title: string) => buttons().find(b => b.textContent === title);
  await show(item);
  assert.equal(byText('Resume'),undefined);
  await show({...item,localHold:true});
  await runWithAct(() => byText('Resume')!.click());
  assert.deepEqual(calls,[{type:'transfer',id:6,action:'resume'}]);
  await show({...item,state:'offered'});
  assert.equal(calls.length,1);
  await runWithAct(() => byText('Save and copy to clipboard…')!.click());
  assert.deepEqual(calls[1],{type:'transfer',id:6,action:'acceptCopy'});
  const conflict = { ...item, state: 'failed', result: 'nameConflict' } as const;
  await show(conflict);
  assert.equal(byText('Keep both…'), undefined);
  await show({ ...conflict, canKeepBoth: true });
  assert.equal(byText('Continue receiving'), undefined);
  assert.equal(calls.length, 2);
  await runWithAct(() => byText('Keep both…')!.click());
  assert.deepEqual(calls[2], { type: 'transfer', id: 6, action: 'acceptKeepBoth' });
  await show({ ...conflict, incoming: false, canKeepBoth: true });
  assert.equal(byText('Keep both…'), undefined);
});

test('transfer outcomes explain who declined or withdrew and keep receipts read-only in history', async t => {
  const { render, container, buttons } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const { HostSharingHistory } = await import('../settings/tabs/HostSharingHistory');
  const grant = { ...viewOnly, extra: extraGrant({ files: { toHost: true, toViewer: true } }) };
  const item: Transfer = { type: 'transfer', kind: 'file', incoming: false, state: 'offered',
    id: 1, name: 'private-name', size: 1, done: 0 };
  const calls: TransferRequest[] = [];
  const show = (rows: Transfer[]) => render(<NativeTransfers grant={grant} transfers={rows}
    onRequest={async cmd => { calls.push(cmd); }} />);
  await show([item]);
  await runWithAct(() => buttons().find(b => b.textContent === 'Withdraw')!.click());
  assert.deepEqual(calls, [{ type:'transfer', action:'cancel', id:1 }]);
  await show([{ ...item, incoming:true, state:'failed', result:'nameConflict', error:'fallback' }]);
  assert.match(container.textContent!, /Nothing was overwritten.*Choose another folder/);
  assert.ok(buttons().some(b => b.textContent === 'Save to…'));
  assert.ok(!buttons().some(b => b.textContent === 'Continue receiving'));
  await show([{ ...item, incoming:true, state:'failed', result:'diskFull', done:1, size:2 }]);
  assert.match(container.textContent!, /Free up space or choose another drive/);
  assert.ok(buttons().some(b => b.textContent === 'Continue receiving'));
  const codes = ['peerDeclined','declined','withdrawn','peerWithdrew','interrupted','tooMany'] as const;
  const labels = ['Declined by peer','Declined by you','Withdrawn by you','Withdrawn by sender','Interrupted','Too many items'];
  await show(codes.map((result, i) => ({ ...item, state:'cancelled', incoming: i % 2 === 1, id:i + 1, result })));
  for (const text of labels) assert.ok(container.textContent?.includes(text));
  assert.match(container.textContent!, /2048 items.*smaller batches/);
  assert.ok(!buttons().some(b => ['Withdraw','Retry','Decline','Resume'].includes(b.textContent ?? '')));
  await render(<HostSharingHistory entries={codes.map(result => ({ at:1, action:'transfer', result }))} />);
  for (const text of labels) assert.ok(container.textContent?.includes(text));
  assert.doesNotMatch(container.textContent!, /private-name/);
});

test('transfer receipts distinguish saving, clipboard handoff and an unsent batch', async t => {
  const { render, container } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const grant = { ...viewOnly, extra: extraGrant({ files: { toHost: true, toViewer: true },
    images: { toHost: true, toViewer: true } }) };
  const item: Transfer = { type:'transfer', id:1, incoming:false, state:'complete', result:'sent',
    kind:'file', size:12, done:12, name:'document' };
  const show = (row: Transfer) => render(<NativeTransfers grant={grant} transfers={[row]} onRequest={async () => {}} />);
  await show(item);
  assert.match(container.textContent!, /Saved on the other device.*Open the file/);
  await show({ ...item, kind:'image' });
  assert.match(container.textContent!, /other device’s clipboard.*Paste it/);
  await show({ ...item, incoming:true, result:'received', copied:true });
  assert.match(container.textContent!, /Copied to your clipboard/);
  await show({ ...item, incoming:true, result:'received', error:'文件已保存。剪贴板已变化，未覆盖新内容。' });
  assert.match(container.textContent!, /newer clipboard contents were kept/);
  assert.doesNotMatch(container.textContent!, /Copied to your clipboard/);
  await show({ ...item, kind:'image', incoming:true, state:'cancelled', result:'changed' });
  assert.match(container.textContent!, /image was not copied/);
  await show({ ...item, state:'sending', result:undefined, remaining:3 });
  assert.match(container.textContent!, /Waiting for receipt/);
  assert.doesNotMatch(container.textContent!, /Saved on the other device/);
  assert.match(container.textContent!, /3 more queued.*stops the batch/);
  await show({ ...item, state:'cancelled', result:'cancelled', remaining:3 });
  assert.match(container.textContent!, /3 left unsent/);
});

test('Finder drop captures transient files before waiting for foreground confirmation', async t => {
  const { render } = await renderWorkspace(t);
  const { useNativeTransferControls } = await import('../../application/state/useNativeTransfers');
  const { netcattyBridge } = await import('../../infrastructure/services/netcattyBridge');
  Object.defineProperty(navigator, 'platform', { value: 'MacIntel' });
  Object.defineProperty(document, 'visibilityState', { value: 'visible' });
  Object.defineProperty(document, 'hasFocus', { value: () => false });
  const calls: string[] = [];
  let activate!: (ok: boolean) => void;
  const focused = new Promise<boolean>(resolve => { activate = resolve; });
  t.mock.method(netcattyBridge, 'get', () => ({
    windowFocus() { calls.push('focus'); return focused; },
  }));
  let controls!: ReturnType<typeof useNativeTransferControls>;
  function DropTarget() {
    controls = useNativeTransferControls({
      grant: { ...viewOnly, extra: extraGrant({ files: { toHost: true } }) },
      onRequest: async command => { calls.push(command.action); },
    });
    return null;
  }
  await render(<DropTarget />);
  await runWithAct(async () => {
    const input = { files: [new File(['a'], 'code.ts')], items: [] };
    const work = controls.drop(input as unknown as DataTransfer, true);
    input.files.length = 0;
    await Promise.resolve();
    assert.deepEqual(calls, ['focus']);
    activate(true);
    await work;
  });
  assert.deepEqual(calls, ['focus', 'dropBegin', 'dropChunk', 'dropCommit']);
});

test('a refused Finder focus request must not start a transfer in the background', async t => {
  const { render } = await renderWorkspace(t);
  const { useNativeTransferControls } = await import('../../application/state/useNativeTransfers');
  const { netcattyBridge } = await import('../../infrastructure/services/netcattyBridge');
  Object.defineProperty(navigator, 'platform', { value: 'MacIntel' });
  Object.defineProperty(document, 'visibilityState', { value: 'visible' });
  Object.defineProperty(document, 'hasFocus', { value: () => false });
  t.mock.method(netcattyBridge, 'get', () => ({ windowFocus: async () => false }));
  const calls: string[] = [];
  let controls!: ReturnType<typeof useNativeTransferControls>;
  function DropTarget() {
    controls = useNativeTransferControls({
      grant: { ...viewOnly, extra: extraGrant({ files: { toHost: true } }) },
      onRequest: async cmd => { calls.push(cmd.action); },
    });
    return null;
  }
  await render(<DropTarget />);
  const drop = { files: [new File(['a'], 'code.ts')], items: [] } as unknown as DataTransfer;
  await runWithAct(() => controls.drop(drop, true));
  assert.ok(calls.every(action => action === 'dropCancel'));
  assert.equal(controls.error, 'focus');
  assert.equal(controls.canDrop, true);
});

test('a late rejection from a previous paste cannot block the next clipboard offer', async t => {
  const { render } = await renderWorkspace(t);
  const { useNativeTransferControls } = await import('../../application/state/useNativeTransfers');
  let reject!: (e: Error) => void;
  const pending = new Promise<void>((_, fail) => { reject = fail; });
  const grant = { ...viewOnly, extra: extraGrant({ files: { toHost: true } }) };
  let controls!: ReturnType<typeof useNativeTransferControls>;
  function Panel({ stamp }: { stamp: string }) {
    controls = useNativeTransferControls({ grant, pasteStamp: stamp, onRequest: () => pending });
    return null;
  }
  await render(<Panel stamp="old" />);
  let work!: Promise<void>;
  await runWithAct(() => { work = controls.request('sendClipboardFiles'); });
  await render(<Panel stamp="new" />);
  await runWithAct(async () => {
    reject(new Error('剪贴板已变化，请重新粘贴。'));
    await work;
  });
  assert.equal(controls.error, undefined);
  assert.equal(controls.task, undefined);
});

test('clipboard offers stay bound on repeated clicks until another paste or dismissal', async t => {
  const { render, container, buttons } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const { useNativeTransferControls } = await import('../../application/state/useNativeTransfers');
  const calls: TransferRequest[] = [];
  const grant = { ...viewOnly, extra: extraGrant({ images: { toHost: true }, files: { toHost: true } }) };
  const onRequest = async (cmd: TransferRequest) => {
    calls.push(cmd);
    if ('pasteStamp' in cmd && cmd.pasteStamp === 'first') throw new Error('剪贴板已变化，请重新粘贴。');
  };
  let returned = false;
  function Panel({ pasteStamp, kind }: { pasteStamp?: string; kind?: 'image' | 'file' }) {
    const controls = useNativeTransferControls({ grant, onRequest, pasteStamp });
    return <NativeTransfers grant={grant} controls={controls} pasteKind={kind} onRequest={onRequest}
      onReturnToSession={() => { returned = true; }} />;
  }
  const click = (label: string) => runWithAct(() => buttons().find(b => b.textContent === label)!.click());
  await render(<Panel pasteStamp="first" kind="file" />);
  await click('Send clipboard files');
  assert.match(container.querySelector('[role="alert"]')!.textContent!, /clipboard changed/);
  assert.doesNotMatch(container.textContent!, /Send the files on/);
  await click('Send clipboard files');
  assert.equal(calls.length, 1);
  await click('Return to session to paste again');
  assert.ok(returned);
  await render(<Panel pasteStamp="second" kind="image" />);
  assert.equal(container.querySelector('[role="alert"]'), null);
  await click('Send clipboard image');
  await click('Send files');
  await render(<Panel />);
  await click('Send clipboard files');
  assert.deepEqual(calls, [
    { type: 'transfer', action: 'sendClipboardFiles', id: undefined, pasteStamp: 'first' },
    { type: 'transfer', action: 'sendImage', id: undefined, pasteStamp: 'second' },
    { type: 'transfer', action: 'send', id: undefined },
    { type: 'transfer', action: 'sendClipboardFiles', id: undefined },
  ]);
});

test('late clipboard changes explain what to do without suggesting a file disappeared', async t => {
  const { render, container } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const grant = { ...viewOnly, extra: extraGrant({ images: { toHost: true } }) };
  const item: Transfer = { type: 'transfer', id: 4, incoming: false, state: 'cancelled', kind: 'image',
    size: 0, done: 0, name: 'Clipboard', result: 'changed', error: '剪贴板已变化，请重新粘贴。' };
  await render(<NativeTransfers grant={grant} transfers={[item]} onRequest={async () => {}} />);
  assert.match(container.textContent!, /Clipboard changed/);
  assert.match(container.textContent!, /Paste again/);
  assert.doesNotMatch(container.textContent!, /File changed/);
});

test('failed images require a fresh send instead of replaying the clipboard', async t => {
  const { render, container, buttons } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const calls: TransferRequest[] = [];
  const grant = { ...viewOnly, extra: extraGrant({ images: { toHost: true, toViewer: true }, files: { toHost: true } }) };
  const item: Transfer = { type: 'transfer', id: 5, incoming: false, state: 'failed', kind: 'image',
    size: 100, done: 30, name: 'Clipboard', error: 'Retry below' };
  const show = (row: Transfer) => render(<NativeTransfers grant={grant} transfers={[row]}
    onRequest={async cmd => { calls.push(cmd); }} />);
  const button = (label: string) => buttons().find(b => b.textContent === label);
  await show(item);
  assert.match(container.textContent!, /Copy the image again/);
  assert.doesNotMatch(container.textContent!, /Retry/);
  assert.equal(calls.length, 0);
  await runWithAct(() => button('Send clipboard image')!.click());
  assert.deepEqual(calls, [{ type: 'transfer', action: 'sendImage', id: undefined }]);
  await show({ ...item, incoming: true });
  assert.match(container.textContent!, /Ask the sender/);
  assert.equal(button('Copy to clipboard'), undefined);
  await show({ ...item, incoming: true, state: 'offered', id: 6 });
  assert.ok(button('Copy to clipboard'));
  await show({ ...item, kind: 'file', id: 7 });
  await runWithAct(() => button('Retry')!.click());
  assert.deepEqual(calls[1], { type: 'transfer', action: 'retry', id: 7 });
});

test('catalog offers no empty search or launch advice without app access, and explains read-only windows up front', async t => {
  const { render, buttons, container } = await renderWorkspace(t);
  const { DesktopSurfacePicker } = await import('./DesktopSurfacePicker');
  const show = (allowed: boolean) => render(<DesktopSurfacePicker catalog
    surfaces={[{ id: 'window:2', title: 'Shared document', kind: 'window' }]}
    text={(_, en) => en} applicationAccess={allowed ? 'allowed' : 'permission'} canLaunch={false}
    onRefresh={async () => {}} onOpen={async () => {}} onClose={() => {}} />);
  await show(false);
  assert.match(container.textContent!, /App access was not granted/);
  assert.doesNotMatch(container.textContent!, /without verifying|Shared document|View only/);
  assert.equal(container.querySelector('input'), null);
  await show(true);
  assert.match(container.textContent!, /View only/);
  assert.equal(buttons().find(b => b.title === 'Shared document')?.disabled, false);
});

test('picker explains why apps are missing without exposing stale titles or suggesting unavailable actions', async t => {
  const { render, buttons, container } = await renderWorkspace(t);
  const { DesktopSurfacePicker } = await import('./DesktopSurfacePicker');
  const screen = { id: 'display:1', title: 'Screen', kind: 'display' } as const;
  const stale = { id: 'window:2', title: 'Secret document', kind: 'window' } as const;
  let refreshed = 0;
  const show = (applicationAccess: 'allowed' | 'permission' | 'private' | 'unsupported') => render(
    <DesktopSurfacePicker surfaces={applicationAccess === 'allowed' ? [screen] : [screen, stale]}
      current="display:1" canLaunch={false} text={(_, en) => en} applicationAccess={applicationAccess}
      onRefresh={async () => { refreshed++; }} onOpen={async () => assert.fail('no selectable target')} onClose={() => {}} />);
  await show('permission');
  assert.match(container.textContent!, /App access was not granted/);
  assert.doesNotMatch(container.textContent!, /Secret document|separate window/);
  assert.equal(container.querySelector('input')?.placeholder, 'Search displays');
  assert.ok(container.querySelector('[aria-current="true"]')?.textContent?.includes('Current'));
  await runWithAct(() => buttons().find(b => b.getAttribute('aria-label') === 'Refresh list')!.click());
  assert.equal(refreshed, 1);
  await show('private');
  assert.match(container.textContent!, /private virtual displays/);
  assert.doesNotMatch(container.textContent!, /Secret document|Allowed applications/);
  await show('unsupported');
  assert.match(container.textContent!, /TD Host version/);
  assert.doesNotMatch(container.textContent!, /Secret document/);
  await show('allowed');
  assert.match(container.textContent!, /Disconnect.*Allowed applications.*reconnect/);
  assert.doesNotMatch(container.textContent!, /not granted/);
});

test('picker opens the exact visible window and never relaunches it from a stale application alias', async t => {
  const { render, buttons } = await renderWorkspace(t);
  const { DesktopSurfacePicker } = await import('./DesktopSurfacePicker');
  const surfaces = [
    { id: 'display:1', title: 'Screen', kind: 'display' },
    { id: 'app:editor', title: 'Editor', kind: 'app' },
    { id: 'app:other', title: 'Other', kind: 'app' },
    { id: 'window:3', title: 'Document', kind: 'window', parentId: 'app:editor' },
    { id: 'window:9', title: 'Document', kind: 'window', parentId: 'app:editor' },
  ] as const;
  const log: string[] = [];
  await render(<DesktopSurfacePicker surfaces={surfaces} applicationAccess="allowed" current="display:1" canLaunch={false}
    text={(_, en) => en} onRefresh={async () => { log.push('refresh'); }}
    onOpen={async id => { log.push(id); }} onClose={() => log.push('closed')} />);
  const byTitle = (label: string) => buttons().filter(b => b.title === label);
  assert.equal(byTitle('Editor').length, 0);
  assert.equal(byTitle('Document').length, 2);
  assert.ok(byTitle('Screen')[0].disabled);
  assert.ok(byTitle('Other')[0].disabled);
  await runWithAct(() => byTitle('Document')[1].click());
  assert.deepEqual(log, ['window:9', 'closed']);
});

test('a game remains selectable without hiding the launcher or offering to relaunch it as a game', async t => {
  const { render, buttons, container } = await renderWorkspace(t);
  const { DesktopSurfacePicker } = await import('./DesktopSurfacePicker');
  const calls: string[] = [];
  const gameId = 'window:g-' + 'a'.repeat(32);
  await render(<DesktopSurfacePicker applicationAccess="allowed" scope="isolated" peerId={'b'.repeat(64)}
    surfaces={[
      { id: 'app:launcher', kind: 'app', title: 'Library' },
      { id: gameId, kind: 'window', parentId: 'app:launcher', title: 'Game' },
    ]} text={(_, en) => en} canLaunch canCreateInstance onRefresh={async () => {}}
    onOpen={async id => { calls.push(id); }} onClose={() => {}} />);
  assert.equal(container.querySelector('input')?.placeholder, 'Search apps or windows');
  assert.equal(buttons().some(b => b.getAttribute('aria-label') === 'New window · Library'), false);
  await runWithAct(() => buttons().find(b => b.title === 'Game')!.click());
  await runWithAct(() => buttons().find(b => b.title === 'Library')!.click());
  assert.deepEqual(calls, [gameId, 'app:launcher']);
});

test('creating another app window requires both the advertised feature and permission to launch', async t => {
  const { render, buttons } = await renderWorkspace(t);
  const { DesktopSurfacePicker } = await import('./DesktopSurfacePicker');
  const calls: [string, boolean?][] = [];
  const show = (canLaunch: boolean, canCreateInstance: boolean) => render(<DesktopSurfacePicker applicationAccess="allowed"
    scope="isolated" peerId={'a'.repeat(64)} surfaces={[
      { id: 'app:editor', kind: 'app', title: 'Editor' },
      { id: 'window:1', kind: 'window', parentId: 'app:editor', title: 'Document' },
    ]} current="window:1" text={(_, en) => en} canLaunch={canLaunch} canCreateInstance={canCreateInstance}
    onRefresh={async () => {}} onOpen={async (id, create) => { calls.push([id, create]); }} onClose={() => {}} />);
  const create = () => buttons().find(b => b.getAttribute('aria-label') === 'New window · Editor');
  await show(false, true);
  assert.equal(create(), undefined);
  await show(true, false);
  assert.equal(create(), undefined);
  await show(true, true);
  assert.ok(buttons().find(b => b.title === 'Document')?.disabled);
  await runWithAct(() => create()!.click());
  assert.deepEqual(calls, [['app:editor', true]]);
});

test('following size never moves the source and stops on minimize or permission revocation', async t => {
  const { render, container } = await renderWorkspace(t);
  const { useRemoteWindow } = await import('../sunshine/useRemoteWindow');
  const { sunshine } = await import('../../infrastructure/sunshine/bridge');
  const operations: unknown[] = [];
  let sample: (() => void) | undefined;
  let observed: Element | undefined;
  const oldResize = Object.getOwnPropertyDescriptor(globalThis, 'ResizeObserver');
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class {
    constructor(private resized: () => void) {}
    observe(element: Element) { observed = element; sample = this.resized; }
    disconnect() { observed = undefined; sample = undefined; }
  } });
  t.after(() => {
    if (oldResize) Object.defineProperty(globalThis, 'ResizeObserver', oldResize);
    else Reflect.deleteProperty(globalThis, 'ResizeObserver');
  });
  t.mock.method(document, 'hasFocus', () => true);
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  t.mock.timers.enable({ apis: ['setTimeout'] });
  t.mock.method(sunshine, 'nativeWindow', async (_id: string, op: unknown) => { operations.push(op); });
  let width = 800;
  t.mock.method(container, 'getBoundingClientRect', () => ({ width, height: 600 }));
  const surface = { current: container };
  function Example({ enabled, minimized }: { enabled: boolean; minimized: boolean }) {
    return useRemoteWindow({
      sessionId: 'view', surface, detached: true, enabled, active: true,
      state: { display: 'display:1', dpi: 144, width: 500, height: 300, x: 0, y: 0,
        popup: false, foreground: true, maximized: false, minimized },
      surfaces: [{ kind: 'display', id: 'display:1', title: 'Monitor', width: 1920, height: 1080 }],
      notify: () => {}, afterDismiss: () => {},
    });
  }
  await render(<Example enabled minimized={false} />);
  assert.equal(sample, undefined);
  await runWithAct(() => container.querySelector<HTMLElement>('[role="switch"]')!.click());
  assert.equal(observed, container);
  function resize() { assert.ok(sample); sample(); }
  resize();
  t.mock.timers.tick(100);
  width = 840;
  resize();
  t.mock.timers.tick(100);
  assert.equal(operations.length, 0);
  t.mock.timers.tick(100);
  resize();
  t.mock.timers.tick(200);
  assert.deepEqual(operations, [{ action: 'resize', width: 1260, height: 900 }]);
  width = 900;
  resize();
  await render(<Example enabled minimized />);
  t.mock.timers.tick(200);
  assert.equal(observed, undefined);
  assert.equal(sample, undefined);
  assert.equal(operations.length, 1);
  await render(<Example enabled minimized={false} />);
  resize();
  await render(<Example enabled={false} minimized={false} />);
  await render(<Example enabled minimized={false} />);
  t.mock.timers.tick(200);
  assert.equal(sample, undefined);
  assert.equal(operations.length, 1);
});

test('an incoming transfer needs a user action and a direction-specific grant, even after recovery', async t => {
  const { render, buttons } = await renderWorkspace(t);
  const { NativeTransfers } = await import('./NativeTransfers');
  const calls: TransferRequest[] = [];
  const onRequest = async (request: TransferRequest) => { calls.push(request); };
  const item: Transfer = { type: 'transfer', id: 222, kind: 'file', incoming: true, state: 'offered',
    name: 'Pictures', size: 4096, done: 512, entries: 8, folder: true };
  const grant = { ...viewOnly, extra: extraGrant({ files: { toViewer: true } }) };
  await render(<NativeTransfers grant={grant} transfers={[item]} onRequest={onRequest} />);
  assert.equal(calls.length, 0);
  assert.ok(!buttons().some(button => button.textContent?.startsWith('Send')));
  const resume = buttons().find(button => button.textContent === 'Continue receiving');
  assert.ok(resume);
  await runWithAct(() => resume.click());
  assert.deepEqual(calls, [{ type: 'transfer', action: 'retry', id: item.id }]);
  await render(<NativeTransfers host grant={grant} transfers={[item]} onRequest={onRequest} />);
  assert.ok(!buttons().some(button => button.textContent === 'Continue receiving'));
  const send = buttons().find(button => button.textContent === 'Send folder');
  assert.ok(send);
  await runWithAct(() => send.click());
  assert.equal(calls[1].action, 'sendFolder');
  await render(<NativeTransfers grant={viewOnly} transfers={[item]} onRequest={onRequest} />);
  assert.equal(buttons().length, 0);
});

test('Finder shortcuts wait for the vault, report a removed host once and only run in the main window', async t => {
  const { render } = await renderWorkspace(t);
  const { ApplicationPickerDialog } = await import('./ApplicationPickerDialog');
  const { netcattyBridge } = await import('../../infrastructure/services/netcattyBridge');
  const { sunshine } = await import('../../infrastructure/sunshine/bridge');
  const { toast } = await import('../ui/toast');
  const messages: string[] = [];
  t.mock.method(toast, 'error', (message: string) => messages.push(message));
  let enabled = false;
  t.mock.method(netcattyBridge, 'get', () => ({ finderAppLinks: enabled }));
  const queue = ['malformed', 'ab'.repeat(16)];
  let label = 'session';
  let subscribed = 0;
  let unsubscribed = 0;
  let notify = () => {};
  Object.defineProperty(window, '__TAURI__', { configurable: true, value: {
    core: { invoke: async (command: string, request: { action: string }) => {
      assert.equal(command, 'sunshine');
      assert.equal(request.action, 'takeAppLaunch');
      return queue.shift() ?? null;
    } },
    webviewWindow: { getCurrentWebviewWindow: () => ({
      label,
      listen: async (event: string, callback: () => void) => {
        assert.equal(event, 'terndock:app-launch');
        subscribed++;
        notify = callback;
        return () => { unsubscribed++; };
      },
    }) },
  } });
  assert.equal(sunshine.supportsAppLinks(), false);
  enabled = true;
  assert.equal(sunshine.supportsAppLinks(), true);
  await sunshine.receiveAppLaunch(async () => { assert.fail('must not consume in session window'); });
  label = 'main';
  await render(<ApplicationPickerDialog hosts={[]} initialized={false} />);
  assert.equal(subscribed, 0);
  assert.equal(queue.length, 2);
  await render(<ApplicationPickerDialog hosts={[]} initialized />);
  assert.equal(subscribed, 1);
  assert.equal(queue.length, 0);
  assert.equal(messages.length, 1);
  assert.match(messages[0], /shortcut is unavailable/);
  await runWithAct(() => { notify(); notify(); });
  assert.equal(messages.length, 1);
  await render(null);
  assert.equal(unsubscribed, 1);
});
