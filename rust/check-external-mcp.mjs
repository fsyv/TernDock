import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { access, mkdir, readFile, writeFile } from "node:fs/promises";
import { request as httpRequest } from "node:http";
import { createServer } from "node:net";
import path from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";

const rpc = (id, method, params = {}) => ({ jsonrpc: "2.0", id, method, params });

// WebView2's document.hidden does not prove that the native parent minimized.
// Target just this debug fixture's random title. SW_SHOWNOACTIVATE restores the
// window without stealing the operator's foreground window or sending input.
export async function checkMinimizedFixture(title, restore = false) {
  const script = `
    $ErrorActionPreference = 'Stop'
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class RdpFixture {
  // PowerShell coerces $null to the empty string for a string parameter.
  // Pass a real null pointer to allow any native class for the random title.
  [DllImport("user32", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(IntPtr cls, string title);
  [DllImport("user32")] public static extern bool IsIconic(IntPtr hwnd);
  [DllImport("user32")] public static extern bool ShowWindowAsync(IntPtr hwnd, int mode);
}
'@
    $handle = [RdpFixture]::FindWindow([IntPtr]::Zero, $env:TD_MCP_FIXTURE_TITLE)
    if ($handle -eq [IntPtr]::Zero) { throw 'Missing RDP test window' }
    if (-not [RdpFixture]::IsIconic($handle)) {
      [Console]::Out.WriteLine('not-minimized')
      exit 0
    }
    if ($env:TD_MCP_RESTORE -eq '1') {
      [void][RdpFixture]::ShowWindowAsync($handle, 4)
      for ($i=0; $i -lt 50 -and [RdpFixture]::IsIconic($handle); $i++) { Start-Sleep -Milliseconds 50 }
      if ([RdpFixture]::IsIconic($handle)) { throw 'RDP test window did not restore' }
    }
    [Console]::Out.WriteLine('verified')`;
  const { stdout } = await promisify(execFile)("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64"),
  ], {
    windowsHide: true, timeout: 10000,
    env: { ...process.env, TD_MCP_FIXTURE_TITLE: title, TD_MCP_RESTORE: restore ? "1" : "0" },
  });
  assert.equal(stdout.trim(), "verified", "RDP test window did not remain minimized");
}

async function checkBackgroundMcpRdp({ evaluate, invoke, sessionId, tool, act, endurance }) {
  // Only the dedicated debug fixture runs this. Its shell is an isolated navy
  // xterm. Change its background with the actual MCP type action and decode the
  // returned image, not the local window, the live canvas or a success receipt.
  const id = JSON.stringify(sessionId);
  const tab = `document.querySelector('[data-tab-id="' + CSS.escape(${id}) + '"]')`;
  const inactive = `!!document.querySelector('[data-section="terminal-split-pane"][inert][data-session-id="'
    + CSS.escape(${id}) + '"] textarea[aria-label="RDP keyboard input"]')`;
  assert.equal(await evaluate(`${tab}?.textContent.includes('Netcatty RDP Fixture')`), true);
  const title = "TernDock xrdp " + randomUUID();
  const palette = async (image) => {
    assert.equal(image?.type, "image", "missing external MCP screenshot");
    return evaluate(`(async () => {
      const bytes = Uint8Array.from(atob(${JSON.stringify(image.data)}), ch => ch.charCodeAt(0));
      const bitmap = await createImageBitmap(new Blob([bytes], {type:${JSON.stringify(image.mimeType)}}));
      const canvas = document.createElement('canvas');
      canvas.width = 48; canvas.height = 32;
      const ctx = canvas.getContext('2d');
      ctx.drawImage(bitmap, 0, 0, 48, 32);
      bitmap.close();
      const data = ctx.getImageData(0, 0, 48, 32).data;
      let red = 0, blue = 0;
      for (let i = 0; i < data.length; i += 4) {
        if (data[i] > Math.max(data[i+1], data[i+2]) + 55) red++;
        if (data[i+2] > Math.max(data[i], data[i+1]) + 55) blue++;
      }
      return { red, blue };
    })()`);
  };
  const read = async () => {
    const response = await tool({ sessionId });
    assert.equal(response.error, undefined, response.error?.message);
    return palette(response.result.content[1]);
  };
  const type = async (text) => {
    const response = await act({ actions: JSON.stringify([{ type: "type", text }]), settleMs: 600 });
    assert.equal(response.error, undefined, response.error?.message);
    const result = JSON.parse(response.result.content[0].text);
    assert.equal(result.ok, true, result.error);
    assert.equal(result.completedActions, 1);
    assert.equal(await evaluate(inactive), true, "MCP brought the RDP tab to the front");
    return palette(response.result.content[1]);
  };
  const before = await read();
  assert.ok(before.blue > 10, "expected the navy xterm");
  const previousTitle = await evaluate("document.title");
  let minimized = false;
  let failed = false;
  try {
    await evaluate(`document.querySelector('[data-tab-id="vault"]').click()`);
    for (let i = 0; i < 40 && !await evaluate(inactive); ++i) await delay(75);
    assert.equal(await evaluate(inactive), true, "RDP tab did not park");
    await invoke("setWindowTitle", title);
    await invoke("windowMinimize");
    minimized = true;
    await checkMinimizedFixture(title);
    const repaint = async () => {
      const changed = await type("tput setab 1\nclear\n");
      assert.ok(changed.red > before.red + 10, "stale post-action frame: " + JSON.stringify({ before, changed }));
      const reread = await read();
      assert.ok(reread.red > before.red + 10, "independent background MCP screenshot missed xterm repaint");
    };
    const start = Date.now();
    let last = start;
    let rounds = 0;
    for (;;) {
      const now = Date.now();
      assert.ok(now >= last && now - last < 60000, "MCP sampling interrupted for a minute or clock changed");
      last = now;
      if (endurance) {
        await endurance.checkSsh(rounds);
        // Check the native window on each sample, not just the parked tab.
        if (rounds) await checkMinimizedFixture(title);
      }
      try {
        await repaint();
      } finally {
        const restored = await type("tput sgr0\nclear\n");
        assert.ok(restored.blue > 10 && restored.red < before.red + 10, "failed to restore navy xterm");
      }
      if (!endurance) break;
      await checkMinimizedFixture(title);
      const elapsedMs = Date.now() - start;
      console.log(JSON.stringify({ fixture: "ssh-sftp-rdp-mcp", rounds: ++rounds, elapsedMs }));
      const remaining = endurance.seconds * 1000 - elapsedMs;
      if (remaining <= 0) break;
      await delay(Math.min(30000, remaining));
    }
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    try {
      // The fixture process is torn down on failure. A second restore check
      // would mask the first failing assertion (e.g. the desktop detached).
      if (minimized && !failed) await checkMinimizedFixture(title, true);
    } finally {
      await invoke("setWindowTitle", previousTitle);
      await evaluate(`${tab}.click()`);
    }
  }
  console.log("MCP typed in an inactive xrdp tab and returned both red and navy xterm frames while the Windows client stayed minimized.");
}

