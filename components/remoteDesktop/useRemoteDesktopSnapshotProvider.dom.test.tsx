import assert from 'node:assert/strict';
import test from 'node:test';
import React, { useLayoutEffect } from 'react';
import {
  captureRemoteDesktopFrame,
  getCapturedRemoteDesktopFrame,
  hasRemoteDesktopSnapshotProvider,
  registerRemoteDesktopSnapshotProvider,
  resetRemoteDesktopSnapshotRegistryForTests,
  subscribeRemoteDesktopCaptureEvents,
  type RemoteDesktopProviderFrame,
} from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';
import { createDomRenderer, installDomEnvironment } from '../test-support/renderReactDom';
import { useRemoteDesktopSnapshotProvider } from './useRemoteDesktopSnapshotProvider';

test('switching monitors invalidates pending and cached captures before paint, even when switching back', async (t) => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
    resetRemoteDesktopSnapshotRegistryForTests();
  });
  const frame: RemoteDesktopProviderFrame = {
    base64Data: 'QUJD', mediaType: 'image/png', width: 800, height: 600, naturalWidth: 800, naturalHeight: 600,
  };
  const left = { id: 0, left: 0, top: 0, width: 800, height: 600 };
  const right = { ...left, id: 1, left: 800 };
  const events: string[] = [];
  subscribeRemoteDesktopCaptureEvents('desktop', event => events.push(event.captureId));
  registerRemoteDesktopSnapshotProvider('other', () => frame);
  const other = await captureRemoteDesktopFrame('other');
  assert.ok(other.ok);
  let pending: Promise<RemoteDesktopProviderFrame> | undefined;
  const capture = () => pending ?? frame;
  const resetSelection = t.mock.fn();
  let cachedBeforePaint = false;
  function Pane({ viewport }: { viewport: typeof left | null }) {
    useRemoteDesktopSnapshotProvider('desktop', capture, viewport, resetSelection);
    useLayoutEffect(() => {
      cachedBeforePaint = !!getCapturedRemoteDesktopFrame(events[0]);
    });
    return null;
  }
  const render = (viewport: typeof left | null) => renderer.render(<Pane viewport={viewport} />);
  await render(left);
  const first = await captureRemoteDesktopFrame('desktop');
  assert.ok(first.ok);
  await render({ ...left });
  assert.equal(cachedBeforePaint, true);
  assert.equal(resetSelection.mock.callCount(), 1);

  let finish!: (value: RemoteDesktopProviderFrame) => void;
  pending = new Promise(resolve => { finish = resolve; });
  const oldCapture = captureRemoteDesktopFrame('desktop');
  await render(right);
  assert.equal(cachedBeforePaint, false);
  assert.equal(getCapturedRemoteDesktopFrame(first.captureId), undefined);
  await render(left);
  finish(frame);
  const result = await oldCapture;
  assert.equal(result.ok, false);
  if (result.ok === false) assert.equal(result.code, 'UNAVAILABLE');
  assert.deepEqual(events, [first.captureId]);

  pending = undefined;
  // Monitor IDs may be replaced while the geometry stays the same, and
  // moving a divider can change the source rectangle without changing IDs.
  for (const viewport of [{ ...left, id: 1 }, right, { ...right, width: 790 }, null]) {
    const current = await captureRemoteDesktopFrame('desktop');
    assert.ok(current.ok);
    await render(viewport);
    assert.equal(getCapturedRemoteDesktopFrame(current.captureId), undefined);
  }
  assert.equal(hasRemoteDesktopSnapshotProvider('desktop'), false);
  assert.ok(getCapturedRemoteDesktopFrame(other.captureId));
});
