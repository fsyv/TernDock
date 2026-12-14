"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { setImmediate: settle } = require("node:timers/promises");
const { createTauriWindow } = require("./__fixtures__/tauriWindow.cjs");

function desktop(initiallyFullscreen = false) {
  const actions = [];
  let fullscreen = initiallyFullscreen;
  let pause;
  const { window, document } = createTauriWindow(async (name, input) => {
    if (name === "window_state" && input.kind === "fullscreen") return fullscreen;
    if (name !== "window_action") return;
    actions.push(input.action);
    if (pause) await pause;
    fullscreen = input.action === "enter-pane-fullscreen";
  });
  const attrs = new Map();
  const root = {
    isConnected: true,
    matches: selector => selector === '[data-section="remote-desktop-pane"]',
    setAttribute: (key, value) => attrs.set(key, value),
    removeAttribute: key => attrs.delete(key),
    showPopover: () => assert.equal(attrs.get("popover"), "manual"),
  };
  const toggle = active => window.netcatty.windowSetPaneFullscreen(root, active);
  return {
    actions, toggle, document, root, attrs, window,
    hold(promise) { pause = promise; },
    restore() { fullscreen = false; window.dispatchEvent(new Event("resize")); },
  };
}

test("Windows keeps an already-fullscreen native window intact on pane exit", async () => {
  const view = desktop(true);
  view.toggle(true);
  await settle();
  view.toggle(false);
  await settle();
  assert.deepEqual(view.actions, []);
});

test("exiting during the native fullscreen transition restores the original window once", async () => {
  const view = desktop();
  let release;
  view.hold(new Promise(resolve => { release = resolve; }));
  view.toggle(true);
  await settle();
  assert.deepEqual(view.actions, ["enter-pane-fullscreen"]);
  view.toggle(false);
  release();
  await settle();
  assert.deepEqual(view.actions, ["enter-pane-fullscreen", "exit-pane-fullscreen"]);
});

test("native restore clears the top layer and the next session can enter again", async () => {
  const view = desktop();
  view.toggle(true);
  await settle();
  view.restore();
  await settle();
  assert.equal(view.attrs.size, 0);
  view.toggle(true);
  await settle();
  view.toggle(false);
  await settle();
  assert.deepEqual(view.actions, ["enter-pane-fullscreen", "enter-pane-fullscreen", "exit-pane-fullscreen"]);
});

test("fullscreen closes only for its owning pane, even when the tab has been removed", async () => {
  const view = desktop();
  const changes = [];
  view.document.addEventListener("terndock-pane-fullscreenchange", () => {
    changes.push(view.attrs.has("data-pane-fullscreen"));
  });
  await view.toggle(true);
  await view.window.netcatty.windowSetPaneFullscreen({}, false);
  assert.deepEqual(changes, [true]);
  view.root.isConnected = false;
  await view.toggle(false);
  assert.deepEqual(changes, [true, false]);
  assert.equal(view.attrs.size, 0);
  assert.deepEqual(view.actions, ["enter-pane-fullscreen", "exit-pane-fullscreen"]);
  await assert.rejects(view.toggle(true), /not available/);
});

test("a rejected native transition restores the pane and allows a new entry", async () => {
  const view = desktop();
  let reject;
  view.hold(new Promise((_, fail) => { reject = fail; }));
  const attempt = view.toggle(true);
  await settle();
  reject(new Error("transition failed"));
  await assert.rejects(attempt, /transition failed/);
  assert.equal(view.attrs.size, 0);
  view.hold(null);
  await view.toggle(true);
  assert.equal(view.attrs.get("popover"), "manual");
  await view.toggle(false);
  assert.equal(view.attrs.size, 0);
});