export async function checkExternalMcpDesktop(evaluate, sessionId, endurance, verifyPeer, reconnect) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const probe = createServer();
  probe.listen(0, "127.0.0.1");
  await once(probe, "listening");
  const httpPort = probe.address().port;
  await new Promise((resolve) => probe.close(resolve));
  const setup = await invoke("externalMcpSetConfig", { httpEnabled: true, httpPort,
    mode: "temporary", idleTimeoutMinutes: 1, sessionIdleTimeoutMinutes: 23,
    redaction: { enabled: true, redactPrivateIps: true, cidrs: [], patterns: [] } });
  assert.equal(setup.ok, true, setup.error);
  await invoke("aiMcpSetPermissionMode", "observer");
  const status = await invoke("externalMcpSetEnabled", true);
  assert.equal(status.http.listening, true, status.http.error);
  for (const mode of ["persistent", "temporary"]) {
    const changed = await invoke("externalMcpSetConfig", { mode });
    assert.equal(changed.mode, mode);
    assert.equal(changed.enabled, true);
    assert.equal(changed.idleTimeoutMinutes, 0);
    assert.equal(changed.idleExpiresAt, null);
    assert.equal(changed.sessionIdleTimeoutMinutes, 23);
    assert.equal(changed.port, status.port);
    assert.ok(changed.http.bearerToken === status.http.bearerToken, "Mode switch rotated the live token");
  }
  const tool = async (args, name = "remote_desktop_read_screen") => {
    const response = await fetch(status.http.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + status.http.bearerToken },
      body: JSON.stringify(rpc(41, "tools/call", { name, arguments: args })),
      signal: AbortSignal.timeout(20000),
    });
    return response.json();
  };
  const live = process.argv.includes("--mcp-live-scope");
  const preference = value => evaluate(`(() => {
    const key = "netcatty_ai_external_mcp_enabled_v1";
    localStorage.setItem(key, JSON.stringify(${value}));
    window.dispatchEvent(new CustomEvent("netcatty:ai-state-changed", { detail: {key} }));
  })()`);
  try {
    if (live) {
      // Use the renderer's real session list. Manually granting a session
      // would hide missing registrations and stale detached tabs.
      await preference(true);
      const deadline = Date.now() + 6000;
      let visible;
      do {
        const response = await tool({ desktopOnly: true }, "get_environment");
        assert.equal(response.error, undefined, response.error?.message);
        visible = JSON.parse(response.result.content[0].text).hosts;
        if (visible.some(item => item.sessionId === sessionId && item.protocol === "rdp" && item.connected)
          && (!verifyPeer || visible.some(item => item.sessionId === verifyPeer.originalTab && item.connected))) break;
        await delay(150);
      } while (Date.now() < deadline);
      assert(visible.some(item => item.sessionId === sessionId && item.protocol === "rdp" && item.connected),
        "renderer did not publish " + (verifyPeer ? "the copied desktop" : "the original desktop") +
        " in get_environment, protocols: " + JSON.stringify(visible.map(item => item.protocol)));
      if (verifyPeer) assert.deepEqual(visible.map(item => item.sessionId).sort(), [sessionId, verifyPeer.originalTab].sort());
      console.log("MCP discovered the requested RDP session through the renderer with", visible.length, "visible desktop(s).");
    } else {
      const scope = [{ sessionId, protocol: "rdp", connected: true }, { sessionId: "other-tab", protocol: "local", connected: true }];
      assert.equal((await invoke("aiMcpUpdateSessions", scope, "__external_mcp__")).ok, true);
    }
    assert.match((await tool({ sessionId: "outside-desktop-scope" })).error.message, /remote desktop session in this scope/);
    const result = await tool({ quality: "standard", ...(live ? { sessionId } : {}) });
    assert.equal(result.error, undefined, result.error?.message);
    const [description, image] = result.result.content;
    assert.equal(description.type, "text");
    const metadata = JSON.parse(description.text);
    assert.equal(metadata.sessionId, sessionId);
    assert.equal(metadata.protocol, "rdp");
    assert(metadata.width >= 600 && metadata.height >= 350);
    assert.equal(metadata.base64Data, undefined);
    assert.equal(image.type, "image");
    assert.equal(image.mimeType, metadata.mediaType);
    assert.equal(Buffer.from(image.data, "base64").length, metadata.byteLength);
    console.log("External MCP returned a real scoped RDP screenshot as separate metadata and image content.");
    const act = (args) => tool({sessionId, ...args}, "remote_desktop_act");
    const actions = JSON.stringify([{type:"move", x:500, y:500}, {type:"wait",ms:100}]);
    assert.match((await act({actions})).error.message, /Observer/);
    await invoke("aiMcpSetPermissionMode", "auto");
    assert.match((await act({sessionId:"outside-desktop-scope", actions})).error.message, /remote desktop session in this scope/);
    const invalid = await act({actions:"[]"});
    assert.equal(invalid.result.isError, true);
    assert.equal(JSON.parse(invalid.result.content[0].text).completedActions, 0);
    const moved = await act({actions, grid:"true"});
    assert.equal(moved.error, undefined, moved.error?.message);
    const [receipt, after] = moved.result.content;
    const resultMeta = JSON.parse(receipt.text);
    assert.equal(resultMeta.ok, true, resultMeta.error);
    assert.equal(resultMeta.completedActions, 2);
    assert.equal(resultMeta.sessionId, sessionId);
    assert.equal(resultMeta.capture.sessionId, sessionId);
    assert.equal(after.type, "image");
    assert.equal(Buffer.from(after.data, "base64").length, resultMeta.capture.byteLength);
    const noImage = await act({actions, captureAfter:"false"});
    assert.equal(noImage.result.content.length, 1);
    assert.equal(JSON.parse(noImage.result.content[0].text).ok, true);
    console.log("Scoped RDP input rejected observer/out-of-scope calls and returned a post-action frame.");
    if (verifyPeer) {
      const paint = async red => {
        const text = red ? "tput setab 1\nclear\n" : "tput sgr0\nclear\n";
        const response = await act({ actions: JSON.stringify([{ type: "type", text }]), settleMs: 600 });
        assert.equal(response.error, undefined, response.error?.message);
        const result = JSON.parse(response.result.content[0].text);
        assert.equal(result.ok, true, result.error);
        assert.equal(result.sessionId, sessionId);
        await verifyPeer.checkColor(red);
      };
      try {
        await paint(true);
      } finally {
        await paint(false);
      }
      console.log("Only the copied RDP desktop changed color when MCP typed into its session.");
      if (live) {
        await verifyPeer.close();
        const deadline = Date.now() + 6000;
        let ids;
        do {
          const response = await tool({ desktopOnly: true }, "get_environment");
          assert.equal(response.error, undefined, response.error?.message);
          ids = JSON.parse(response.result.content[0].text).hosts.map(item => item.sessionId);
          if (ids.length === 1 && ids[0] === verifyPeer.originalTab) break;
          await delay(150);
        } while (Date.now() < deadline);
        assert.deepEqual(ids, [verifyPeer.originalTab], "closing the copy must leave only the original desktop in scope");
        assert.match((await tool({ sessionId })).error.message, /remote desktop session in this scope/);
        console.log("Closing the copied window revoked its MCP scope and retained the original.");
      }
    } else if (process.argv.includes("--external-mcp-rdp-only")) {
      if (reconnect) {
        const waitForScope = async connected => {
          for (let i = 0; i < 40; i++) {
            const response = await tool({ desktopOnly: true }, "get_environment");
            assert.equal(response.error, undefined, response.error?.message);
            const { hosts } = JSON.parse(response.result.content[0].text);
            if (hosts.some(h => h.sessionId === sessionId && h.connected) === connected) return;
            await delay(150);
          }
          assert.fail("MCP did not observe the RDP connection state " + connected);
        };
        assert(metadata.connectionId && metadata.captureId);
        await reconnect(async () => {
          await waitForScope(false);
          const stale = await tool({ sessionId });
          assert(stale.error || stale.result?.isError, "Disconnected RDP allowed stale capture");
        });
        await waitForScope(true);
        const restored = await tool({ sessionId });
        assert.equal(restored.error, undefined, restored.error?.message);
        const current = JSON.parse(restored.result.content[0].text);
        assert.equal(current.sessionId, sessionId);
        assert.equal(restored.result.content[1]?.type, "image");
        assert(current.connectionId && current.connectionId !== metadata.connectionId);
        assert(current.captureId && current.captureId !== metadata.captureId);
        console.log("MCP revoked the dropped desktop and captured the replacement connection in the same tab.");
      }
      await checkBackgroundMcpRdp({ evaluate, invoke, sessionId, tool, act, endurance });
    }
  } finally {
    if (live) await preference(false);
    await invoke("externalMcpSetEnabled", false);
    await invoke("aiMcpSetPermissionMode", "observer");
  }
}

