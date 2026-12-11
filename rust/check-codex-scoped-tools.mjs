import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { createInterface } from "node:readline";

const appServer = String.raw`
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { readFile, writeFile } = require("node:fs/promises");
const { join } = require("node:path");
const { createInterface } = require("node:readline");
const send = (message) => console.log(JSON.stringify(message));
const threadId = "codex-test-thread";
const turnId = "codex-test-turn";
let mcp;
assert.deepEqual(process.argv.slice(2), ["app-server", "--stdio"]);

async function verify(params) {
  const caseName = params.input[0].text.trim();
  assert.deepEqual(params.sandboxPolicy, { type: "readOnly", networkAccess: false });
  if (caseName === "Skills") {
    assert.equal(mcp, undefined);
    return false;
  }
  assert(mcp);
  assert.deepEqual(mcp.env, {});
  assert.equal(mcp.default_tools_approval_mode, "approve");
  assert.equal(mcp.args[0], "--external-mcp-stdio");
  const child = spawn(mcp.command, mcp.args, { windowsHide: true, stdio: ["pipe", "pipe", "inherit"] });
  const responses = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  async function request(method, params = {}) {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params }) + "\n");
    const { value } = await responses.next();
    assert(value, "MCP returned a response");
    const reply = JSON.parse(value);
    assert.equal(reply.id, id);
    return reply;
  }
  const call = (name, args = {}) => request("tools/call", { name, arguments: args });
  const value = (reply) => JSON.parse(reply.result.content[0].text);
  try {
    assert.equal((await request("initialize", { protocolVersion: "2025-03-26" })).result.protocolVersion, "2025-03-26");
    const tools = (await request("tools/list")).result.tools.map(({ name }) => name);
    for (const name of ["get_environment", "terminal_read_context", "list_attachments", "read_attachment", "sftp_list", "vault_notes_get"]) {
      assert(tools.includes(name), name);
    }
    for (const name of ["terminal_execute", "terminal_start", "sftp_write_file", "remote_desktop_read_screen"]) {
      assert(!tools.includes(name), name);
    }
    assert.equal((await call("terminal_execute")).error.code, -32602);
    const context = value(await call("get_environment"));
    assert.equal(context.hostCount, caseName === "Empty" ? 0 : 1);
    assert.equal((await call("terminal_read_context", { sessionId: "unattached" })).error.code, -32000);
    const attachments = value(await call("list_attachments")).attachments;
    assert.equal(attachments.length, caseName === "Empty" ? 0 : 2);
    if (caseName === "Empty") {
      assert.equal((await call("read_attachment", { filename: "范围内.txt" })).error.code, -32000);
    } else {
      const terminal = value(await call("terminal_read_context", { sessionId: context.hosts[0].sessionId, maxLines: 80 }));
      assert.match(terminal.content, /界面输入成功/);
      const input = { filename: "范围内.txt" };
      const item = { id: "codex-mcp-read", server: "netcatty-remote-hosts", type: "mcpToolCall", tool: "read_attachment", arguments: input };
      send({ method: "item/started", params: { threadId, turnId, item } });
      const read = await call("read_attachment", input);
      const attachment = value(read);
      assert.match(attachment.text, /原版工具/);
      assert.doesNotMatch(attachment.text, /codex-private-fixture/);
      assert.equal(attachment.base64Data, undefined);
      const completed = { method: "item/completed", params: { threadId, turnId, item: { ...item, result: read.result } } };
      send(completed);
      send(completed);
      assert.equal((await call("read_attachment", { filename: "binary.bin" })).error.code, -32000);
    }
    const endpoint = JSON.parse(await readFile(mcp.args[1], "utf8"));
    const url = "http://127.0.0.1:" + endpoint.port + "/mcp";
    const probe = (token, headers = {}) => fetch(url, {
      method: "POST", headers: { "Content-Type": "application/json", Authorization: "Bearer " + token, ...headers },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping" }),
    });
    assert.equal((await probe("0".repeat(64))).status, 401);
    assert.equal((await probe(endpoint.token, { Origin: "http://127.0.0.1" })).status, 403);
    await writeFile(join(__dirname, caseName + ".json"), JSON.stringify({ port: endpoint.port, discovery: mcp.args[1], mcp }));
  } finally {
    child.stdin.end();
  }
  return caseName === "Hold";
}

const lines = createInterface({ input: process.stdin });
(async () => {
  for await (const line of lines) {
    const { id, method, params } = JSON.parse(line);
    const reply = (result) => send({ id, result });
    if (method === "initialize") {
      reply({ userAgent: "codex-fixture" });
    } else if (method === "thread/start" || method === "thread/resume") {
      if (method === "thread/resume") assert.equal(params.threadId, threadId);
      mcp = params.config.mcp_servers["netcatty-remote-hosts"];
      reply({ thread: { id: threadId } });
    } else if (method === "turn/start") {
      reply({ turn: { id: turnId } });
      const hold = await verify(params);
      send({ method: "item/agentMessage/delta", params: { threadId, turnId, delta: "原版 MCP 验收" } });
      if (!hold) send({ method: "turn/completed", params: { threadId, turn: { id: turnId, status: "completed" } } });
    }
  }
})().catch(async (error) => {
  await writeFile(join(__dirname, "codex-fixture-error.txt"), error.stack);
  process.exit(1);
});
`;

