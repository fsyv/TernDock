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
import { learnWake, wakeEndpoint } from '../../application/state/nativeWake';
import { installTestLocalStorage } from '../../application/state/testSupport/localStorage';
import { DesktopPower } from '../host/DesktopPower';
import type { PowerEvent, PowerRequest } from '../../domain/nativePower';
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

test('only an unanswered connection offers wake, while a refusal points to sharing and the endpoint', async t => {
  const app = setup(t, host);
  const wake = t.mock.fn();
  const show = (failureCode: string) => app.render(<NativeConnectionFailure host={host}
    sessionId={app.session.id} failedAt="connecting" failureCode={failureCode} detail="UDP 45970"
    onWake={wake} onClose={() => assert.fail()} onRetry={() => assert.fail()} />);
  await show('connection_refused');
  assert.match(app.text(), /Connection refused.*sharing.*address and port/);
  assert.doesNotMatch(app.text(), /No response|Wake and connect/);
  assert.ok(app.button('Edit host'));
  await show('network_timeout');
  assert.match(app.root.findByProps({ role: 'alert' }).children.join(''), /No response.*firewall prompt/);
  await act(async () => app.button('Wake and connect').props.onClick());
  assert.equal(wake.mock.callCount(), 1);
  await show('network_unreachable');
  assert.match(app.root.findByProps({ role: 'alert' }).children.join(''), /Host unreachable.*LAN address/);
  assert.doesNotMatch(app.text(), /firewall prompt/);
  assert.ok(app.button('Wake and connect'));
});

test('Mac local denial offers reconnect without wake or misleading firewall advice, while unconfirmed failures keep details', async t => {
  const app = setup(t, host);
  Object.defineProperty(navigator, 'platform', { configurable: true, value: 'MacIntel' });
  const retry = t.mock.fn();
  const show = (failureCode: string) => app.render(<NativeConnectionFailure host={host}
    sessionId={app.session.id} failedAt="connecting" failureCode={failureCode} detail="Host firewall detail"
    onWake={() => assert.fail()} onWait={() => assert.fail()} onClose={() => assert.fail()} onRetry={retry} />);
  await show('local_network_denied');
  assert.match(app.text(), /macOS blocked local network access.*Privacy & Security → Local Network.*use “\+” to add it/);
  assert.doesNotMatch(app.text(), /firewall|Wake and connect|Wait for host/);
  await act(async () => app.button('Reconnect').props.onClick());
  assert.equal(retry.mock.callCount(), 1);
  for (const code of ['network_timeout', 'network_unreachable']) {
    await show(code);
    assert.match(app.text(), /Also check.*Local Network/);
    assert.match(app.text(), /Host firewall detail/);
    assert.doesNotMatch(app.text(), /macOS blocked/);
    assert.ok(app.button('Wake and connect'));
  }
  await show('connection_refused');
  assert.doesNotMatch(app.text(), /Local Network/);
  Object.defineProperty(navigator, 'platform', { configurable: true, value: 'Win32' });
  await show('network_timeout');
  assert.match(app.text(), /firewall prompt/);
  assert.doesNotMatch(app.text(), /Local Network/);
});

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

test('wake uses the detected adapter without requiring the user to open Advanced or type an address', async t => {
  const app = setup(t, host);
  const form = { ...host, desktopWakeMac: undefined };
  t.after(installTestLocalStorage());
  const target = wakeEndpoint(form);
  assert.ok(target);
  t.mock.method(nativeLan, 'learnWake', async () => '001122334455');
  await learnWake(target, app.session.id, () => true);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const provider = { id: 'td.client', name: 'Desktop', enabled: true, capabilities: ['wake'], defaultPort: 45970 };
  await app.render(<NativeDesktopHost form={form} id={provider.id} provider={provider} setForm={() => {}} />);
  assert.match(app.text(), /Wake information saved/);
  assert.ok(!app.root.findAllByType('details').some(detail => detail.props.open));
  assert.equal(wake.mock.callCount(), 0);
  await act(async () => app.button('Wake computer').props.onClick());
  assert.deepEqual(wake.mock.calls[0].arguments, [provider.id, host.hostname, '001122334455', true]);
});

