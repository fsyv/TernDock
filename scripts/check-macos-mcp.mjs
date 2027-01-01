// Exercise installed stdio launchers, or launch a separate debug bundle with --smoke.
// Never print service output: errors may contain credentials or host metadata.
import { spawn, spawnSync } from "node:child_process";
import console from "node:console";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, lstatSync, readFileSync } from "node:fs";
import { request } from "node:http";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { performance } from "node:perf_hooks";
import { frameSelector, frameTarget, isDesktopView, measureFrame, statsSelector, streamSampler } from "./macos-mcp-frame.mjs";

function check(condition, message) {
  if (!condition) throw new Error(message);
}

const [app, option, file, ...extra] = process.argv.slice(2);
const frameCheck = option === "--live" && frameSelector(extra);
const statsCheck = option === "--live" && statsSelector(extra);
const binary = app && resolve(app, "Contents/MacOS/terndock");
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

// The desktop launcher cancels in-flight HTTP requests when stdin closes.
// Wait for each corresponding reply, including the last one, before EOF.
export async function exchange(executable, args, commands, timeout = 15_000, onReply) {
  const child = spawn(executable, args, {
    stdio: ["pipe", "pipe", "ignore"], timeout, killSignal: "SIGKILL", windowsHide: true,
  });
  const closed = new Promise(resolve => child.once("close", resolve));
  let failed = false;
  child.on("error", () => { failed = true; });
  child.stdin.on("error", () => { failed = true; });
  let bytes = 0;
  child.stdout.on("data", chunk => {
    bytes += chunk.length;
    if (bytes > 8 * 1024 * 1024) {
      failed = true;
      child.kill("SIGKILL");
    }
  });
  const replies = [];
  const sendNext = () => {
    const id = replies.length;
    if (id === commands.length) child.stdin.end();
    else child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, ...commands[id] }) + "\n");
  };
  try {
    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
    sendNext();
    for await (const line of lines) {
      const reply = decode(line);
      check(replies.length < commands.length && reply?.jsonrpc === "2.0" && reply.id === replies.length,
        "Invalid stdio reply sequence");
      replies.push(reply);
      if (onReply) await onReply(reply);
      sendNext();
    }
    check(await closed === 0 && !failed, "The native MCP launcher did not exit cleanly");
    check(replies.length === commands.length, "Missing stdio reply");
    return replies;
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    await closed;
  }
}