async function checkNativeCodex(executable, profile, mcp) {
  const home = join(profile, "isolated-native-codex");
  await mkdir(home);
  await writeFile(join(home, "config.toml"), [
    'model = "gpt-5.4"', 'model_provider = "isolated"', 'check_for_update_on_startup = false',
    '[model_providers.isolated]', 'name = "Local fixture"', 'base_url = "http://127.0.0.1:1/v1"',
    'wire_api = "responses"', '[analytics]', 'enabled = false', '[feedback]', 'enabled = false',
  ].join("\n"));
  const child = spawn(executable, ["app-server", "--stdio"], {
    cwd: profile, windowsHide: true, stdio: ["pipe", "pipe", "ignore"],
    env: { ...Object.fromEntries(Object.entries(process.env).filter(([key]) =>
      ["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PATH", "COMSPEC", "PATHEXT"].includes(key.toUpperCase()))),
      CODEX_HOME: home, HOME: home, USERPROFILE: home, LOCALAPPDATA: home, APPDATA: home, TEMP: home, TMP: home },
  });
  const closed = once(child, "close");
  closed.catch(() => {});
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const watchdog = setTimeout(() => child.kill(), 20_000);
  let id = 0;
  const send = (value) => child.stdin.write(JSON.stringify(value) + "\n");
  child.stdin.on("error", () => {});
  const request = async (method, params) => {
    send({ id: ++id, method, params });
    for (;;) {
      const line = await lines.next();
      if (line.done) assert.fail(`The native Codex process exited during ${method}`);
      const response = JSON.parse(line.value);
      if (response.id !== id) continue;
      assert.equal(response.error, undefined, `${method} ${JSON.stringify(response.error)}`);
      return response.result;
    }
  };
  try {
    await request("initialize", { clientInfo: { name: "netcatty-test", version: "1.0.0" }, capabilities: { experimentalApi: true } });
    send({ method: "initialized", params: {} });
    const server = "netcatty-remote-hosts";
    const { thread } = await request("thread/start", { cwd: profile, approvalPolicy: "never", sandbox: "read-only",
      config: { mcp_servers: { [server]: mcp } } });
    const status = await request("mcpServerStatus/list", { threadId: thread.id });
    const listing = status.data.find(({ name }) => name === server);
    assert(listing?.tools.read_attachment, "The installed Codex CLI discovered the original attachment tool");
    const reply = await request("mcpServer/tool/call", { threadId: thread.id, server, tool: "get_environment", arguments: {} });
    assert.equal(JSON.parse(reply.content[0].text).hostCount, 1);
    console.log("The installed Codex App Server discovered the scoped MCP launcher and read the original context without a model request.");
  } finally {
    clearTimeout(watchdog);
    child.kill();
    await closed;
  }
}

