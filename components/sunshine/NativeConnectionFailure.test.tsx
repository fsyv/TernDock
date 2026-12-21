import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { registerAppSessionRuntime, registerAppVaultRuntime, type AppSessionRuntime, type AppVaultRuntime } from '../../application/state/appRuntimeBridge';
import { editNativeEndpoint } from '../../application/state/nativeEndpoint';
import { createHostTerminalSession } from '../../application/state/sessionFactories';
import type { Host, TerminalSession } from '../../domain/models';
import { desktopPort, withNativeDesktop } from '../../domain/nativeDesktop';
import { nativeLan } from '../../application/state/nativeDesktops';
import { NativeDesktopHost } from '../NativeDesktopHost';
import { installDomEnvironment } from '../test-support/renderReactDom';
import { NativeConnectionFailure } from './NativeConnectionFailure';

const ssh: Host = { id: 'saved', label: 'Office', hostname: '192.168.1.7', username: 'user',
  protocol: 'ssh', os: 'windows', tags: [], password: 'test-only' };
const host = withNativeDesktop({
  ...ssh, desktopPreferences: { 'td.client': { fps: 120, audio: false, viewOnly: true } },
  desktopWakeMac: '00:11:22:33:44:55',
}, 'td.client', 45970);

function setup(t: test.TestContext, saved: Host) {
  const dom = installDomEnvironment();
  let renderer: ReactTestRenderer | undefined;
  const moves: Host[] = [];
  const session = createHostTerminalSession('failed-tab', host);
  session.status = 'disconnected';
  const vault = {
    hosts: [saved],
    updateHosts: (apply: (previous: Host[]) => Host[]) => { vault.hosts = apply(vault.hosts); },
  };
  registerAppVaultRuntime(vault as unknown as AppVaultRuntime);
  registerAppSessionRuntime({
    sessions: [session],
    repairNativeEndpoint: (expected: TerminalSession, next: Host) => {
      assert.equal(expected, session);
      moves.push(next);
    },
  } as unknown as AppSessionRuntime);
  t.after(async () => {
    await act(async () => renderer?.unmount());
    registerAppSessionRuntime(null);
    registerAppVaultRuntime(null);
    dom.cleanup();
  });
  return {
    session, vault, moves,
    render: async (node: React.ReactNode) => {
      await act(async () => {
        const app = <I18nProvider locale="en">{node}</I18nProvider>;
        if (renderer) renderer.update(app);
        else renderer = create(app);
      });
    },
    get root() { return renderer!.root; },
    text: () => JSON.stringify(renderer!.toJSON()),
    button: (label: string) => renderer!.root.findAllByType('button').find(n => n.props.children === label)!,
  };
}

test('failure shows the reached step, hides EOF, and repairs the same saved host without resetting preferences', async t => {
  const app = setup(t, host);
  await app.render(<NativeConnectionFailure host={host} sessionId={app.session.id} failedAt="connecting"
    detail="unexpected end of file" onClose={() => assert.fail()} onRetry={() => assert.fail()} />);
  assert.match(app.text(), /Connecting to host/);
  assert.match(app.text(), /45970/);
  assert.match(app.text(), /192\.168\.1\.7/);
  assert.doesNotMatch(app.text(), /unexpected end of file/);
  await act(async () => app.button('Edit host').props.onClick());
  const update = (index: number, value: string) => act(async () => {
    app.root.findAllByType('input')[index].props.onChange({ target: { value } });
  });
  await update(0, '169.254.12.34');
  assert.equal(app.button('Save and retry').props.disabled, true);
  await update(0, '192.168.1.33');
  await update(1, '45971');
  assert.equal(app.button('Save and retry').props.disabled, false);
  await act(async () => app.root.findByType('form').props.onSubmit({ preventDefault() {} }));
  assert.equal(app.moves.length, 1);
  const saved = app.vault.hosts[0];
  assert.equal(saved.hostname, '192.168.1.33');
  assert.equal(desktopPort(saved), 45971);
  assert.equal(saved.desktopWakeMac, undefined);
  assert.deepEqual(saved.desktopPreferences, host.desktopPreferences);
});

test('companion retry is session-only and a stale editor cannot redirect a live desktop', t => {
  const app = setup(t, ssh);
  const editor = editNativeEndpoint(app.session.id, host)!;
  assert.equal(editor.persist, false);
  assert.equal(editor.apply('192.168.1.44', 45971), true);
  assert.equal(app.vault.hosts[0], ssh);
  assert.equal(app.moves[0].password, undefined);
  app.session.status = 'connected';
  assert.equal(editor.apply('192.168.1.45', 45972), false);
  assert.equal(app.moves.length, 1);
});

test('manual address and port edits clear discovery messages and invalidate pending searches', async t => {
  const app = setup(t, host);
  const provider = { id: 'td.client', name: 'Desktop', enabled: true, capabilities: ['discovery'], defaultPort: 45970 };
  const show = (form: Host) => app.render(<NativeDesktopHost form={form} id={provider.id} provider={provider} setForm={() => {}} />);
  const discover = t.mock.method(nativeLan, 'discover', async () => []);
  await show(host);
  await act(async () => app.button('Find nearby computers').props.onClick());
  assert.match(app.text(), /No computers found/);
  const edited = { ...host, hostname: '192.168.1.33' };
  await show(edited);
  assert.doesNotMatch(app.text(), /No computers found/);
  let finish!: () => void;
  discover.mock.mockImplementationOnce(() => new Promise<never[]>(resolve => { finish = () => resolve([]); }));
  await act(async () => app.button('Find nearby computers').props.onClick());
  await show(withNativeDesktop(edited, 'td.client', 45971));
  await act(async () => { finish(); });
  assert.doesNotMatch(app.text(), /No computers found/);
  assert.equal(app.button('Find nearby computers').props.disabled, false);
});
