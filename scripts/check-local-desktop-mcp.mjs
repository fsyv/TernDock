// node --import tsx scripts/check-local-desktop-mcp.mjs <path-to-debug-binary>
// Real desktop stdio transport and renderer handlers. The HTTP service and
// native window endpoints are fixtures. Never discover a user's running TD.
import assert from 'node:assert/strict';
import { randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { exchange } from './check-macos-mcp.mjs';
import { desktopProtocol } from '../domain/nativeDesktop.ts';
import { handleRemoteDesktopScreenRead } from '../infrastructure/ai/vaultAgentBridgeClient.ts';
import { handleRemoteDesktopActionRequest } from '../infrastructure/ai/remoteDesktopMcpActions.ts';
import {
  registerRemoteDesktopSnapshotProvider, clearRemoteDesktopSessionState,
} from '../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry.ts';
import { registerSunshineDesktop } from '../infrastructure/sunshine/desktopController.ts';
import { sunshine } from '../infrastructure/sunshine/bridge.ts';

const call = (name, args = {}) => ({ method: 'tools/call', params: { name, arguments: args } });
const env = call('get_environment');
const read = sessionId => call('remote_desktop_read_screen', { sessionId });
const act = sessionId => call('remote_desktop_act', { sessionId, captureAfter: false,
  actions: JSON.stringify([{ type: 'type', text: '窗口一' }]) });
const text = value => ({ type: 'text', text: JSON.stringify(value) });

test('desktop stdio isolates same-title app windows, consumed frames and paused sessions', async t => {
  const binary = resolve(process.argv[2]);
  const dir = await mkdtemp(join(tmpdir(), 'td-mcp-fixture-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const protocol = desktopProtocol('terndock.remote');
  const [a, b] = ['sample-a', 'sample-b'];
  const connections = new Map([[a, randomUUID()], [b, randomUUID()]]);
  const inputs = [];
  t.mock.method(sunshine, 'subscribe', () => () => {});
  t.mock.method(sunshine, 'desktopRequest', async (id, op, event) => {
    inputs.push([id, op, event]);
    return { ok: true };
  });
  const size = { width: 1, height: 1 };
  for (const id of connections.keys()) {
    const dispose = registerSunshineDesktop(id, 'Editor', '127.0.0.1', () => size, protocol);
    const remove = registerRemoteDesktopSnapshotProvider(id, () => ({
      ...size, naturalWidth: 1, naturalHeight: 1, protocol, hostLabel: 'Editor', hostname: '127.0.0.1',
      base64Data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
      mediaType: 'image/png',
    }));
    t.after(() => { remove(); dispose(); clearRemoteDesktopSessionState(id); });
  }
  let listed = false;
  async function respond({ name, arguments: args }) {
    if (name === 'get_environment') {
      assert.deepEqual(args, { desktopOnly: true });
      const hosts = (listed ? [a] : [a, b]).map(sessionId => ({
        sessionId, label: 'Editor', protocol, connected: true, view: { kind: 'window', detached: true },
      }));
      listed = true;
      return [text({ environment: 'terndock-desktop', hosts, hostCount: hosts.length })];
    }
    const connectionId = connections.get(args.sessionId);
    assert.ok(connectionId);
    if (name === 'remote_desktop_read_screen') {
      const { base64Data, ...meta } = await handleRemoteDesktopScreenRead(args);
      assert.equal(meta.ok, true);
      return [text({ ...meta, connectionId }), { type: 'image', data: base64Data, mimeType: meta.mediaType }];
    }
    assert.equal(name, 'remote_desktop_act');
    assert.equal(args.connectionId, connectionId);
    assert.ok(args.observedCaptureId);
    const action = await handleRemoteDesktopActionRequest('remoteDesktop.act',
      { ...args, expiresAt: Date.now() + 5000, runId: 'local-test' });
    assert.equal(action.completedActions, 1);
    return [text({ ...action, sessionId: args.sessionId })];
  }
  const host = '127.0.0.1';
  const token = randomBytes(32).toString('hex');
  let failure;
  const server = createServer(async (request, response) => {
    if (request.method !== 'POST' || request.url !== '/mcp' || request.headers.authorization !== 'Bearer ' + token) {
      response.writeHead(403).end();
      return;
    }
    try {
      let body = '';
      for await (const chunk of request) body += chunk;
      const { id, params } = JSON.parse(body);
      const content = await respond(params);
      response.end(JSON.stringify({ jsonrpc: '2.0', id, result: { content } }));
    } catch (error) {
      failure ??= error;
      response.writeHead(500).end();
    }
  });
  server.listen(0, host);
  t.after(() => server.close());
  await once(server, 'listening');
  const file = join(dir, 'fixture.json');
  await writeFile(file, JSON.stringify({ host, port: server.address().port, token }), { mode: 0o600 });
  const replies = await exchange(binary, ['--desktop-mcp-stdio', file], [
    { method: 'initialize', params: { protocolVersion: '2025-11-25' } }, { method: 'tools/list' },
    env, read(a), act(b), read(b), act(a), act(a), env, act(b),
  ]);
  if (failure) throw failure;
  assert.equal(replies[1].result.tools.length, 3);
  assert.match(replies[1].result.tools.find(tool => tool.name === 'get_environment').description, /view.kind/);
  assert.equal(JSON.parse(replies[2].result.content[0].text).hostCount, 2);
  for (const index of [3, 5]) assert.equal(replies[index].result.content[1].type, 'image');
  for (const index of [4, 7, 9]) assert.match(replies[index].error.message, /read_screen/);
  assert.equal(JSON.parse(replies[6].result.content[0].text).completedActions, 1);
  assert.deepEqual(inputs, [[a, 'input', { type: 'text', text: '窗口一' }]]);
});
