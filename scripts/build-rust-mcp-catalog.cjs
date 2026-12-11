const fs = require('node:fs');
const path = require('node:path');
const { z } = require('zod');
const { listMcpTools } = require('../electron/capabilities/codegen/toolSurfaces.cjs');
const { buildZodSchema } = require('../electron/capabilities/codegen/mcpToolRegistry.cjs');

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
  vault_hosts_delete: 'host.delete',
  portforward_rules_create: 'portforward.rules.create',
  portforward_rules_update: 'portforward.rules.update',
  portforward_rules_duplicate: 'portforward.rules.duplicate',
  portforward_rules_delete: 'portforward.rules.delete',
  portforward_start: 'portforward.start',
  portforward_stop: 'portforward.stop',
};

const nativeTools = [
  'get_environment', 'terminal_read_context', 'remote_desktop_read_screen', 'vault_hosts_list', 'sftp_list', 'sftp_read_file',
  'sftp_stat', 'sftp_home', 'sftp_write_file', 'sftp_download', 'sftp_upload', 'sftp_mkdir', 'sftp_delete', 'sftp_rename', 'sftp_chmod',
  'host_open', 'session_close', 'portforward_rules_list', 'portforward_tunnels_list',
];

function writeRustMcpCatalog(destination) {
  const original = new Map(listMcpTools().map((tool) => [tool.mcpTool, tool]));
  const tools = [...nativeTools, ...Object.keys(vaultReads), ...Object.keys(vaultWrites)].map((name) => {
    const tool = original.get(name);
    if (!tool) throw new Error(`Native MCP tool is missing from the original catalog: ${name}`);
    const vaultOperation = vaultReads[name] || vaultWrites[name];
    const vaultWrite = Boolean(vaultWrites[name]);
    if (vaultOperation && tool.policy.write !== vaultWrite) {
      throw new Error(`Native MCP tool permissions changed in the original catalog: ${name}`);
    }
    const inputSchema = z.toJSONSchema(buildZodSchema(tool.inputShape), { io: 'input' });
    return { info: { name, description: tool.description, inputSchema }, vaultOperation, vaultWrite };
  });
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  fs.writeFileSync(destination, JSON.stringify(tools));
}

module.exports = { writeRustMcpCatalog };
