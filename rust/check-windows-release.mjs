import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";

const installerVersion = process.env.TERNDOCK_INSTALLED_VERSION;
const upgradeVersion = process.env.TERNDOCK_UPGRADE_VERSION;
const binary = process.env.TERNDOCK_INSTALLED_EXE;
assert.match(binary, /[\\/]terndock\.exe$/i);
assert.match(installerVersion, /^\d+\.\d+\.\d+(?:\.\d+)?$/);

const listener = createServer();
listener.listen(0, "127.0.0.1");
await once(listener, "listening");
const { port } = listener.address();
await new Promise(resolve => listener.close(resolve));

async function waitFor(read, description, timeout = 24000) {
  const until = Date.now() + timeout;
  do {
    const value = await read();
    if (value) return value;
    await delay(150);
  } while (Date.now() < until);
  throw new Error("Timed out waiting for " + description);
}

const sockets = [];
async function webview(fragment) {
  const url = await waitFor(async () => {
    try {
      const response = await fetch("http://127.0.0.1:" + port + "/json/list", { signal: AbortSignal.timeout(600) });
      return (await response.json()).find(({ type, url }) => {
        if (type !== "page" || !/^https?:\/\/tauri\.localhost\//.test(url)) return false;
        const hash = new URL(url).hash;
        return fragment ? hash.startsWith(fragment) : !hash || hash === "#/";
      })?.webSocketDebuggerUrl;
    } catch { return null; }
  }, fragment || "main WebView");
  const socket = new WebSocket(url);
  sockets.push(socket);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  let sequence = 0;
  const evaluate = expression => new Promise((resolve, reject) => {
    const id = ++sequence;
    const onMessage = ({ data }) => {
      const reply = JSON.parse(data);
      if (reply.id !== id) return;
      clearTimeout(timeout);
      socket.removeEventListener("message", onMessage);
      if (reply.error || reply.result.exceptionDetails) {
        reject(new Error(reply.error?.message || reply.result.result?.description || reply.result.exceptionDetails.text));
      } else {
        resolve(reply.result.result.value);
      }
    };
    const timeout = setTimeout(() => {
      socket.removeEventListener("message", onMessage);
      reject(new Error("WebView evaluation exceeded its deadline."));
    }, 40000);
    socket.addEventListener("message", onMessage);
    socket.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true, userGesture: true } }));
  });
  await waitFor(() => evaluate('typeof window.netcatty?.getAppInfo === "function"'), "the native bridge");
  return evaluate;
}

async function about(main, version) {
  await waitFor(() => main('netcatty.getAppInfo().then(app => app.name === "TernDock" && app.version === ' + JSON.stringify(version) + ')'), "TernDock " + version);
  await main("netcatty.openSettingsWindow()");
  const settings = await webview("#/settings");
  const tab = '[role="tab"][id$="-trigger-application"]';
  await waitFor(() => settings(`(() => {
    document.querySelector(${JSON.stringify(tab)})?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    const name = document.querySelector('svg[aria-label="TernDock"]');
    return !!name?.getClientRects().length && !!document.querySelector('[data-settings-anchor="application-check-updates"] button');
  })()`), "About and the update button");
  return settings;
}

