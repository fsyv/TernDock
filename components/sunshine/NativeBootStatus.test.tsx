import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import type { BootProgress } from '../../domain/nativeBoot';
import { NativeBootStatus } from './NativeBootStatus';

test('startup wait only offers an early connection once sending or the restart grace period has ended', t => {
  t.mock.method(Date, 'now', () => 1000);
  const render = (progress: BootProgress, macHost = false) => renderToStaticMarkup(
    <I18nProvider locale="zh-CN"><NativeBootStatus progress={progress} visible macHost={macHost} /></I18nProvider>,
  );
  const initial = { reason: 'wake', until: 121000 } as const;
  const pending = render({ ...initial, state: 'waking' });
  assert.match(pending, /正在发送唤醒请求/);
  assert.doesNotMatch(pending, /立即连接|已发送唤醒请求/);
  const queue = { ...initial, state: 'waiting', nextAt: 7500, attempt: 1, connectNow: () => {} } as const;
  const wake = render(queue);
  assert.match(wake, /7 秒后自动连接/);
  assert.match(wake, /立即连接/);
  assert.doesNotMatch(render({ ...queue, reason: 'restart' }), /立即连接/);
  const ready = render({ ...queue, reason: 'ready' });
  assert.match(ready, /等待 TD Host 响应.*登录 Windows.*立即连接/);
  assert.doesNotMatch(ready, /已发送唤醒|RDP/);
  const mac = render({ ...queue, reason: 'ready' }, true);
  assert.match(mac, /Mac.*远端登录/);
  assert.doesNotMatch(mac, /Windows|RDP/);
  const connecting = render({ ...initial, state: 'connecting', attempt: 2 });
  assert.match(connecting, /第 2 次/);
  assert.doesNotMatch(connecting, /立即连接|秒后自动连接/);
});
