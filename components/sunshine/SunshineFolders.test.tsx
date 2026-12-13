import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import type { SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { createDomRenderer, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { SunshineFolders } from './SunshineFolders';

interface Request {
  action: string;
  input: { sessionId: string; mapping?: string; path?: string; transferId?: string };
}

test('Sunshine browses host shares, saves nested files and folders and cancels by transfer ID', async () => {
  const dom = installDomEnvironment();
  const renderer = await createDomRenderer(dom.document);
  const calls: Request[] = [];
  let emit!: (event: { payload: SunshineEvent }) => void;
  let finish!: (result: object) => void;
  const shares = { entries: [{ id: 'share-id', kind: 'mapping', name: 'Projects' }] };
  let truncated = false;
  let downloadable = true;
  Object.assign(window, {
    __TAURI__: {
      core: {
        invoke: async (command: string, req: Request) => {
          assert.equal(command, 'sunshine');
          calls.push(req);
          if (req.action === 'folderList') {
            if (!req.input.mapping) return shares;
            return { downloadable, truncated, entries: req.input.path
              ? [{ name: 'hello.txt', kind: 'file', size: 123 }]
              : [{ name: '测试', kind: 'directory' }] };
          }
          if (req.action === 'folderDownload') return new Promise(resolve => { finish = resolve; });
          assert.equal(req.action, 'folderCancel');
        },
      },
      webviewWindow: {
        getCurrentWebviewWindow: () => ({
          listen: async (_: string, handler: typeof emit) => { emit = handler; return () => {}; },
        }),
      },
    },
  });
  const { container } = renderer;
  const panel = <I18nProvider locale="en"><SunshineFolders sessionId="stream" /></I18nProvider>;
  function button(label: string) {
    const match = [...container.querySelectorAll('button')].find(el =>
      el.getAttribute('aria-label') === label || el.textContent?.trim() === label);
    assert.ok(match, 'Missing button ' + label);
    return match;
  }
  const click = (label: string) => runWithAct(() => button(label).click());
  try {
    await renderer.render(panel);
    await click('Projects');
    await click('测试');
    assert.deepEqual(calls.at(-1), { action: 'folderList',
      input: { sessionId: 'stream', mapping: 'share-id', path: '测试' } });
    await click('Download hello.txt');
    const last = calls.at(-1)!;
    assert.equal(last.action, 'folderDownload');
    const { transferId } = last.input;
    assert.ok(transferId);
    assert.deepEqual(last.input, { sessionId: 'stream', mapping: 'share-id', path: '测试/hello.txt', transferId });
    await runWithAct(() => emit({ payload: { type: 'folderProgress', sessionId: 'another',
      hostId: 'remote', bytes: 42, transferId } }));
    assert.doesNotMatch(container.textContent!, /42 B/);
    await runWithAct(() => emit({ payload: { type: 'folderProgress', sessionId: 'stream',
      hostId: 'remote', bytes: 101, transferId } }));
    assert.match(container.textContent!, /101 B/);
    await runWithAct(() => finish({ files: 1, bytes: 123 }));
    assert.match(container.textContent!, /Downloaded/);
    await click('Up one level');
    await click('Download this folder');
    const whole = calls.at(-1)!;
    assert.equal(whole.input.path, '');
    assert.equal(whole.input.mapping, 'share-id');
    await renderer.render(null);
    await runWithAct(() => emit({ payload: { type: 'folderProgress', sessionId: 'stream',
      hostId: 'remote', bytes: 214, files: 2, transferId: whole.input.transferId } }));
    await runWithAct(() => emit({ payload: { type: 'folderProgress', sessionId: 'stream',
      hostId: 'remote', bytes: 77, files: 1, transferId } }));
    await renderer.render(<I18nProvider locale="en"><SunshineFolders sessionId="another" /></I18nProvider>);
    assert.doesNotMatch(container.textContent!, /Cancel download|214 B/);
    await renderer.render(panel);
    assert.match(container.textContent!, /2 files · 214 B/);
    await click('Cancel download');
    assert.deepEqual(calls.at(-1), { action: 'folderCancel',
      input: { sessionId: 'stream', transferId: whole.input.transferId } });
    await renderer.render(null);
    await renderer.render(panel);
    assert.ok(button('Cancelling…').disabled);
    assert.equal(calls.filter(call => call.action === 'folderCancel').length, 1);
    await runWithAct(() => finish({ cancelled: true }));
    assert.match(container.textContent!, /Download cancelled/);
    truncated = true;
    await click('Projects');
    assert.ok(button('Download this folder').disabled);
    assert.match(container.textContent!, /partial list/);
    downloadable = false;
    truncated = false;
    await click('Refresh');
    assert.match(container.textContent!, /Browse only · Downloads not authorized/);
    assert.equal(container.querySelector('[aria-label^="Download "]'), null);
    assert.doesNotMatch(container.textContent!, /Download this folder/);
    await click('测试');
    assert.match(container.textContent!, /hello.txt/);
    assert.equal(container.querySelector('[aria-label^="Download "]'), null);
    await click('Back to shares');
    assert.equal(calls.at(-1)?.input.mapping, undefined);
  } finally {
    await renderer.unmount();
    dom.cleanup();
  }
});