export async function checkCodexScopedTools(evaluate, eventually, profile, terminalId) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const path = join(profile, "codex-app-server.cjs");
  const chat = "codex-private-mcp-check";
  const empty = "codex-empty-mcp-check";
  const params = { enabled: true, redactPrivateIps: false, cidrs: [], patterns: ["codex-private-fixture"] };
  await writeFile(path, appServer);
  const start = (key, scope, previous, mode) => evaluate(`(async () => {
    const api = window.netcatty;
    const [requestId, ...args] = ${JSON.stringify([`codex-${key}`, scope, "codex", key, profile, null,
      "fixture/high", previous, [], [], mode, null, null, { CODEX_HOME: profile }, path, "app-server", "observer"])};
    const states = window.codexScoped ||= {};
    const state = states[requestId] = { events: [], done: false, error: null };
    const off = [api.onAiSdkAgentEvent(requestId, value => state.events.push(value)),
      api.onAiSdkAgentDone(requestId, () => { state.done = true; off.forEach(fn => fn()); }),
      api.onAiSdkAgentError(requestId, value => { state.error = value; off.forEach(fn => fn()); })];
    return api.aiSdkAgentStream(requestId, ...args);
  })()`);
  const state = (key) => evaluate(`window.codexScoped[${JSON.stringify(`codex-${key}`)}]`);
  const finish = async (key) => {
    const result = await eventually(() => state(key), (item) => item?.done || item?.error, `Codex ${key} turn`);
    const diagnostics = await readFile(join(profile, "codex-fixture-error.txt"), "utf8").catch(() => "");
    assert.equal(result.error, null, `${result.error ?? ""}\n${diagnostics}`);
    return result;
  };
  const checkClosed = async ({ port, discovery }) => {
    await assert.rejects(readFile(discovery), { code: "ENOENT" });
    await eventually(async () => {
      try {
        await fetch(`http://127.0.0.1:${port}/mcp`, { signal: AbortSignal.timeout(500) });
        return false;
      } catch { return true; }
    }, Boolean, "the chat's MCP listener to close");
  };
  const endpoint = async (key) => JSON.parse(await readFile(join(profile, `${key}.json`), "utf8"));
  await invoke("aiPrivacySetConfig", params);
  try {
    assert.equal((await invoke("aiMcpUpdateSessions", [{ sessionId: terminalId, connected: true, protocol: "local" }], chat)).ok, true);
    assert.equal((await invoke("aiMcpUpdateSessions", [], empty)).ok, true);
    assert.equal((await invoke("aiMcpUpdateAttachments", [
      { filename: "范围内.txt", mediaType: "text/plain", base64Data: Buffer.from("原版工具 codex-private-fixture").toString("base64") },
      { filename: "binary.bin", mediaType: "application/octet-stream", base64Data: "AAE=" },
    ], chat)).ok, true);
    assert.equal((await start("Read", chat, null, "mcp")).ok, true);
    const first = await finish("Read");
    assert.equal(first.events.filter(({ type }) => type === "text-delta").map(({ textDelta }) => textDelta).join(""), "原版 MCP 验收");
    assert.deepEqual(first.events.filter(({ type }) => type === "tool-call"), [{
      type: "tool-call", toolCallId: "codex-mcp-read", toolName: "netcatty-remote-hosts.read_attachment", args: { filename: "范围内.txt" },
    }]);
    const result = first.events.filter(({ type }) => type === "tool-result");
    assert.equal(result.length, 1);
    assert.equal(JSON.parse(result[0].output).text, "原版工具 codex-private-fixture");
    const thread = first.events.find(({ type }) => type === "session-id").sessionId;
    await checkClosed(await endpoint("Read"));
    assert.equal((await start("Hold", chat, thread, "mcp")).ok, true);
    await eventually(() => state("Hold"), (item) => item?.error || item?.events.some(({ type }) => type === "text-delta"), "the resumed Codex turn and MCP listener");
    assert.equal((await state("Hold")).error, null);
    assert.equal((await start("Empty", empty, null, "mcp")).ok, true);
    await finish("Empty");
    const held = await endpoint("Hold");
    const other = await endpoint("Empty");
    assert.notEqual(held.port, other.port);
    await checkClosed(other);
    await readFile(held.discovery);
    if (process.env.NETCATTY_TEST_CODEX_APP_SERVER) {
      await checkNativeCodex(process.env.NETCATTY_TEST_CODEX_APP_SERVER, profile, held.mcp);
    }
    assert.equal((await invoke("aiSdkAgentCancel", "codex-Hold", chat)).ok, true);
    await finish("Hold");
    await checkClosed(held);
    assert.equal((await start("Skills", chat, thread, "skills")).ok, true);
    await finish("Skills");
  } finally {
    await invoke("aiSdkAgentCleanup", chat);
    await invoke("aiSdkAgentCleanup", empty);
    await invoke("aiPrivacyClearSession", chat);
    await invoke("aiPrivacyClearSession", empty);
    await invoke("aiPrivacySetConfig", { ...params, enabled: false, patterns: [] });
  }
  console.log("Codex App Server used the scoped MCP launcher in WebView2. Terminal context, text redaction, concurrent chat isolation and listener cleanup passed.");
}