const clientFixture = String.raw`
const fs = require("node:fs");
const path = require("node:path");
const [client, ...args] = process.argv.slice(2);
const filename = path.join(__dirname, client + ".json");
const existing = fs.existsSync(filename) ? JSON.parse(fs.readFileSync(filename, "utf8")) : null;
if (args[0] !== "mcp") process.exit(20);
if (args[1] === "list") {
  console.log(JSON.stringify(existing ? [{ name: "netcatty-external", transport: existing }] : []));
} else if (args[1] === "get") {
  if (!existing) {
    console.error("No MCP server found with name: netcatty-external");
    process.exit(1);
  }
  console.log("Scope: User\nCommand: \"" + existing.command + "\"\nEnvironment:");
  for (const [key, value] of Object.entries(existing.env)) console.log("  " + key + "=" + value);
} else if (args[1] === "add") {
  const separator = args.indexOf("--");
  const flag = client === "codex" ? "--env" : "-e";
  const envAt = args.indexOf(flag);
  if (separator < 0 || envAt < 0 || args[separator + 2] || !args.includes("netcatty-external")) process.exit(21);
  const env = {};
  for (let index = envAt; index < separator; index += 2) {
    const variable = args[index + 1];
    const equals = variable?.indexOf("=");
    if (args[index] !== flag || !(equals > 0)) process.exit(21);
    env[variable.slice(0, equals)] = variable.slice(equals + 1);
  }
  fs.writeFileSync(filename, JSON.stringify({type: "stdio", command: args[separator + 1], args: [], env }));
} else if (args[1] === "remove") {
  fs.unlinkSync(filename);
} else process.exit(22);
`;

export async function prepareExternalMcpClients(profile) {
  const home = path.join(profile, "MCP 用户配置");
  const bin = path.join(profile, "mcp-client-bin");
  const roaming = path.join(home, "AppData", "Roaming");
  const local = path.join(home, "AppData", "Local");
  await Promise.all([bin, roaming, local].map((folder) => mkdir(folder, { recursive: true })));
  const script = path.join(bin, "fixture.cjs");
  await writeFile(script, clientFixture);
  for (const client of ["codex", "claude", "grok"]) {
    await writeFile(path.join(bin, client + ".cmd"), `@"${process.execPath}" "${script}" ${client} %*\r\n`);
  }
  return { home, bin, env: { HOME: home, USERPROFILE: home, APPDATA: roaming, LOCALAPPDATA: local, CLAUDE_CONFIG_DIR: path.join(home, ".claude"),
    GROK_HOME: path.join(home, ".grok"), PATH: bin + path.delimiter + process.env.PATH } };
}

async function checkClientSetup(invoke, status, clients) {
  const prompt = await invoke("externalMcpGetUniversalSetupPrompt");
  assert.equal(prompt.ok, true, prompt.error);
  assert(prompt.prompt.includes("netcatty-external") && prompt.prompt.includes("terminal_read_context"));
  assert(prompt.prompt.includes(JSON.stringify(status.launcherPath)) && prompt.prompt.includes(JSON.stringify(status.discoveryPath)));
  const unrelated = { type: "stdio", command: "other-client.exe", args: [], env: {} };
  const conflict = path.join(clients.bin, "grok.json");
  await writeFile(conflict, JSON.stringify(unrelated));
  assert.equal((await invoke("externalMcpGrokAdd")).state, "conflict");
  assert.deepEqual(JSON.parse(await readFile(conflict, "utf8")), unrelated);
  await writeFile(conflict, "null");
  for (const [client, key, skillDir] of [["codex", "Codex", ".agents"], ["claude", "Claude", ".claude"], ["grok", "Grok", ".grok"]]) {
    const before = await invoke(`externalMcp${key}GetStatus`);
    assert.equal(before.state, "not_configured", before.error);
    const result = await invoke(`externalMcp${key}Add`);
    assert.equal(result.state, "configured", `${client} registration: ${JSON.stringify(result)}`);
    assert.equal(result.skillInstalled, true);
    assert.match(await readFile(path.join(clients.home, skillDir, "skills", "netcatty-mcp", "SKILL.md"), "utf8"), /managed-by: netcatty/);
    const config = await readFile(path.join(clients.bin, client + ".json"), "utf8").then(JSON.parse, async (error) => {
      if (client !== "claude" || error.code !== "ENOENT") throw error;
      const persisted = JSON.parse(await readFile(path.join(clients.home, ".claude", ".claude.json"), "utf8"));
      return persisted.mcpServers["netcatty-external"];
    });
    assert.equal(config.command, status.launcherPath);
    assert.deepEqual(config.env, status.launcherEnv);
    assert.equal((await invoke(`externalMcp${key}Add`)).state, "configured");
  }
}

