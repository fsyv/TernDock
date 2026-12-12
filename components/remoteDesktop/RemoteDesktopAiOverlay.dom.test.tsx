import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import {
  executeRemoteDesktopActions,
  registerRemoteDesktopController,
} from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { RemoteDesktopAiOverlay } from './RemoteDesktopAiOverlay';

test('MCP and Catty controls identify the initiator and allow immediate takeover', async (t) => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const sessionId = 'test-overlay-rdp';
  let resets = 0;
  const unregister = registerRemoteDesktopController(sessionId, {
    getState: () => ({ connected: true, viewOnly: false, protocol: 'rdp', desktopWidth: 1280, desktopHeight: 800 }),
    releaseAllInputs: () => { resets += 1; },
    performAction: () => assert.fail('The second action should be cancelled'),
  });
  t.after(async () => {
    unregister();
    await renderer.unmount();
    env.cleanup();
  });
  const render = (ownsEscape: boolean) => renderer.render(
    <I18nProvider locale="en">
      <RemoteDesktopAiOverlay sessionId={sessionId} ownsEscape={ownsEscape} />
    </I18nProvider>,
  );
  await render(true);
  const banner = () => env.document.querySelector('[data-testid="remote-desktop-ai-control-banner"]');
  for (const [chatSessionId, name] of [['__external_mcp__', 'External MCP'], ['chat', 'Catty']]) {
    let run!: ReturnType<typeof executeRemoteDesktopActions>;
    resets = 0;
    await runWithAct(() => {
      run = executeRemoteDesktopActions(sessionId, [{ type: 'wait', ms: 2500 }, { type: 'key', key: 'Tab' }], { chatSessionId });
    });
    assert.ok(banner()?.textContent?.includes(name), banner()?.textContent ?? 'missing banner');
    if (name === 'External MCP') {
      await render(false);
      const escape = new env.window.KeyboardEvent('keydown', { key: 'Escape', cancelable: true });
      await dispatchDomEvent(env.window, escape);
      assert.equal(escape.defaultPrevented, false);
      assert.equal(resets, 0, 'Escape in another tab does not interrupt the background session');
      await render(true);
      await dispatchDomEvent(env.window, new env.window.KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    } else {
      await dispatchDomEvent(banner()!.querySelector('button')!, new env.window.MouseEvent('click', { bubbles: true }));
    }
    const result = await run;
    assert.equal(result.ok, false);
    assert.equal(result.code, 'USER_PREEMPTED');
    assert.equal(result.completedActions, 0);
    assert.equal(resets, 1);
    assert.equal(banner(), null);
  }
});