test('selecting a power action does not send it, and cancellation addresses the announced request only', async t => {
  const app = setup(t, host);
  const sent: PowerRequest[] = [];
  const render = (event?: PowerEvent) => app.render(<DesktopPower name="Office" event={event}
    send={async request => { sent.push(request); }} />);
  await render();
  const restart = app.root.findAllByType('button').find(button => button.children.includes('Restart'))!;
  await act(async () => restart.props.onClick());
  assert.match(app.text(), /Restart Office/);
  assert.deepEqual(sent, []);
  await act(async () => app.button('Back').props.onClick());
  assert.deepEqual(sent, []);
  await render({ type: 'power', action: 'restart', state: 'pending', requestId: 44, seconds: 15, deadline: Date.now() + 15000 });
  await act(async () => app.button('Cancel restart').props.onClick());
  assert.deepEqual(sent, [{ action: 'cancel', requestId: 44 }]);
  await render({ type: 'power', action: 'restart', state: 'pending', requestId: 45, seconds: 15, deadline: Date.now() - 1000 });
  assert.equal(app.button('Cancel restart'), undefined);
  assert.match(app.text(), /Waiting for the remote PC/);
  await render({ type: 'power', action: 'restart', state: 'cancelled', requestId: 45, seconds: 0 });
  assert.match(app.text(), /Cancelled/);
});

test('a stalled live desktop gives a retry path without suggesting wake or firewall changes', async t => {
  const app = setup(t, host);
  const retry = t.mock.fn();
  await app.render(<NativeConnectionFailure host={host} sessionId={app.session.id} failedAt="playing"
    detail="deadline has elapsed" onClose={() => assert.fail()} onRetry={retry} onWake={() => assert.fail()} />);
  const message = app.root.findByProps({ role: 'alert' }).children.join('');
  assert.match(message, /desktop stopped responding/i);
  assert.doesNotMatch(message, /deadline|firewall/i);
  assert.doesNotMatch(app.text(), /Wake and connect/);
  assert.match(app.text(), /deadline has elapsed/);
  await act(async () => app.button('Reconnect').props.onClick());
  assert.equal(retry.mock.callCount(), 1);
});

test('TD Remote discovery uses names, distinguishes duplicates and preserves user aliases', async t => {
  const app = setup(t, host);
  const provider = { id: 'terndock.remote', name: 'TD Remote', enabled: true, capabilities: ['discovery'], defaultPort: 45970 };
  const first = { address: '192.168.1.8', discoveryId: 'AB1234ABCDEF', deviceName: 'Studio', port: 45971, latencyMs: 3 };
  t.mock.method(nativeLan, 'discover', async () => [first, { ...first, discoveryId: 'AB1234AAAAAA', address: '192.168.1.9' }]);
  let value = withNativeDesktop({ ...host, label: '' }, provider.id, 45970);
  await app.render(<NativeDesktopHost form={value} id={provider.id} provider={provider}
    setForm={change => { value = typeof change === 'function' ? change(value) : change; }} />);
  await act(async () => app.button('Find nearby computers').props.onClick());
  assert.doesNotMatch(app.text(), /192\.168\.1\.[89]/);
  const entry = app.root.findAllByType('button').find(n => n.findAllByType('bdi').some(b => b.children.join('').includes('ABCDEF')))!;
  await act(async () => entry.props.onClick());
  assert.equal(value.hostname, first.address);
  assert.equal(value.label, first.deviceName);
  value.label = 'My editor';
  await act(async () => app.button('Find nearby computers').props.onClick());
  await act(async () => app.root.findAllByType('button').find(n => n.findAllByType('bdi').length)!.props.onClick());
  assert.equal(value.label, 'My editor');
});
