import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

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

export async function checkHostBrowserPanel(evaluate, { isolatedStorage = true } = {}) {
  const visits = [];
  const server = createServer((request, response) => {
    if (request.url === "/redirect") {
      response.writeHead(302, { Location: "/second" }).end();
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
      (request.url === "/first" ? '<a style="position:fixed;inset:0;display:block" href="/popup" target="_blank">Open another tab</a>' : '') +
      '<script>(async () => {let denied = false; try { await window.__TAURI_INTERNALS__.invoke("window_state", {kind:"maximized"}); } catch { denied = true; }' +
      'await fetch("/probe?bridge=" + typeof window.netcatty + "&denied=" + denied); })()</script>');
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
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
    assert.equal(first.canGoBack, false);
    assert.deepEqual(await open(id, "browser-host-a"), { reused: true });
    await wait(() => visits.some(({ path }) => path === "/probe?bridge=undefined&denied=true"), "Remote page was not isolated from desktop commands");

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
    assert.equal(await layout(id, true, true), true);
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
      assert.deepEqual(await call("listHostBrowserPanelBookmarks", id), [...allHosts, bookmark]);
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
    if (process.platform === "linux") await checkOriginalBrowserControls(evaluate, origin);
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
  await click(findButton(["New tab", "新标签页"], controls));
  await wait(`document.querySelectorAll(${JSON.stringify(controls + ' [role="tab"]')}).length === 2`, "The original new tab button did not add a tab");
  console.log("The original local terminal toolbar opened the browser panel, and its address field and new-tab button updated the native tabs.");
}
