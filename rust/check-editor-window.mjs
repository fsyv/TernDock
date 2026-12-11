import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";

async function until(read, description) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) {
    const value = await read();
    if (value) return value;
    await delay(80);
  }
  assert.fail("Timed out waiting for " + description);
}

const js = JSON.stringify;
const popOut = ["Open in editor window", "在编辑器窗口打开", "在編輯器視窗開啟"];
const dock = ["Dock to main window", "停靠回主窗口", "停靠回主視窗"];
const save = ["Save to Remote", "保存到远程", "儲存到遠端"];
const cancel = ["Cancel", "取消"];

function click(view, labels, selector = "button") {
  return view.evaluate(`(() => {
    const button = [...document.querySelectorAll(${js(selector)})].find(node =>
      node.getClientRects().length && getComputedStyle(node).visibility === "visible" && !node.disabled
      && [node.textContent.trim(), node.getAttribute("aria-label")].some(name => ${js(labels)}.includes(name)));
    button?.click();
    return Boolean(button);
  })()`);
}

function shows(view, text) {
  return view.evaluate(`[...document.querySelectorAll(".monaco-editor .view-lines")].some(node =>
    node.getClientRects().length && getComputedStyle(node).visibility === "visible"
    && node.textContent.replaceAll("\u00a0", " ").includes(${js(text)})
  )`);
}

async function replace(view, content) {
  await until(() => view.evaluate(`(() => {
    const editor = [...document.querySelectorAll(".monaco-editor")].find(node =>
      node.getClientRects().length && getComputedStyle(node).visibility === "visible");
    const area = editor?.querySelector("textarea.inputarea, [role=textbox], [contenteditable=true]");
    if (!area || area.readOnly || area.getAttribute("aria-readonly") === "true") return false;
    area.focus();
    return document.activeElement === area;
  })()`), "editable Monaco keyboard input");
  await view.request("Input.dispatchKeyEvent", { type: "rawKeyDown", key: "a", code: "KeyA", windowsVirtualKeyCode: 65, modifiers: 2 });
  await view.request("Input.dispatchKeyEvent", { type: "keyUp", key: "a", code: "KeyA", windowsVirtualKeyCode: 65, modifiers: 2 });
  await view.request("Input.insertText", { text: content });
  await until(() => shows(view, content), "edited Monaco content " + content);
}

export async function checkEditorWindow(home, connect, { name, input, readSource, beforeFirstSave }) {
  const saved = "saved-detached-window-中文";
  const dirty = "pending-dock-中文";
  await until(() => home.evaluate(`(() => {
    const row = [...document.querySelectorAll('[data-sftp-pane-side="left"] [data-entry-name]')]
      .find(node => node.dataset.entryName === ${js(name)} && node.getClientRects().length);
    if (!row) return false;
    row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 160, clientY: 220 }));
    return true;
  })()`), "text file in the original SFTP panel");
  await until(() => click(home, ["Edit", "编辑", "編輯"], '[role="menuitem"]'), "original Edit action");
  await until(() => shows(home, input), "the original Monaco editor in the source window").catch(async error => {
    const state = await home.evaluate(`({ lines: [...document.querySelectorAll('.monaco-editor .view-lines')]
      .map(node => node.textContent.slice(0, 150)), alerts: [...document.querySelectorAll('[role=alert], [data-sonner-toast]')]
      .map(node => node.textContent.slice(0, 150)) })`);
    throw new Error(`${error.message}\nEditor: ${js(state)}`, { cause: error });
  });
  await until(() => click(home, popOut), "original Open in Editor Window button");
  const peer = await connect("#/editor-window");
  const closed = new Promise(resolve => peer.socket.addEventListener("close", resolve, { once: true }));
  try {
    await until(() => shows(peer, input), "the detached Monaco editor with the original text");
    await replace(peer, saved);
    await beforeFirstSave?.();
    await until(() => click(peer, save), "Save to Remote in the detached editor");
    await until(async () => (await readSource()) === saved, "the detached editor's file bytes").catch(async error => {
      const status = await peer.evaluate(`document.body.innerText.slice(-800)`);
      throw new Error(`${error.message}\nEditor status: ${status}`, { cause: error });
    });
    await until(() => peer.evaluate(`[...document.querySelectorAll('button')].some(button =>
      !button.disabled && ${js(save)}.includes(button.textContent.trim())
    )`), "the detached editor to finish saving");
    await replace(peer, dirty);
    const hasPrompt = () => peer.evaluate(`[...document.querySelectorAll('[role=alertdialog],[role=dialog]')].some(node =>
      node.textContent.includes(${js(name)}))`);
    await home.evaluate("window.netcatty.setCloseToTray(false)");
    for (const target of [home, peer]) {
      await target.evaluate("window.netcatty.windowClose()");
      await until(hasPrompt, "the original native-close confirmation");
      await until(() => click(peer, cancel, '[role=alertdialog] button, [role=dialog] button'), "Cancel for the native close");
      await until(async () => !await hasPrompt(), "the close confirmation to dismiss");
      assert.equal(await home.evaluate("Boolean(window.netcatty)"), true);
    }
    assert.equal(await readSource(), saved);
    await until(() => shows(peer, dirty), "retained unsaved text after cancel");
    await until(() => click(peer, dock), "original Dock to Main Window button");
    await until(() => shows(home, dirty), "the same dirty text in the docked editor");
    assert.equal(await Promise.race([closed.then(() => true), delay(8000).then(() => false)]), true);
    assert.equal(await readSource(), saved);
    await until(() => click(home, save), "Save to Remote in the docked editor");
    await until(async () => (await readSource()) === dirty, "the docked editor's file bytes");
    await until(() => click(home, popOut), "detaching the same file again");
    const reopened = await connect("#/editor-window");
    const reopenedClosed = new Promise(resolve => reopened.socket.addEventListener("close", resolve, { once: true }));
    const finalText = "saved-while-closing-中文";
    try {
      await until(() => shows(reopened, dirty), "the reopened editor's saved text");
      await replace(reopened, finalText);
      await reopened.evaluate("window.netcatty.windowClose()");
      await until(() => click(reopened, ["Save and close", "保存并关闭", "儲存並關閉"], '[role=dialog] button'),
        "the native Save and Close action");
      await until(async () => (await readSource()) === finalText, "the bytes saved while closing");
      assert.equal(await Promise.race([reopenedClosed.then(() => true), delay(8000).then(() => false)]), true);
    } finally {
      reopened.socket.close();
    }
    console.log(`The original file pane detached ${name}, preserved text on both close cancellations, docked unsaved text, and saved exact bytes from both windows and on native close.`);
  } finally {
    peer.socket.close();
  }
}