async function run(mode, path, commands, timeout, onReply) {
  const replies = await exchange(binary, [mode, path], commands, timeout, onReply);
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

async function checkLive(path, childPid) {
  const stat = lstatSync(path);
  check(stat.isFile() && stat.uid === process.getuid() && !(stat.mode & 0o077) && stat.size <= 65536,
    "MCP discovery file must be private to the current user");
  const { host, port, pid, permissionMode } = decode(readFileSync(path, "utf8"));
  if (childPid) {
    check(pid === childPid, "MCP discovery belongs to a different process");
    check(permissionMode === "observer", "MCP smoke service lost its observer policy");
  }
  check(host === "127.0.0.1" && Number.isInteger(port) && port > 0 && port <= 65535, "Invalid local MCP endpoint");
  check(await unauthenticatedStatus(port) === 401, "Unauthenticated MCP request was not rejected");
  check(await unauthenticatedStatus(port, { Origin: "https://example.invalid" }) === 403,
    "Browser-origin MCP request was not rejected");
  const commands = [initialize, list, call("get_environment")];
  const full = await run("--external-mcp-stdio", path, childPid ? [...commands, call("session_reconnect")] : commands);
  if (childPid) check(full.replies[3].error?.message?.includes("Observer"), "Observer mode was not enforced");
  check(["terminal_execute", "terminal_read_context", "sftp_list", "session_recover"].every(name => full.tools.includes(name)),
    "Expected full MCP tool catalog");
  const sessions = environment(full.replies[2], "netcatty-terminal");
  const visible = environment((await run(desktop, path, commands)).replies[2], "terndock-desktop");
  if (childPid) check(!sessions.length && !visible.length, "Isolated smoke profile must start without sessions");
  check(visible.every(isDesktopView),
    "Desktop profile listed a disconnected or non-graphical session");
  console.log("Passed local MCP authentication, Origin check and enumeration.", sessions.length, "sessions,", visible.length, "desktops.");
  if (statsCheck) {
    const sample = streamSampler(visible, statsCheck);
    const rows = [];
    // Reuse one launcher so process startup does not perturb every sample.
    const reads = Array(statsCheck.count).fill(call("get_environment"));
    let start;
    await run(desktop, path, [initialize, list, ...reads], 15_000 + reads.length * 1500, async reply => {
      if (reply.id < 2) return;
      const now = performance.now();
      start ??= now;
      rows.push(sample(environment(reply, "terndock-desktop"), now - start));
      if (rows.length < reads.length) await delay(1000);
    });
    console.log(JSON.stringify({ samples: rows }));
    check(rows.some(row => row.status === "sample"), "No fresh stream statistics were available");
  }
  if (frameCheck) {
    const target = frameTarget(visible, frameCheck.protocol, frameCheck.hostname, frameCheck.kind);
    const read = call("remote_desktop_read_screen", { sessionId: target.sessionId, quality: "high" });
    const reply = (await run(desktop, path, [initialize, list, read], 130_000)).replies[2];
    check(!reply.error && !reply.result?.isError, "Screen read failed or was denied");
    const [metadata, image] = reply.result?.content ?? [];
    const result = measureFrame(target, decode(metadata?.text), image);
    console.log("Remote frame sample", result);
    check(result.maxGray !== 0, "The sampled frame is all black. Check the capture source before sending input.");
  }
}

async function checkSmokeActivity(path, since) {
  // Only inspect the dedicated smoke profile, never the user's log.
  const file = join(dirname(path), "activity.jsonl");
  for (let attempt = 0; attempt < 50; attempt++) {
    if (existsSync(file)) {
      const stat = lstatSync(file);
      check(stat.isFile() && stat.uid === process.getuid() && (stat.mode & 0o777) === 0o600 && stat.size <= 256 * 1024,
        "Unsafe smoke MCP activity file");
      const text = readFileSync(file, "utf8");
      if (text.endsWith("\n")) {
        const entry = decode(text.trimEnd().split("\n").at(-1));
        if (entry.at >= since && entry.tool === "get_environment" && entry.status === "returned") {
          check(Object.keys(entry).sort().join(",") === "at,durationMs,mode,status,tool" && entry.mode === "observer",
            "Unexpected MCP activity fields");
          console.log("Passed private, metadata-only MCP activity recording.");
          return;
        }
      }
    }
    await delay(50);
  }
  throw new Error("Missing MCP activity record for the smoke session");
}

async function smoke() {
  const id = spawnSync("/usr/bin/plutil", [
    "-extract", "CFBundleIdentifier", "raw", "-o", "-", resolve(app, "Contents/Info.plist"),
  ], { encoding: "utf8" });
  check(id.status === 0 && id.stdout.trim() === "app.terndock.smoke", "Use the isolated macOS debug smoke app");
  const path = join(homedir(), "Library/Application Support/app.terndock.smoke/external-mcp/discovery.json");
  check(!existsSync(path), "An existing smoke discovery file is present. Close the other test instance first.");
  const child = spawn(binary, [], {
    env: { ...process.env, TERNDOCK_MACOS_SMOKE: "mcp" },
    stdio: ["pipe", "ignore", "pipe"], timeout: 90_000, killSignal: "SIGKILL",
  });
  const closed = once(child, "close");
  let checked = false;
  let stopped = false;
  try {
    for await (const line of createInterface({ input: child.stderr })) {
      if (line === "TERNDOCK_MACOS_MCP_READY") {
        const since = Date.now();
        await checkLive(path, child.pid);
        await checkSmokeActivity(path, since);
        checked = true;
        child.stdin.end("1");
      } else if (line === "TERNDOCK_MACOS_MCP_STOPPED") {
        stopped = true;
      } else if (/^Minimized input clock: 256 native delays in \d+ms$/.test(line)) {
        console.log(line);
      } else if (line.startsWith("TernDock MCP smoke failed:")) {
        throw new Error(line);
      }
    }
  } finally {
    if (!child.stdin.writableEnded) child.stdin.end();
    await closed;
  }
  check(checked && stopped && child.exitCode === 0 && !existsSync(path), "MCP smoke app failed to start or stop cleanly");
  console.log("Passed isolated activation changes, minimized observer service and shutdown cleanup.");
}

if (process.argv[1] && resolve(process.argv[1]) === import.meta.filename) {
  check(app && (!extra.length || frameCheck || statsCheck) && (option === undefined || (option === "--smoke" && !file) || (option === "--live" && file)),
    "Usage: node scripts/check-macos-mcp.mjs /path/to/TernDock.app [--smoke | --live /path/to/discovery.json [--frame rdp|vnc|sunshine|td-remote hostname [kind] | --stats count sunshine|td-remote hostname [kind]]]");
  const absent = join(resolve(app), "Contents", randomUUID(), "discovery.json");
  const { replies } = await run(desktop, absent, [
    initialize, list, call("get_environment"), call("terminal_read_context"),
    call("remote_desktop_act", { sessionId: "unobserved" }),
  ]);
  check(replies[2].error?.message?.includes("Enable External MCP"), "Missing service was not reported");
  check(replies[3].error?.message?.includes("only supports remote desktops"), "Desktop profile accepted a terminal tool");
  check(replies[4].error?.message?.includes("read_screen"), "Input was not gated on a fresh observation");
  console.log("Passed offline MCP initialization, desktop-only catalog, scope isolation and input guard.");
  if (option === "--live") await checkLive(file);
  if (option === "--smoke") await smoke();
}
