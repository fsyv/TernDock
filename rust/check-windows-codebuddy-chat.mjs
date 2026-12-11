import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { basename, dirname, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

assert(process.argv[2], "Supply the path to the Windows CodeBuddy executable or npm entry point");
const cli = resolve(process.argv[2]);
const repo = fileURLToPath(new URL("../", import.meta.url));
const testName = "real_codebuddy_conversations_keep_context_across_turns_and_interrupts";
const build = spawn("cargo", ["test", "--manifest-path", "rust/app/Cargo.toml", "--offline", "--locked",
  "--jobs", "3", "--no-run", "--message-format=json", testName],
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

const scratch = await mkdtemp(resolve(tmpdir(), "netcatty-codebuddy-chat-"));
const observed = [];
const failures = [];
const memoryId = randomUUID();
const diskId = randomUUID();
let interrupted = false;
const server = createServer(async (request, response) => {
  try {
    assert.equal(request.url, "/chat/completions");
    const payload = JSON.parse(Buffer.concat(await Array.fromAsync(request)));
    assert.equal(payload.model, "netcatty-fixture");
    assert.equal(payload.stream, true);
    assert.equal(payload.tools?.length ?? 0, 0);
    const prompts = payload.messages.filter(({ role }) => role === "user").map(({ content }) => {
      const text = typeof content === "string" ? content : content.filter(({ type }) => type === "text").map(({ text }) => text).join("");
      return text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>\s*/g, "")
        .trim().replace(/^<user_query>([\s\S]*)<\/user_query>$/, "$1");
    });
    const turn = observed.push(prompts.filter(Boolean));
    response.writeHead(200, { "Content-Type": "text/event-stream" });
    const send = (delta, finish_reason = null, usage) => response.write(`data: ${JSON.stringify({
      id: `chatcmpl_fixture_${turn}`, object: "chat.completion.chunk", created: 1, model: payload.model,
      choices: [{ index: 0, delta, finish_reason }], usage,
    })}\n\n`);
    send({ role: "assistant", content: "" });
    if (turn === 3) {
      response.once("close", () => { interrupted = true; });
      send({ content: "Fixture pending." });
      return;
    }
    send({ content: "Fixture " });
    send({ content: `answer ${turn}.` });
    send({}, "stop", { prompt_tokens: 7, completion_tokens: 4, total_tokens: 11 });
    response.end("data: [DONE]\n\n");
  } catch (failure) {
    failures.push(failure);
    if (!response.headersSent) response.writeHead(400, { "Content-Type": "application/json" });
    response.end('{"error":{"message":"Invalid loopback fixture request"}}');
  }
});

try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const env = Object.fromEntries(["SystemRoot", "SystemDrive", "WINDIR", "Path", "PATH", "COMSPEC", "PATHEXT"]
    .filter((key) => process.env[key]).map((key) => [key, process.env[key]]));
  Object.assign(env, {
    HOME: scratch, USERPROFILE: scratch, APPDATA: scratch, LOCALAPPDATA: scratch, TEMP: scratch, TMP: scratch,
    NETCATTY_TEST_CODEBUDDY_BINARY: cli, NETCATTY_TEST_CODEBUDDY_MEMORY_ID: memoryId, NETCATTY_TEST_CODEBUDDY_DISK_ID: diskId,
    CODEBUDDY_BASE_URL: `http://127.0.0.1:${server.address().port}`, CODEBUDDY_API_KEY: "netcatty-loopback-fixture",
    CODEBUDDY_MODEL: "netcatty-fixture", CODEBUDDY_BIG_SLOW_MODEL: "netcatty-fixture", CODEBUDDY_SMALL_FAST_MODEL: "netcatty-fixture",
    HTTP_PROXY: "http://127.0.0.1:1", HTTPS_PROXY: "http://127.0.0.1:1", ALL_PROXY: "http://127.0.0.1:1", NO_PROXY: "127.0.0.1",
  });
  const testPath = `ai_cli_discovery::codex_app_server::turns::codebuddy::tests::${testName}`;
  const test = spawn(testExe, ["--exact", testPath, "--ignored"], { cwd: repo, env, stdio: "inherit", windowsHide: true });
  const deadline = setTimeout(() => test.kill(), 65000);
  let exitCode;
  try {
    [exitCode] = await once(test, "exit");
  } finally {
    clearTimeout(deadline);
  }
  assert.deepEqual(failures, []);
  assert.equal(exitCode, 0);
  assert.equal(observed.length, 6);
  assert.deepEqual(observed.slice(0, 3), [
    ["Memory turn 1"], ["Memory turn 1", "Memory turn 2"], ["Memory turn 1", "Memory turn 2", "Interrupt turn"],
  ]);
  assert.deepEqual(observed[3].slice(0, 2), ["Memory turn 1", "Memory turn 2"]);
  assert.equal(observed[3].at(-1), "Continue after interrupt");
  assert.deepEqual(observed.slice(4), [["Saved turn 5"], ["Saved turn 5", "Saved turn 6"]]);
  for (let check = 0; !interrupted && check < 20; check++) await delay(50);
  assert(interrupted, "CodeBuddy did not close the interrupted request");
  const files = await readdir(scratch, { recursive: true });
  assert(!files.some((file) => basename(file) === `${memoryId}.jsonl`));
  assert(files.some((file) => basename(file) === `${diskId}.jsonl`));
  console.log("CodeBuddy streamed two in-memory turns, interrupted and continued, and resumed a saved conversation in a new process.");
} finally {
  server.closeAllConnections();
  server.close();
  assert.equal(dirname(scratch), resolve(tmpdir()));
  assert(basename(scratch).startsWith("netcatty-codebuddy-chat-"));
  await rm(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
}
