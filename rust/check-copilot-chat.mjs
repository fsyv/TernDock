import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";

const fixture = String.raw`
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { appendFileSync } = require("node:fs");
const { join } = require("node:path");
const { createInterface } = require("node:readline");
const id = "6155dd33-baf3-4d62-9950-69c91d6cc47d";
const log = join(process.env.COPILOT_HOME, "copilot-rpc.jsonl");
const emit = (frame) => {
  const data = Buffer.from(JSON.stringify({ jsonrpc: "2.0", ...frame }));
  process.stdout.write("Content-Length: " + data.length + "\r\n\r\n");
  process.stdout.write(data);
};
const notify = (type, data = {}) => emit({ method: "session.event", params: { sessionId: id, event: { type, data } } });
let mcp;
async function checkScopedRead() {
  const child = spawn(mcp.command, mcp.args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const request = async (id, method, params) => {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    const reply = JSON.parse((await lines.next()).value);
    assert.equal(reply.id, id);
    assert.equal(reply.error, undefined);
    return reply.result;
  };
  try {
    await request(1, "initialize", { protocolVersion: "2025-03-26" });
    const list = await request(2, "tools/list", {});
    assert.equal(list.tools.find(({ name }) => name === "read_attachment").annotations.readOnlyHint, true);
    const reply = await request(3, "tools/call", { name: "read_attachment", arguments: { filename: "说明.txt" } });
    const text = reply.content[0].text;
    assert.equal(JSON.parse(text).text, "本地附件");
    return text;
  } finally {
    child.stdin.end();
  }
}
async function handle(request) {
  const { id: requestId, method, params } = request;
  appendFileSync(log, JSON.stringify({ pid: process.pid, method, params }) + "\n");
  const result = (value) => emit({ id: requestId, result: value });
  switch (method) {
    case "connect":
      emit({ id: requestId, error: { code: -32601, message: "Unhandled method connect" } });
      break;
    case "ping": result({ protocolVersion: 3 }); break;
    case "session.create":
    case "session.resume":
      mcp = params.mcpServers["netcatty-remote-hosts"];
      result({ sessionId: id });
      break;
    case "session.send":
      result({ messageId: "fixture-message" });
      if (params.prompt === "Hold this turn") {
        notify("assistant.message_delta", { deltaContent: "Waiting" });
        break;
      }
      if (params.prompt === "First turn") {
        notify("assistant.reasoning_delta", { deltaContent: "考虑中" });
        notify("assistant.message_delta", { deltaContent: "第一" });
        notify("assistant.message_delta", { deltaContent: "轮" });
        notify("assistant.message", { content: "第一轮" });
        if (mcp) {
          notify("permission.requested", { requestId: "scoped-read", permissionRequest: { kind: "mcp", readOnly: true,
            serverName: "netcatty-remote-hosts", toolName: "read_attachment" } });
        } else {
          notify("permission.requested", { requestId: "fixture-permission" });
        }
      } else {
        notify("assistant.message", { content: "第二轮" });
        notify("session.idle");
      }
      break;
    case "session.permissions.handlePendingPermissionRequest":
      result({});
      if (params.requestId === "scoped-read") {
        assert.equal(params.result.kind, "approve-once");
        notify("tool.execution_start", { toolCallId: "scoped-read-id", toolName: "netcatty-remote-hosts-read_attachment",
          mcpServerName: "netcatty-remote-hosts", mcpToolName: "read_attachment", arguments: { filename: "说明.txt" } });
        const text = await checkScopedRead();
        notify("tool.execution_complete", { toolCallId: "scoped-read-id", success: true, result: { content: [{ text }] } });
        notify("permission.requested", { requestId: "scoped-write", permissionRequest: { kind: "mcp", readOnly: true,
          serverName: "netcatty-remote-hosts", toolName: "terminal_execute" } });
      } else {
        assert.equal(params.result.kind, "reject");
        notify("session.idle");
      }
      break;
    case "session.abort":
    case "session.destroy": result({}); break;
  }
}
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const end = buffer.indexOf("\r\n\r\n");
    if (end < 0) break;
    const size = Number(/Content-Length: (\d+)/i.exec(buffer.subarray(0, end).toString())[1]);
    if (buffer.length < end + 4 + size) break;
    handle(JSON.parse(buffer.subarray(end + 4, end + 4 + size))).catch((error) => {
      appendFileSync(log, JSON.stringify({ error: String(error.stack) }) + "\n");
      process.exit(1);
    });
    buffer = buffer.subarray(end + 4 + size);
  }
});
`;

