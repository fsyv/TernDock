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
let token, connectionId, reads = 0, actions = 0;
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
    return send({ result: { content: [text({ environment: 'terndock-desktop', hosts: [{ sessionId }] })] } });
  }
  assert.equal(args.sessionId, sessionId);
  if (name === 'remote_desktop_act') {
    actions++;
    if (args.connectionId !== connectionId) {
      return send({ error: { code: -32000, message: 'Connection changed' } });
    }
  } else {
    assert.equal(name, 'remote_desktop_read_screen');
    reads++;
  }
  const frame = { ok: true, sessionId, connectionId };
  const meta = name === 'remote_desktop_act' ? { ok: true, sessionId, capture: frame } : frame;
  send({ result: { content: [text(meta), { type: 'image', mimeType: 'image/png', data: 'AA==' }] } });
});
const call = (name, args = {}) => client.callTool({ name, arguments: args }, undefined, { timeout: 8000 });
const read = () => call('remote_desktop_read_screen', { sessionId });
const act = (id = sessionId) => call('remote_desktop_act', {
  sessionId: id, actions: '[{"type":"move","x":200,"y":200}]',
});
const publish = async () => {
  token = randomBytes(32).toString('hex');
  connectionId = randomUUID();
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
  await act();
  await act();
  await publish();
  await assert.rejects(act(), /Connection changed/);
  await assert.rejects(act(), /read_screen/);
  await read();
  await act();
  assert.equal(reads, 3);
  assert.equal(actions, 4);
  console.log('TernDock desktop stdio passed offline startup, scoped tools, frame binding, rotation and reconnect.');
} finally {
  await client.close();
  server.close();
  await rm(dir, { recursive: true, force: true });
}
