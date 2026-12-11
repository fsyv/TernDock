import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const REPLY = "已读取所选终端";
const CALL = "fixture_scoped_environment";

function anthropicReply(response, model, tool) {
  const send = (type, value) => response.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...value })}\n\n`);
  send("message_start", { message: { id: "msg_scoped_tools", type: "message", role: "assistant", model, content: [],
    stop_reason: null, stop_sequence: null, usage: { input_tokens: 10, output_tokens: 0 } } });
  send("content_block_start", { index: 0, content_block: tool
    ? { type: "tool_use", id: CALL, name: tool, input: {} }
    : { type: "text", text: "" } });
  send("content_block_delta", { index: 0, delta: tool
    ? { type: "input_json_delta", partial_json: "{}" }
    : { type: "text_delta", text: REPLY } });
  send("content_block_stop", { index: 0 });
  send("message_delta", { delta: { stop_reason: tool ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: 4 } });
  send("message_stop", {});
  response.end();
}

function openAiReply(response, model, tool) {
  const send = (delta, reason = null) => response.write("data: " + JSON.stringify({
    id: "chatcmpl-scoped", created: 1, model, object: "chat.completion.chunk",
    choices: [{ index: 0, delta, finish_reason: reason }],
  }) + "\n\n");
  send({ role: "assistant", content: tool ? "" : REPLY });
  if (tool) {
    send({ tool_calls: [{ index: 0, id: CALL, type: "function", function: { name: tool, arguments: "{}" } }] });
  }
  send({}, tool ? "tool_calls" : "stop");
  response.end("data: [DONE]\n\n");
}

export async function checkSdkScopedTools(evaluate, eventually, profile, terminalId) {
  const toolsBackends = (process.env.NETCATTY_TEST_SCOPED_SDKS ?? "claude,opencode").split(",");
  assert(toolsBackends.every((backend) => ["claude", "opencode"].includes(backend)));
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  for (const backend of toolsBackends) {
    const claude = backend === "claude";
    const chat = `${backend}-selected-tools`;
    const home = join(profile, chat);
    await mkdir(home);
    let calls = 0;
    let verified = false;
    let providerError;
    const server = createServer(async (request, response) => {
      try {
        const requestPath = new URL(request.url, "http://127.0.0.1").pathname;
        if (request.method !== "POST" || requestPath !== (claude ? "/v1/messages" : "/v1/chat/completions")) {
          response.writeHead(404).end();
          return;
        }
        const payload = JSON.parse(Buffer.concat(await Array.fromAsync(request)));
        const result = claude
          ? payload.messages.flatMap(({ content }) => Array.isArray(content) ? content : [])
            .find((item) => item.type === "tool_result" && item.tool_use_id === CALL)
          : payload.messages.find((item) => item.role === "tool" && item.tool_call_id === CALL);
        const names = (payload.tools ?? []).map(({ name, function: spec }) => name ?? spec?.name).filter(Boolean);
        let tool;
        if (result) {
          const resultText = JSON.stringify(result.content);
          assert(resultText.includes(terminalId), resultText);
          assert.match(resultText, /hostCount\\*":\s*1/);
          verified = true;
        } else {
          assert.equal(++calls, 1);
          assert(!names.some((name) => /^(bash|read|write|edit|terminal_execute)$/i.test(name)), names.join(", "));
          tool = names.find((name) => name.endsWith("get_environment"));
          assert(tool, names.join(", "));
        }
        response.writeHead(200, { "Content-Type": "text/event-stream" });
        (claude ? anthropicReply : openAiReply)(response, payload.model, tool);
      } catch (error) {
        providerError = String(error.stack);
        if (!response.headersSent) response.writeHead(400, { "Content-Type": "application/json" });
        response.end(JSON.stringify({ type: "error", error: { type: "invalid_request_error", message: error.message } }));
      }
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    try {
      const base = `http://127.0.0.1:${server.address().port}`;
      const env = { HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
        XDG_CONFIG_HOME: join(home, "config"), XDG_DATA_HOME: join(home, "data") };
      const providerModel = claude ? "sonnet" : "fixture/scoped";
      const binary = resolve(claude
        ? process.env.NETCATTY_TEST_CLAUDE_BINARY ?? join(ROOT, "node_modules/@anthropic-ai/claude-agent-sdk/node_modules/@anthropic-ai/claude-agent-sdk-win32-x64/claude.exe")
        : process.env.NETCATTY_TEST_OPENCODE_V1_BINARY ?? join(ROOT, "rust/app/target/opencode-native-v1/node_modules/opencode-windows-x64/bin/opencode.exe"));
      if (claude) {
        await writeFile(join(home, ".claude.json"), '{"hasCompletedOnboarding":true}');
        Object.assign(env, { ANTHROPIC_BASE_URL: base, ANTHROPIC_API_KEY: "loopback-fixture",
          CLAUDE_CONFIG_DIR: home, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
      } else {
        const file = join(home, "opencode.json");
        await writeFile(file, JSON.stringify({ model: providerModel, enabled_providers: ["fixture"], provider: { fixture: {
          name: "Local fixture", npm: "@ai-sdk/openai-compatible", options: { baseURL: base + "/v1", apiKey: "fixture" },
          models: { scoped: { name: "Scoped fixture", limit: { context: 32768, output: 1024 } } },
        } } }));
        Object.assign(env, { OPENCODE_CONFIG: file, OPENCODE_CONFIG_DIR: home, OPENCODE_DISABLE_MODELS_FETCH: "true" });
      }
      assert.equal((await invoke("aiMcpUpdateSessions", [{ sessionId: terminalId, connected: true, protocol: "local" }], chat)).ok, true);
      const args = [chat, chat, backend, "Read the selected terminal context.", home, null, providerModel, null,
        [], [], "mcp", null, null, env, binary, null, "observer"];
      const started = await evaluate(`(async () => {
        const api = window.netcatty, args = ${JSON.stringify(args)};
        const state = window.nativeSdkTools = { events: [], done: false, error: null };
        const release = [api.onAiSdkAgentEvent(args[0], event => state.events.push(event)),
          api.onAiSdkAgentDone(args[0], () => { state.done = true; release.forEach(fn => fn()); }),
          api.onAiSdkAgentError(args[0], error => { state.error = error; release.forEach(fn => fn()); })];
        return api.aiSdkAgentStream(...args);
      })()`);
      assert.equal(started.ok, true);
      const state = await eventually(() => evaluate("window.nativeSdkTools"), ({ done, error }) => done || error || providerError,
        `${backend} scoped MCP turn`, 90_000);
      assert.equal(providerError, undefined, providerError);
      assert.equal(state.error, null, state.error);
      assert(verified, `${backend} returned the original tool's scoped result to the provider`);
      assert.equal(state.events.filter(({ type }) => type === "text-delta").map(({ textDelta }) => textDelta).join(""), REPLY);
      const toolName = claude ? "mcp__netcatty-remote-hosts__get_environment" : "netcatty-remote-hosts_get_environment";
      assert(state.events.some((event) => event.type === "tool-call" && event.toolName === toolName), JSON.stringify(state.events));
      assert(state.events.some((event) => event.type === "tool-result" && event.output.includes(terminalId)), JSON.stringify(state.events));
      console.log(`Actual ${backend} CLI used the original scoped MCP tool through WebView2 and its loopback provider.`);
    } finally {
      await invoke("aiSdkAgentCleanup", chat);
      await invoke("aiPrivacyClearSession", chat);
      server.closeAllConnections();
      await new Promise((finish) => server.close(finish));
    }
  }
}
