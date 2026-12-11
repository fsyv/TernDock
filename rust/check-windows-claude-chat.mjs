import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { basename, dirname, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const binary = resolve(process.argv[2] ?? resolve(repo,
  "node_modules/@anthropic-ai/claude-agent-sdk/node_modules/@anthropic-ai/claude-agent-sdk-win32-x64/claude.exe"));
const expectedTest = "ai_cli_discovery::codex_app_server::turns::claude::tests::real_claude_streams_and_resumes_with_loopback_provider";
const build = spawn("cargo", ["test", "--manifest-path", "rust/app/Cargo.toml", "--offline", "--locked",
  "--jobs", "3", "--no-run", "--message-format=json", "real_claude_streams_and_resumes_with_loopback_provider"],
{ cwd: repo, stdio: ["ignore", "pipe", "inherit"], windowsHide: true });
const built = once(build, "exit");
let testExe;
for await (const line of createInterface({ input: build.stdout })) {
  const event = JSON.parse(line);
  if (event.reason === "compiler-artifact" && event.target.name === "netcatty-desktop" && event.profile.test) {
    testExe = event.executable;
  }
  if (event.reason === "compiler-message" && event.message.rendered) process.stderr.write(event.message.rendered);
}
assert.equal((await built)[0], 0);
assert(testExe, "Rust test executable was not built");

const scratch = await mkdtemp(resolve(tmpdir(), "netcatty-claude-chat-"));
const observed = [];
let cancelled = false;
const server = createServer(async (request, response) => {
  try {
    if (new URL(request.url, "http://127.0.0.1").pathname !== "/v1/messages") {
      response.writeHead(404, { "Content-Type": "application/json" });
      response.end('{"type":"error","error":{"type":"not_found_error","message":"Fixture path not used"}}');
      return;
    }
    const payload = JSON.parse(Buffer.concat(await Array.fromAsync(request)));
    const turn = observed.length + 1;
    const prompts = payload.messages.filter(({ role }) => role === "user")
      .map(({ content }) => content.filter(({ type }) => type === "text").map(({ text }) => text).join("")
        .replace(/^<system-reminder>[\s\S]*?<\/system-reminder>\s*/, ""));
    observed.push({ prompts, tools: payload.tools?.length ?? 0 });
    if (payload.tools?.length) throw new Error("The Claude fixture does not accept tools");

    response.writeHead(200, { "Content-Type": "text/event-stream" });
    const send = (type, value) => response.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...value })}\n\n`);
    send("message_start", { message: {
      id: `msg_fixture_${turn}`, type: "message", role: "assistant", model: payload.model,
      content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 9, output_tokens: 0 },
    } });
    send("content_block_start", { index: 0, content_block: { type: "text", text: "" } });
    if (turn === 3) {
      response.once("close", () => { cancelled = true; });
      send("content_block_delta", { index: 0, delta: { type: "text_delta", text: "Fixture pending." } });
      return;
    }
    for (const text of ["Fixture ", `answer ${turn}.`]) {
      send("content_block_delta", { index: 0, delta: { type: "text_delta", text } });
    }
    send("content_block_stop", { index: 0 });
    send("message_delta", { delta: { stop_reason: "end_turn", stop_sequence: null }, usage: { output_tokens: 4 } });
    send("message_stop", {});
    response.end();
  } catch {
    if (!response.headersSent) response.writeHead(400, { "Content-Type": "application/json" });
    response.end('{"type":"error","error":{"type":"invalid_request_error","message":"Invalid fixture request"}}');
  }
});

try {
  await writeFile(resolve(scratch, ".claude.json"), '{"hasCompletedOnboarding":true}');
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const env = Object.fromEntries(["SystemRoot", "SystemDrive", "WINDIR", "Path", "PATH", "COMSPEC", "PATHEXT"]
    .filter((key) => process.env[key]).map((key) => [key, process.env[key]]));
  Object.assign(env, {
    HOME: scratch, USERPROFILE: scratch, APPDATA: scratch, LOCALAPPDATA: scratch, TEMP: scratch, TMP: scratch,
    CLAUDE_CONFIG_DIR: scratch, NETCATTY_TEST_CLAUDE_BINARY: binary,
    ANTHROPIC_API_KEY: "netcatty-loopback-fixture", ANTHROPIC_BASE_URL: `http://127.0.0.1:${server.address().port}`,
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1", DISABLE_TELEMETRY: "1",
  });
  const test = spawn(testExe, ["--exact", expectedTest, "--ignored"], { cwd: repo, env, stdio: "inherit", windowsHide: true });
  const deadline = setTimeout(() => test.kill(), 78000);
  try {
    assert.equal((await once(test, "exit"))[0], 0);
  } finally {
    clearTimeout(deadline);
  }
  assert.deepEqual(observed, [
    { prompts: ["Fixture turn 1"], tools: 0 },
    { prompts: ["Fixture turn 1", "Fixture turn 2"], tools: 0 },
    { prompts: ["Fixture turn 1", "Fixture turn 2", "Fixture cancel"], tools: 0 },
  ]);
  for (let check = 0; !cancelled && check < 20; check++) await delay(50);
  assert(cancelled, "Claude Code did not close the cancelled provider request");
  console.log("Claude Code streamed two turns, resumed its saved conversation and closed the cancelled request.");
} finally {
  server.closeAllConnections();
  server.close();
  assert.equal(dirname(scratch), resolve(tmpdir()));
  assert(basename(scratch).startsWith("netcatty-claude-chat-"));
  await rm(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
}