async function checkNativeCopilot(executable, profile, wire) {
  const { CopilotClient, RuntimeConnection } = await import("@github/copilot-sdk");
  const home = path.join(profile, "isolated-native-copilot");
  await mkdir(home);
  const platformEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    ["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PATH", "COMSPEC", "PATHEXT"].includes(key.toUpperCase())));
  const client = new CopilotClient({ mode: "empty", baseDirectory: home, workingDirectory: home,
    connection: RuntimeConnection.forStdio({ path: executable, args: ["--no-auto-update"] }),
    useLoggedInUser: false, logLevel: "none", env: { ...platformEnv, HOME: home, USERPROFILE: home,
      APPDATA: home, LOCALAPPDATA: home, TEMP: home, TMP: home, COPILOT_TELEMETRY_DISABLED: "1" } });
  const watchdog = setTimeout(() => client.forceStop().catch(() => {}), 25_000);
  try {
    const session = await client.createSession({ model: "gpt-4.1", availableTools: wire.availableTools,
      provider: { type: "openai", baseUrl: "http://127.0.0.1:1/v1", apiKey: "local-fixture" },
      mcpServers: wire.mcpServers, onPermissionRequest: () => ({ kind: "reject" }) });
    await session.rpc.tools.initializeAndValidate();
    const { tools } = await session.rpc.tools.getCurrentMetadata();
    assert(tools?.some(({ name }) => name === "netcatty-remote-hosts-read_attachment"), JSON.stringify(tools));
    assert(tools.every(({ name }) => /^netcatty-remote-hosts-/.test(name)), JSON.stringify(tools));
    console.log("The actual Copilot CLI loaded the application's scoped MCP tool inventory without calling a model.");
  } finally {
    clearTimeout(watchdog);
    await client.stop();
  }
}

