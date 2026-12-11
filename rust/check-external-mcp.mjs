import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access } from "node:fs/promises";
import { createServer } from "node:net";
import path from "node:path";
import { createInterface } from "node:readline";

const rpc = (id, method, params = {}) => ({ jsonrpc: "2.0", id, method, params });

export async function checkExternalMcp(evaluate, eventually) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const request = (status, message, override = {}) => fetch(status.http.url, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: "Bearer " + status.http.bearerToken, ...override },
    body: JSON.stringify(message),
  });
  const portProbe = createServer();
  portProbe.listen(0, "127.0.0.1");
  await once(portProbe, "listening");
  const port = portProbe.address().port;
  await new Promise((resolve) => portProbe.close(resolve));
  await invoke("externalMcpSetConfig", { httpEnabled: true, httpPort: port });
  const status = await invoke("externalMcpSetEnabled", true);
  assert.equal(status.ok, true, status.error);
  assert.equal(status.http.listening, true, status.http.error);
  assert.equal(status.permissionMode, "observer");
  await access(status.launcherPath);
  await access(status.discoveryPath);
  let child;
  try {
    const synced = await invoke("aiMcpUpdateSessions", [
      { sessionId: "mcp-fixture", protocol: "ssh", os: "linux", connected: true,
        hostname: "192.168.0.17", label: "fixture-label", auth: "synthetic-secret" },
      { sessionId: "mcp-disconnected", protocol: "ssh", connected: false },
    ], "__external_mcp__");
    assert.deepEqual(synced, { ok: true });
    assert.equal((await request(status, rpc(1, "ping"), { Authorization: "Bearer " + "0".repeat(64) })).status, 401);
    assert.equal((await request(status, rpc(1, "ping"), { Origin: "https://example.com" })).status, 403);
    const tools = await request(status, rpc(1, "tools/list"));
    assert.deepEqual((await tools.json()).result.tools.map((tool) => tool.name), ["get_environment"]);
    child = spawn(path.join(process.env.SystemRoot, "System32", "cmd.exe"),
      ["/d", "/s", "/c", `""${status.launcherPath}""`],
      { windowsHide: true, windowsVerbatimArguments: true, stdio: ["pipe", "pipe", "inherit"] });
    const lines = createInterface({ input: child.stdout });
    const replies = new Map();
    lines.on("line", (line) => {
      const data = JSON.parse(line);
      replies.set(data.id, data);
    });
    child.stdin.write(JSON.stringify(rpc(2, "initialize", { protocolVersion: "2025-11-25" })) + "\n");
    child.stdin.write(JSON.stringify(rpc(3, "tools/call", { name: "get_environment", arguments: {} })) + "\n");
    const initialized = await eventually(() => replies.get(2), Boolean, "the native External MCP stdio handshake");
    assert.equal(initialized.result.protocolVersion, "2025-11-25");
    const observed = await eventually(() => replies.get(3), Boolean, "the scoped External MCP environment");
    const environment = JSON.parse(observed.result.content[0].text);
    assert.equal(environment.environment, "netcatty-terminal");
    assert.equal(environment.hostCount, 2);
    assert.equal(environment.hosts[0].hostname, "192.168.0.17");
    assert.equal(environment.hosts[0].label, "fixture-label");
    assert.equal(environment.hosts[0].auth, undefined);
    assert.equal(environment.hosts[1].connected, false);
    const protectedState = await invoke("externalMcpSetConfig", {
      redaction: { enabled: true, redactPrivateIps: true, cidrs: [], patterns: ["fixture-label"] },
    });
    assert.equal(protectedState.ok, true, protectedState.error);
    assert.deepEqual(await invoke("aiPrivacyStatus"), { ok: true, enabled: true });
    const redacted = await request(protectedState, rpc(7, "tools/call", { name: "get_environment", arguments: {} }));
    const text = (await redacted.json()).result.content[0].text;
    assert(!text.includes("192.168.0.17") && !text.includes("fixture-label") && !text.includes("synthetic-secret"));
    assert.equal(JSON.parse(text).hosts[0].sessionId, "mcp-fixture");

    const exited = once(child, "exit");
    child.stdin.end();
    assert.deepEqual(await exited, [0, null]);
    const rotated = await invoke("externalMcpSetConfig", { rotateHttpToken: true });
    assert.notEqual(rotated.http.bearerToken, status.http.bearerToken);
    assert.equal((await request(status, rpc(4, "ping"))).status, 401);
    assert.equal((await request(rotated, rpc(4, "ping"))).status, 200);
    assert.equal((await invoke("externalMcpSetConfig", { httpEnabled: false })).http.listening, false);
    const reopened = await invoke("externalMcpSetConfig", { httpEnabled: true });
    assert.equal(reopened.http.listening, true, reopened.http.error);
    assert.equal((await request(reopened, rpc(5, "ping"))).status, 200);
    assert.equal((await invoke("aiPrivacySetConfig", null)).ok, false);
    assert.equal((await invoke("aiPrivacyStatus")).ok, false);
    const invalidated = await request(reopened, rpc(8, "tools/call", { name: "get_environment" }));
    assert.match((await invalidated.json()).error.message, /privacy settings are unavailable/);
  } finally {
    if (child?.exitCode === null) child.kill();
    await invoke("externalMcpSetEnabled", false);
  }
  await assert.rejects(access(status.discoveryPath), { code: "ENOENT" });
  await eventually(() => request(status, rpc(5, "ping")).then(() => false, () => true), Boolean,
    "the stopped External MCP listener");
  console.log("External MCP passed authenticated HTTP, native stdio, scoped environment, token rotation and shutdown.");
}
