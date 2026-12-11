import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createServer as createHttpsServer } from "node:https";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const favicon = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAABQUlEQVR4nBXMoW5YIQAAwH5O5SQSiXwSiUQtiApSRSYWxASpQjWIqqqqqqqq/dV2T5y9h8efv/79IBBJXGQKlUZnMFlsDg+PTwICkcRFplBpdAaTxeY83cGzgEAkcZEpVBqdwWSxOc93MAQEIomLTKHS6Awmi80Zd/BbQCCSuMgUKo3OYLLYnN938EdAIJK4yBQqjc5gsticP3fwIiAQSVxkCpVGZzBZbM7LHWwBgUjiIlOoNDqDyWJz9h28CghEEheZQqXRGUwWm/N6B28CApHERaZQaXQGk8XmvN3Bu4BAJHGRKVQancFksTnvd/AhIBBJXGQKlUZnMFlszscdfAoIRBIXmUKl0RlMFpvzeQdfAgKRxEWmUGl0BpPF5nzdwbeAQCRxkSlUGp3BZLE533fwV0AgkrjIFCqNzmCy2Bz+A2qggB+bDTjsAAAAAElFTkSuQmCC", "base64");

function windowsKey(key) {
  const command = String.raw`
    $ErrorActionPreference = 'Stop'
    Add-Type -TypeDefinition @'
    using System;
    using System.Runtime.InteropServices;
    public static class NetcattyBrowserShortcut {
      [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
      [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
      [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    }
'@
    $current = [uint32]0
    $foreground = [NetcattyBrowserShortcut]::GetForegroundWindow()
    [void][NetcattyBrowserShortcut]::GetWindowThreadProcessId($foreground, [ref]$current)
    if ((Get-Process -Id $current).Path -ne $env:NETCATTY_TEST_EXECUTABLE) { throw 'The browser fixture is not the active native window' }
    $key = [byte]$env:NETCATTY_TEST_BROWSER_KEY
    [NetcattyBrowserShortcut]::keybd_event(17, 0, 0, [UIntPtr]::Zero)
    try {
      Start-Sleep -Milliseconds 65
      [NetcattyBrowserShortcut]::keybd_event($key, 0, 0, [UIntPtr]::Zero)
      Start-Sleep -Milliseconds 60
    } finally {
      [NetcattyBrowserShortcut]::keybd_event($key, 0, 2, [UIntPtr]::Zero)
      [NetcattyBrowserShortcut]::keybd_event(17, 0, 2, [UIntPtr]::Zero)
    }
  `;
  execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", command], {
    env: { ...process.env, NETCATTY_TEST_BROWSER_KEY: String(key.charCodeAt(0)) },
    timeout: 8500, windowsHide: true,
  });
}

export async function seedHostBrowserDownloads(profile) {
  const stateDirectory = join(profile, "app.netcatty.rust");
  const present = join(profile, "retained.txt");
  await mkdir(stateDirectory, { recursive: true });
  await writeFile(present, "Previous download");
  const row = {
    id: "retained", hostId: "browser-host-a", filename: "retained.txt", url: "http://example.test/retained",
    savePath: present, status: "completed", received: 17, total: 17, startedAt: 1, endedAt: 2,
  };
  await writeFile(join(stateDirectory, "host-browser-downloads.json"), JSON.stringify([
    row,
    { ...row, id: "missing", savePath: join(profile, "missing.txt"), startedAt: 2 },
    { ...row, id: "pending", status: "progressing", startedAt: 3, endedAt: null },
    { ...row, id: "another-host", hostId: "elsewhere", startedAt: 4 },
  ]));
}