const checkButton = '[data-settings-anchor="application-check-updates"] button';
const visible = label => `document.body.innerText.includes(${JSON.stringify(label)})`;
const versionRequest = "netcatty.getAppInfo().then(info => info.version)";
const child = spawn(binary, [], {
  windowsHide: true, stdio: "ignore",
  env: { ...process.env, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-address=127.0.0.1 --remote-debugging-port=" + port },
});
const exited = once(child, "exit");
try {
  let main = await webview();
  const preference = upgradeVersion ? await main("netcatty.getAutoUpdate()") : null;
  if (preference) await main("netcatty.setAutoUpdate(false)");
  let settings = await about(main, installerVersion);
  const logoHash = createHash("sha256").update(await readFile("public/icon.svg")).digest("hex");
  const embedded = await waitFor(() => settings(`(async () => {
    const logo = [...document.images].find(img => img.getAttribute("src") === "/icon.svg");
    if (!logo?.complete || !logo.naturalWidth || !logo.getClientRects().length) return null;
    const bytes = await (await fetch(logo.src)).arrayBuffer();
    return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), n => n.toString(16).padStart(2, "0")).join("");
  })()`), "the bundled logo in About");
  assert.equal(embedded, logoHash, "the installed About page uses the branded icon");
  assert.equal(await settings('netcatty.updateSource'), "native");
  const fork = "https://github.com/fsyv/TernDock";
  const links = await settings(`["github", "community", "report-problem", "whats-new"].map(row =>
    document.querySelector('[data-settings-anchor="application-' + row + '"] a')?.href?.split("?")[0])`);
  assert.deepEqual(links, [fork, fork + "/discussions", fork + "/issues/new", fork + "/releases"]);

  if (upgradeVersion) {
    // With the background toggle off, the manual button is responsible for discovery.
    await main('localStorage.setItem("netcatty-release-test-marker", "保留")');
    assert.deepEqual(await settings("netcatty.getAutoUpdate()"), { enabled: false });
    await settings(`document.querySelector(${JSON.stringify(checkButton)}).click()`);
    await waitFor(() => settings(visible("v" + upgradeVersion)), "the newer version reported in About", 45000);
    const afterCheck = await settings("netcatty.getUpdateStatus()");
    assert.equal(afterCheck.version, upgradeVersion);
    assert.equal(afterCheck.status, "available");
    await waitFor(() => settings(visible(afterCheck.releaseNotes.split(/\r?\n/)[0])), "the release notes in About");
    assert.equal(await main(versionRequest), installerVersion, "discovery must not install an update");
    const download = '[role="tabpanel"][id$="-content-application"] button';
    await settings(`[...document.querySelectorAll(${JSON.stringify(download)})].find(button => button.textContent.includes("v" + ${JSON.stringify(upgradeVersion)})).click()`);
    await waitFor(() => settings('netcatty.getUpdateStatus().then(status => { if (status.status === "error") throw Error(status.error); return status.status === "ready"; })'), "signed download from GitHub", 180000);
    assert.equal(await main(versionRequest), installerVersion, "the installed version changes only after confirmation");
    void settings(`[...document.querySelectorAll(${JSON.stringify(download)})].find(button => button.textContent.includes("v" + ${JSON.stringify(upgradeVersion)})).click()`).catch(() => {});
    assert.deepEqual(await Promise.race([exited, delay(20000, null, { ref: false })]), [0, null]);
    main = await webview();
    settings = await about(main, upgradeVersion);
    assert.equal(await main('localStorage.getItem("netcatty-release-test-marker")'), "保留");
    assert.deepEqual(await settings("netcatty.getAutoUpdate()"), { enabled: false });
    const status = await settings("netcatty.checkForUpdate()");
    assert.deepEqual(status, { available: false, supported: true });
    await main(`(async () => {
      localStorage.removeItem("netcatty-release-test-marker");
      netcatty.onUpdateNotAvailable(() => { window.observedScheduledUpdateCheck = true; });
      await netcatty.setAutoUpdate(true);
    })()`);
    await waitFor(() => main("window.observedScheduledUpdateCheck === true"), "the scheduled check with automatic updates enabled", 45000);
    if (!preference.enabled) await main("netcatty.setAutoUpdate(false)");
    console.log("The installed app discovered, downloaded and confirmed the signed GitHub upgrade, restarted, and retained its settings and data.");
  }

  await main("netcatty.closeSettingsWindow()");
  await main("netcatty.setCloseToTray(false)");
  void main("netcatty.windowClose()").catch(() => {});
  if (!upgradeVersion) assert.deepEqual(await Promise.race([exited, delay(12000, null, { ref: false })]), [0, null]);
  console.log("Verified installed Windows About, TernDock artwork, project links, and the native update controls.");
} finally {
  for (const socket of sockets) socket.close();
  if (child.exitCode === null && child.signalCode === null) child.kill();
}