export async function checkExternalMcp(evaluate, eventually, terminalId, clients) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const request = (status, message, override = {}) => new Promise((resolve, reject) => {
    const body = Buffer.from(JSON.stringify(message));
    const pending = httpRequest(status.http.url, {
      agent: false,
      method: "POST",
      headers: { "Content-Type": "application/json", "Content-Length": body.length,
        Authorization: "Bearer " + status.http.bearerToken, ...override },
    }, (reply) => {
      const chunks = [];
      reply.on("data", (chunk) => chunks.push(chunk));
      reply.on("error", reject);
      reply.on("end", () => resolve({ status: reply.statusCode, json: () => JSON.parse(Buffer.concat(chunks)) }));
    });
    pending.on("error", reject);
    pending.setTimeout(25000, () => pending.destroy(new Error("External MCP fixture request timed out")));
    pending.end(body);
  });
  const call = async (status, name, args) => {
    const reply = await request(status, rpc(6, "tools/call", { name, arguments: args }));
    assert.equal(reply.status, 200);
    const body = await reply.json();
    return body.error ? { error: body.error.message } : JSON.parse(body.result.content[0].text);
  };
  const setVaultStorage = (key, value) => evaluate(`((key, newValue) => {
    const oldValue = localStorage.getItem(key);
    if (newValue === null) localStorage.removeItem(key);
    else localStorage.setItem(key, newValue);
    window.dispatchEvent(new StorageEvent('storage', {key, oldValue, newValue, storageArea: localStorage}));
  })(${JSON.stringify(key)}, ${JSON.stringify(value)})`);
  const setHosts = (value) => setVaultStorage('netcatty_hosts_v1', value);
  const setNotes = (value) => setVaultStorage('netcatty_notes_v1', value);
  const previousHosts = await evaluate("localStorage.getItem('netcatty_hosts_v1')");
  const previousNotes = await evaluate("localStorage.getItem('netcatty_notes_v1')");
  const previousSnippets = await evaluate("localStorage.getItem('netcatty_snippets_v1')");
  const previousGroups = await evaluate("localStorage.getItem('netcatty_groups_v1')");
  const fixtureHost = { id: "mcp-vault-host", label: "fixture-label", hostname: "192.168.0.17",
    port: 22, username: "mcp-user", protocol: "ssh", group: "fixture/child", password: "synthetic-secret", notes: "主机说明" };
  const now = Date.now();
  const fixtureNote = { id: "mcp-note-fixture", title: "外部笔记 fixture-label", content: "设🟢定 fixture-label\n",
    linkedHostIds: [fixtureHost.id], createdAt: now, updatedAt: now };
  const portProbe = createServer();
  portProbe.listen(0, "127.0.0.1");
  await once(portProbe, "listening");
  const port = portProbe.address().port;
  await new Promise((resolve) => portProbe.close(resolve));
  await invoke("aiMcpSetPermissionMode", "observer");
  await invoke("externalMcpSetConfig", { httpEnabled: true, httpPort: port,
    redaction: { enabled: false, redactPrivateIps: false, cidrs: [], patterns: [] } });
  const status = await invoke("externalMcpSetEnabled", true);
  assert.equal(status.ok, true, status.error);
  assert.equal(status.http.listening, true, status.http.error);
  assert.equal(status.permissionMode, "observer");
  assert.match(status.discoveryPath, /MCP 用户配置/);
  assert.equal(status.launcherEnv.NETCATTY_EXTERNAL_MCP_DISCOVERY_FILE, status.discoveryPath);
  assert.equal(status.launcherEnv.NETCATTY_EXTERNAL_MCP_STDIO, "1");
  await access(status.launcherPath);
  await access(status.discoveryPath);
  let child;
  try {
    await checkClientSetup(invoke, status, clients);
    const synced = await invoke("aiMcpUpdateSessions", [
      { sessionId: terminalId, protocol: "local", os: "windows", connected: true,
        hostname: "192.168.0.17", label: "fixture-label", auth: "synthetic-secret" },
      { sessionId: "mcp-disconnected", protocol: "ssh", connected: false },
    ], "__external_mcp__");
    assert.deepEqual(synced, { ok: true });
    assert.equal((await request(status, rpc(1, "ping"), { Authorization: "Bearer " + "0".repeat(64) })).status, 401);
    assert.equal((await request(status, rpc(1, "ping"), { Origin: "https://example.com" })).status, 403);
    const tools = await request(status, rpc(1, "tools/list"));
    const catalogFile = process.env.NETCATTY_TEST_MCP_CATALOG ?? new URL("../dist/rust-host/native-mcp-catalog.json", import.meta.url);
    const generated = JSON.parse(await readFile(catalogFile, "utf8"));
    assert.deepEqual((await tools.json()).result.tools, generated.map((tool) => tool.info));
    child = spawn(status.launcherPath, [], {
      windowsHide: true, stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, ...status.launcherEnv },
    });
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
    const terminalQuery = { sessionId: terminalId, range: "viewport", maxLines: 80 };
    const terminal = await call(status, "terminal_read_context", terminalQuery);
    assert.equal(terminal.ok, true, terminal.error);
    assert.equal(terminal.sessionId, terminalId);
    assert.match(terminal.content, /界面输入成功/);
    assert(terminal.returnedLines <= 80);
    assert.match((await call(status, "terminal_read_context", { sessionId: "mcp-unscoped" })).error, /outside.*scope/);
    const terminalTool = async (command, sessionId = terminalId) => {
      const reply = await request(status, rpc(37, "tools/call", { name: "terminal_execute", arguments: { sessionId, command } }));
      assert.equal(reply.status, 200);
      const response = await reply.json();
      return response.error ?? response.result;
    };
    assert.match((await terminalTool("Write-Output 'fixture'")).message, /Observer/);
    await setHosts(JSON.stringify([...(JSON.parse(previousHosts) ?? []), fixtureHost]));
    const listed = await eventually(() => call(status, "vault_hosts_list", { group: "fixture", query: "fixture-label mcp-user" }),
      (result) => result.hosts?.some((host) => host.id === fixtureHost.id), "the original vault to publish the saved host");
    assert.equal(listed.hosts.find((host) => host.id === fixtureHost.id).hostname, fixtureHost.hostname);
    assert(!JSON.stringify(listed).includes("synthetic-secret"));
    const hostDetails = await call(status, "host_get", { hostId: fixtureHost.id });
    assert.equal(hostDetails.host.hostname, fixtureHost.hostname);
    assert(!JSON.stringify(hostDetails).includes("synthetic-secret"));
    assert.equal((await call(status, "host_notes_get", { hostId: fixtureHost.id })).notes, fixtureHost.notes);
    await setNotes(JSON.stringify([...(JSON.parse(previousNotes) ?? []), fixtureNote]));
    const notes = await eventually(() => call(status, "vault_notes_list"),
      (result) => result.notes?.some((note) => note.id === fixtureNote.id), "the original vault to publish the note");
    const summary = notes.notes.find((note) => note.id === fixtureNote.id);
    assert.equal(summary.contentLength, fixtureNote.content.length);
    assert.equal(summary.content, undefined);
    const preview = await call(status, "vault_notes_get", { noteId: fixtureNote.id, maxChars: 2 });
    assert.equal(preview.note.content, "设");
    const continued = await call(status, "vault_notes_get", { noteId: fixtureNote.id, offset: preview.nextOffset,
      maxChars: 2, expectedUpdatedAt: preview.note.updatedAt });
    assert.equal(continued.note.content, "🟢");
    const stale = await call(status, "vault_notes_get", { noteId: fixtureNote.id, expectedUpdatedAt: 1 });
    assert.match(stale.error, /The note changed/);
    const draft = { title: "验收笔记", content: "从原版审批卡保存" };
    assert.match((await call(status, "vault_notes_create", draft)).error, /Observer/);
    await invoke("aiMcpSetPermissionMode", "confirm");
    const review = async (pending, name, allow, exactCommand = null) => {
      pending.catch(() => {});
      const labels = allow ? ["Once", "允许", "允許"] : ["Reject", "拒绝", "拒絕"];
      await eventually(() => evaluate(`(() => {
        const card = document.querySelector('[data-testid="external-mcp-approvals-host"]');
        if (${JSON.stringify(exactCommand)} !== null && !card?.textContent.includes(${JSON.stringify(exactCommand)})) return false;
        const button = [...card?.querySelectorAll('button') ?? []].find(element => ${JSON.stringify(labels)}.includes(element.textContent.trim()));
        button?.click();
        return Boolean(button);
      })()`), Boolean, `the original approval card for ${name}`);
      return pending;
    };
    const approveVault = (name, args, allow = true) => review(call(status, name, args), name, allow);
    assert.match((await terminalTool("Write-Output 'fixture'", "mcp-unscoped")).message, /outside.*scope/);
    const deniedCommand = "Write-Output 'EXTERNAL_MCP_DENIED_COMMAND'";
    const denied = await review(terminalTool(deniedCommand), "terminal_execute", false, deniedCommand);
    assert.equal(denied.isError, true);
    assert.match(denied.content[0].text, /denied/);
    const exact = "Write-Output ('外部' + '终端验收')";
    const executed = await review(terminalTool(exact), "terminal_execute", true, exact);
    assert.equal(executed.isError, undefined, JSON.stringify(executed));
    assert.equal(executed.content[0].text, "外部终端验收\n[exit code: 0]");
    const updatedTerminal = await call(status, "terminal_read_context", terminalQuery);
    assert.match(updatedTerminal.content, /外部终端验收/);
    assert.doesNotMatch(updatedTerminal.content, /__NCMCP_|EXTERNAL_MCP_DENIED_COMMAND/);
    const revoked = "Write-Output 'EXTERNAL_MCP_REVOKED_COMMAND'";
    const pending = request(status, rpc(38, "tools/call", {
      name: "terminal_execute", arguments: { sessionId: terminalId, command: revoked },
    }));
    pending.catch(() => {});
    const reviewIsVisible = () => evaluate(`Boolean(document.querySelector('[data-testid="external-mcp-approvals-host"]')?.textContent.includes(${JSON.stringify(revoked)}))`);
    await eventually(reviewIsVisible, Boolean, "the command awaiting review before switching to Observer");
    await invoke("aiMcpSetPermissionMode", "observer");
    assert.equal((await pending).status, 401);
    await eventually(reviewIsVisible, (visible) => !visible, "the revoked approval card to disappear");
    assert.doesNotMatch((await call(status, "terminal_read_context", terminalQuery)).content, /EXTERNAL_MCP_REVOKED_COMMAND/);
    await invoke("aiMcpSetPermissionMode", "confirm");
    const created = await approveVault("vault_notes_create", draft);
    assert.equal(created.ok, true, created.error);
    const noteId = created.note.id;
    const updated = await approveVault("vault_notes_update", { noteId, content: "保留的改动" });
    assert.equal(updated.ok, true, updated.error);
    assert.equal((await call(status, "vault_notes_get", { noteId })).note.content, "保留的改动");
    assert.match((await approveVault("vault_notes_delete", { noteId }, false)).error, /denied/);
    assert.equal((await call(status, "vault_notes_get", { noteId })).ok, true);
    assert.equal((await approveVault("vault_notes_delete", { noteId })).ok, true);
    assert.equal((await call(status, "vault_notes_get", { noteId })).ok, false);
    if (generated.some(({ info }) => info.name === "vault_hosts_create")) {
      const tools = (name, args) => call(status, name, args);
      await checkVaultEdits(tools, approveVault);
    }
    await invoke("aiMcpSetPermissionMode", "observer");
    const protectedState = await invoke("externalMcpSetConfig", {
      redaction: { enabled: true, redactPrivateIps: true, cidrs: [], patterns: ["fixture-label", "界面输入成功"] },
    });
    assert.equal(protectedState.ok, true, protectedState.error);
    assert.deepEqual(await invoke("aiPrivacyStatus"), { ok: true, enabled: true });
    const redacted = await request(protectedState, rpc(7, "tools/call", { name: "get_environment", arguments: {} }));
    const text = (await redacted.json()).result.content[0].text;
    assert(!text.includes("192.168.0.17") && !text.includes("fixture-label") && !text.includes("synthetic-secret"));
    assert.equal(JSON.parse(text).hosts[0].sessionId, terminalId);
    const privateTerminal = await call(protectedState, "terminal_read_context", terminalQuery);
    assert.equal(privateTerminal.ok, true, privateTerminal.error);
    assert(!privateTerminal.content.includes("界面输入成功"));
    const privateVault = await call(protectedState, "vault_hosts_list", { group: "fixture" });
    assert.equal(privateVault.hosts[0].hostname, JSON.parse(text).hosts[0].hostname);
    assert(!JSON.stringify(privateVault).includes("fixture-label"));
    const matchingAlias = await call(protectedState, "vault_hosts_list", { query: privateVault.hosts[0].label });
    assert.equal(matchingAlias.hosts[0].id, fixtureHost.id);
    const privateNote = await call(protectedState, "vault_notes_get", { noteId: fixtureNote.id });
    assert.equal(privateNote.ok, true, privateNote.error);
    assert(!JSON.stringify(privateNote).includes("fixture-label"));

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
    await setHosts(previousHosts);
    await setNotes(previousNotes);
    await setVaultStorage('netcatty_snippets_v1', previousSnippets);
    await setVaultStorage('netcatty_groups_v1', previousGroups);
  }
  await assert.rejects(access(status.discoveryPath), { code: "ENOENT" });
  await eventually(() => request(status, rpc(5, "ping")).then(() => false, () => true), Boolean,
    "the stopped External MCP listener");
  console.log("External MCP passed authenticated HTTP and stdio, scoped xterm and vault reads, privacy, token rotation and shutdown.");
}

