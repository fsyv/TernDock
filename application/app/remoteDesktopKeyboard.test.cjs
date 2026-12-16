"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { setImmediate: settle } = require("node:timers/promises");
const { createTauriWindow } = require("./__fixtures__/tauriWindow.cjs");

function fixture(platform) {
  const { api, window, document } = createTauriWindow(async () => {}, platform);
  const grabs = [];
  window.__TAURI__.core.Channel = class {};
  window.__TAURI__.core.invoke = async (cmd, args) => {
    if (cmd === "set_remote_desktop_keyboard_grab") {
      grabs.push(args);
      return { active: args.active };
    }
  };
  document.hasFocus = () => true;
  function canvas() {
    const events = [];
    const target = new EventTarget();
    target.matches = selector => selector === 'canvas[data-remote-keyboard]';
    target.closest = selector => selector === '[data-remote-desktop-capture="true"]';
    for (const name of ["keydown", "keyup"]) {
      target.addEventListener(name, e => events.push([name, e.code, e.metaKey, e.repeat]));
    }
    document.activeElement = target;
    document.dispatchEvent(new Event("focusin"));
    return events;
  }
  return { desktop: api.remoteDesktop, window, document, grabs, canvas };
}

test("Win+D reaches only the active remote canvas, never a dialog or a later session", async () => {
  const { desktop, document, grabs, canvas, window } = fixture();
  const first = canvas();
  await desktop.setKeyboardGrab(true);
  const old = grabs[0].shortcuts;
  old.onmessage([91, true, false, true, false, false]);
  old.onmessage([68, true, false, true, false, false]);
  old.onmessage([68, false, false, true, false, false]);
  old.onmessage([91, false, false, false, false, false]);
  assert.deepEqual(first, [
    ["keydown", "MetaLeft", true, false], ["keydown", "KeyD", true, false],
    ["keyup", "KeyD", true, false], ["keyup", "MetaLeft", false, false],
  ]);
  document.activeElement = null;
  document.dispatchEvent(new Event("focusout"));
  await settle();
  assert.equal(grabs.at(-1).active, false);
  const next = canvas();
  await settle();
  old.onmessage([68, true, false, true, false, false]);
  assert.deepEqual(next, []);
  const current = grabs.at(-1).shortcuts;
  current.onmessage([9, true, false, false, true, false]);
  window.dispatchEvent(new Event("blur"));
  current.onmessage([68, true, false, true, false, false]);
  await settle();
  assert.equal(grabs.at(-1).active, false);
  assert.deepEqual(next, [["keydown", "Tab", false, false]]);
});

test("switching to local before the queued grab takes effect cancels it", async () => {
  const { desktop, grabs, canvas } = fixture();
  canvas();
  await Promise.all([desktop.setKeyboardGrab(true), desktop.setKeyboardGrab(false)]);
  assert.equal(grabs.some(entry => entry.active), false);
});

test("hiding the window releases capture and restoring focus alone does not take it back", async () => {
  const { desktop, document, grabs, canvas } = fixture();
  const keys = canvas();
  await desktop.setKeyboardGrab(true);
  document.hidden = true;
  document.dispatchEvent(new Event("visibilitychange"));
  await settle();
  document.hidden = false;
  document.dispatchEvent(new Event("visibilitychange"));
  document.dispatchEvent(new Event("focusin"));
  await settle();
  grabs[0].shortcuts.onmessage([91, true, false, true, false, false]);
  assert.deepEqual(keys, []);
  assert.deepEqual(grabs.map(g => g.active), [true, false]);
});

test("a rejected native grab leaves the desktop in local mode", async () => {
  const { desktop, window, canvas } = fixture();
  const keys = canvas();
  let channel;
  window.__TAURI__.core.invoke = async (_, args) => {
    if (args.active) channel = args.shortcuts;
    return { active: false };
  };
  assert.equal((await desktop.setKeyboardGrab(true)).active, false);
  channel.onmessage([91, true, false, true, false, false]);
  assert.deepEqual(keys, []);
});

test("macOS keeps the native Command path, even with app shortcuts forwarded", async () => {
  const { desktop, grabs, canvas } = fixture({ userAgent: "Macintosh", platform: "MacIntel" });
  canvas();
  assert.equal((await desktop.setKeyboardGrab(true)).active, true);
  await desktop.setKeyboardGrab(false);
  assert.deepEqual(grabs, []);
});
