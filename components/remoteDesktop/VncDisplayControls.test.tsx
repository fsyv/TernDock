import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { loadLocaleMessages } from '../../application/i18n/messages';
import { useVncDisplays } from '../../application/state/useVncDisplays';
import type { Host } from '../../domain/models';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';
import { VncLayoutOptions, VncScreenSwitcher } from './VncDisplayControls';

function Session({ id, ephemeral }: { id: string; ephemeral?: boolean }) {
  const host = { id, label: 'macmini', ephemeral } as Host;
  const view = useVncDisplays(host, true, { width: 7680, height: 2160 }, null);
  return <I18nProvider locale="zh-CN">
    <VncScreenSwitcher view={view} compact={false} />
    <VncLayoutOptions view={view} />
    <output>{JSON.stringify(view.viewport)}</output>
  </I18nProvider>;
}

test('VNC switcher restores the last view per saved host and keeps temporary sessions local', async () => {
  await loadLocaleMessages('zh-CN');
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: env.window.localStorage });
  const active = () => env.document.querySelector('[data-vnc-display][aria-pressed="true"]')?.textContent;
  const click = async (selector: string) => {
    const item = env.document.querySelector(selector);
    assert.ok(item, selector);
    await dispatchDomEvent(item, new env.window.MouseEvent('click', { bubbles: true }));
  };
  const connect = (id: string, ephemeral = false) => renderer.render(<Session key={id + ephemeral} id={id} ephemeral={ephemeral} />);
  try {
    await connect('A');
    assert.equal(active(), undefined);
    await click('[data-vnc-layout="horizontal"]');
    assert.equal(active(), '屏幕 1');
    await click('[data-vnc-display="1"]');
    assert.equal(active(), '屏幕 2');
    assert.match(env.document.querySelector('output')!.textContent!, /"x":3840/);
    await connect('B');
    assert.equal(active(), undefined);
    await click('[data-vnc-layout="horizontal"]');
    assert.equal(active(), '屏幕 1');
    await click('[data-vnc-display="all"]');
    assert.equal(active(), '总览');
    await connect('A', true);
    assert.equal(active(), undefined);
    await click('[data-vnc-layout="horizontal"]');
    assert.equal(active(), '屏幕 1');
    await click('[data-vnc-layout="single"]');
    assert.equal(active(), undefined);
    await connect('A');
    assert.equal(active(), '屏幕 2');
    await connect('B');
    assert.equal(active(), '总览');
    await click('[data-vnc-layout="vertical"]');
    assert.equal(active(), '屏幕 1');
    await click('[data-vnc-display="1"]');
    assert.equal(active(), '屏幕 2');
    const divider = env.document.querySelector('input');
    assert.ok(divider);
    const change = Object.getOwnPropertyDescriptor(env.window.HTMLInputElement.prototype, 'value')!.set!;
    change.call(divider, '2160');
    await dispatchDomEvent(divider, new env.window.Event('input', { bubbles: true }));
    assert.ok(env.document.querySelector('button[type="submit"]:disabled'));
    change.call(divider, '960');
    await dispatchDomEvent(divider, new env.window.Event('input', { bubbles: true }));
    await click('button[type="submit"]:enabled');
    assert.match(env.document.querySelector('output')!.textContent!, /"y":960/);
    await connect('A');
    await connect('B');
    assert.equal(active(), '屏幕 2');
    assert.match(env.document.querySelector('output')!.textContent!, /"height":1200/);
  } finally {
    await renderer.unmount();
    if (previous) Object.defineProperty(globalThis, 'localStorage', previous);
    else Reflect.deleteProperty(globalThis, 'localStorage');
    env.cleanup();
  }
});
