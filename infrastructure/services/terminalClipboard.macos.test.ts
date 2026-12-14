import assert from "node:assert/strict";
import test from "node:test";
import { readTerminalClipboardText, writeTerminalClipboardText } from "./terminalClipboard";

test("Desktop terminal copy/paste uses the lock-aware bridge even after an async lookup", async (t) => {
  const savedNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    for (const [key, descriptor] of [["navigator", savedNavigator], ["window", savedWindow]] as const) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });

  let nativeText = "";
  let browserText = "";
  let locked = false;
  const nav = {
    platform: "MacIntel",
    clipboard: {
      readText: async () => browserText,
      writeText: async (text: string) => { browserText = text; },
    },
  };
  const bridge = {
    readClipboardText: async () => {
      if (locked) throw new Error("Locked");
      return nativeText;
    },
    writeClipboardText: async (text: string) => {
      if (locked) return false;
      nativeText = text;
      return true;
    },
  };
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: nav });
  Object.defineProperty(globalThis, "window", { configurable: true, value: { netcatty: bridge } });
  const text = "中文\n$HOME";
  await writeTerminalClipboardText(text);
  assert.equal(await readTerminalClipboardText(), text);
  assert.equal(nativeText, text);
  assert.equal(browserText, "");
  locked = true;
  await assert.rejects(readTerminalClipboardText(), /Locked/);
  await assert.rejects(writeTerminalClipboardText("blocked"), /Clipboard write failed/);
  assert.equal(browserText, "");

  nav.platform = "Win32";
  await assert.rejects(readTerminalClipboardText(), /Locked/);
  await assert.rejects(writeTerminalClipboardText("blocked"), /Clipboard write failed/);
  locked = false;
  await writeTerminalClipboardText("Windows");
  assert.equal(await readTerminalClipboardText(), "Windows");
  assert.equal(nativeText, "Windows");
  assert.equal(browserText, "");
  Reflect.deleteProperty(globalThis, "window");
  await writeTerminalClipboardText("Preview");
  assert.equal(await readTerminalClipboardText(), "Preview");
});