export async function checkCopilotChat(evaluate, eventually, profile) {
  const home = path.join(profile, "copilot-chat");
  await mkdir(home);
  const command = path.join(home, "fixture.js");
  await writeFile(command, fixture);
  const agentEnv = { COPILOT_HOME: home, HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home };
  const chat = "copilot-chat-fixture";
  const image = { mediaType: "text/plain", base64Data: Buffer.from("本地附件").toString("base64"), filename: "说明.txt" };
  const useMcp = process.argv.includes("--copilot-scoped-tools");
  if (useMcp) {
    assert.equal((await evaluate(`netcatty.aiMcpUpdateSessions([], ${JSON.stringify(chat)})`)).ok, true);
    assert.equal((await evaluate(`netcatty.aiMcpUpdateAttachments([${JSON.stringify(image)}], ${JSON.stringify(chat)})`)).ok, true);
  }
  const records = () => readFile(path.join(home, "copilot-rpc.jsonl"), "utf8").then((contents) =>
    contents.trim().split("\n").map(JSON.parse));
  const start = (id, prompt, existing, images) => evaluate(`(async () => {
    const api = netcatty;
    const req = ${JSON.stringify(id)};
    const state = window.copilotTurn = { events: [], done: false, error: null };
    const unsubs = [api.onAiSdkAgentEvent(req, value => state.events.push(value)),
      api.onAiSdkAgentDone(req, () => { state.done = true; unsubs.forEach(fn => fn()); }),
      api.onAiSdkAgentError(req, error => { state.error = error; unsubs.forEach(fn => fn()); })];
    return api.aiSdkAgentStream(req, ...${JSON.stringify([chat, "copilot", prompt, home, null, "fixture-model", existing, [], images,
      useMcp ? "mcp" : null, null, null, agentEnv, command, null, "confirm", null, false, false])});
  })()`);
  const read = () => evaluate("window.copilotTurn");
  const finished = async (name) => {
    const state = await eventually(read, (x) => x.done || x.error, name);
    assert.equal(state.error, null, JSON.stringify(await records()));
    return state.events;
  };
  const text = (events) => events.filter((e) => e.type === "text-delta").map((e) => e.textDelta).join("");
  assert.equal((await start("copilot-first", "First turn", null, [image])).ok, true);
  const first = await finished("Copilot streaming");
  assert.equal(text(first), "第一轮");
  assert.equal(first.find((e) => e.type === "reasoning-delta")?.delta, "考虑中");
  if (useMcp) {
    assert.equal(first.find(({ type }) => type === "tool-call")?.toolName, "netcatty-remote-hosts-read_attachment");
    assert.equal(JSON.parse(first.find(({ type }) => type === "tool-result").output).text, "本地附件");
  }
  const reasoningEnd = first.findIndex((e) => e.type === "reasoning-end");
  assert(reasoningEnd >= 0 && reasoningEnd < first.findIndex((e) => e.type === "text-delta"));
  const id = first[0].sessionId;
  assert.equal(first[0].sdkBackend, "copilot");
  assert(id);
  assert.equal((await start("copilot-second", "Second turn", id, [])).ok, true);
  assert.equal(text(await finished("Copilot session resume")), "第二轮");
  assert.equal((await start("copilot-cancel", "Hold this turn", id, [])).ok, true);
  await eventually(read, (state) => text(state.events) === "Waiting", "Copilot pending turn");
  if (useMcp && process.env.NETCATTY_TEST_NATIVE_COPILOT_MCP) {
    const { params } = (await records()).findLast(({ method }) => method === "session.resume");
    await checkNativeCopilot(process.env.NETCATTY_TEST_NATIVE_COPILOT_MCP, profile, params);
  }
  assert.equal((await evaluate(`netcatty.aiSdkAgentCancel("copilot-cancel", ${JSON.stringify(chat)})`)).ok, true);
  await finished("Copilot cancellation");
  const observed = await records();
  const opens = observed.filter((row) => row.method === "session.create" || row.method === "session.resume");
  assert.deepEqual(opens.map((row) => row.method), ["session.create", "session.resume", "session.resume"]);
  for (const { params } of opens) {
    if (useMcp) {
      const scope = params.mcpServers["netcatty-remote-hosts"];
      assert.equal(scope.type, "stdio");
      assert(scope.tools.includes("read_attachment"));
      assert(!scope.tools.includes("terminal_execute"));
      assert(params.availableTools.includes("mcp:netcatty-remote-hosts-read_attachment"));
      assert(params.availableTools.every((name) => name.startsWith("mcp:netcatty-remote-hosts-")));
    } else {
      assert.deepEqual(params.availableTools, []);
      assert.deepEqual(params.mcpServers, {});
    }
    assert.equal(params.enableConfigDiscovery, false);
  }
  assert.deepEqual(observed.find((r) => r.method === "session.send").params.attachments, [{
    type: "blob", data: image.base64Data, mimeType: image.mediaType, displayName: image.filename,
  }]);
  const processed = observed.filter((r) => r.method === "session.permissions.handlePendingPermissionRequest").map(({ params }) => params.result.kind);
  assert.deepEqual(processed, useMcp ? ["approve-once", "reject"] : ["reject"]);
  const abort = observed.find((r) => r.method === "session.abort");
  assert.equal(abort?.params.sessionId, id);
  assert.equal(observed.filter((r) => r.method === "session.destroy").length, 3);
  await eventually(() => {
    try { process.kill(abort.pid, 0); return false; }
    catch (error) { if (error.code === "ESRCH") return true; throw error; }
  }, Boolean, "cancelled Copilot process to exit");
  await evaluate(`netcatty.aiSdkAgentCleanup(${JSON.stringify(chat)})`);
  if (useMcp) {
    await evaluate(`netcatty.aiPrivacyClearSession(${JSON.stringify(chat)})`);
    console.log("Copilot protocol verification used the scoped attachment and rejected an out-of-catalog tool.");
  }
  console.log("Copilot desktop chat verified streaming, reasoning, attachments, restored sessions, rejected permissions and process cancellation.");
}