export async function checkHostBrowserPanel(evaluate, { isolatedStorage = true, certificate } = {}) {
  const visits = [];
  const respond = (request, response) => {
    response.setHeader("Access-Control-Allow-Origin", "*");
    if (request.url === "/redirect") {
      response.writeHead(302, { Location: "/second" }).end();
      return;
    }
    if (request.url === "/icon.png" || request.url === "/favicon.ico") {
      response.writeHead(200, { "Content-Type": "image/png" }).end(favicon);
      return;
    }
    visits.push({ path: request.url, cookie: request.headers.cookie });
    if (request.url?.startsWith("/probe")) {
      response.writeHead(204).end();
      return;
    }
    if (request.url === "/first") response.setHeader("Set-Cookie", "isolated=present; Path=/; SameSite=Strict");
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end('<title>' + (request.url === "/first" ? "First local page" : "Second local page") + '</title>' +
      '<link rel="icon" type="image/png" href="/icon.png"><style>body {background: #287c65}</style>' +
      (request.url === "/first" ? '<a style="position:fixed;inset:0;display:block" href="/popup" target="_blank">Open another tab</a>' : '') +
      '<script>(async () => {let denied = false; try { await window.__TAURI_INTERNALS__.invoke("window_state", {kind:"maximized"}); } catch { denied = true; }' +
      'await fetch("/probe?bridge=" + typeof window.netcatty + "&denied=" + denied); })()</script>');
  };
  const server = (certificate ? createHttpsServer(certificate, respond) : createServer(respond))
    .listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = `${certificate ? "https" : "http"}://127.0.0.1:${server.address().port}`;
  const call = async (method, ...args) => {
    const result = await evaluate(`(async () => {
      try { return { value: await window.netcatty[${JSON.stringify(method)}](...${JSON.stringify(args)}) }; }
      catch (error) { return { error: error?.message ?? String(error) }; }
    })()`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const ids = ["local-browser-test", "different-host-browser-test"];
  const [id, different] = ids;
  const command = (input, browserId = id) => call("commandHostBrowserPanel", browserId, input);
  const state = (browserId = id) => call("getHostBrowserPanelState", browserId);
  const wait = async (get, message) => {
    const end = Date.now() + 12000;
    while (Date.now() < end) {
      const value = await get();
      if (value) return value;
      await delay(70);
    }
    throw new Error(message + ': ' + JSON.stringify({ state: await state().catch(String), visits }));
  };
  const loaded = (path, title) => wait(async () => {
    const next = await state();
    const tab = next.tabs.find((tab) => tab.id === next.activeTabId);
    return tab?.url === origin + path && tab.title === title && !tab.loading && tab;
  }, 'Page failed to load ' + path);
  const open = (browserId, hostId) => call("openHostBrowser", { browserId, embedded: true, hostId, label: "Fixture", local: true });
  const layout = (browserId, visible, occluded = false) => call("setHostBrowserPanelLayout", {
    browserId, visible, occluded, bounds: { x: 22, y: 150, width: 280, height: 180 },
  });
  try {
    assert.equal(await layout(id, true), true);
    assert.equal(await call("openHostBrowserUrl", { browserId: id, url: origin + "/first" }), true);
    assert.deepEqual(await open(id, "browser-host-a"), { reused: false });
    const first = await loaded("/first", "First local page");
    if (certificate) {
      assert.equal(await evaluate(`fetch(${JSON.stringify(origin + "/probe?main=1")})
        .then(() => true, () => false)`), false, "the main WebView must still reject the untrusted certificate");
      assert(!visits.some(({ path }) => path === "/probe?main=1"));
      console.log("The self-signed device page loaded in the host browser profile, and the main WebView rejected the same certificate.");
    }
    assert.equal(first.canGoBack, false);
    assert.deepEqual(await open(id, "browser-host-a"), { reused: true });
    await wait(() => visits.some(({ path }) => path === "/probe?bridge=undefined&denied=true"), "Remote page was not isolated from desktop commands");
    if (process.platform === "win32") {
      const auto = await wait(async () => (await state()).tabs[0].iconDataUrl, "WebView2 did not supply its favicon");
      assert.equal(Buffer.from(auto.split(",")[1], "base64").subarray(1, 4).toString(), "PNG");
      const customized = await command({ type: "set-icon", glyph: "网站", color: "#b1274e" });
      assert.equal(customized.tabs[0].iconGlyph, "网站");
      assert.equal(customized.tabs[0].iconColor, "#b1274e");
      const bookmark = await call("saveHostBrowserPanelBookmark", id, {
        url: origin + "/first", title: "Native favicon fixture", scope: "host",
      });
      try {
        const saved = (await call("listHostBrowserPanelBookmarks", id)).find(item => item.id === bookmark.id);
        assert.equal(saved.siteIconGlyph, "网站");
        assert.equal(saved.siteIconColor, "#b1274e");
      } finally {
        assert.equal(await call("removeHostBrowserPanelBookmark", id, bookmark.id), true);
      }
      assert.equal((await command({ type: "reset-icon" })).tabs[0].iconGlyph, null);
      await wait(async () => (await state()).tabs[0].iconDataUrl, "The site icon did not return after resetting the custom icon");

      if (process.env.NETCATTY_TEST_HOST_BROWSER_KEYS) {
        await evaluate(`(() => {
          window.browserShortcutEvents = [];
          window.disposeBrowserShortcutProbe = netcatty.onHostBrowserPanelEvent(event => {
            if (event.type === "shortcut") browserShortcutEvents.push(event.shortcut);
          });
        })()`);
        try {
          await call("windowFocus");
          for (const [input, type] of [["T", "new-tab"], ["W", "close-tab"], ["R", "reload"], ["L", "focus-address"]]) {
            await command({ type: "activate", tabId: first.id });
            windowsKey(input);
            await wait(() => evaluate("browserShortcutEvents.some(event => event.type === " + JSON.stringify(type) + ")"),
              "Native WebView2 did not forward Ctrl+" + input);
          }
          assert.deepEqual(await evaluate("window.browserShortcutEvents"), [
            { type: "new-tab", tabId: first.id }, { type: "close-tab", tabId: first.id },
            { type: "reload", tabId: first.id }, { type: "focus-address", tabId: first.id },
          ]);
          console.log("The Windows native browser forwarded Ctrl+T, Ctrl+W, Ctrl+R and Ctrl+L once to its owner.");
        } finally {
          await evaluate("window.disposeBrowserShortcutProbe()");
        }
        const password = "host-browser-fixture-lock";
        assert.equal((await call("getAppLockSettings")).enabled, false);
        await call("requestAppLockPasswordChange", { nextPassword: password });
        try {
          assert.equal((await call("setAppLockRuntimeLocked", "manual")).locked, true);
          await assert.rejects(state(), /locked/i);
          assert.deepEqual(await call("requestAppLockUnlock", password), { ok: true });
          assert.equal(await layout(id, true), true);
          assert.equal((await loaded("/first", "First local page")).id, first.id);
        } finally {
          await call("requestAppLockDisable", password);
        }
      }
    }

    await command({ type: "navigate", url: origin + "/redirect" });
    const second = await loaded("/second", "Second local page");
    assert.equal(second.id, first.id);
    assert.equal(second.canGoBack, true);
    assert(visits.some(({ path, cookie }) => path === "/second" && cookie === "isolated=present"));
    await command({ type: "back" });
    assert.equal((await loaded("/first", "First local page")).canGoForward, true);
    await command({ type: "forward" });
    assert.equal((await loaded("/second", "Second local page")).canGoForward, false);
    await assert.rejects(command({ type: "navigate", url: "file:///etc/passwd" }), /HTTP and HTTPS/);
    await assert.rejects(command({ type: "navigate", url: "http://user:pass@localhost/" }), /without credentials/);
    await assert.rejects(command({ type: "navigate", url: "http://tauri.localhost/" }), /valid web address/);

    const tabbed = await command({ type: "new-tab", url: origin + "/second" });
    const extra = tabbed.activeTabId;
    assert.notEqual(extra, first.id);
    const reordered = await command({ type: "reorder", tabId: extra, beforeTabId: first.id });
    assert.deepEqual(reordered.tabs.map((tab) => tab.id), [extra, first.id]);
    assert.equal((await command({ type: "activate", tabId: first.id })).activeTabId, first.id);
    assert.equal((await command({ type: "close-tab", tabId: extra })).tabs.length, 1);
    if (process.platform === "linux") {
      await command({ type: "back" });
      await loaded("/first", "First local page");
      const title = "Netcatty embedded browser test";
      await call("setWindowTitle", title);
      const desktop = await wait(() => {
        try {
          return execFileSync("xdotool", ["search", "--onlyvisible", "--name", "^" + title + "$"], { encoding: "utf8" }).trim().split(/\s+/)[0];
        } catch { return null; }
      }, "The original desktop window was unavailable");
      execFileSync("xdotool", ["windowactivate", "--sync", desktop, "mousemove", "--window", desktop, "92", "205", "click", "1"]);
      const popup = await loaded("/popup", "Second local page");
      assert.notEqual(popup.id, first.id);
      assert.equal((await command({ type: "close-tab", tabId: popup.id })).tabs.length, 1);
    }
    const occluded = await layout(id, true, true);
    if (process.platform === "win32") {
      assert.equal(occluded.layers.length, 1);
      assert.deepEqual(occluded.layers[0].bounds, { x: 0, y: 0, width: 280, height: 180 });
      const pixels = Buffer.from(occluded.layers[0].image.split(",")[1], "base64");
      assert.equal(pixels.subarray(1, 4).toString(), "PNG");
      assert(pixels.readUInt32BE(16) >= 280);
      assert(pixels.readUInt32BE(20) >= 180);
      assert.equal(await layout(id, true), true);
      assert.equal((await loaded("/second", "Second local page")).id, first.id);
      assert.equal(await layout(id, true, true).then(result => result.layers.length), 1);
      console.log("Windows WebView2 matched host-scoped favicon overrides, bookmarks, and actual PNG snapshots while preserving the live browser tab.");
    } else {
      assert.equal(occluded, true);
    }
    assert.equal(await layout(id, false), true);

    await open(different, "browser-host-b");
    const checkpoint = visits.length;
    await command({ type: "navigate", url: origin + "/second?another" }, different);
    const isolated = await wait(() => visits.slice(checkpoint).find(({ path }) => path === "/second?another"), "Different host did not load");
    assert.equal(isolated.cookie, undefined);
    if (isolatedStorage) {
      const allHosts = (await call("listHostBrowserPanelBookmarks", id)).filter((item) => item.scope === "all-hosts");
      const bookmark = await call("saveHostBrowserPanelBookmark", id, {
        url: origin + "/first", title: "Local bookmark", scope: "host", hostId: "spoofed",
      });
      assert.equal(bookmark.hostId, "browser-host-a");
      assert.deepEqual(await call("listHostBrowserPanelBookmarks", id), [
        ...allHosts, { ...bookmark, siteIconDataUrl: null, siteIconGlyph: null, siteIconColor: null },
      ]);
      assert.deepEqual(await call("listHostBrowserPanelBookmarks", different), allHosts);
      assert.equal(await call("removeHostBrowserPanelBookmark", different, bookmark.id), false);
      assert.equal(await call("removeHostBrowserPanelBookmark", id, bookmark.id), true);
      console.log("The embedded browser preserved global bookmarks and scoped additions and removals by host.");
      const downloads = await call("listHostBrowserPanelDownloads", id);
      assert.deepEqual(downloads.map(({ id, status, missing }) => [id, status, missing]), [
        ["pending", "interrupted", false], ["missing", "completed", true], ["retained", "completed", false],
      ]);
      assert.deepEqual(await call("listHostBrowserPanelDownloads", different), []);
    }
    assert.equal(await call("closeHostBrowserPanel", id), true);
    await assert.rejects(state(), /unavailable/);
    console.log("Native browser tabs loaded local pages, navigated redirects and history, and isolated profiles and desktop commands.");
    if (process.platform === "linux" || process.env.NETCATTY_TEST_HOST_BROWSER_KEYS) {
      await checkOriginalBrowserControls(evaluate, origin);
    }
  } finally {
    for (const browserId of ids) await call("closeHostBrowserPanel", browserId).catch(() => {});
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
}

async function checkOriginalBrowserControls(evaluate, origin) {
  const findButton = (labels, section = "") => [...labels].map(
    (label) => (section ? section + " " : "") + 'button[aria-label="' + label + '"]',
  ).join(", ");
  const wait = async (expression, message) => {
    const end = Date.now() + 12000;
    while (Date.now() < end) {
      const result = await evaluate(expression);
      if (result) return result;
      await delay(70);
    }
    const detail = await evaluate(`document.querySelector('[data-section="host-browser-root"]')?.innerText.slice(-250)
      || [...document.querySelectorAll('[role="alert"], [role="status"]')].map(el => el.innerText).join(' ').slice(-250)`);
    throw new Error(message + (detail ? ": " + detail : ""));
  };
  const click = (selector) => wait(`(() => {
    const button = [...document.querySelectorAll(${JSON.stringify(selector)})].find(el => el.getClientRects().length && !el.disabled);
    if (!button) return false;
    button.click();
    return true;
  })()`, "The original browser control was unavailable");
  await wait(`(() => {
    const button = [...document.querySelectorAll('button')].find(el => ['Terminal', '终端'].includes(el.textContent.trim()) && el.getClientRects().length);
    if (!button) return false;
    button.click();
    return true;
  })()`, "The original local terminal button was unavailable");
  await wait('Boolean(document.querySelector(".xterm-helper-textarea"))', "The original terminal did not open");
  await click(findButton(["Open Browser", "打开浏览器"]));
  const root = '[data-section="host-browser-root"]';
  const controls = root + ' [data-section="host-browser-controls"]';
  const address = controls + ' form input';
  await wait(`Boolean(document.querySelector(${JSON.stringify(controls + ' [role="tab"]')}))`, "The original browser panel did not show its initial tab");
  await evaluate(`(() => {
    const input = document.querySelector(${JSON.stringify(address)});
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, ${JSON.stringify(origin + "/first")});
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await evaluate(`document.querySelector(${JSON.stringify(address)}).form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))`);
  await wait(`[...document.querySelectorAll(${JSON.stringify(controls + ' [role="tab"]')})].some(tab => tab.textContent.includes("First local page"))`, "The address field did not load the page in the original panel");
  if (process.platform === "win32") {
    const siteIcon = controls + ' [role="tab"] img[src^="data:image/png"]';
    const visibleSnapshot = root + ' [data-section="host-browser-panel"] img[src^="data:image/png"]';
    await wait("Boolean(document.querySelector(" + JSON.stringify(siteIcon) + "))", "the original browser tab did not render its favicon");
    await evaluate(`(() => {
      const overlay = document.createElement('div');
      overlay.id = 'browser-native-preview-fixture';
      overlay.setAttribute('role', 'dialog');
      overlay.setAttribute('aria-modal', 'true');
      overlay.style.cssText = 'position:fixed;inset:10px auto auto 10px;width:150px;height:40px';
      document.body.append(overlay);
    })()`);
    try {
      await wait("Boolean(document.querySelector(" + JSON.stringify(visibleSnapshot) + "))",
        "the original browser panel did not render a native snapshot beneath the modal");
    } finally {
      await evaluate("document.getElementById('browser-native-preview-fixture')?.remove()");
    }
    await wait("!document.querySelector(" + JSON.stringify(visibleSnapshot) + ")",
      "closing the modal did not restore the live browser");
  }
  await click(findButton(["New tab", "新标签页"], controls));
  await wait(`document.querySelectorAll(${JSON.stringify(controls + ' [role="tab"]')}).length === 2`, "The original new tab button did not add a tab");
  console.log("The original local terminal toolbar opened the browser panel, and its address field and new-tab button updated the native tabs.");
}
