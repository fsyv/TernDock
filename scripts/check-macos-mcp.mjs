// Exercise the installed stdio launchers. Only --live reads a discovery file.
// Never print service output: errors may contain credentials or host metadata.
import { spawnSync } from "node:child_process";
import console from "node:console";
import { randomUUID } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { request } from "node:http";
import { join, resolve } from "node:path";
import process from "node:process";

function check(condition, message) {
  if (!condition) throw new Error(message);
}

const [app, option, file, ...extra] = process.argv.slice(2);
check(app && !extra.length && (option === undefined || (option === "--live" && file)),
  "Usage: node scripts/check-macos-mcp.mjs /path/to/TernDock.app [--live /path/to/discovery.json]");
const binary = resolve(app, "Contents/MacOS/terndock");
const desktop = "--desktop-mcp-stdio";
const initialize = { method: "initialize", params: { protocolVersion: "2025-11-25" } };
const list = { method: "tools/list" };
const call = (name, args = {}) => ({ method: "tools/call", params: { name, arguments: args } });
const desktopTools = ["get_environment", "remote_desktop_act", "remote_desktop_read_screen"];

function decode(text) {
  try {
    return JSON.parse(text);
  } catch {
    throw new Error("The MCP payload was invalid JSON");
  }
}

function run(mode, path, commands) {
  const input = commands.map((command, id) => JSON.stringify({ jsonrpc: "2.0", id, ...command })).join("\n") + "\n";
  const result = spawnSync(binary, [mode, path], {
    input, encoding: "utf8", timeout: 15_000, killSignal: "SIGKILL", maxBuffer: 8 * 1024 * 1024,
  });
  check(!result.error && result.status === 0, "The native MCP launcher did not exit cleanly");
  const replies = result.stdout.trim().split(/\r?\n/).map(decode);
  check(replies.length === commands.length &&
    replies.every((reply, i) => reply?.jsonrpc === "2.0" && reply.id === i), "Invalid stdio reply sequence");
  check(replies[0].result?.serverInfo?.name === "terndock", "Unexpected MCP identity");
  check(Array.isArray(replies[1].result?.tools), "Missing MCP tools");
  const tools = replies[1].result.tools.map(tool => tool.name);
  check(desktopTools.every(name => tools.includes(name)), "Missing standard desktop tools");
  if (mode === desktop) check(tools.length === desktopTools.length, "Unexpected desktop-only tools");
  return { replies, tools };
}

function unauthenticatedStatus(port, headers = {}) {
  return new Promise((resolveStatus, reject) => {
    const req = request({
      host: "127.0.0.1", port, path: "/mcp", method: "POST", agent: false,
      headers: { "Content-Type": "application/json", ...headers },
    }, (res) => {
      res.resume();
      resolveStatus(res.statusCode);
    });
    req.on("error", () => reject(new Error("MCP loopback request failed")));
    req.setTimeout(5_000, () => req.destroy());
    req.end(JSON.stringify({ jsonrpc: "2.0", id: 0, method: "ping" }));
  });
}

function environment(reply, expected) {
  check(typeof reply.result?.content?.[0]?.text === "string", "MCP environment request failed");
  const data = decode(reply.result.content[0].text);
  check(data?.environment === expected && Array.isArray(data.hosts) && data.hostCount === data.hosts.length,
    "Unexpected MCP environment");
  return data.hosts;
}

const absent = join(resolve(app), "Contents", randomUUID(), "discovery.json");
const { replies } = run(desktop, absent, [
  initialize, list, call("get_environment"), call("terminal_read_context"),
  call("remote_desktop_act", { sessionId: "unobserved" }),
]);
check(replies[2].error?.message?.includes("Enable External MCP"), "Missing service was not reported");
check(replies[3].error?.message?.includes("only supports remote desktops"), "Desktop profile accepted a terminal tool");
check(replies[4].error?.message?.includes("read_screen"), "Input was not gated on a fresh observation");
console.log("Passed offline MCP initialization, desktop-only catalog, scope isolation and input guard.");

if (option === "--live") {
  const stat = lstatSync(file);
  check(stat.isFile() && stat.uid === process.getuid() && !(stat.mode & 0o077) && stat.size <= 65536,
    "MCP discovery file must be private to the current user");
  const { host, port } = decode(readFileSync(file, "utf8"));
  check(host === "127.0.0.1" && Number.isInteger(port) && port > 0 && port <= 65535, "Invalid local MCP endpoint");
  check(await unauthenticatedStatus(port) === 401, "Unauthenticated MCP request was not rejected");
  check(await unauthenticatedStatus(port, { Origin: "https://example.invalid" }) === 403,
    "Browser-origin MCP request was not rejected");
  const commands = [initialize, list, call("get_environment")];
  const full = run("--external-mcp-stdio", file, commands);
  check(["terminal_execute", "terminal_read_context", "sftp_list", "session_recover"].every(name => full.tools.includes(name)),
    "Expected full MCP tool catalog");
  const sessions = environment(full.replies[2], "netcatty-terminal");
  const visible = environment(run(desktop, file, commands).replies[2], "terndock-desktop");
  check(visible.every(view => view.connected && ["rdp", "vnc", "sunshine"].includes(view.protocol)),
    "Desktop profile listed a disconnected or non-graphical session");
  console.log("Passed local MCP authentication, Origin check and enumeration.", sessions.length, "sessions,", visible.length, "desktops.");
}
