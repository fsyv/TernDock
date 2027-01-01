const { test } = require('node:test');
const assert = require('node:assert/strict');
const { mkdtempSync, readFileSync, rmSync } = require('node:fs');
const { join } = require('node:path');
const { tmpdir } = require('node:os');
const { writeRustMcpCatalog, writeRustAgentMcpCatalog } = require('./build-rust-mcp-catalog.cjs');

test('native external MCP exposes desktop control without adding it to the read-only agent', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'terndock-mcp-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const generate = (name, write) => {
    const file = join(dir, name);
    write(file);
    return JSON.parse(readFileSync(file, 'utf8')).map((entry) => entry.info);
  };
  const tools = generate('external.json', writeRustMcpCatalog);
  const agent = generate('agent.json', writeRustAgentMcpCatalog);
  const actions = tools.filter((tool) => tool.name === 'remote_desktop_act');
  assert.equal(actions.length, 1);
  assert.match(actions[0].description, /Verify the focused field before typing/i);
  assert.match(actions[0].description, /submit in a separate call/i);
  assert.doesNotMatch(actions[0].description, /type text, and press Enter/i);
  const schema = actions[0].inputSchema;
  assert.deepEqual(schema.required, ['actions']);
  assert.equal(schema.properties.actions.type, 'string');
  for (const key of ['runId', 'highRiskApproved', 'expiresAt']) {
    assert.equal(schema.properties[key], undefined);
  }
  for (const key of ['sessionId', 'grid', 'quality', 'captureAfter', 'settleMs']) {
    assert.ok(schema.properties[key]);
  }
  assert.ok(tools.some((tool) => tool.name === 'remote_desktop_read_screen'));
  assert.equal(agent.some((tool) => tool.name === 'remote_desktop_act'), false);
});