async function checkVaultEdits(call, approve) {
  const draft = { label: "测试主机", hostname: "vault-fixture.invalid", username: "vault", protocol: "ssh" };
  const created = await approve("vault_hosts_create", { hosts: JSON.stringify([draft]) });
  assert.equal(created.ok, true, created.error);
  assert.equal(created.addedCount, 1);
  const hostId = created.previewHosts[0].id;
  const changed = await approve("vault_hosts_update", { hostId, label: "测试主机修改", port: 2200 });
  assert.equal(changed.host?.label, "测试主机修改", changed.error);
  assert.equal(changed.host?.port, 2200);
  const source = "Host netcatty-import-fixture\n  HostName vault-import.invalid\n  User imported\n  Port 2222\n";
  const imported = await approve("vault_hosts_import", { text: source, format: "ssh_config", dryRun: "true" });
  assert.equal(imported.ok, true, imported.error);
  assert.equal(imported.dryRun, true);
  assert.equal(imported.previewHosts[0].hostname, "vault-import.invalid");
  assert.equal((await call("vault_hosts_list", { query: "vault-import.invalid" })).hosts.length, 0);
  const committed = await approve("vault_hosts_import", { text: source, format: "ssh_config" });
  assert.equal(committed.addedCount, 1, committed.error);
  const importedHost = (await call("vault_hosts_list", { query: "vault-import.invalid" })).hosts[0];
  assert(importedHost?.id);
  assert.equal((await approve("vault_hosts_delete", { hostId: importedHost.id })).ok, true);

  const snippet = await approve("snippets_create", { label: "测试片段", content: "echo fixture" });
  assert.equal(snippet.ok, true, snippet.error);
  const snippetId = snippet.snippet.id;
  const updated = await approve("snippets_update", { snippetId, content: "echo changed" });
  assert.equal(updated.snippet?.command, "echo changed", updated.error);
  assert.equal((await approve("snippets_delete", { snippetId })).ok, true);
  const script = await approve("scripts_create", { label: "测试脚本", content: "return 42;", trigger: "onConnect" });
  assert.equal(script.ok, true, script.error);
  const scriptId = script.script.id;
  const scriptUpdate = await approve("scripts_update", { scriptId, content: "return 43;" });
  assert.equal(scriptUpdate.script?.command, "return 43;", scriptUpdate.error);
  const targeted = await approve("scripts_targets_set", { scriptId, targets: JSON.stringify([hostId]) });
  assert.equal(targeted.ok, true, targeted.error);
  const attached = await approve("host_connect_scripts_set", { hostId, scriptIds: JSON.stringify([scriptId]) });
  assert.deepEqual(attached.connectScriptIds, [scriptId], attached.error);
  assert.equal((await call("scripts_reference", {})).ok, true);
  assert.equal((await approve("scripts_delete", { scriptId })).ok, true);
  assert.equal((await approve("vault_hosts_delete", { hostId })).ok, true);
  console.log("External MCP used original approval cards for Vault host create, edit and import, saved snippets and script targets.");
}

