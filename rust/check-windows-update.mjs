import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

export async function startSignedUpdateFixture(directory) {
  const port = Number(await readFile(path.join(directory, "update-port.txt"), "utf8"));
  const installer = await readFile(path.join(directory, "update-0.0.2.exe"));
  const signature = (await readFile(path.join(directory, "update-0.0.2.exe.sig"), "utf8")).trim();
  let phase = "empty";
  const server = createServer((request, response) => {
    if (request.url === "/latest.json" && phase === "empty") {
      response.writeHead(204).end();
    } else if (request.url === "/latest.json") {
      response.setHeader("Content-Type", "application/json");
      response.end(JSON.stringify({
        version: "0.0.2",
        notes: "签名更新验收",
        pub_date: "2026-12-10T00:00:00Z",
        url: `http://127.0.0.1:${port}/update.exe`,
        signature,
      }));
    } else if (request.url === "/update.exe") {
      const content = phase === "corrupt" ? Buffer.from("not the signed bundle") : installer;
      response.writeHead(200, { "Content-Length": content.length, "Content-Type": "application/octet-stream" });
      response.end(content);
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", resolve);
  });
  return {
    setPhase(value) { phase = value; },
    close() { server.close(); },
  };
}

export async function checkSignedUpdate({ evaluate, ended, connectWebView, eventually, fixture, profile }) {
  const marker = path.join(profile, "shutdown-before-update.txt");
  assert.equal(await evaluate("netcatty.getAppInfo().then(info => info.version)"), "0.0.1");
  await evaluate(`(async () => {
    localStorage.setItem("netcatty-installation-acceptance", "升级前的数据");
    window.updateTestEvents = [];
    netcatty.onUpdateNotAvailable(() => updateTestEvents.push("current"));
    netcatty.onUpdateAvailable(({version}) => updateTestEvents.push(version));
    netcatty.onUpdateError(() => updateTestEvents.push("error"));
    netcatty.onUpdateDownloaded(() => updateTestEvents.push("downloaded"));
    netcatty.onFinalizeSessionLogs(() => netcatty.writeLocalFile(
      ${JSON.stringify(marker)}, new TextEncoder().encode("升级前保存").buffer,
    ));
    await netcatty.setAutoUpdate(false);
  })()`);
  assert.deepEqual(await evaluate("netcatty.getAutoUpdate()"), { enabled: false });
  assert.deepEqual(await evaluate("netcatty.checkForUpdate()"), { available: false, supported: true });
  fixture.setPhase("corrupt");
  const discovery = await evaluate("netcatty.checkForUpdate()");
  assert.equal(discovery.available, true);
  assert.equal(discovery.version, "0.0.2");
  assert.equal(discovery.releaseNotes, "签名更新验收");
  const rejected = await evaluate("netcatty.downloadUpdate()");
  assert.equal(rejected.success, false);
  assert.match(rejected.error, /signatur/i);
  assert.equal((await evaluate("netcatty.getUpdateStatus()")).status, "error");
  fixture.setPhase("signed");
  assert.deepEqual(await evaluate("netcatty.downloadUpdate()"), { success: true });
  const status = await evaluate("netcatty.getUpdateStatus()");
  assert.equal(status.status, "ready");
  assert.equal(status.percent, 100);
  await eventually(() => evaluate("window.updateTestEvents"),
    events => ["current", "0.0.2", "error", "downloaded"].every(event => events.includes(event)),
    "update notifications");
  void evaluate("netcatty.installUpdate()").catch(() => {});
  const exit = await Promise.race([ended, delay(18000, null, { ref: false })]);
  assert.deepEqual(exit, { code: 0, signal: null });
  assert.equal(await readFile(marker, "utf8"), "升级前保存");
  let restarted;
  try {
    restarted = await eventually(async () => {
      try {
        return await connectWebView();
      } catch {
        return null;
      }
    }, Boolean, "the installed update to restart", 45000);
    await eventually(async () => {
      try {
        return await restarted.evaluate("netcatty.getAppInfo().then(info => info.version)");
      } catch {
        return null;
      }
    }, version => version === "0.0.2", "the updated application version", 15000);
    assert.equal(await restarted.evaluate('localStorage.getItem("netcatty-installation-acceptance")'), "升级前的数据");
    assert.deepEqual(await restarted.evaluate("netcatty.getAutoUpdate()"), { enabled: false });
    await restarted.evaluate("netcatty.setCloseToTray(false)");
    const closed = new Promise(resolve => restarted.socket.addEventListener("close", resolve, { once: true }));
    void restarted.evaluate("netcatty.windowClose()").catch(() => {});
    assert(await Promise.race([closed.then(() => true), delay(12000, false, { ref: false })]));
    console.log("The installed NSIS app rejected a tampered package, accepted the signed upgrade, flushed logs, and restarted with both WebView data and updater settings preserved.");
  } finally {
    restarted?.socket.close();
  }
}
