"use strict";

// Exercise the actual initialization script. Only the WebView event transport
// and the Rust command boundary are provided by the test.
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { runInNewContext } = require("node:vm");
const source = readFileSync(join(__dirname, "../../../rust/app/src/bridge.js"), "utf8");

function createTauriWindow(invoke, navigator = { userAgent: "Windows", platform: "Win32" }) {
  const listeners = new Map();
  const window = new EventTarget();
  const document = new EventTarget();
  window.top = window;
  window.__TAURI__ = {
    core: { invoke: async (command, args) => invoke(command, structuredClone(args)) },
    event: {
      async listen(name, callback) {
        if (!listeners.has(name)) listeners.set(name, new Set());
        const handlers = listeners.get(name);
        handlers.add(callback);
        return () => handlers.delete(callback);
      },
    },
  };
  runInNewContext(source, {
    window, document, console, Event, TextEncoder, TextDecoder, setTimeout, clearTimeout, queueMicrotask,
    navigator,
    KeyboardEvent: class extends Event {
      constructor(type, { bubbles, cancelable, ...keys }) {
        super(type, { bubbles, cancelable });
        Object.assign(this, keys);
      }
    },
    location: new URL("http://tauri.localhost/"),
  }, { filename: "rust/app/src/bridge.js" });
  window.dispatchEvent(new Event("DOMContentLoaded"));
  return {
    api: window.netcatty,
    window,
    document,
    emit(name, payload) {
      const handlers = listeners.get(name);
      if (!handlers?.size) throw new Error("No listener for " + name);
      for (const handler of handlers) handler({ payload });
    },
  };
}

module.exports = { createTauriWindow };
