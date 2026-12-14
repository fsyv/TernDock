import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(import.meta.url);
const { createBookmarkStore, normalizeBookmark } = require("../test-support/hostBrowser/bookmarkStore.cjs");
const appId = "app.terndock.dev";
const rasterIcon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLytQAAAABJRU5ErkJggg==";
const seed = {
  id: "legacy-host-bookmark", title: "  控制面板  ", url: "http://[::1]:8080/文件?q=保留",
  scope: "host", hostId: "host-a", icon: "面板", iconMode: "custom", iconDataUrl: rasterIcon,
  color: "#247969", order: 2, createdAt: 1700000001000, updatedAt: 1700000002000,
};

export function seedHostBrowserBookmarks(profile) {
  createBookmarkStore({ getPath: () => join(profile, appId) }).apply([seed]);
}

export async function checkHostBrowserBookmarks(evaluate, profile) {
  const list = () => evaluate("window.netcatty.getHostBrowserBookmarks()");
  const apply = (items) => evaluate(`window.netcatty.applyHostBrowserBookmarks(${JSON.stringify(items)})`);
  assert.deepEqual(await list(), [normalizeBookmark(seed)]);
  await evaluate(`(() => {
    window.browserBookmarksChanged = 0;
    window.stopBrowserBookmarkEvents = window.netcatty.onHostBrowserBookmarksChanged(() => window.browserBookmarksChanged++);
  })()`);
  try {
    const input = [
      { ...seed, scope: "all-hosts", hostId: null, updatedAt: seed.updatedAt + 1 },
      { ...seed, id: "another-host-bookmark", url: "https://例子.example:443/a?value=中文#链接",
        hostId: "host-b", iconDataUrl: "data:image/svg+xml;base64,AAA=", iconMode: "auto", color: "invalid", order: 3 },
    ];
    const expected = input.map((item) => normalizeBookmark(item));
    const disk = join(profile, appId, "host-browser-bookmarks.json");
    assert.equal(await apply(input), true);
    const end = Date.now() + 5000;
    while (Date.now() < end && !await evaluate("window.browserBookmarksChanged")) await delay(50);
    assert.equal(await evaluate("window.browserBookmarksChanged"), 1);
    assert.deepEqual(await list(), expected);
    assert.deepEqual(createBookmarkStore({ getPath: () => join(profile, appId) }).list(), expected);
    const committed = await readFile(disk);
    await assert.rejects(apply([input[0], input[0]]), /Duplicate bookmark ID/);
    await assert.rejects(apply([{ ...input[0], url: "https://user:password@example.test" }]), /without credentials/);
    await assert.rejects(apply([{ ...input[1], hostId: "" }]), /missing its host/);
    await assert.rejects(apply(Array.from({ length: 1001 }, (_, index) => ({ ...input[0], id: String(index) }))), /Invalid bookmark list/);
    assert.equal(await evaluate("window.browserBookmarksChanged"), 1);
    assert.deepEqual(await list(), expected);
    assert.deepEqual(await readFile(disk), committed);
    console.log("The WebView synced original browser bookmarks, preserved custom icons, and rejected invalid imports without changing disk or notifying readers.");
  } finally {
    await evaluate("window.stopBrowserBookmarkEvents()");
  }
}
