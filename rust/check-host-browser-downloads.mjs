import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, readFile, readdir, unlink, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { basename, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

export async function seedHostBrowserDownloadFolder(profile) {
  const downloads = join(profile, "Downloads");
  await mkdir(downloads, { recursive: true });
  await writeFile(join(profile, "user-dirs.dirs"), 'XDG_DOWNLOAD_DIR="$HOME/Downloads"\n');
  return downloads;
}

async function saveWithGtk(path) {
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    let dialog;
    try {
      dialog = execFileSync("xdotool", ["search", "--onlyvisible", "--name", "^Save File$"], { encoding: "utf8" }).trim().split(/\s+/)[0];
    } catch {
      await delay(80);
      continue;
    }
    execFileSync("xdotool", ["windowactivate", "--sync", dialog, "key", "--clearmodifiers", "ctrl+a"]);
    execFileSync("xdotool", ["type", "--clearmodifiers", basename(path)]);
    execFileSync("xdotool", ["key", "--clearmodifiers", "Return"]);
    return;
  }
  throw new Error("The browser's native save dialog did not open");
}

export async function checkHostBrowserDownloads(evaluate, directory, saveDialog, checkReveal) {
  const key = "netcatty-browser-test-" + randomUUID();
  const stem = key + "-中文, 文件";
  const filename = stem + ".bin";
  const cancelledName = key + "-cancel.bin";
  const pdfName = key + ".pdf";
  const payload = Buffer.from(Uint8Array.from({ length: 384 * 1024 }, (_, index) => (index * 13 + (index >>> 6)) & 255));
  const pdf = Buffer.from("%PDF-1.4\nNetcatty download fixture\n%%EOF\n");
  const visited = [];
  let cancelledSocketClosed = false;
  const server = createServer((request, response) => {
    visited.push({ url: request.url, cookie: request.headers.cookie });
    if (request.url === "/private") {
      response.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8", "Set-Cookie": "private-download=yes; Path=/; HttpOnly",
      }).end("<title>Authenticated download fixture</title>");
      return;
    }
    if (request.headers.cookie !== "private-download=yes") {
      response.writeHead(401).end();
      return;
    }
    if (request.url === "/document") {
      response.writeHead(200, {
        "Content-Type": "application/pdf", "Content-Disposition": 'inline; filename="' + pdfName + '"',
        "Content-Length": pdf.length,
      }).end(pdf);
      return;
    }
    const cancel = request.url === "/cancel";
    const name = cancel ? cancelledName : filename;
    response.writeHead(200, {
      "Content-Type": "application/octet-stream",
      "Content-Disposition": "attachment; filename*=UTF-8''" + encodeURIComponent(name),
      "Content-Length": cancel ? payload.length * 50 : payload.length,
    });
    let offset = 0;
    const timer = setInterval(() => {
      const next = Math.min(offset + 8192, payload.length);
      response.write(payload.subarray(offset, next));
      offset = next;
      if (offset === payload.length && cancel) offset = 0;
      else if (offset === payload.length) {
        clearInterval(timer);
        response.end();
      }
    }, 35);
    response.on("close", () => {
      clearInterval(timer);
      if (cancel) cancelledSocketClosed = true;
    });
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
  const browserId = key + "-panel";
  const other = key + "-other-panel";
  const hostId = key + "-host";
  const seed = join(directory, filename);
  const intervening = join(directory, stem + " (1).bin");
  const final = join(directory, stem + " (2).bin");
  const copy = join(directory, key + "-copy.bin");
  const filesToClean = new Map([[final, payload], [join(directory, pdfName), pdf]]);
  const existingStage = new Set((await readdir(directory)).filter((name) => name.startsWith(".netcatty-browser-download-")));
  const call = async (method, ...args) => {
    const result = await evaluate(`(async () => {
      try { return { value: await window.netcatty[${JSON.stringify(method)}](...${JSON.stringify(args)}) }; }
      catch (error) { return { error: error?.message ?? String(error) }; }
    })()`).catch((error) => { throw new Error("Browser download call " + method + " failed: " + error.message, { cause: error }); });
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const navigate = (path) => call("commandHostBrowserPanel", browserId, { type: "navigate", url: origin + path });
  const downloads = (id = browserId) => call("listHostBrowserPanelDownloads", id);
  const operation = (type, id, owner = browserId) => call("commandHostBrowserPanelDownload", owner, { type, id });
  const wait = async (condition, message) => {
    const deadline = Date.now() + 14000;
    while (Date.now() < deadline) {
      const value = await condition();
      if (value) return value;
      await delay(65);
    }
    throw new Error(message + ": " + JSON.stringify({
      history: await downloads().catch(() => []), paths: visited.map(({ url, cookie }) => [url, cookie === "private-download=yes"]).slice(-8),
    }));
  };
  const download = (path, check) => async () => (await downloads()).find((row) => row.url === origin + path && check(row));
  const open = (id, hostId) => call("openHostBrowser", { browserId: id, embedded: true, hostId, label: "Native download", local: true });
  try {
    const existing = Buffer.from("retain the existing download");
    await writeFile(seed, existing, { flag: "wx" });
    filesToClean.set(seed, existing);
    assert.deepEqual(await open(browserId, hostId), { reused: false });
    await evaluate(`(() => {
      window.nativeDownloadFixture = { events: [] };
      window.nativeDownloadFixture.off = window.netcatty.onHostBrowserPanelEvent(event => {
        if (event.browserId === ${JSON.stringify(browserId)} && event.type === "downloads")
          window.nativeDownloadFixture.events.push(event);
      });
    })()`);
    await navigate("/private");
    await wait(async () => (await call("getHostBrowserPanelState", browserId)).tabs
      .some((tab) => !tab.loading && tab.title === "Authenticated download fixture"), "The browser did not load the cookie fixture");
    await navigate("/payload");
    const started = await wait(download("/payload", (row) => row.status === "progressing"), "The native download did not start");
    assert.equal(started.filename, stem + " (1).bin");
    assert.equal(started.total, payload.length);
    const interveningBytes = Buffer.from("keep a file created while the download was active");
    await writeFile(intervening, interveningBytes, { flag: "wx" });
    filesToClean.set(intervening, interveningBytes);
    await wait(download("/payload", (row) => 0 < row.received && row.received < row.total), "Native byte progress was not reported");
    const completed = await wait(download("/payload", (row) => row.status === "completed"), "The download did not finish");
    assert.equal(completed.id, started.id);
    assert.equal(completed.filename, stem + " (2).bin");
    assert.equal(completed.received, payload.length);
    assert.deepEqual(await readFile(final), payload);
    if (checkReveal) {
      await checkReveal(final, async () => assert.equal(await operation("reveal", completed.id), true));
    }
    assert.equal(await readFile(seed, "utf8"), "retain the existing download");
    assert.equal(await readFile(intervening, "utf8"), "keep a file created while the download was active");
    await wait(() => evaluate(`window.nativeDownloadFixture.events.some(event => event.startedId === ${JSON.stringify(started.id)})`), "The downloads pane did not receive the start event");
    console.log("The native download reached completion and kept both existing files.");
    const selectSaveTarget = saveDialog ?? (process.platform === "linux" ? saveWithGtk : null);
    if (selectSaveTarget) {
      filesToClean.set(copy, payload);
      await evaluate(`(() => {
        window.nativeDownloadFixture.saved = null;
        window.netcatty.commandHostBrowserPanelDownload(${JSON.stringify(browserId)}, ${JSON.stringify({ type: "save-as", id: completed.id })})
          .then(value => { window.nativeDownloadFixture.saved = { value }; }, error => { window.nativeDownloadFixture.saved = { error: error.message }; });
        return true;
      })()`);
      await selectSaveTarget(copy);
      const saved = await wait(() => evaluate("window.nativeDownloadFixture.saved"), "The native save did not finish");
      assert.deepEqual(saved, { value: true });
      assert.deepEqual(await readFile(copy), payload);
    }

    await open(other, hostId + "-other");
    assert.deepEqual(await downloads(other), []);
    await assert.rejects(operation("open", completed.id, other), /File moved or deleted/);

    await navigate("/cancel");
    const cancel = await wait(download("/cancel", (row) => row.status === "progressing" && row.received > 0), "The cancellable download did not start");
    assert.equal(await operation("cancel", cancel.id), true);
    await wait(download("/cancel", (row) => row.status === "cancelled"), "The native transfer was not cancelled");
    await wait(() => cancelledSocketClosed, "The browser left the cancelled response connected");
    assert(!(await readdir(directory)).includes(cancelledName));
    assert.equal(await operation("remove", cancel.id), true);
    assert.equal(await operation("remove", cancel.id), false);

    if (process.platform === "linux" || process.platform === "win32") {
      await navigate("/document");
      const document = await wait(download("/document", (row) => row.status === "completed"), "The inline PDF was not sent to the download manager");
      assert.equal(document.filename, pdfName);
      assert.deepEqual(await readFile(join(directory, pdfName)), pdf);
      console.log("An inline PDF used the native download manager with the original filename and exact response bytes.");
    }
    cancelledSocketClosed = false;
    await navigate("/cancel");
    const closing = await wait(download("/cancel", (row) => row.status === "progressing" && row.received > 0), "A download did not start before panel closure");
    assert.equal(await call("closeHostBrowserPanel", browserId), true);
    await wait(() => cancelledSocketClosed, "Closing the panel left its download connected");
    await open(browserId, hostId);
    await wait(download("/cancel", (row) => row.id === closing.id && row.status === "cancelled"), "Closing the panel did not record the cancellation");
    assert(visited.filter(({ url }) => url !== "/private").every(({ cookie }) => cookie === "private-download=yes"));
    assert.equal(await operation("clear"), true);
    assert.deepEqual(await downloads(), []);
    assert.deepEqual(await readFile(final), payload);
    assert.deepEqual((await readdir(directory)).filter((name) => name.startsWith(".netcatty-browser-download-") && !existingStage.has(name)), []);
    console.log("Authenticated native browser downloads reported progress, preserved two same-name files, saved a copy through the native dialog, cancelled the live response, and cleared history without deleting files.");
  } finally {
    await evaluate("window.nativeDownloadFixture?.off()").catch(() => {});
    for (const id of [browserId, other]) await call("closeHostBrowserPanel", id).catch(() => {});
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    for (const [path, expected] of filesToClean) {
      try {
        if ((await readFile(path)).equals(expected)) await unlink(path);
      } catch (error) {
        // eslint-disable-next-line no-unsafe-finally -- An undeletable fixture invalidates the test run.
        if (error.code !== "ENOENT") throw error;
      }
    }
  }
}
