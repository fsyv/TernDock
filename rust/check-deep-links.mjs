import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdtemp, mkdir, readFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

assert.equal(process.platform, "win32");
const binary = path.resolve(process.env.NETCATTY_TEST_EXECUTABLE);
const product = process.env.NETCATTY_TEST_PRODUCT_NAME;
if (product === "TernDock") {
  const token = process.env.NETCATTY_TEST_CLEAN_PROFILE_TOKEN;
  assert.match(token, /^[a-f\d-]{36}$/i);
  const profile = path.join(process.env.APPDATA, "app.terndock.desktop", ".acceptance-profile");
  assert.equal(await readFile(profile, "utf8"), token);
} else {
  assert.match(product, /^(?:TernDock|Netcatty) Windows (?:Acceptance|Verification) [a-z0-9-]+$/i, "Use a Windows build with its own Tauri app identifier");
}
const profile = await mkdtemp(path.join(tmpdir(), "netcatty-rust-deep-link-check-"));
const directory = path.join(profile, "终端 目录");
await mkdir(directory);

function listen(server) {
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve(server.address().port));
  });
}

function closed(process) {
  return new Promise((resolve, reject) => {
    process.once("error", reject);
    process.once("exit", (code, signal) => resolve({ code, signal }));
  });
}

function shellCommand(entry, value) {
  try {
    const result = execFileSync("reg.exe", ["query", entry, ...(value ? ["/v", value] : ["/ve"])], {
      timeout: 4000, windowsHide: true, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"],
    });
    return /REG_SZ\s+([^\r\n]+)/.exec(result)?.[1].trim();
  } catch (error) {
    if (error.status !== 1) throw error;
    return undefined;
  }
}

