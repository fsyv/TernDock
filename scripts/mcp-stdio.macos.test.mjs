import assert from "node:assert/strict";
import process from "node:process";
import test from "node:test";
import { exchange } from "./check-macos-mcp.mjs";

const requests = [{ method: "initialize" }, { method: "tools/list" }, { method: "tools/call" }];
const probe = (script, timeout = 5000) => exchange(process.execPath, ["-e", script], requests, timeout);

test("the macOS MCP probe keeps stdin open through the final asynchronous reply", async () => {
  const replies = await probe(`
    const lines = require("node:readline").createInterface({ input: process.stdin });
    let busy = false;
    lines.on("line", line => {
      if (busy) process.exit(2);
      const { id, method } = JSON.parse(line);
      busy = true;
      setTimeout(() => {
        busy = false;
        console.log(JSON.stringify({ jsonrpc: "2.0", id, result: method }));
      }, 20);
    });
    lines.on("close", () => process.exit(busy ? 3 : 0));
  `);
  assert.deepEqual(replies.map(reply => reply.result), requests.map(request => request.method));
});

test("a failed sampling check shuts down the launcher before issuing more calls", async () => {
  const seen = [];
  const script = `
    const lines = require("node:readline").createInterface({ input: process.stdin });
    lines.on("line", line => {
      const { id } = JSON.parse(line);
      console.log(JSON.stringify({ jsonrpc: "2.0", id, result: "ok" }));
    });
  `;
  await assert.rejects(exchange(process.execPath, ["-e", script], requests, 5000, async reply => {
    await Promise.resolve();
    seen.push(reply.id);
    if (reply.id === 1) throw new Error("sample target changed");
  }), /target changed/);
  assert.deepEqual(seen, [0, 1]);
});

test("the macOS MCP probe rejects stale, incomplete and stalled replies", async () => {
  await assert.rejects(probe('console.log(JSON.stringify({ jsonrpc: "2.0", id: 1 }));'), /sequence/);
  await assert.rejects(probe('process.stdin.once("data", () => process.exit(0));'), /Missing stdio reply/);
  await assert.rejects(probe('process.stdin.resume();', 500), /did not exit cleanly/);
});
