import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";

const fixture = String.raw`
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { appendFileSync } = require("node:fs");
const { join } = require("node:path");
const { createInterface } = require("node:readline");
const args = process.argv.slice(2);
const backend = args.includes("agent") ? "grok" : "agy";
const log = (entry) => appendFileSync(join(__dirname, backend + ".jsonl"), JSON.stringify(entry) + "\n");
const send = (payload) => console.log(JSON.stringify({ jsonrpc: "2.0", ...payload }));
const sessionId = backend + "-fixture-session";
const update = (sessionUpdate, text, id = sessionId) =>
  send({ method: "session/update", params: { sessionId: id, update: { sessionUpdate, content: { type: "text", text } } } });
let active;
let resumed = false;
let scopedResult;
async function readScopedTool(servers) {
  if (!servers.length) return undefined;
  const [config] = servers;
  assert.equal(servers.length, 1);
  assert.equal(config.name, "netcatty-remote-hosts");
  assert.equal(config.type, "stdio");
  assert.deepEqual(config.env, []);
  const tool = spawn(config.command, config.args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
  const lines = createInterface({ input: tool.stdout })[Symbol.asyncIterator]();
  const request = async (id, method, params) => {
    tool.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    const reply = JSON.parse((await lines.next()).value);
    assert.equal(reply.id, id);
    assert.equal(reply.error, undefined, JSON.stringify(reply.error));
    return reply.result;
  };
  try {
    await request(1, "initialize", { protocolVersion: "2025-03-26" });
    const result = await request(2, "tools/call", { name: "read_attachment", arguments: { filename: "范围.txt" } });
    assert.equal(JSON.parse(result.content[0].text).text, "Grok 会话范围");
    return result.content[0].text;
  } finally {
    tool.stdin.end();
  }
}
log({ args });
createInterface({ input: process.stdin }).on("line", async (line) => {
  const { id, method, params, result } = JSON.parse(line);
  log({ id, method, params, result });
  const reply = (result) => send({ id, result });
  switch (method) {
    case "initialize": reply({
      agentCapabilities: { sessionCapabilities: { resume: {} } },
      authMethods: backend === "grok" ? [{ id: "cached_token" }] : [],
    }); break;
    case "authenticate": reply({}); break;
    case "session/new":
      scopedResult = await readScopedTool(params.mcpServers);
      reply({ sessionId, models: { currentModelId: "default" } });
      break;
    case "session/resume":
      resumed = true;
      scopedResult = await readScopedTool(params.mcpServers);
      update("agent_message_chunk", "历史文本");
      reply({ sessionId, models: { currentModelId: "fixture-model" } });
      break;
    case "session/set_model": reply({}); break;
    case "session/prompt":
      active = id;
      if (params.prompt[0]?.text === "Hold") {
        update("agent_message_chunk", "等待");
        break;
      }
      update("agent_message_chunk", "其他会话", "foreign-session");
      update("agent_thought_chunk", "思考中");
      if (scopedResult) {
        const toolCallId = "scoped-mcp-call";
        const toolName = "mcp__netcatty-remote-hosts__read_attachment";
        send({ method: "session/update", params: { sessionId, update: { sessionUpdate: "tool_call", toolCallId, toolName,
          rawInput: { filename: "范围.txt" } } } });
        send({ method: "session/update", params: { sessionId, update: { sessionUpdate: "tool_call_update", toolCallId,
          status: "completed", rawOutput: scopedResult } } });
      }
      if (backend === "grok" && !resumed) {
        send({ id: "question", method: "_x.ai/ask_user_question", params: { sessionId, toolCallId: "question-id",
          questions: [{ question: "目标环境", options: [{ label: "测试" }, { label: "演示" }] }] } });
        break;
      }
      send({ id: "permission", method: "session/request_permission", params: {
        sessionId, options: [{ optionId: "allow", kind: "allow_once" }],
      } });
      break;
    case "session/cancel": process.exit(0); break;
    default:
      if (id === "question") {
        assert.deepEqual(result, { outcome: "accepted", answers: { "目标环境": ["测试"] } });
        send({ id: "permission", method: "session/request_permission", params: {
          sessionId, options: [{ optionId: "allow", kind: "allow_once" }],
        } });
      }
      if (id === "permission") {
        update("agent_message_chunk", resumed ? "继续" : "欢迎");
        send({ id: active, result: { stopReason: "end_turn", usage: { inputTokens: 6, outputTokens: 3 } } });
      }
  }
});
`;

