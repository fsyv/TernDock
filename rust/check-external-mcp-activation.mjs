// Run with Node against a Windows cargo debug build containing the current UI.
// The same disposable native directory and initially empty WebView2 profile
// survive four real process launches. No installed profile or client setup.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { createReadStream } from "node:fs";
import { access, mkdir, mkdtemp, readFile, readdir, realpath, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

assert.equal(process.platform, "win32", "Windows WebView2 required");
const target = process.env.CARGO_TARGET_DIR || fileURLToPath(new URL("./app/target", import.meta.url));
const binary = await realpath(process.env.NETCATTY_TEST_EXECUTABLE || path.join(target, "debug", "netcatty-desktop.exe"));
assert.match(binary, /[\\/]debug[\\/]netcatty-desktop\.exe$/i, "Only a cargo debug executable is accepted");

// The directory override is compiled out of release builds. Reject renamed
// release binaries before launching, even when they are copied to debug/.
async function supportsIsolation() {
  const marker = Buffer.from("NETCATTY_TEST_APP_DATA_DIR");
  let tail = Buffer.alloc(0);
  for await (const chunk of createReadStream(binary)) {
    const bytes = Buffer.concat([tail, chunk]);
    if (bytes.includes(marker)) return true;
    tail = bytes.subarray(-marker.length);
  }
  return false;
}
assert(await supportsIsolation(), "This build does not support isolated test app data");

const temp = await realpath(tmpdir());
const root = await mkdtemp(path.join(temp, "terndock-mcp-activation-"));
const native = path.join(root, "native-data");
const profile = path.join(root, "webview");

async function waitFor(read, description, timeout = 25000) {
  const end = Date.now() + timeout;
  do {
    const value = await read();
    if (value) return value;
    await delay(120);
  } while (Date.now() < end);
  throw new Error("Timed out waiting for " + description);
}

async function debugPort() {
  const probe = createServer();
  probe.listen(0, "127.0.0.1");
  await once(probe, "listening");
  const { port } = probe.address();
  await new Promise(resolve => probe.close(resolve));
  return port;
}

async function pages(port) {
  try {
    const response = await fetch("http://127.0.0.1:" + port + "/json/list", { signal: AbortSignal.timeout(600) });
    return await response.json();
  } catch {
    return null;
  }
}

function evaluator(socket) {
  let sequence = 0;
  return expression => new Promise((resolve, reject) => {
    const id = ++sequence;
    const cleanup = () => {
      clearTimeout(timer);
      socket.removeEventListener("message", receive);
      socket.removeEventListener("close", disconnected);
    };
    const disconnected = () => { cleanup(); reject(new Error("WebView2 closed during evaluation")); };
    const receive = ({ data }) => {
      const reply = JSON.parse(data);
      if (reply.id !== id) return;
      cleanup();
      if (reply.error || reply.result.exceptionDetails) {
        reject(new Error(reply.error?.message || reply.result.result?.description || reply.result.exceptionDetails.text));
      } else resolve(reply.result.result.value);
    };
    const timer = setTimeout(() => { cleanup(); reject(new Error("WebView2 evaluation timed out")); }, 10000);
    socket.addEventListener("message", receive);
    socket.addEventListener("close", disconnected);
    socket.send(JSON.stringify({
      id, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true, userGesture: true },
    }));
  });
}

const trigger = '[data-section="top-tabs-quick-controls"]';
const picker = '[role="radiogroup"]:has(input[type="radio"][value="persistent"])';
const uiState = '(() => {'
  + 'const group = document.querySelector(' + JSON.stringify(picker) + ');'
  + 'if (!group || group.getAttribute("aria-busy") === "true") return null;'
  + 'return { selected: group.querySelector("input:checked")?.value,'
  + 'choices: Array.from(group.querySelectorAll("input[type=radio]"), input => input.value),'
  + 'enabled: localStorage.getItem("netcatty_ai_external_mcp_enabled_v1"),'
  + 'mode: localStorage.getItem("netcatty_ai_external_mcp_mode_v1") }; })()';

// Keep the bearer token, launcher environment and any live data out of logs.
const nativeState = 'window.netcatty.externalMcpGetStatus().then(({ok,enabled,mode,hostRunning,state,error,'
  + 'port,launcherPath,discoveryPath,idleTimeoutMinutes,idleExpiresAt,sessionIdleTimeoutMinutes,http}) =>'
  + '({ok,enabled,mode,hostRunning,state,error,port,launcherPath,discoveryPath,idleTimeoutMinutes,'
  + 'idleExpiresAt,sessionIdleTimeoutMinutes,httpListening:http?.listening}))';

function checkIsolation(status) {
  assert.equal(status.ok, true, status.error || "Native status unavailable");
  assert.equal(path.relative(binary, status.launcherPath.replace(/^\\\\\?\\/, "")), "");
  const file = path.relative(native, status.discoveryPath.replace(/^\\\\\?\\/, ""));
  assert(!file.startsWith("..") && !path.isAbsolute(file), "Native data outside the disposable test root");
  assert.equal(path.basename(file), "discovery.json");
}

