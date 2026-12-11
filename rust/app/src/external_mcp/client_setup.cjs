"use strict";

const { createExternalMcpCodexSetup } = require("../../../../electron/bridges/externalMcp/codexSetup.cjs");
const { createExternalMcpClaudeSetup } = require("../../../../electron/bridges/externalMcp/claudeSetup.cjs");
const { createExternalMcpGrokSetup } = require("../../../../electron/bridges/externalMcp/grokSetup.cjs");
const { buildUniversalSetupPrompt } = require("../../../../electron/bridges/externalMcp/universalSetupPrompt.cjs");

function host(operation, args = []) {
  const reply = JSON.parse(__netcattyMcpSetup(operation, JSON.stringify(args)));
  if (!reply.ok) throw new Error(reply.error);
  return reply.value;
}

module.exports = async function request(input) {
  try {
    const { client, action, launcherPath, discoveryPath, skillContent, homeDir, cliPath } = JSON.parse(input);
    if (action === "prompt") {
      return JSON.stringify({ ok: true, prompt: buildUniversalSetupPrompt({ launcherPath, discoveryPath, skillContent }), error: null });
    }
    const run = (_path, _env, arguments_) => host("run", arguments_);
    const deps = {
      launcherPath,
      discoveryEnv: { NETCATTY_EXTERNAL_MCP_DISCOVERY_FILE: discoveryPath },
      getShellEnv: () => ({ USERPROFILE: homeDir }),
      resolveCliFromPath: () => cliPath,
      resolveDesktopManagedCli: () => null,
      prepareCommandForSpawn: () => { throw new Error("MCP setup command must use the Rust host"); },
      spawn: () => { throw new Error("MCP setup command must use the Rust host"); },
      stripAnsi: (text) => text,
      runCodexCommand: run,
      runClaudeCommand: run,
      runGrokCommand: run,
      getSkillStatus: () => host("skillStatus"),
      installSkill: () => host("installSkill"),
    };
    const clients = {
      codex: [createExternalMcpCodexSetup, "addToCodex"],
      claude: [createExternalMcpClaudeSetup, "addToClaude"],
      grok: [createExternalMcpGrokSetup, "addToGrok"],
    };
    const [create, add] = clients[client];
    const setup = create(deps);
    if (action !== "add") return JSON.stringify(await setup.getStatus());
    const current = await setup.getStatus();
    const existing = current.existingCommand?.trim().replace(/^"(.*)"$/u, "$1");
    if (current.state === "not_configured" && existing && existing !== launcherPath) {
      return JSON.stringify({ ...current, state: "conflict" });
    }
    return JSON.stringify(await setup[add]());
  } catch (error) {
    return JSON.stringify({ ok: false, state: "error", error: error.message });
  }
};
