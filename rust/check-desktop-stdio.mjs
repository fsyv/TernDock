// Run with the candidate Windows executable, without touching a saved host.
import assert from 'node:assert/strict';
import { randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

const command = process.argv[2];
if (!command) throw new Error('Usage: node rust/check-desktop-stdio.mjs <terndock.exe>');
const dir = await mkdtemp(join(tmpdir(), 'td-desktop-'));
const file = join(dir, 'discovery.json');
const client = new Client({ name: 'td-integration', version: '1.0.0' }, { capabilities: {} });
const transport = new StdioClientTransport({
  command, args: ['--desktop-mcp-stdio', file], stderr: 'inherit',
});
const sessionId = randomUUID();
const second = randomUUID();
const connections = new Map([[second, randomUUID()]]);
const captures = new Map();
let withCaptureId = false;
let token, reads = 0, actions = 0, pause, mismatch, deferList;
const interrupt = () => {
  const started = Promise.withResolvers();
  const closed = Promise.withResolvers();
  pause = { started, closed };
  return pause;
};
const within = (p) => {
  const result = Promise.withResolvers();
  const timer = setTimeout(() => result.reject(new Error('No stdio cancellation or progress')), 5000);
  p.then(result.resolve, result.reject);
  return result.promise.finally(() => clearTimeout(timer));
};
const server = createServer(async (request, response) => {
  assert.equal(request.url, '/mcp');
  assert.equal(request.headers.authorization, 'Bearer ' + token);
  let body = '';
  for await (const chunk of request) body += chunk;
  const { id, params: { name, arguments: args } } = JSON.parse(body);
  const send = (payload) => response.end(JSON.stringify({ jsonrpc: '2.0', id, ...payload }));
  const text = (x) => ({ type: 'text', text: JSON.stringify(x) });
  if (name === 'get_environment') {
    assert.deepEqual(args, { desktopOnly: true });
    const hosts = Array.from(connections.keys(), (sessionId) => ({ sessionId, connected: true }));
    if (deferList) {
      const started = deferList;
      deferList = null;
      await new Promise((resume) => started.resolve(resume));
    }
    return send({ result: { content: [text({ environment: 'terndock-desktop', hosts })] } });
  }
  const connectionId = connections.get(args.sessionId);
  assert.ok(connectionId);
  if (name === 'remote_desktop_act') {
    actions++;
    if (args.connectionId !== connectionId) {
      return send({ error: { code: -32000, message: 'Connection changed' } });
    }
    assert.equal(args.observedCaptureId, captures.get(args.sessionId), 'Wrong observed capture for session');
  } else {
    assert.equal(name, 'remote_desktop_read_screen');
    reads++;
  }
  const frame = { ok: true, sessionId: args.sessionId, connectionId };
  if (withCaptureId) {
    frame.captureId = 'rdcap-' + randomUUID();
    captures.set(args.sessionId, frame.captureId);
  }
  if (mismatch) {
    mismatch = false;
    frame.sessionId = second;
    frame.connectionId = connections.get(second);
  }
  const meta = name === 'remote_desktop_act' ? { ok: true, sessionId: args.sessionId, capture: frame } : frame;
  if (pause && args.sessionId === sessionId) {
    const delay = pause;
    pause = null;
    response.once('close', delay.closed.resolve);
    await new Promise((resume) => delay.started.resolve(resume));
  }
  if (args.captureAfter === false) {
    return send({ result: { content: [text({ ok: true, sessionId: args.sessionId, completedActions: 1 })] } });
  }
  send({ result: { content: [text(meta), { type: 'image', mimeType: 'image/png', data: 'AA==' }] } });
});
const call = (name, args = {}) => client.callTool({ name, arguments: args }, undefined, { timeout: 8000 });
const read = (id = sessionId) => call('remote_desktop_read_screen', { sessionId: id });
const act = (id = sessionId, options = {}, signal) => client.callTool({
  name: 'remote_desktop_act',
  arguments: { sessionId: id, actions: '[{"type":"move","x":200,"y":200}]', ...options },
}, undefined, { timeout: 8000, signal });
const publish = async () => {
  token = randomBytes(32).toString('hex');
  connections.set(sessionId, randomUUID());
  await writeFile(file, JSON.stringify({ host: '127.0.0.1', port: server.address().port, token }));
};
try {
  await client.connect(transport);
  assert.deepEqual((await client.listTools()).tools.map((t) => t.name).sort(),
    ['get_environment', 'remote_desktop_act', 'remote_desktop_read_screen']);
  await assert.rejects(call('get_environment'), /Enable External MCP/);
  await assert.rejects(call('terminal_execute'), /only supports remote desktops/);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  await publish();
  await call('get_environment');
  await assert.rejects(act(), /read_screen/);
  await read();
  await assert.rejects(act('other'), /read_screen/);
  await read();
  await act(sessionId, { observedCaptureId: 'forged' });
  await act();
  await publish();
  await assert.rejects(act(), /Connection changed/);
  await assert.rejects(act(), /read_screen/);
  await read();
  await act();
  assert.equal(reads, 3);
  assert.equal(actions, 3, 'An input crossed a token rotation');
  connections.set(sessionId, randomUUID());
  await assert.rejects(act(), /Connection changed/);
  await assert.rejects(act(), /read_screen/);
  assert.equal(actions, 4, 'Do not replay after a reconnect');

  withCaptureId = true;
  await Promise.all([read(), read(second)]);
  await call('get_environment');
  await Promise.all([act(second), act(sessionId, { observedCaptureId: 'forged' })]);
  await act(second, { captureAfter: false });
  await assert.rejects(act(second), /read_screen/);
  mismatch = true;
  await assert.rejects(act(), /Connection changed/);
  await assert.rejects(act(second), /read_screen/);
  await assert.rejects(act(), /read_screen/);

  await read();
  const blocked = interrupt();
  const controller = new AbortController();
  const cancelled = assert.rejects(act(sessionId, {}, controller.signal));
  const resume = await within(blocked.started.promise);
  const count = actions;
  try {
    // Host A must not block host B or enqueue a second write behind an approval.
    await within(assert.rejects(act(), /busy/));
    await within(read(second));
    await within(act(second));
    controller.abort();
    await within(cancelled);
    await within(blocked.closed.promise);
    assert.equal(actions, count + 1);
    await assert.rejects(act(), /read_screen/);
  } finally { resume(); }
  await read();
  await act();
  const pending = interrupt();
  const obsolete = assert.rejects(read(), /Connection changed/);
  const finish = await within(pending.started.promise);
  try { await publish(); } finally { finish(); }
  await obsolete;
  await assert.rejects(act(), /read_screen/);
  await read();
  await act();
  // A slow host-list response was taken during a disconnect. A new screen
  // read after the reconnect must survive that older snapshot.
  connections.delete(sessionId);
  const deferred = deferList = Promise.withResolvers();
  const oldList = call('get_environment');
  const sendOldList = await within(deferred.promise);
  try {
    connections.set(sessionId, randomUUID());
    await within(read());
  } finally { sendOldList(); }
  await within(oldList);
  await act();
  // A listing issued after this frame must still revoke it when disconnected.
  connections.delete(sessionId);
  await call('get_environment');
  await assert.rejects(act(), /read_screen/);
  console.log('TernDock desktop stdio passed offline startup, scope, frame binding, rotation, reconnect, parallel sessions and cancellation.');
} finally {
  await client.close();
  server.close();
  server.closeAllConnections();
  await rm(dir, { recursive: true, force: true });
}