async function launch(number, exercise) {
  const port = await debugPort();
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    !/^(WEBVIEW2_|NETCATTY_|TERNDOCK_)/i.test(key)));
  Object.assign(env, {
    NETCATTY_TEST_APP_DATA_DIR: native, WEBVIEW2_USER_DATA_FOLDER: profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=" + port,
  });
  // Mirror the existing WebView fixture: changing USERPROFILE or LOCALAPPDATA
  // interferes with WebView2 initialization. Isolate native and browser data
  // through their dedicated overrides and check both before the first click.
  const app = spawn(binary, ["--hidden"], { env, stdio: "inherit", windowsHide: true });
  await once(app, "spawn");
  const ended = once(app, "exit");
  let socket;
  try {
    const url = await waitFor(async () => {
      assert.equal(app.exitCode, null, "Debug app exited before startup. Close other debug instances before running.");
      const targets = await pages(port);
      return targets?.find(page => page.type === "page"
        && /^https?:\/\/tauri\.localhost\//.test(page.url) && !/^#\/(tray|settings)/.test(new URL(page.url).hash))?.webSocketDebuggerUrl;
    }, "the isolated TernDock main WebView");
    assert.equal(new URL(url).host, "127.0.0.1:" + port);
    socket = new WebSocket(url);
    await once(socket, "open", { signal: AbortSignal.timeout(8000) });
    const evaluate = evaluator(socket);
    await waitFor(() => evaluate('Boolean(window.netcatty?.externalMcpGetStatus && document.querySelector('
      + JSON.stringify(trigger) + '))'), "React quick controls");
    const status = await evaluate(nativeState);
    checkIsolation(status);
    assert((await readdir(profile)).length > 0, "WebView2 did not use the disposable profile");
    await waitFor(() => evaluate("window.netcatty.aiPrivacyStatus().then(s => s.ok)"), "privacy configuration");
    await evaluate("document.querySelector(" + JSON.stringify(trigger) + ").click()");

    async function verify(activation, mode = activation) {
      const enabled = activation !== "off";
      const selection = await waitFor(async () => {
        const ui = await evaluate(uiState);
        if (!ui || ui.selected !== activation) return false;
        const current = await evaluate(nativeState);
        checkIsolation(current);
        if (current.enabled !== enabled || current.mode !== mode || current.sessionIdleTimeoutMinutes !== 480) return false;
        return { ui, current };
      }, "launch " + number + " UI and runtime to agree on " + activation);
      const { ui, current } = selection;
      assert.deepEqual(ui.choices, ["off", "temporary", "persistent"]);
      if (number !== 1 || enabled) {
        assert.equal(ui.enabled, String(enabled));
        assert.equal(ui.mode, mode);
      } else {
        assert.notEqual(ui.enabled, "true");
        assert.equal(ui.mode, null, "first launch must have an empty profile");
      }
      assert.equal(current.hostRunning, enabled);
      assert.equal(current.state, enabled ? "running" : "disabled");
      assert.equal(current.httpListening, false);
      assert.equal(current.idleTimeoutMinutes, 0);
      assert.equal(current.idleExpiresAt, null);
      assert.equal(current.error, null);
      console.log("Launch", number, "verified", activation, "with no endpoint idle timeout.");
      if (!enabled) {
        await assert.rejects(access(current.discoveryPath), { code: "ENOENT" });
        return;
      }
      const discovery = JSON.parse(await readFile(current.discoveryPath, "utf8"));
      assert.equal(discovery.pid, app.pid);
      assert.equal(discovery.port, current.port);
      assert(discovery.token?.length > 0);
      return { port: current.port, digest: createHash("sha256").update(discovery.token).digest("hex") };
    }

    async function choose(activation, mode = activation) {
      const selector = picker + ' input[type="radio"][value="' + activation + '"]:not(:disabled)';
      await evaluate("document.querySelector(" + JSON.stringify(selector) + ").click()");
      return verify(activation, mode);
    }

    await exercise({ verify, choose });
    await evaluate("window.netcatty.setCloseToTray(false)");
    void evaluate("window.netcatty.windowClose()").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(15000, null, { ref: false })]), [0, null], "normal debug exit");
    await waitFor(async () => !(await pages(port)), "WebView2 to release the profile");
    await assert.rejects(access(status.discoveryPath), { code: "ENOENT" });
  } finally {
    socket?.close();
    if (app.exitCode === null && app.signalCode === null) {
      app.kill();
      await Promise.race([ended, delay(5000, null, { ref: false })]);
    }
  }
}

try {
  for (const dir of [native, profile]) {
    await mkdir(dir, { recursive: true });
  }
  assert.deepEqual(await readdir(profile), []);
  await launch(1, async ({ verify, choose }) => {
    await verify("off", "temporary");
    await choose("temporary");
  });
  await launch(2, async ({ verify, choose }) => {
    await verify("off", "temporary");
    const endpoint = await choose("persistent");
    assert.deepEqual(await choose("temporary"), endpoint, "live mode change must preserve the port and token");
    assert.deepEqual(await choose("persistent"), endpoint, "changing back must not restart the service");
  });
  await launch(3, async ({ verify, choose }) => {
    await verify("persistent");
    await choose("off", "persistent");
  });
  await launch(4, async ({ verify }) => { await verify("off", "persistent"); });
  console.log("PASS: temporary expires on restart, persistent is restored, and off stays off.");
} finally {
  assert.equal(await realpath(root), root);
  assert.equal(path.dirname(root), temp);
  assert.match(path.basename(root), /^terndock-mcp-activation-[a-zA-Z0-9]{6}$/);
  await rm(root, { recursive: true, force: true, maxRetries: 12, retryDelay: 150 });
}
