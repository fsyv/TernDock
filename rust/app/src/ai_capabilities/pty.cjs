"use strict";

const { buildWrappedCommand, normalizePtyOutput } = require("../../../../electron/bridges/ai/ptyExecHelpers.cjs");
const { classifyShellReadiness, SHELL_READINESS_UNKNOWN_MESSAGE } = require("../../../../electron/bridges/ai/shellReadinessState.cjs");
const { getVisibleIdlePrompt, isDefaultPowerShellPromptLine, isDefaultCmdPromptLine } = require("../../../../electron/bridges/ai/shellUtils.cjs");
const { checkBlocklistForShell } = require("../../../../electron/bridges/ai/commandSafety.cjs");
const { formatTerminalExecuteMcpResponse } = require("../../../../electron/capabilities/codegen/mcpToolRegistry.cjs");

module.exports = function pty(operation, inputJson) {
  const input = JSON.parse(inputJson);
  if (operation === "output") {
    return JSON.stringify(normalizePtyOutput(input.text, { stripMarkers: true, markerToStrip: input.marker }));
  }
  if (operation === "mcpResult") return JSON.stringify(formatTerminalExecuteMcpResponse(input));
  const view = { _promptTrackTail: input.context };
  const tail = input.context.split(/\r?\n/).at(-1);
  const nativePowerShell = input.directoryState?.shellKind === "powershell"
    && typeof input.directoryState.cwd === "string"
    && tail.replace(/^\([^()\r\n]{1,63}\)\s+/, "").trimEnd().toLowerCase() === `ps ${input.directoryState.cwd}>`.toLowerCase();
  const prompt = getVisibleIdlePrompt(view) || (nativePowerShell ? tail : "");
  if (!prompt) {
    return JSON.stringify(classifyShellReadiness(view) === "busy"
      ? { code: "SHELL_NOT_READY", error: "The terminal is busy or waiting for interactive input." }
      : { code: "SHELL_READINESS_UNKNOWN", error: SHELL_READINESS_UNKNOWN_MESSAGE });
  }
  const shell = nativePowerShell || isDefaultPowerShellPromptLine(prompt.trim()) ? "powershell"
    : isDefaultCmdPromptLine(prompt.trim()) ? "cmd"
      : input.shellHint === "fish" ? "fish" : "posix";
  const outcome = checkBlocklistForShell(input.command, shell, input.blocklist);
  if (outcome.blocked) {
    return JSON.stringify({ error: `Command blocked by safety policy. Pattern: ${outcome.matchedPattern}` });
  }
  return JSON.stringify({ prompt, shell, wrapped: buildWrappedCommand(input.command, shell, input.marker) });
};
