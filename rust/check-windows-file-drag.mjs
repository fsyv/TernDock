import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, readFile } from "node:fs/promises";
import path from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

async function waitFor(read, message) {
  for (let retry = 0; retry < 120; retry += 1) {
    const value = await read();
    if (value) return value;
    await delay(80);
  }
  assert.fail("Timed out waiting for " + message);
}

async function openLocalPane(evaluate, directory) {
  assert(await evaluate(`(() => {
    const tab = document.querySelector('[data-tab-id="sftp"]');
    tab?.click();
    return Boolean(tab);
  })()`));
  await waitFor(() => evaluate(`(() => {
    const visible = node => node?.getClientRects().length > 0;
    const pane = document.querySelector('[data-section="sftp-main-split"] > [data-sftp-pane-side="left"]');
    if (visible(pane?.querySelector('[data-section="terminal-sftp-path"]'))) return true;
    const picker = [...document.querySelectorAll('[data-host-picker-virtual="sftp"]')].find(visible);
    if (picker) {
      [...picker.querySelectorAll('span')].find(node => /^(Local filesystem|本地文件系统|本機檔案系統)$/i.test(node.textContent.trim()))?.click();
    } else {
      [...pane?.querySelectorAll('button') ?? []].find(node => visible(node)
        && /^(Select host|选择主机|選擇主機)$/i.test(node.textContent.trim()))?.click();
    }
    return false;
  })()`), "the original local SFTP pane");
  const selector = '[data-sftp-pane-side="left"] [data-section="terminal-sftp-path"]';
  assert(await evaluate("(() => { const path = document.querySelector(" + JSON.stringify(selector) + "); path?.dispatchEvent(new MouseEvent('dblclick',{bubbles:true,button:0})); return Boolean(path); })()"));
  await waitFor(() => evaluate("(() => { const input = document.querySelector(" + JSON.stringify(selector + " input") + "); if (!input) return false; " +
    "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input," + JSON.stringify(directory) + "); input.dispatchEvent(new Event('input',{bubbles:true})); return true; })()"), "the original editable SFTP path");
  await evaluate("document.querySelector(" + JSON.stringify(selector + " input") + ")?.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',code:'Enter',bubbles:true}))");
  await waitFor(() => evaluate("Boolean(document.querySelector('[data-sftp-pane-side=\"left\"] [data-entry-name=\"panel-fixture.tgz\"]'))"), "the fixture archive in SFTP");
}

export async function checkWindowsFileDrag({ evaluate }, appPid, profile) {
  const product = process.env.NETCATTY_TEST_PRODUCT_NAME;
  assert.match(product, /^(?:TernDock|(?:TernDock|Netcatty) Windows (?:Acceptance|Verification) [a-z0-9-]+)$/i);
  assert.equal((await evaluate("window.netcatty.getAppInfo()")).name, product);
  const name = "panel-fixture.tgz";
  const source = path.join(profile, name);
  const target = path.join(profile, "Explorer 放置验收");
  await mkdir(target);
  const bytes = await readFile(source);
  await openLocalPane(evaluate, profile);
  const noGesture = await evaluate("netcatty.startLocalFileDrag({requestId:'no-pointer',paths:[" + JSON.stringify(source) + "]})");
  assert.deepEqual(noGesture, { started: false, error: "Start a new mouse drag to share local files" });

  const nativeGesture = fileURLToPath(new URL("./check-windows-file-drag.ps1", import.meta.url));
  const child = spawn("powershell.exe", ["-NoProfile", "-NonInteractive", "-File", nativeGesture, "-SourceProcessId", String(appPid)], {
    windowsHide: true, stdio: ["pipe", "pipe", "pipe"],
    env: { ...process.env, NETCATTY_TEST_EXPLORER_TARGET: target },
  });
  let stderr = "";
  child.stderr.on("data", data => { stderr += data; });
  const exited = new Promise((resolve, reject) => {
    child.once("exit", resolve);
    child.once("error", reject);
  });
  const output = createInterface({ input: child.stdout });
  const marker = "NETCATTY_DRAG_READY ";
  const ready = new Promise(resolve => {
    output.on("line", line => {
      if (line.startsWith(marker)) resolve(JSON.parse(line.slice(marker.length)));
    });
  });
  try {
    const bounds = await Promise.race([ready, exited.then(() => null), delay(20000, null, { ref: false })]);
    assert(bounds, stderr || "Native Explorer did not position its drop window");
    await evaluate("netcatty.openMainWindow()");
    await waitFor(() => evaluate("document.hasFocus()"), "the source WebView to receive native input");
    const coordinates = await evaluate(`(() => {
      const row = document.querySelector('[data-sftp-pane-side="left"] [data-entry-name="panel-fixture.tgz"]');
      if (!row) return null;
      window.testDragInput = [];
      for (const type of ['pointerdown', 'dragstart', 'dragend']) {
        document.addEventListener(type, event => {
          if (testDragInput.length < 10) testDragInput.push({
            type, trusted: event.isTrusted, file: event.target.closest('[data-entry-name]')?.getAttribute('data-entry-name'),
          });
        }, {capture:true, once:true});
      }
      row.scrollIntoView({block:'center'});
      const rect = row.getBoundingClientRect();
      const x = rect.left + Math.min(rect.width * .4, 120);
      const y = rect.top + rect.height / 2;
      if (document.elementFromPoint(x, y)?.closest('[data-entry-name]') !== row) return null;
      return { x, y, innerWidth, innerHeight };
    })()`);
    assert(coordinates, "The original SFTP pane displayed the fixture file");
    child.stdin.end(JSON.stringify({
      x: Math.round(bounds.x + coordinates.x * bounds.width / coordinates.innerWidth),
      y: Math.round(bounds.y + coordinates.y * bounds.height / coordinates.innerHeight),
    }) + "\n");
    const status = await Promise.race([exited, delay(10000, null, { ref: false })]);
    assert.equal(status, 0, stderr);
    let copied;
    for (let retry = 0; retry < 50 && !copied; retry += 1) {
      copied = await readFile(path.join(target, name)).catch(error => { if (error.code !== "ENOENT") throw error; });
      if (!copied) await delay(100);
    }
    if (!copied) {
      const trace = await evaluate("({events: window.testDragInput, toast: document.body.innerText.slice(-600)})");
      assert.fail("Explorer did not receive the original pane's drag. " + JSON.stringify(trace));
    }
    assert.deepEqual(copied, bytes, "The actual Windows Explorer drop copied the archive exactly");
    assert.deepEqual(await readFile(source), bytes);
    console.log("The original SFTP pane dragged the archive into a real Explorer folder, preserving the source and exact bytes.");
  } finally {
    child.stdin.end();
    output.close();
  }
}