export async function checkAcpChat(evaluate, eventually, profile) {
  const folder = path.join(profile, "acp-chat");
  await mkdir(folder);
  const command = path.join(folder, "fixture.cjs");
  await writeFile(command, fixture);
  for (const backend of ["grok", "agy"]) {
    const chat = backend + "-observer-fixture";
    const useMcp = backend === "grok" && process.argv.includes("--grok-scoped-tools");
    if (useMcp) {
      assert.equal((await evaluate(`netcatty.aiMcpUpdateSessions([], ${JSON.stringify(chat)})`)).ok, true);
      const attachment = { filename: "范围.txt", mediaType: "text/plain", base64Data: Buffer.from("Grok 会话范围").toString("base64") };
      assert.equal((await evaluate(`netcatty.aiMcpUpdateAttachments([${JSON.stringify(attachment)}], ${JSON.stringify(chat)})`)).ok, true);
    }
    const start = (suffix, previous, prompt = "Hello") => evaluate(`(async () => {
      const api = window.netcatty;
      const requestId = ${JSON.stringify(chat + "-" + suffix)};
      const state = window.acpTurn = { events: [], done: false, error: null };
      const off = [api.onAiSdkAgentEvent(requestId, value => state.events.push(value)),
        api.onAiSdkAgentDone(requestId, () => { state.done = true; off.forEach(fn => fn()); }),
        api.onAiSdkAgentError(requestId, value => { state.error = value; off.forEach(fn => fn()); })];
      return api.aiSdkAgentStream(requestId, ...${JSON.stringify([chat, backend, prompt, folder, null,
        backend === "grok" ? "fixture-model/high" : "fixture-model", previous, [], [],
        useMcp ? "mcp" : null, null, null, { HOME: folder, USERPROFILE: folder }, command, null, "observer", null, false, false])});
    })()`);
    const finished = (label) => eventually(() => evaluate("window.acpTurn"), (state) => state.done || state.error, label);
    const text = (events) => events.filter((event) => event.type === "text-delta").map((event) => event.textDelta).join("");
    assert.equal((await start("first", null)).ok, true);
    if (backend === "grok") {
      const requesting = await eventually(() => evaluate("window.acpTurn"), (state) => state.error ||
        state.events.some(({ type }) => type === "elicitation-create"), "Grok user question");
      assert.equal(requesting.error, null, requesting.error);
      const form = requesting.events.find(({ type }) => type === "elicitation-create");
      assert.equal(form.request.source, "grok");
      assert.equal((await evaluate(`netcatty.aiSdkAgentElicitationResponse(${JSON.stringify(form.elicitationId)}, "accept", { q0: "0" })`)).ok, true);
    }
    const first = await finished(backend + " first ACP turn");
    assert.equal(first.error, null, first.error);
    assert.equal(text(first.events), "欢迎");
    if (useMcp) {
      assert.equal(first.events.find(({ type }) => type === "tool-call")?.toolName, "mcp__netcatty-remote-hosts__read_attachment");
      assert.equal(JSON.parse(first.events.find(({ type }) => type === "tool-result").output).text, "Grok 会话范围");
    }
    assert(first.events.some((event) => event.type === "reasoning-end"));
    assert(first.events.some((event) => event.type === "usage" && event.inputTokens === 6));
    const identity = first.events.find((event) => event.type === "session-id");
    assert.equal(identity.sessionId, backend + "-fixture-session");
    assert.equal((await start("second", identity.sessionId)).ok, true);
    const second = await finished(backend + " resumed ACP turn");
    assert.equal(second.error, null, second.error);
    assert.equal(text(second.events), "继续");
    assert.equal((await start("hold", identity.sessionId, "Hold")).ok, true);
    await eventually(() => evaluate("window.acpTurn"), (state) => text(state.events) === "等待", backend + " active ACP turn");
    await evaluate(`window.netcatty.aiSdkAgentCancel(${JSON.stringify(chat + "-hold")}, ${JSON.stringify(chat)})`);
    assert.equal((await finished(backend + " cancelled ACP turn")).error, null);
    const records = (await readFile(path.join(folder, backend + ".jsonl"), "utf8")).trim().split("\n").map(JSON.parse);
    assert(records.some((row) => row.method === "session/resume"));
    assert(records.some((row) => row.method === "session/cancel" && row.params.sessionId === identity.sessionId));
    assert.deepEqual(records.filter((row) => row.id === "permission").map((row) => row.result?.outcome?.outcome),
      ["cancelled", "cancelled"]);
    if (backend === "grok") {
      assert(records[0].args.includes("--disallowed-tools") && records[0].args.includes("high"));
      assert(records.some((row) => row.method === "authenticate" && row.params.methodId === "cached_token"));
      if (useMcp) await evaluate(`netcatty.aiPrivacyClearSession(${JSON.stringify(chat)})`);
    } else {
      assert.deepEqual(records[0].args, ["acp", "--stdio"]);
      assert(records.some((row) => row.method === "session/set_model" && row.params.modelId === "fixture-model"));
    }
  }
  console.log("Grok and Antigravity ACP Observer turns passed session resume, streaming, usage and permission denial in WebView2.");
}
