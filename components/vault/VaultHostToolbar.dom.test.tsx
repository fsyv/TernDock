import assert from "node:assert/strict";
import test from "node:test";
import React from "react";
import { loadLocaleMessages } from "../../application/i18n/messages";
import { I18nProvider } from "../../application/i18n/I18nProvider";
import { createDomRenderer, installDomEnvironment, runWithAct } from "../test-support/renderReactDom";

test("the Chinese host toolbar names each button and restores focus after keyboard selection", async t => {
  await loadLocaleMessages("zh-CN");
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const globals = {
    localStorage: env.window.localStorage, Element: env.window.Element, HTMLButtonElement: env.window.HTMLButtonElement,
    HTMLInputElement: env.window.HTMLInputElement, NodeFilter: env.window.NodeFilter, SVGElement: env.window.SVGElement,
    MutationObserver: env.window.MutationObserver, StorageEvent: env.window.StorageEvent,
    ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
    requestAnimationFrame: (cb: FrameRequestCallback) => setTimeout(() => cb(Date.now()), 0),
    cancelAnimationFrame: clearTimeout,
  };
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries(globals)) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  t.after(async () => {
    await renderer.unmount();
    for (const [key, value] of previous) {
      if (value) Object.defineProperty(globalThis, key, value);
      else Reflect.deleteProperty(globalThis, key);
    }
    env.cleanup();
  });
  const { VaultView } = await import("../VaultView");
  const { TooltipProvider } = await import("../ui/tooltip");
  const props = {
    hosts: [], keys: [], identities: [], proxyProfiles: [], snippets: [], snippetPackages: [], customGroups: [],
    knownHosts: [], managedSources: [], groupConfigs: [], sessionCount: 0, keyBindings: [], terminalFontSize: 14,
  } as unknown as React.ComponentProps<typeof VaultView>;
  await renderer.render(<I18nProvider locale="zh-CN"><TooltipProvider><VaultView {...props} /></TooltipProvider></I18nProvider>);
  const toolbar = env.document.querySelector('[data-section="vault-hosts-header"]');
  assert.ok(toolbar);
  const find = (label: string) => {
    const button = toolbar.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    assert.ok(button, label);
    return button;
  };
  const sort = find("排序方式，手动顺序");
  const view = find("视图模式，网格");
  find("按标签筛选");
  const multi = find("多选");
  for (const button of [view, sort]) {
    await runWithAct(() => button.click());
    const menu = env.document.querySelector('[role="menu"]');
    assert.ok(menu);
    const items = menu.querySelectorAll("button");
    assert.equal(env.document.activeElement, items[0]);
    await runWithAct(() => { items[0].dispatchEvent(new env.window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })); });
    assert.equal(env.document.activeElement, items[1]);
    await runWithAct(() => items[1].click());
    assert.equal(env.document.activeElement, button);
  }
  find("视图模式，列表");
  find("排序方式，A-z");
  assert.equal(multi.getAttribute("aria-pressed"), "false");
  await runWithAct(() => multi.click());
  assert.equal(multi.getAttribute("aria-pressed"), "true");
});
