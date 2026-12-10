import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const before = "Handoff-Screen-Before-中文";
const during = "Handoff-Screen-During-中文";

async function until(read, label, predicate = Boolean) {
  const deadline = Date.now() + 16000;
  while (Date.now() < deadline) {
    const result = await read();
    if (predicate(result)) return result;
    await delay(55);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

async function type(view, text, root = "") {
  await view.evaluate("window.netcatty.windowFocus()");
  const selector = JSON.stringify(root + " .xterm-helper-textarea");
  await until(() => view.evaluate(`(() => {
    const input = [...document.querySelectorAll(${selector})].find((element) => element.getClientRects().length);
    if (!input) return false;
    input.focus();
    return document.activeElement === input;
  })()`), "keyboard focus in the visible terminal");
  await view.request("Input.insertText", { text });
  await view.request("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", text: "\r", windowsVirtualKeyCode: 13 });
  await view.request("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
}

const psQuote = (text) => "'" + text.replaceAll("'", "''") + "'";

async function waitForFile(file) {
  return until(() => readFile(file, "utf8").catch((error) => {
    if (error.code === "ENOENT") return "";
    throw error;
  }), file, (text) => text.length > 3);
}

async function openMovedTerminal(evaluate, connectWebView, session) {
  const tabLiteral = JSON.stringify(`[data-tab-id="${session}"]`);
  assert.equal(await evaluate(`(() => {
    const tab = document.querySelector(${tabLiteral});
    if (!tab) return false;
    const {x, y} = tab.getBoundingClientRect();
    tab.dispatchEvent(new MouseEvent('contextmenu', {bubbles: true, cancelable: true, button: 2, clientX: x + 15, clientY: y + 10}));
    return true;
  })()`), true);
  await until(() => evaluate(`(() => {
    const item = [...document.querySelectorAll('[role="menuitem"]')].find((element) =>
      /^(Move Tab to New Window|移动标签页到新窗口|移動分頁到新視窗)$/i.test(element.textContent.trim())
    );
    item?.click();
    return Boolean(item);
  })()`), "Move Tab to New Window menu item");
  const popup = await connectWebView("#/terminal-popup");
  await until(() => evaluate(`!document.querySelector(${tabLiteral})`), "source tab hidden after successful handoff");
  await until(() => popup.evaluate(`Boolean(document.querySelector('[data-section="terminal-popup"] .xterm-helper-textarea')?.getClientRects().length)`), "live input in attached window");
  return popup;
}

export async function checkRemoteHandoff(evaluate, connectWebView, session, counts, readInput) {
  const original = { ...counts };
  const popup = await openMovedTerminal(evaluate, connectWebView, session);
  try {
    await type(popup, "netcatty-moved-ssh-input");
    await until(() => readInput(original.shells).includes("netcatty-moved-ssh-input"), "input on the original SSH channel");
    assert.equal(counts.ssh, original.ssh);
    assert.equal(counts.auth, original.auth);
    assert.equal(counts.shells, original.shells);
    const closed = new Promise((resolve) => popup.socket.addEventListener("close", () => resolve(true), { once: true }));
    void popup.evaluate("window.netcatty.windowClose()").catch(() => {});
    assert.equal(await Promise.race([closed, delay(12000).then(() => false)]), true);
    await until(() => evaluate(`Boolean(document.querySelector(${JSON.stringify(`[data-tab-id="${session}"]`)}))`), "original SSH tab returned");
    await evaluate(`window.netcatty.writeToSession(${JSON.stringify(session)}, 'netcatty-returned-ssh-input\\r')`);
    await until(() => readInput(original.shells).includes("netcatty-returned-ssh-input"), "input after returning the SSH channel");
    console.log("Moving the original saved-host tab and returning it preserved its live SSH channel without reconnecting or opening another shell.");
  } finally {
    popup.socket.close();
  }
}

export async function checkLiveHandoff(home, connectWebView, profile, shellPid) {
  const { evaluate } = home;
  const session = await until(() => evaluate(`(() => [...document.querySelectorAll('[data-session-id]')].find(
    (element) => element.querySelector('.xterm-helper-textarea') && element.getClientRects().length > 0
  )?.dataset.sessionId)()`), "original running PowerShell tab");
  const tabLiteral = JSON.stringify(`[data-tab-id="${session}"]`);
  const readyFile = path.join(profile, "live-handoff-ready.txt");
  const popupFile = path.join(profile, "live-handoff-popup.txt");
  const homeFile = path.join(profile, "live-handoff-home.txt");
  const unauthorized = await evaluate(`window.netcatty.requestTerminalSessionSnapshot(${JSON.stringify(session)}, crypto.randomUUID())`);
  assert.equal(unauthorized.success, false);
  await evaluate(`(() => {
    window.handoffSnapshots = [];
    window.stopHandoffObservation = window.netcatty.onTerminalSessionApplySnapshot((payload) => {
      if (payload.sessionId === ${JSON.stringify(session)}) window.handoffSnapshots.push(payload.snapshot);
      return false;
    });
  })()`);

  const close = async (popup, osClose = false) => {
    const closed = new Promise((resolve) => popup.socket.addEventListener("close", () => resolve(true), { once: true }));
    const action = osClose ? "window.netcatty.windowClose()"
      : `document.querySelector('[data-section="terminal-popup-titlebar"] button[aria-label="Close"]').click()`;
    void popup.evaluate(action).catch(() => {});
    assert.equal(await Promise.race([closed, delay(13000).then(() => false)]), true, "native popup closed");
    await until(() => evaluate(`Boolean(document.querySelector(${tabLiteral}))`), "return of the same terminal tab");
    await evaluate(`document.querySelector(${tabLiteral})?.click()`);
    await until(() => evaluate(`Boolean(document.querySelector(${JSON.stringify(`[data-session-id="${session}"] .xterm-helper-textarea`)})?.getClientRects().length)`), "reattached home xterm");
  };

  let popup;
  try {
    await type(home, `$global:NetcattyHandoff='kept-中文'; Write-Output ('Handoff-Screen-' + 'Before-' + '中文'); 1..60 | ForEach-Object { Write-Output ('scrollback ' + $_) }; Set-Content -LiteralPath ${psQuote(readyFile)} -Value $PID`);
    assert.equal(Number((await waitForFile(readyFile)).trim()), shellPid);
    popup = await openMovedTerminal(evaluate, connectWebView, session);
    await type(popup, `Write-Output ('Handoff-Screen-' + 'During-' + '中文'); Set-Content -LiteralPath ${psQuote(popupFile)} -Value "$PID|$NetcattyHandoff"`);
    assert.equal((await waitForFile(popupFile)).trim(), `${shellPid}|kept-中文`);
    await close(popup);
    popup = undefined;
    const snapshots = await until(() => evaluate("window.handoffSnapshots"), "snapshot returned by the first popup", (rows) => rows.length === 1);
    assert(snapshots[0].includes(before), "original scrollback preserved in the attached renderer");
    assert(snapshots[0].includes(during), "popup output captured in the reverse snapshot");

    await type(home, `Set-Content -LiteralPath ${psQuote(homeFile)} -Value "$PID|$NetcattyHandoff"`, `[data-session-id="${session}"]`);
    assert.equal((await waitForFile(homeFile)).trim(), `${shellPid}|kept-中文`);
    popup = await openMovedTerminal(evaluate, connectWebView, session);
    await close(popup, true);
    popup = undefined;
    const returned = await until(() => evaluate("window.handoffSnapshots"), "snapshot from the reopened popup", (rows) => rows.length === 2);
    assert(returned[1].includes(before) && returned[1].includes(during), "home applied the reverse snapshot before reattachment");
    assert.equal(process.kill(shellPid, 0), true);
    console.log("The original Move Tab action preserved the same PowerShell PID, environment and scrollback in both directions. The custom close button and native close handshake returned the existing tab.");
    return session;
  } finally {
    if (popup?.socket.readyState === WebSocket.OPEN) {
      void popup.evaluate("window.netcatty.windowClose()").catch(() => {});
      popup.socket.close();
    }
    await evaluate("window.stopHandoffObservation?.()").catch(() => {});
  }
}

export async function closeHomeWithMovedTerminal(home, connectWebView, profile, shellPid, session) {
  const popup = await openMovedTerminal(home.evaluate, connectWebView, session);
  try {
    const homeClosed = new Promise((resolve) => home.socket.addEventListener("close", () => resolve(true), { once: true }));
    void home.evaluate("window.netcatty.windowClose()").catch(() => {});
    assert.equal(await Promise.race([homeClosed, delay(12000).then(() => false)]), true, "the original home window closed");
    assert.equal(process.kill(shellPid, 0), true);
    const marker = path.join(profile, "live-handoff-after-home-close.txt");
    await type(popup, `Set-Content -LiteralPath ${psQuote(marker)} -Value "$PID|$NetcattyHandoff"`);
    assert.equal((await waitForFile(marker)).trim(), `${shellPid}|kept-中文`);
    const closed = new Promise((resolve) => popup.socket.addEventListener("close", () => resolve(true), { once: true }));
    void popup.evaluate("window.netcatty.windowClose()").catch(() => {});
    assert.equal(await Promise.race([closed, delay(12000).then(() => false)]), true);
    console.log("The moved PowerShell session kept accepting input after its source window closed. Closing the remaining popup ended the desktop and shell.");
  } finally {
    popup.socket.close();
  }
}