export async function checkExternalMcpSftp(evaluate, eventually, sessionId, profile) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  assert.deepEqual(await invoke("setExternalMcpApprovalAlertMode", { mode: "off" }), { mode: "off" });
  assert.deepEqual(await invoke("setExternalMcpApprovalAlertMode", { mode: "always" }), { mode: "always" });
  assert.deepEqual(await invoke("setExternalMcpApprovalAlertMode", { mode: "unfocused" }), { mode: "unfocused" });
  const app = await invoke("externalMcpSetConfig", {
    redaction: { enabled: true, redactPrivateIps: false, cidrs: [], patterns: ["原始文件", "原文件"] },
  });
  assert.equal(app.ok, true, app.error);
  await invoke("aiMcpSetPermissionMode", "confirm");
  const status = await invoke("externalMcpSetEnabled", true);
  assert.equal(status.permissionMode, "confirm");
  const call = async (name, parameters) => {
    const response = await fetch(status.http.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + status.http.bearerToken },
      body: JSON.stringify(rpc(10, "tools/call", { name, arguments: parameters })),
      signal: AbortSignal.timeout(25000),
    });
    const data = await response.json();
    return data.error ? { error: data.error.message } : JSON.parse(data.result.content[0].text);
  };
  const clickApproval = (names) => eventually(() => evaluate(`(() => {
    const area = document.querySelector('[data-testid="external-mcp-approvals-host"]');
    const button = [...area?.querySelectorAll('button') ?? []].find(
      element => ${JSON.stringify(names)}.includes(element.textContent.trim()));
    button?.click();
    return Boolean(button);
  })()`), Boolean, "the original External MCP approval card");
  try {
    assert.equal((await invoke("aiMcpUpdateSessions", [{ sessionId, protocol: "ssh", os: "linux", connected: true,
      hostname: "127.0.0.1", label: "MCP SFTP fixture" }], "__external_mcp__")).ok, true);
    const rejected = call("sftp_read_file", { sessionId, path: "/原文件.txt" });
    rejected.catch(() => {});
    await clickApproval(["Reject", "拒绝", "拒絕"]);
    assert.match((await rejected).error, /denied/);
    const approved = call("sftp_read_file", { sessionId, path: "/原文件.txt" });
    approved.catch(() => {});
    await clickApproval(["Once", "允许", "允許"]);
    const file = await approved;
    assert.equal(file.ok, true, file.error);
    assert.match(file.path, /^\/.+\.txt$/);
    assert(!file.path.includes("原文件"));
    assert.equal(typeof file.content, "string");
    assert(!file.content.includes("原始文件") && file.content.endsWith("\n"));
    await invoke("aiMcpSetPermissionMode", "observer");
    const listing = await call("sftp_list", { sessionId, path: "/" });
    assert.equal(listing.ok, true, listing.error);
    const aliased = listing.entries.find((entry) => entry.name.endsWith(".txt") && !entry.name.includes("原文件"));
    assert(aliased, "the file name was redacted in the SFTP listing");
    const reusedAlias = await call("sftp_read_file", { sessionId, path: "/" + aliased.name });
    assert.equal(reusedAlias.ok, true, reusedAlias.error);
    assert.equal(reusedAlias.path, "/" + aliased.name);
    const stat = await call("sftp_stat", { sessionId, path: "/" + aliased.name });
    assert.equal(stat.ok, true, stat.error);
    assert.equal(stat.stat.size, Buffer.byteLength("原始文件\n"));
    assert.deepEqual(await call("sftp_home", { sessionId }), { ok: true, homeDir: "/" });
    assert.match((await call("sftp_list", { sessionId: "outside-sftp-fixture", path: "/" })).error, /outside.*scope/);
    const folder = "/MCP验收";
    const relative = (path) => ({ sessionId, path });
    assert.match((await call("sftp_mkdir", relative(folder))).error, /Observer/);
    await invoke("aiMcpSetPermissionMode", "confirm");
    const approve = async (tool, args) => {
      const pending = call(tool, args);
      pending.catch(() => {});
      await clickApproval(["Once", "允许", "允許"]);
      const result = await pending;
      assert.equal(result.ok, true, result.error);
      return result;
    };
    await approve("sftp_mkdir", relative(folder));
    const source = folder + "/新建.txt";
    const destination = folder + "/已改名.txt";
    await approve("sftp_write_file", { ...relative(source), content: "这是一行\r\n第二行\n" });
    await approve("sftp_rename", { sessionId, oldPath: source, newPath: destination });
    await approve("sftp_chmod", { ...relative(destination), mode: "640" });
    const refused = call("sftp_delete", relative(destination));
    refused.catch(() => {});
    await clickApproval(["Reject", "拒绝", "拒絕"]);
    assert.match((await refused).error, /denied/);
    await invoke("aiMcpSetPermissionMode", "observer");
    const written = await call("sftp_read_file", relative(destination));
    assert.equal(written.content, "这是一行\n第二行\n");
    assert.equal((await call("sftp_stat", relative(destination))).stat.permissions, "640");
    await invoke("aiMcpSetPermissionMode", "auto");
    await approve("sftp_delete", relative(destination));
    assert((await call("sftp_stat", relative(destination))).error);
    const packageCatalog = process.env.NETCATTY_TEST_MCP_CATALOG;
    const hasTransfers = !packageCatalog || JSON.parse(await readFile(packageCatalog, "utf8"))
      .some((tool) => tool.info.name === "sftp_upload");
    if (hasTransfers) {
      const localSource = path.join(profile, "MCP 上传.bin");
      const localTarget = path.join(profile, "MCP 下载.bin");
      const remotePath = folder + "/真实传输.bin";
      const payload = Buffer.concat([Buffer.from("中文原始内容\r\n"), Buffer.of(0xff, 0x00)]);
      await writeFile(localSource, payload);
      await evaluate(`window.agentTransferEvents = [];
        window.stopAgentTransferEvents = netcatty.onGlobalSftpTransferEvent((event) => {
          if (window.agentTransferEvents.length < 100) window.agentTransferEvents.push(event);
        });`);
      const uploaded = await approve("sftp_upload", { sessionId, localPath: localSource, remotePath });
      const downloaded = await approve("sftp_download", { sessionId, localPath: localTarget, remotePath });
      assert.deepEqual(await readFile(localTarget), payload);
      assert.equal(uploaded.totalBytes, payload.length);
      assert.equal(downloaded.totalBytes, payload.length);
      const transferIds = [uploaded.transferId, downloaded.transferId];
      const events = await eventually(() => evaluate("window.agentTransferEvents"),
        (events) => transferIds.every((id) => events.some((event) => event.type === "completed" && event.transferId === id)),
        "the native transfer completion events in the original WebView");
      await evaluate("window.stopAgentTransferEvents?.()");
      for (const id of [uploaded.transferId, downloaded.transferId]) {
        assert(events.some((event) => event.type === "started" && event.transferId === id && event.origin === "agent" && event.sessionId === sessionId));
        assert(events.some((event) => event.type === "completed" && event.transferId === id));
      }
      console.log("External MCP uploaded and downloaded binary data through the original transfer queue and approval cards.");
    }
  } finally {
    await invoke("externalMcpSetEnabled", false);
  }
  console.log("External MCP reused the live SSH transport for SFTP, with scoped reads, file redaction and approval for file changes.");
}

