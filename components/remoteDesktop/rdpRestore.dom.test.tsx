import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { createDomRenderer, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { createRemoteDesktopSession } from '../../application/state/sessionFactories';
import { buildSessionRestorePayload, sanitizeSessionRestorePayload } from '../../domain/sessionRestore';
import { buildStandaloneRdpHost } from '../../domain/remoteDesktop';

test('restoring a Windows tab or workspace never starts RDP until that pane is reconnected', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
  });
  Object.defineProperty(env.window.navigator, 'platform', { value: 'Win32' });
  const start = t.mock.fn(async (_options: { sessionId: string }) => {
    throw new Error('Stop at the connection boundary');
  });
  Object.defineProperty(env.window, 'netcatty', { value: { remoteDesktop: {
    start, stop: async () => {}, onStatus: () => () => {}, onCertVerify: () => () => {},
  } } });
  const { I18nProvider } = await import('../../application/i18n/I18nProvider');
  const { TooltipProvider } = await import('../ui/tooltip');
  const { DesktopSessionPane } = await import('../protocols/DesktopSessionPane');
  const host = buildStandaloneRdpHost({ id: 'saved', hostname: 'pc.example.test', username: 'test', password: 'test' });
  const tab = createRemoteDesktopSession('tab', host, 'rdp');
  const pane = createRemoteDesktopSession('pane', host, 'rdp', { workspaceId: 'ws' });
  const unsaved = buildStandaloneRdpHost({ id: 'prompt', hostname: 'other.example.test' });
  const detached = createRemoteDesktopSession('detached', unsaved, 'rdp');
  const restored = sanitizeSessionRestorePayload(buildSessionRestorePayload({
    sessions: [tab, pane, { ...detached, poppedOut: true, hiddenFromTabs: true }].map(session => ({ ...session, status: 'connected' })),
    workspaces: [{ id: 'ws', title: 'Workspace', root: { id: 'split', type: 'pane', sessionId: 'pane' } }],
    tabOrder: ['tab', 'ws'], activeTabId: 'tab',
  }));
  assert.equal(restored.sessions.length, 3);
  const render = async (active: string) => {
    await renderer.render(<I18nProvider locale="en"><TooltipProvider>
      {restored.sessions.map(session =>
        <div key={session.id} id={session.id}>
          <DesktopSessionPane session={session} protocol="rdp" host={session.hostId === unsaved.id ? unsaved : host}
            keys={[]} identities={[]}
            isVisible={session.id === active} isFocused={session.id === active}
            onFocus={() => {}} onCloseSession={() => {}} />
        </div>)}
    </TooltipProvider></I18nProvider>);
  };
  const flush = () => runWithAct(() => new Promise<void>(resolve => setTimeout(resolve, 20)));
  await render('tab');
  await runWithAct(async () => { await import('./RemoteDesktopPane'); });
  await flush();
  await render('detached');
  await render('pane');
  await flush();
  assert.equal(start.mock.callCount(), 0);
  assert.match(renderer.container.textContent!, /Tab restored/);
  assert.equal(env.document.querySelector('#rd-auth-password'), null);
  const button = [...env.document.querySelectorAll<HTMLButtonElement>('#pane button')]
    .find(node => node.textContent?.trim() === 'Reconnect');
  assert.ok(button);
  await runWithAct(() => button.click());
  await flush();
  assert.equal(start.mock.callCount(), 1);
  assert.match(start.mock.calls[0].arguments[0].sessionId, /^pane:/);
});
