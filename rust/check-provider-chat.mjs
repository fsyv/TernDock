import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const implementations = [
  ["v1", "opencode", "OPENCODE", "NETCATTY_TEST_OPENCODE_V1_BINARY", "opencode-native-v1/node_modules/opencode-windows-x64/bin/opencode.exe"],
  ["v2", "opencode", "OPENCODE", "NETCATTY_TEST_OPENCODE_V2_BINARY", "opencode-native-v2/node_modules/@opencode/cli-windows-x64/bin/opencode.exe"],
  ["mimo", "mimo", "MIMOCODE", "NETCATTY_TEST_MIMO_BINARY", "mimo-native-cli/node_modules/@mimo-ai/mimocode-windows-x64/bin/mimo.exe"],
];
const model = "fixture/assistant";

export async function checkProviderChat(evaluate, eventually, profile) {
  const selected = (process.env.NETCATTY_TEST_PROVIDER_CHAT_BACKENDS ?? "v1,v2,mimo").split(",");
  assert(selected.every((id) => implementations.some(([name]) => name === id)), "Unknown AI CLI fixture backend");
  for (const [version, backend, prefix, variable, relative] of implementations.filter(([id]) => selected.includes(id))) {
    const observed = [];
    let cancelled = false;
    const questions = version === "v1" && process.argv.includes("--opencode-questions");
    let questionReceived = false;
    const server = createServer(async (req, res) => {
      try {
        if (req.method !== "POST" || !req.url.endsWith("/chat/completions")) {
          res.writeHead(404).end();
          return;
        }
        const payload = JSON.parse(Buffer.concat(await Array.fromAsync(req)));
        const prompts = payload.messages.filter((message) => message.role === "user")
          .map((message) => typeof message.content === "string" ? message.content :
            message.content.filter((part) => part.type === "text").map((part) => part.text).join(""));
        observed.push(prompts);
        const next = prompts.at(-1);
        assert.match(next, /^Fixture (first|second|stop|question)$/);
        const label = next.endsWith("first") ? "第一轮" : "第二轮";
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        const emit = (delta, reason = null) => res.write("data: " + JSON.stringify({
          id: "chatcmpl-fixture", created: 1, model: payload.model, object: "chat.completion.chunk",
          choices: [{ index: 0, delta, finish_reason: reason }],
        }) + "\n\n");
        if (next === "Fixture stop") {
          res.once("close", () => { cancelled = true; });
          emit({ role: "assistant", content: "等待" });
          return;
        }
        if (next === "Fixture question") {
          assert(questions);
          const submitted = payload.messages.findLast(({ role }) => role === "tool");
          if (submitted) {
            assert.match(JSON.stringify(submitted), /测试环境/);
            questionReceived = true;
            emit({ role: "assistant", content: "已收到回复" });
            emit({}, "stop");
          } else {
            assert(payload.tools?.some(({ function: tool }) => tool.name === "question"));
            emit({ role: "assistant", content: "" });
            emit({ tool_calls: [{ index: 0, id: "opencode-fixture-question", type: "function", function: {
              name: "question", arguments: JSON.stringify({ questions: [{ question: "目标环境", header: "环境",
                options: [{ label: "测试环境", description: "用于回环测试" }, { label: "演示环境", description: "用于演示" }] }] }),
            } }] });
            emit({}, "tool_calls");
          }
          res.end("data: [DONE]\n\n");
          return;
        }
        emit({ role: "assistant", content: "回答 " });
        emit({ content: label });
        emit({}, "stop");
        res.end("data: [DONE]\n\n");
      } catch (error) {
        if (!res.headersSent) res.writeHead(400, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: { message: String(error.message), type: "fixture_error" } }));
      }
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const home = path.join(profile, "provider-chat-" + version);
    const chatId = "native-provider-chat-" + version;
    try {
      const baseURL = "http://127.0.0.1:" + server.address().port + "/v1";
      const details = { name: "Fixture", limit: { context: 32768, output: 1024 } };
      const config = version === "v2" ? {
        model, providers: { fixture: {
          name: "Fixture", package: "@opencode/ai/providers/openai-compatible",
          settings: { baseURL, apiKey: "fixture" }, models: { assistant: details },
        } },
      } : {
        model, enabled_providers: ["fixture"], provider: { fixture: {
          name: "Fixture", npm: "@ai-sdk/openai-compatible",
          options: { baseURL, apiKey: "fixture" }, models: { assistant: details },
        } },
      };
      await mkdir(home);
      const configPath = path.join(home, prefix.toLowerCase() + ".json");
      await writeFile(configPath, JSON.stringify(config));
      const env = { HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
        XDG_CONFIG_HOME: path.join(home, "config"), XDG_DATA_HOME: path.join(home, "data"),
        XDG_STATE_HOME: path.join(home, "state"), XDG_CACHE_HOME: path.join(home, "cache"),
        MIMOCODE_HOME: home, OPENCODE_DISABLE_MODELS_FETCH: "true",
        [prefix + "_CONFIG"]: configPath, [prefix + "_CONFIG_DIR"]: home,
      };
      const bin = path.resolve(process.env[variable] ?? path.join(repo, "rust/app/target", relative));
      const start = async (name, existing, mode, ask = false) => {
        const req = chatId + "-" + name;
        const args = [req, chatId, backend, "Fixture " + name, home, null, model, existing, [], [],
          null, null, null, env, bin, null, mode, null, false, ask];
        const started = await evaluate(`(async () => {
          const api = window.netcatty, id = ${JSON.stringify(req)};
          const state = window.providerChatTest = { events: [], done: false, error: null };
          const release = [api.onAiSdkAgentEvent(id, e => state.events.push(e)),
            api.onAiSdkAgentDone(id, () => { state.done = true; release.forEach(fn => fn()); }),
            api.onAiSdkAgentError(id, error => { state.error = error; release.forEach(fn => fn()); })];
          return api.aiSdkAgentStream(...${JSON.stringify(args)});
        })()`);
        assert.equal(started.ok, true, started.error);
        return req;
      };
      const finish = async (name) => {
        const state = await eventually(() => evaluate("window.providerChatTest"), (row) => row.done || row.error,
          version + " " + name + " conversation turn", 85000);
        assert.equal(state.error, null, version + ": " + state.error + " " + JSON.stringify(state.events));
        const output = state.events.filter((e) => e.type === "text-delta").map((e) => e.textDelta).join("");
        assert.equal(output, name === "first" ? "回答 第一轮" : "回答 第二轮",
          version + " " + JSON.stringify({ events: state.events, observed }));
        return state.events.find((e) => e.type === "session-id")?.sessionId;
      };
      await start("first", null, "observer");
      const id = await finish("first");
      assert(id, version + " did not emit a session ID");
      await start("second", id, "confirm");
      assert.equal(await finish("second"), id);
      const req = await start("stop", id, "observer");
      await eventually(() => evaluate("window.providerChatTest"), (row) =>
        row.events.some((event) => event.type === "text-delta" && event.textDelta === "等待"), version + " pending reply", 85000);
      assert.equal((await evaluate(`netcatty.aiSdkAgentCancel(${JSON.stringify(req)}, ${JSON.stringify(chatId)})`)).ok, true);
      const stopped = await eventually(() => evaluate("window.providerChatTest"), (row) => row.done || row.error,
        version + " stopped reply");
      assert.equal(stopped.error, null);
      await eventually(() => cancelled, Boolean, version + " provider request cancellation");
      assert.deepEqual(observed, [["Fixture first"], ["Fixture first", "Fixture second"],
        ["Fixture first", "Fixture second", "Fixture stop"]], version);
      if (questions) {
        await start("question", null, "confirm", true);
        const current = () => evaluate("window.providerChatTest");
        const pending = await eventually(current, (state) => state.error || state.done ||
          state.events.some(({ type }) => type === "elicitation-create"), "OpenCode native form", 65000);
        assert.equal(pending.error, null, pending.error);
        const form = pending.events.find(({ type }) => type === "elicitation-create");
        assert.equal(form?.request.source, "opencode-native", JSON.stringify(pending));
        assert.equal((await evaluate(`netcatty.aiSdkAgentElicitationResponse(${JSON.stringify(form.elicitationId)}, "accept", { q0: "0" })`)).ok, true);
        const finished = await eventually(current, (state) => state.done || state.error, "OpenCode native answer", 65000);
        assert.equal(finished.error, null, finished.error);
        assert.equal(questionReceived, true);
        assert.equal(finished.events.filter(({ type }) => type === "text-delta").map(({ textDelta }) => textDelta).join(""), "已收到回复");
        console.log("The actual OpenCode v1 CLI delivered a native question and continued after the WebView answer.");
      }
      console.log("Windows WebView2 streamed, resumed and cancelled chat through the native " + version + " CLI and its loopback model.");
    } finally {
      await evaluate("netcatty.aiSdkAgentCleanup(" + JSON.stringify(chatId) + ")").catch(() => {});
      server.closeAllConnections();
      server.close();
    }
  }
}