export async function checkExternalMcpHost(evaluate, eventually, sshOptions, dropConnection) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const host = { ...sshOptions, id: "mcp-open-fixture", label: "MCP saved host fixture", protocol: "ssh", savePassword: true, createdAt: Date.now() };
  const storageKey = "netcatty_hosts_v1";
  const enabledKey = "netcatty_ai_external_mcp_enabled_v1";
  const terminalKey = "netcatty_term_settings_v1";
  const original = await evaluate(`localStorage.getItem(${JSON.stringify(storageKey)})`);
  const originalEnabled = await evaluate(`localStorage.getItem(${JSON.stringify(enabledKey)})`);
  const originalTerminalSettings = await evaluate(`localStorage.getItem(${JSON.stringify(terminalKey)})`);
  const setStorage = (key, newValue) => evaluate(`((key, newValue) => {
    const oldValue = localStorage.getItem(key);
    if (newValue === null) localStorage.removeItem(key);
    else localStorage.setItem(key, newValue);
    window.dispatchEvent(new StorageEvent('storage', {key, oldValue, newValue, storageArea: localStorage}));
  })(${JSON.stringify(key)}, ${JSON.stringify(newValue)})`);
  await setStorage(terminalKey, JSON.stringify({ ...JSON.parse(originalTerminalSettings), sshAutoReconnectEnabled: false }));
  await setStorage(storageKey, JSON.stringify([...(JSON.parse(original) ?? []), host]));
  const state = await invoke("externalMcpSetEnabled", true);
  assert.equal(state.ok, true, state.error);
  const send = async (method, params = {}) => {
    const response = await fetch(state.http.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + state.http.bearerToken },
      body: JSON.stringify(rpc(11, method, params)),
      signal: AbortSignal.timeout(25000),
    });
    return response.json();
  };
  const call = async (name, params = {}) => {
    const data = await send("tools/call", { name, arguments: params });
    return data.error ? { error: data.error.message } : JSON.parse(data.result.content[0].text);
  };
  const matchingTabs = () => evaluate(`Array.from(document.querySelectorAll('[data-tab-type="session"]'))
    .filter(tab => tab.textContent.includes(${JSON.stringify(host.label)})).map(tab => tab.dataset.tabId)`);
  const approveOnce = () => eventually(() => evaluate(`(() => {
    const area = document.querySelector('[data-testid="external-mcp-approvals-host"]');
    const button = [...area?.querySelectorAll('button') ?? []].find(element =>
      ["Once", "允许", "允許"].includes(element.textContent.trim()));
    button?.click();
    return Boolean(button);
  })()`), Boolean, "the original approve-once button for managing the host");
  const cattyOpenChat = process.argv.includes("--ai-host-open") ? "catty-open-host-fixture" : null;
  const cattyOpen = (params) => invoke("aiCapability", "vault/hosts/open", params, cattyOpenChat);
  let openedId;
  try {
    await invoke("aiMcpSetPermissionMode", "observer");
    assert.match((await call("host_open", { hostId: host.id })).error, /Observer/);
    if (cattyOpenChat) {
      await invoke("aiMcpUpdateSessions", [], cattyOpenChat);
      assert.match((await cattyOpen({ hostId: host.id })).error, /Observer/);
    }
    assert.deepEqual(await matchingTabs(), []);
    await invoke("aiMcpSetPermissionMode", "confirm");
    await eventually(() => call("vault_hosts_list", { query: host.label }),
      (value) => value.hosts?.some(({ id }) => id === host.id), "the saved loopback host");
    const approved = cattyOpenChat ? cattyOpen({ hostId: host.id }) : call("host_open", { hostId: host.id });
    approved.catch(() => {});
    await approveOnce();
    const opened = await approved;
    assert.equal(opened.ok, true, opened.error);
    openedId = opened.sessionId;
    assert(openedId);
    if (cattyOpenChat) {
      assert.equal(opened.scopeBound, true, JSON.stringify(opened));
      const cattyScope = await invoke("aiCapability", "netcatty/getContext", {}, cattyOpenChat);
      assert(cattyScope.hosts.some((entry) => entry.sessionId === openedId));
      console.log("The built-in AI opened the original saved-host tab after review and bound it to the requesting conversation.");
    }
    await eventually(matchingTabs, (tabs) => tabs.includes(openedId), "the original saved-host terminal tab");
    await eventually(() => evaluate(`(() => {
      const security = [...document.querySelectorAll('[data-host-security-surface]')]
        .find(surface => surface.innerText.includes('SHA256:') && surface.getClientRects().length);
      const confirm = [...security?.querySelectorAll('button') ?? []].at(-1);
      confirm?.click();
      return Boolean(confirm);
    })()`), Boolean, "the original SSH host key confirmation in the terminal");
    if (!cattyOpenChat) assert((await call("get_environment")).hosts.some((entry) => entry.sessionId === openedId));
    await invoke("aiMcpSetPermissionMode", "auto");
    const reused = await call("host_open", { hostId: host.id });
    assert.equal(reused.reused, true, reused.error);
    assert.equal(reused.sessionId, openedId);
    assert.deepEqual(await matchingTabs(), [openedId]);
    assert((await call("get_environment")).hosts.some((entry) => entry.sessionId === openedId));
    await invoke("aiMcpSetPermissionMode", "observer");
    assert.match((await call("session_close", { sessionId: openedId })).error, /Observer/);
    const catalog = (await send("tools/list")).result.tools;
    if (catalog.some(({ name }) => name === "session_recover")) {
      await setStorage(enabledKey, "true");
      assert.match((await call("session_reconnect", { sessionId: openedId })).error, /Observer/);
      await invoke("aiMcpSetPermissionMode", "confirm");
      assert.match((await call("session_recover", { sessionId: "outside-scope" })).error, /outside.*scope/);
      const inspectConnection = () => call("get_environment").then(({ hosts }) => hosts.find(({ sessionId }) => sessionId === openedId));
      await eventually(inspectConnection, (session) => session?.connected === true, "the active saved-host SSH session");
      await eventually(dropConnection, Boolean, "the authenticated SSH fixture transport");
      await eventually(inspectConnection, (session) => session?.connected === false, "the disconnected saved-host SSH session");
      const recovery = call("session_recover", { sessionId: openedId });
      recovery.catch(() => {});
      await approveOnce();
      const recovered = await recovery;
      assert.equal(recovered.status, "ready", JSON.stringify({ result: recovered,
        dialogs: await evaluate(`Array.from(document.querySelectorAll('[role="dialog"]')).map(dialog => dialog.innerText.slice(0, 500))`) }));
      assert.equal(recovered.sessionId, openedId);
      assert.deepEqual(await matchingTabs(), [openedId]);
      const again = call("session_reconnect", { sessionId: openedId });
      again.catch(() => {});
      await approveOnce();
      const reconnected = await again;
      assert.equal(reconnected.status, "connected", JSON.stringify(reconnected));
      assert.equal(reconnected.started, false);
      console.log("External MCP restored the disconnected SSH session in its original tab after individual user review.");
      if (process.argv.includes("--ai-session-actions")) {
        const chat = "catty-recovery-fixture";
        const catty = (operation, sessionId = openedId) => invoke("aiCapability", `session/${operation}`, { sessionId }, chat);
        try {
          const current = { ...await inspectConnection(), hostname: host.hostname, username: host.username };
          assert.equal((await invoke("aiMcpUpdateSessions", [current], chat)).ok, true);
          await invoke("aiMcpSetPermissionMode", "observer");
          assert.match((await catty("reconnect")).error, /Observer/);
          await invoke("aiMcpSetPermissionMode", "confirm");
          assert.match((await catty("recover", "catty-outside-fixture")).error, /outside.*scope/);
          await eventually(dropConnection, Boolean, "the authenticated transport before Catty recovery");
          await eventually(inspectConnection, (session) => session?.connected === false, "the disconnected Catty SSH session");
          const requested = catty("recover");
          requested.catch(() => {});
          await approveOnce();
          const recoveredByCatty = await requested;
          assert.equal(recoveredByCatty.status, "ready", JSON.stringify(recoveredByCatty));
          assert.equal(recoveredByCatty.sessionId, openedId);
          assert.deepEqual(await matchingTabs(), [openedId]);
          await invoke("aiMcpSetPermissionMode", "observer");
          const closedByCatty = await catty("close");
          assert.equal(closedByCatty.status, "closed", JSON.stringify(closedByCatty));
          await eventually(matchingTabs, (tabs) => tabs.length === 0, "the Catty-managed tab to close normally");
          const cattyScope = await invoke("aiCapability", "netcatty/getContext", {}, chat);
          assert(!cattyScope.hosts.some((entry) => entry.sessionId === openedId));
          openedId = undefined;
          console.log("The built-in AI recovered the scoped SSH session in its original tab, then closed it in Observer mode.");
          return;
        } finally {
          await invoke("aiPrivacyClearSession", chat);
          await invoke("aiMcpSetPermissionMode", "confirm");
        }
      }
    }
    await invoke("aiMcpSetPermissionMode", "confirm");
    assert.match((await call("session_close", { sessionId: "outside-scope" })).error, /outside.*scope/);
    const close = call("session_close", { sessionId: openedId });
    close.catch(() => {});
    await approveOnce();
    const closed = await close;
    assert.equal(closed.status, "closed", closed.error);
    assert.equal(closed.sessionId, openedId);
    await eventually(matchingTabs, (tabs) => tabs.length === 0, "the original saved-host tab to close");
    assert(!(await call("get_environment")).hosts.some((entry) => entry.sessionId === openedId));
    openedId = undefined;
  } finally {
    if (cattyOpenChat) await invoke("aiPrivacyClearSession", cattyOpenChat);
    if (openedId) await evaluate(`document.querySelector('[data-tab-id=' + CSS.escape(${JSON.stringify(openedId)}) + '] button[aria-label]')?.click()`);
    await setStorage(enabledKey, originalEnabled);
    await setStorage(terminalKey, originalTerminalSettings);
    await invoke("externalMcpSetEnabled", false);
    await setStorage(storageKey, original);
  }
  console.log("External MCP opened, reused and closed a saved host through the original tab and approval card.");
}

