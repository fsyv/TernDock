import assert from 'node:assert/strict';
import test from 'node:test';
import { handleConnectToHostImpl, handleTrayPanelConnectImpl, moveSessionToNewWindowImpl } from './app/AppHandlers';
import { createHostTerminalSession } from './state/sessionFactories';
import { watchNativeDesktops } from './state/nativeDesktops';
import { withNativeDesktop } from '../domain/nativeDesktop';
import type { Host, TerminalSession } from '../domain/models';
import { sunshine } from '../infrastructure/sunshine/bridge';
import { netcattyBridge } from '../infrastructure/services/netcattyBridge';

const computer: Host = {
  id: 'office', hostname: 'office.local', label: 'Office', tags: [], os: 'windows',
  protocol: 'ssh', username: 'ssh-only', port: 22,
  sunshineConfig: { enabled: true, defaultConnect: true, port: 48489, fps: 90 },
};

test('saved desktop routes only launch through a live API 2 viewer, never the package manager', async t => {
  const host = withNativeDesktop({ ...computer, hostname: '192.168.1.7' }, 'example.viewer', 45970);
  let api = 1;
  let enabled = true;
  let changed = () => {};
  t.mock.method(netcattyBridge, 'get', () => ({
    nativeDesktop: () => assert.fail('package actions must never launch a session'),
    listPlugins: async () => [{ id: 'example.viewer', enabled, manifest: { main: { native: { api, kind: 'desktop' } } } }],
    onPluginContributionsChanged: (listener: () => void) => { changed = listener; return () => {}; },
  }));
  const unsubscribe = watchNativeDesktops();
  t.after(unsubscribe);
  const logs: { protocol: string; username: string }[] = [];
  const errors: string[] = [];
  const context = () => ({
    systemInfoRef: { current: { username: 'user', hostname: 'laptop' } },
    resolveHostAuth: () => assert.fail('desktop route must not resolve SSH credentials'),
    connectToHost: (target: Host) => { assert.equal(target, host); return 'session'; },
    addConnectionLog: (log: typeof logs[number]) => logs.push(log),
    toast: { error: (error: string) => errors.push(error) },
  });
  await Promise.resolve();
  assert.equal(handleConnectToHostImpl(context, host), null);
  api = 2;
  changed();
  await Promise.resolve();
  assert.equal(handleConnectToHostImpl(context, host, true), null);
  assert.equal(handleConnectToHostImpl(context, host), 'session');
  enabled = false;
  changed();
  await Promise.resolve();
  assert.equal(handleConnectToHostImpl(context, host), null);
  assert.equal(errors.length, 2);
  assert.deepEqual(logs.map(log => [log.protocol, log.username]), [[host.protocol, '']]);
});

test('unsupported clients prompt before changing a Sunshine default and never open a hidden fallback', t => {
  t.mock.method(netcattyBridge, 'get', () => ({ sunshineAvailable: false }));
  const prompts: Host[] = [];
  const context = () => ({
    resolveEffectiveHost: (host: Host) => host,
    setProtocolSelectHost: (host: Host) => prompts.push(host),
    hosts: [computer],
    systemInfoRef: { current: { username: 'user', hostname: 'laptop' } },
    resolveHostAuth: () => assert.fail('must not resolve SSH credentials'),
    connectToHost: () => assert.fail('must not start an unsupported stream'),
  });
  const original = structuredClone(computer);
  assert.equal(handleConnectToHostImpl(context, computer), null);
  assert.equal(handleConnectToHostImpl(context, computer, true), null);
  assert.equal(handleTrayPanelConnectImpl(context, computer.id), null);
  assert.deepEqual(prompts, [original, original]);
  assert.deepEqual(computer, original);
});

test('Sunshine uses its host profile and never resolves SSH credentials on default launch', () => {
  const sessions: TerminalSession[] = [];
  const logs: { protocol: string; username: string }[] = [];
  const context = () => ({
    resolveEffectiveHost: (host: Host) => host,
    resolveHostAuth: () => assert.fail('Sunshine has no SSH prompt'),
    systemInfoRef: { current: { username: 'user', hostname: 'laptop' } },
    connectToHost: (host: Host) => {
      if (sessions.length) return '';
      sessions.push(createHostTerminalSession('stream', host));
      return 'stream';
    },
    addConnectionLog: (log: typeof logs[number]) => logs.push(log),
  });
  assert.equal(handleConnectToHostImpl(context, computer), 'stream');
  assert.equal(handleConnectToHostImpl(context, computer), null);
  assert.equal(sessions[0].protocol, 'sunshine');
  assert.equal(sessions[0].port, 48489);
  assert.equal(sessions[0].sunshineConfig?.fps, 90);
  assert.equal(sessions[0].username, '');
  assert.deepEqual(logs.map(l => [l.protocol, l.username]), [['sunshine', '']]);
  assert.equal(computer.port, 22);
});

test('moving a stream to a new window retains the native player instead of opening a terminal', async t => {
  const detach = t.mock.method(sunshine, 'detach', async () => {});
  const context = () => ({
    sessions: [{ id: 'stream', protocol: 'sunshine', status: 'connected' }],
    netcattyBridge: { get: () => assert.fail('terminal popup should not be used') },
  });
  assert.equal(await moveSessionToNewWindowImpl(context, 'stream'), true);
  assert.deepEqual(detach.mock.calls[0].arguments, ['stream']);
});