async function eventually(read, check, label, limit = 15000) {
  const until = Date.now() + limit;
  while (Date.now() < until) {
    const result = await read();
    if (check(result)) return result;
    await delay(80);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

const allocation = createServer();
const port = await listen(allocation);
await new Promise(resolve => allocation.close(resolve));
const env = {
  ...process.env,
  WEBVIEW2_USER_DATA_FOLDER: profile,
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
};

async function connect() {
  const debuggerUrl = await eventually(async () => {
    assert.equal(app.exitCode, null, "application exited before starting WebView2");
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(350) });
      const pages = await response.json();
      return pages.find(({ type, url }) => type === "page" && /^https?:\/\/tauri\.localhost\//.test(url))?.webSocketDebuggerUrl;
    } catch {
      return null;
    }
  }, Boolean, "the WebView2 UI");
  const socket = new WebSocket(debuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  let next = 0;
  const replies = new Map();
  socket.addEventListener("message", ({ data }) => {
    const reply = JSON.parse(data);
    replies.get(reply.id)?.(reply);
  });
  const request = (method, params) => new Promise((resolve, reject) => {
    const id = ++next;
    const deadline = setTimeout(() => {
      replies.delete(id);
      reject(new Error("WebView2 evaluation did not reply"));
    }, 9000);
    replies.set(id, ({ result, error }) => {
      replies.delete(id);
      clearTimeout(deadline);
      if (error) reject(new Error(error.message));
      else resolve(result);
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async expression => {
    const result = await request("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true, userGesture: true });
    if (result.exceptionDetails) {
      throw new Error(result.result?.description || result.exceptionDetails.text);
    }
    return result.result.value;
  };
  return { socket, request, evaluate };
}

const launch = argv => spawn(binary, argv, { env, cwd: profile, stdio: "inherit" });
const app = launch(["--netcatty-shell-url=ssh", "ssh://first-user@cold-link.invalid:2229"]);
const appClosed = closed(app);
const clients = new Set();
let connections = 0;
const telnet = createServer(client => {
  connections += 1;
  clients.add(client);
  client.on("close", () => clients.delete(client));
  client.on("error", () => {});
  client.write("Netcatty launch acceptance\r\n");
});
const telnetPort = await listen(telnet);
const launchAgain = async (...args) => {
  const secondary = launch(args);
  const result = await Promise.race([closed(secondary), delay(7000, null, { ref: false })]);
  if (!result) secondary.kill();
  assert.deepEqual(result, { code: 0, signal: null }, "secondary process handed off argv and exited");
};

let webview;
let restore;
let lockSet = false;
let completed = false;
let shutdown;
const password = "deep-link-fixture-pin";
try {
  webview = await connect();
  const { evaluate, request } = webview;
  const readInputs = async () => {
    try {
      return await evaluate("Array.from(document.querySelectorAll('input'), node => node.value)");
    } catch (error) {
      if (/default execution context|execution context was destroyed/i.test(error.message)) return [];
      throw error;
    }
  };
  const includesValues = (...expected) => values => expected.every(value => values.includes(value));
  await eventually(readInputs, includesValues("cold-link.invalid", "2229", "first-user"), "the original Create Host form prefilled from the cold SSH URL");
  assert.equal(await evaluate("netcatty.getAppInfo().then(info => info.name)"), product);
  restore = await evaluate(`Promise.all([
    netcatty.getSshDeepLinkEnabled(), netcatty.getJmsDeepLinkEnabled(), netcatty.getExplorerContextMenuEnabled(),
  ])`);
  assert.equal(await evaluate("new Promise(resolve => netcatty.onColdStartIntentsSettled(() => resolve(true)))"), true);
  await evaluate(`(() => {
    window.launchEvents = [];
    netcatty.onSshDeepLink(payload => launchEvents.push(payload));
    netcatty.onTelnetDeepLink(payload => launchEvents.push(payload));
    netcatty.onJmsDeepLink(payload => launchEvents.push(payload));
    netcatty.onOpenTerminalPath(payload => launchEvents.push(payload));
  })()`);

  const telnetUrl = `telnet://127.0.0.1:${telnetPort}`;
  await launchAgain("--netcatty-shell-url=telnet", telnetUrl);
  await eventually(() => connections, count => count === 1, "a real Telnet connection from the system launch arguments");
  assert.deepEqual(await evaluate("launchEvents.at(-1)"), { kind: "telnet", url: telnetUrl });

  assert.deepEqual(await evaluate("netcatty.setSshDeepLinkEnabled(false)"), { enabled: false, success: true });
  await launchAgain("ssh://suppressed.invalid");
  await launchAgain("--netcatty-shell-url=ssh", "ssh://suppressed.invalid", `--open-terminal-path=${directory}.`);
  await launchAgain("-ssh", "putty@putty-link.invalid:2241", "-newtab", "PuTTY launch");
  await eventually(readInputs, includesValues("PuTTY launch", "putty-link.invalid", "2241", "putty"), "the PuTTY launch bypassing URI preference");
  assert.equal(await evaluate("launchEvents.some(event => event.url === 'ssh://suppressed.invalid')"), false);
  assert.equal(await evaluate("launchEvents.some(event => event.kind === 'terminalPath')"), false);

  await launchAgain("/SSH2", "/L", "secure-user", "/P", "2242", "/N", "SecureCRT launch", "secure-link.invalid");
  await eventually(readInputs, includesValues("SecureCRT launch", "secure-link.invalid", "2242", "secure-user"), "the original form for SecureCRT argv");
  assert.deepEqual(await evaluate("launchEvents.at(-1)"), { kind: "ssh", url: "ssh://secure-user@secure-link.invalid:2242", tabName: "SecureCRT launch" });

  const jmsPayload = Buffer.from(JSON.stringify({
    protocol: "telnet", asset: { name: "JumpServer launch" }, token: { id: "synthetic", value: "fixture" },
    endpoint: { host: "127.0.0.1", port: telnetPort },
  })).toString("base64url");
  const jmsUrl = `jms://${jmsPayload}`;
  assert.deepEqual(await evaluate("netcatty.setJmsDeepLinkEnabled(true)"), { enabled: true, success: true });
  await launchAgain("--netcatty-shell-url=jms", jmsUrl);
  await eventually(() => connections, count => count === 2, "the JumpServer URI making its own Telnet connection");
  assert.deepEqual(await evaluate("launchEvents.at(-1)"), { kind: "jms", url: jmsUrl });

  const originalVerb = "HKCR\\Directory\\shell\\Netcatty\\command";
  const originalCommand = product === "TernDock" ? shellCommand(originalVerb) : undefined;
  assert.deepEqual(await evaluate("netcatty.setExplorerContextMenuEnabled(true)"), { enabled: true, supported: true, success: true });
  if (product === "TernDock") {
    assert.equal(shellCommand(originalVerb), originalCommand);
    for (const entry of ["Directory", "Directory\\Background"]) {
      const verb = "HKCU\\Software\\Classes\\" + entry + "\\shell\\TernDock";
      assert.equal(shellCommand(verb, "MUIVerb"), "Open in TernDock");
      assert.equal(shellCommand(verb, "Icon"), binary + ",0");
    }
    assert.equal(shellCommand("HKCU\\Software\\Classes\\Directory\\shell\\TernDock\\command"),
      `"${binary}" -- --open-terminal-path="%1."`);
    assert.equal(shellCommand("HKCU\\Software\\Classes\\Directory\\Background\\shell\\TernDock\\command"),
      `"${binary}" -- --open-terminal-path="%V."`);
  }
  await launchAgain("--", `--open-terminal-path=${directory}.`);
  await eventually(() => evaluate("launchEvents.at(-1)"), event => event?.kind === "terminalPath", "the Explorer terminal launch");
  assert.deepEqual(await evaluate("launchEvents.at(-1)"), { kind: "terminalPath", path: directory });
  const focusTerminal = `(() => {
    const input = [...document.querySelectorAll('.xterm-helper-textarea')].findLast(node => node.checkVisibility());
    if (!input) return false;
    input.focus();
    return document.activeElement === input;
  })()`;
  await eventually(() => evaluate(focusTerminal), Boolean, "the Explorer-launched local shell in xterm");
  await delay(350);
  const marker = path.join(profile, "explorer-cwd.txt");
  const location = "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((Get-Location).Path))";
  const command = `Set-Content -LiteralPath '${marker.replaceAll("'", "''")}' -Encoding ASCII -Value (${location})`;
  await request("Input.insertText", { text: command });
  await request("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", text: "\r", windowsVirtualKeyCode: 13 });
  await request("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  const cwd = await eventually(async () => {
    const encoded = await readFile(marker, "utf8").catch(() => "");
    return Buffer.from(encoded.trim(), "base64").toString("utf8");
  }, Boolean, "PowerShell reporting the working directory");
  assert.equal(cwd, directory);

  assert.equal(await evaluate("netcatty.getAppLockSettings().then(settings => settings.enabled)"), false);
  assert.equal(await evaluate(`netcatty.requestAppLockPasswordChange({nextPassword: ${JSON.stringify(password)}}).then(settings => settings.enabled)`), true);
  lockSet = true;
  assert.equal(await evaluate("netcatty.setAppLockRuntimeLocked('manual').then(state => state.locked)"), true);
  await launchAgain("-ssh", "after-lock@unlock-link.invalid:2243");
  assert.equal(await evaluate("launchEvents.some(event => event.url?.includes('unlock-link.invalid'))"), false);
  assert.deepEqual(await evaluate(`netcatty.requestAppLockUnlock(${JSON.stringify(password)})`), { ok: true });
  await eventually(readInputs, includesValues("unlock-link.invalid", "2243", "after-lock"), "the queued launch after App Lock unlocks");
  assert.equal(await evaluate("launchEvents.filter(event => event.url?.includes('unlock-link.invalid')).length"), 1);

  completed = true;
} finally {
  if (webview) {
    const { evaluate, socket } = webview;
    if (lockSet) {
      await evaluate(`netcatty.requestAppLockDisable(${JSON.stringify(password)})`).catch(() => {});
    }
    if (restore) {
      const [ssh, jms, explorer] = restore;
      await evaluate(`(async () => {
        await netcatty.setSshDeepLinkEnabled(${ssh});
        await netcatty.setJmsDeepLinkEnabled(${jms});
        await netcatty.setExplorerContextMenuEnabled(${explorer.enabled});
      })()`).catch(() => {});
    }
    await evaluate("netcatty.setCloseToTray(false)").catch(() => {});
    void evaluate("netcatty.windowClose()").catch(() => {});
    shutdown = await Promise.race([appClosed, delay(8000, null, { ref: false })]);
    if (!shutdown) app.kill();
    socket.close();
  } else {
    app.kill();
  }
  for (const client of clients) client.destroy();
  telnet.close();
}
if (completed) {
  assert.deepEqual(shutdown, { code: 0, signal: null });
  console.log("Windows WebView2 delivered a cold SSH URL to the original editor, opened live Telnet and JumpServer connections, preserved PuTTY and SecureCRT arguments, opened the Unicode Explorer path in PowerShell, queued requests while locked, and closed normally.");
}