export async function checkExternalMcpPortForward(evaluate, rule) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  await invoke("externalMcpSetConfig", { redaction: { enabled: true,
    redactPrivateIps: false, patterns: [rule.label], cidrs: [] } });
  const state = await invoke("externalMcpSetEnabled", true);
  assert.equal(state.ok, true, state.error);
  const inspect = async (name) => {
    const response = await fetch(state.http.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + state.http.bearerToken },
      body: JSON.stringify(rpc(12, "tools/call", { name, arguments: {} })),
    });
    const body = await response.json();
    assert.equal(body.error, undefined, body.error?.message);
    return JSON.parse(body.result.content[0].text);
  };
  try {
    const rules = (await inspect("portforward_rules_list")).rules;
    const current = rules.find(({ id }) => id === rule.id);
    assert(current);
    assert.equal(current.localPort, rule.localPort);
    assert.notEqual(current.label, rule.label);
    const tunnels = (await inspect("portforward_tunnels_list")).tunnels;
    const active = tunnels.find(({ ruleId }) => ruleId === rule.id);
    assert.equal(active?.status, "active");
    assert((await inspect("get_environment")).activePortForwardTunnels.some(({ tunnelId }) => tunnelId === active.tunnelId));
  } finally {
    await invoke("externalMcpSetEnabled", false);
  }
  console.log("External MCP listed original saved rules and live port forwarding tunnel metadata with privacy applied.");
}

export async function checkExternalMcpForwardChanges(evaluate, rule, { eventually, approveHostKey, checkRelay }) {
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  await invoke("externalMcpSetConfig", { redaction: { enabled: true, redactPrivateIps: false, patterns: [], cidrs: [] } });
  await invoke("aiMcpSetPermissionMode", "confirm");
  const state = await invoke("externalMcpSetEnabled", true);
  assert.equal(state.ok, true, state.error);
  const send = async (method, params) => {
    const response = await fetch(state.http.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + state.http.bearerToken },
      body: JSON.stringify(rpc(12, method, params)),
      signal: AbortSignal.timeout(20000),
    });
    return response.json();
  };
  const call = async (name, args = {}) => {
    const body = await send("tools/call", { name, arguments: args });
    return body.error ? { ok: false, error: body.error.message } : JSON.parse(body.result.content[0].text);
  };
  const review = async (name, args, { allow = true, checkHostKey = false } = {}) => {
    let settled = false;
    const pending = call(name, args).finally(() => { settled = true; });
    pending.catch(() => {});
    const options = allow ? ["Once", "允许", "允許"] : ["Reject", "拒绝", "拒絕"];
    await eventually(() => evaluate(`(() => {
      const card = document.querySelector('[data-testid="external-mcp-approvals-host"]');
      const button = [...(card?.querySelectorAll('button') ?? [])].find(
        button => ${JSON.stringify(options)}.includes(button.textContent.trim()));
      button?.click();
      return Boolean(button);
    })()`), `approval for ${name}`);
    if (checkHostKey) await eventually(async () => settled || await approveHostKey(), "optional host-key approval");
    return pending;
  };
  try {
    const list = await send("tools/list", {});
    if (!list.result.tools.some(({ name }) => name === "portforward_start")) return;
    const { type, localPort, bindAddress, remoteHost, remotePort, hostId } = rule;
    const created = await review("portforward_rules_create", {
      type, localPort, bindAddress, remoteHost, remotePort, hostId,
      label: "验证原生端口转发", autoStart: "false", autoReconnect: "false",
    });
    assert.equal(created.ok, true, created.error);
    assert.equal(created.rule.remotePort, remotePort);
    const ruleId = created.rule.id;
    const updated = await review("portforward_rules_update", { ruleId, label: "验证修改" });
    assert.equal(updated.rule?.label, "验证修改", updated.error);
    const duplicated = await review("portforward_rules_duplicate", { ruleId });
    assert.equal(duplicated.ok, true, duplicated.error);
    assert.notEqual(duplicated.rule.id, ruleId);
    assert.equal((await review("portforward_rules_delete", { ruleId: duplicated.rule.id })).ok, true);
    await invoke("aiMcpSetPermissionMode", "observer");
    assert.match((await call("portforward_start", { ruleId })).error, /Observer/);
    await invoke("aiMcpSetPermissionMode", "confirm");
    assert.match((await review("portforward_start", { ruleId }, { allow: false })).error, /denied/);
    assert(!(await invoke("listPortForwards")).some((tunnel) => tunnel.ruleId === ruleId));
    const started = await review("portforward_start", { ruleId }, { checkHostKey: true });
    assert.equal(started.ok, true, started.error);
    await checkRelay(localPort);
    assert.equal((await review("portforward_stop", { ruleId })).ok, true);
    assert(!(await invoke("listPortForwards")).some((tunnel) => tunnel.ruleId === ruleId));
    assert.equal((await review("portforward_rules_delete", { ruleId })).ok, true);
    assert(!(await call("portforward_rules_list")).rules.some((entry) => entry.id === ruleId));
    console.log("External MCP applied individually approved forwarding edits, started and stopped a saved tunnel, and verified loopback bytes.");
  } finally {
    await invoke("externalMcpSetEnabled", false);
  }
}
