const fs = require('node:fs');
const path = require('node:path');
const { z } = require('zod');
const { listMcpTools, listCattyToolSpecs } = require('../runtime/capabilities/codegen/toolSurfaces.cjs');
const { buildZodSchema } = require('../runtime/capabilities/codegen/mcpToolRegistry.cjs');
const globalTools = require('../infrastructure/ai/harness/generated/globalAgentToolSpecs.json');

const vaultReads = {
  host_get: 'host.get',
  host_notes_get: 'host.notes.get',
  vault_notes_list: 'note.list',
  vault_notes_get: 'note.get',
  vault_identities_list: 'identity.list',
  vault_proxy_profiles_list: 'proxyProfile.list',
  vault_groups_list: 'group.list',
  snippets_list: 'snippets.list',
  snippets_get: 'snippets.get',
  scripts_list: 'scripts.list',
  scripts_get: 'scripts.get',
  scripts_runs_list: 'scripts.runs.list',
  scripts_reference: 'scripts.reference',
  host_connect_scripts_list: 'host.connectScripts.list',
};

const vaultWrites = {
  host_notes_set: 'host.notes.set',
  vault_notes_create: 'note.create',
  vault_notes_update: 'note.update',
  vault_notes_delete: 'note.delete',
  vault_notes_import: 'note.import',
  vault_groups_create: 'group.create',
  vault_groups_update: 'group.update',
  vault_groups_delete: 'group.delete',
  vault_hosts_create: 'hosts.create',
  vault_hosts_update: 'host.update',
  vault_hosts_delete: 'host.delete',
  vault_hosts_import: 'host.import',
  snippets_create: 'snippets.create',
  snippets_update: 'snippets.update',
  snippets_delete: 'snippets.delete',
  scripts_create: 'scripts.create',
  scripts_update: 'scripts.update',
  scripts_delete: 'scripts.delete',
  scripts_targets_set: 'scripts.targets.set',
  host_connect_scripts_set: 'host.connectScripts.set',
  portforward_rules_create: 'portforward.rules.create',
  portforward_rules_update: 'portforward.rules.update',
  portforward_rules_duplicate: 'portforward.rules.duplicate',
  portforward_rules_delete: 'portforward.rules.delete',
  portforward_start: 'portforward.start',
  portforward_stop: 'portforward.stop',
};

const nativeTools = [
  'get_environment', 'terminal_read_context', 'terminal_execute', 'remote_desktop_read_screen', 'remote_desktop_act', 'vault_hosts_list', 'sftp_list', 'sftp_read_file',
  'sftp_stat', 'sftp_home', 'sftp_write_file', 'sftp_download', 'sftp_upload', 'sftp_mkdir', 'sftp_delete', 'sftp_rename', 'sftp_chmod',
  'host_open', 'session_close', 'session_reconnect', 'session_recover', 'portforward_rules_list', 'portforward_tunnels_list',
];

function writeRustMcpCatalog(destination) {
  const original = new Map(listMcpTools().map((tool) => [tool.mcpTool, tool]));
  // The native server routes this renderer-local capability itself. Keep the
  // Electron RPC surface and the separate read-only agent catalog unchanged.
  const act = listCattyToolSpecs().find((tool) => tool.capabilityId === 'harness.remote_desktop.act');
  if (act?.toolName !== 'remote_desktop_act' || !act.policy.write || act.policy.bypassesApproval || act.policy.bypassesObserverBlock) {
    throw new Error('Unexpected remote desktop control capability policy');
  }
  original.set(act.toolName, act);
  const globalMethods = new Map(globalTools.map(({ toolName, rpcMethod }) => [toolName, rpcMethod]));
  const tools = [...nativeTools, ...Object.keys(vaultReads), ...Object.keys(vaultWrites)].map((name) => {
    const tool = original.get(name);
    if (!tool) throw new Error(`Native MCP tool is missing from the original catalog: ${name}`);
    const vaultOperation = vaultReads[name] || vaultWrites[name];
    const vaultWrite = Boolean(vaultWrites[name]);
    if (vaultOperation && tool.policy.write !== vaultWrite) {
      throw new Error(`Native MCP tool permissions changed in the original catalog: ${name}`);
    }
    const inputSchema = z.toJSONSchema(buildZodSchema(tool.inputShape), { io: 'input' });
    const description = name.startsWith('remote_desktop_')
      ? tool.description.replaceAll('VNC or RDP', 'RDP, VNC, Sunshine or authorized desktop extension')
      : tool.description;
    return { info: { name, description, inputSchema }, vaultOperation, vaultWrite,
      globalRpc: globalMethods.get(name) };
  });
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  fs.writeFileSync(destination, JSON.stringify(tools));
}

function writeRustAgentMcpCatalog(destination) {
  const names = [
    'get_environment', 'list_attachments', 'read_attachment', 'terminal_read_context',
    'sftp_list', 'sftp_read_file', 'sftp_stat', 'sftp_home', 'vault_hosts_list',
    ...Object.keys(vaultReads), 'portforward_rules_list', 'portforward_tunnels_list',
  ];
  const original = new Map(globalTools.map((tool) => [tool.toolName, tool]));
  const tools = names.map((name) => {
    const tool = original.get(name);
    if (!tool?.rpcMethod || tool.policy.write || tool.localExecution) {
      throw new Error(`Invalid scoped Agent MCP tool: ${name}`);
    }
    const inputSchema = z.toJSONSchema(buildZodSchema(tool.inputShape), { io: 'input' });
    const description = name === 'read_attachment'
      ? 'Read text from a user-attached file in the current AI chat scope.'
      : tool.description;
    return { info: { name, description, inputSchema, annotations: { readOnlyHint: true } }, globalRpc: tool.rpcMethod };
  });
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  fs.writeFileSync(destination, JSON.stringify(tools));
}

module.exports = { writeRustMcpCatalog, writeRustAgentMcpCatalog };
