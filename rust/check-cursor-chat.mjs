import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";

const fixture = String.raw`
const { appendFileSync } = require("node:fs");
const { join } = require("node:path");
const args = process.argv.slice(2);
const id = "d15fce86-64a0-42f5-bb30-5d9c0895ac40";
const emit = (message) => console.log(JSON.stringify(message));
if (!args.includes("--print") || args[args.indexOf("--mode") + 1] !== "ask"
    || args.includes("--force") || args.includes("--approve-mcps") || process.env.CURSOR_API_KEY) {
  emit({ type: "error", message: "Unexpected fixture launch" });
  process.exit(1);
}
const prompt = args[args.indexOf("--") + 1];
appendFileSync(join(__dirname, "turns.jsonl"), JSON.stringify({ args, pid: process.pid, cwd: process.cwd() }) + "\n");
const assistant = (text, more) => emit({ type: "assistant", message: { content: [{ type: "text", text }] }, ...more });
emit({ type: "system", subtype: "init", session_id: id });
if (prompt === "Wait") {
  assistant("Waiting", { timestamp_ms: 1 });
  setInterval(() => {}, 1000);
} else if (args.includes("--resume=" + id)) {
  assistant("续聊正文", {});
  emit({ type: "result", subtype: "success", session_id: id });
} else {
  emit({ type: "thinking", subtype: "delta", text: "思考中" });
  emit({ type: "thinking", subtype: "completed" });
  assistant("第一", { timestamp_ms: 1 });
  assistant("轮", { timestamp_ms: 2 });
  assistant("重复消息", { timestamp_ms: 3, model_call_id: "full-message" });
  assistant("第一轮", {});
  emit({ type: "result", subtype: "success", session_id: id });
}
`;

export async function checkCursorChat(evaluate, eventually, profile) {
  const folder = path.join(profile, "cursor-chat");
  await mkdir(folder);
  const command = path.join(folder, "cursor-agent.cmd");
  const script = path.join(folder, "index.js");
  await writeFile(script, fixture);
  await writeFile(command, `@"${process.execPath}" "${script}" %*\r\n`);
  const identity = "d15fce86-64a0-42f5-bb30-5d9c0895ac40";
  const chat = "cursor-observer-fixture";
  const agentEnv = { NETCATTY_CURSOR_AUTH_MODE: "cli-login", HOME: folder, USERPROFILE: folder };
  const records = async () => (await readFile(path.join(folder, "turns.jsonl"), "utf8")).trim().split("\n").map(JSON.parse);
  const start = (id, prompt, previous, mode = "observer") => evaluate(`(async () => {
    const api = window.netcatty;
    const requestId = ${JSON.stringify(id)};
    const state = window.cursorTurn = { events: [], done: false, error: null };
    const off = [api.onAiSdkAgentEvent(requestId, value => state.events.push(value)),
      api.onAiSdkAgentDone(requestId, () => { state.done = true; off.forEach(fn => fn()); }),
      api.onAiSdkAgentError(requestId, value => { state.error = value; off.forEach(fn => fn()); })];
    return api.aiSdkAgentStream(requestId, ...${JSON.stringify([chat, "cursor", prompt, folder, null,
      "fixture-model/high", previous, [], [], null, null, null, agentEnv, command, null, mode, null, false, false])});
  })()`);
  const read = () => evaluate("window.cursorTurn");
  const waitEnd = (label) => eventually(read, (state) => state.done || state.error, label);
  const text = (events) => events.filter((event) => event.type === "text-delta").map((event) => event.textDelta).join("");
  const first = await start("cursor-first", "First");
  assert.equal(first.ok, true, first.error);
  const result = await waitEnd("the first Cursor turn");
  assert.equal(result.error, null, result.error);
  assert.equal(text(result.events), "第一轮");
  assert.deepEqual(result.events.filter((event) => event.type.startsWith("reasoning")).map((event) => event.type),
    ["reasoning-delta", "reasoning-end"]);
  const session = result.events.find((event) => event.type === "session-id");
  assert.equal(session.sessionId, identity);
  assert.equal(session.authMode, "cli-login");
  assert.equal(session.cliMode, "ask");
  assert((await records())[0].args.includes("--model=fixture-model?effort=high"));

  const second = await start("cursor-second", "Continue", identity);
  assert.equal(second.ok, true, second.error);
  const resumed = await waitEnd("the resumed Cursor turn");
  assert.equal(resumed.error, null, resumed.error);
  assert.equal(text(resumed.events), "续聊正文");
  assert((await records())[1].args.includes("--resume=" + identity));

  assert.equal((await start("cursor-hold", "Wait", identity)).ok, true);
  await eventually(read, ({ events }) => text(events) === "Waiting", "the active Cursor process");
  const { pid } = (await records()).at(-1);
  await evaluate(`window.netcatty.aiSdkAgentCancel("cursor-hold", "${chat}")`);
  await waitEnd("the cancelled Cursor turn");
  await eventually(() => {
    try { process.kill(pid, 0); return false; } catch (error) { return error.code === "ESRCH"; }
  }, Boolean, "Cursor process exit after cancellation");
  assert.equal((await start("cursor-confirm", "Blocked", identity, "confirm")).ok, true);
  assert.match((await waitEnd("the Cursor mode check")).error, /Observer mode/);
  assert.equal((await records()).length, 3);
  console.log("Cursor CLI Observer streamed text and reasoning, resumed the session and stopped its Windows process.");
}
