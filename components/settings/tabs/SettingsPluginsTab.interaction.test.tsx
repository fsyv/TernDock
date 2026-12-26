import assert from 'node:assert/strict';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import React, { act } from 'react';
import { createDomRenderer, installDomEnvironment } from '../../test-support/renderReactDom';

test('native-only settings show signed desktop packages without requesting a browser catalog', async t => {
  const dom = installDomEnvironment();
  const restored = new Map<string, PropertyDescriptor | undefined>();
  for (const key of ['NodeFilter', 'MutationObserver', 'HTMLInputElement', 'Element', 'DocumentFragment']) {
    restored.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, value: dom.window[key as keyof Window] });
  }
  t.after(() => {
    for (const [key, property] of restored) {
      if (property) Object.defineProperty(globalThis, key, property);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  const previousRaf = globalThis.requestAnimationFrame;
  const previousCancel = globalThis.cancelAnimationFrame;
  globalThis.requestAnimationFrame = callback => setTimeout(() => callback(0), 0) as unknown as number;
  globalThis.cancelAnimationFrame = handle => clearTimeout(handle);
  const { I18nProvider } = await import('../../../application/i18n/I18nProvider');
  const { Tabs } = await import('../../ui/tabs');
  const { default: SettingsPluginsTab } = await import('./SettingsPluginsTab');
  const renderer = await createDomRenderer(dom.document);
  t.after(async () => {
    await renderer.unmount();
    globalThis.requestAnimationFrame = previousRaf;
    globalThis.cancelAnimationFrame = previousCancel;
    dom.cleanup();
  });
  let browserRequests = 0;
  const unsupported = async () => { ++browserRequests; throw new Error('Native only'); };
  Object.assign(dom.window, { netcatty: {
    async getPluginRuntimeStatus() { return { available: true, nativeDesktopOnly: true }; },
    async selectFile() { return 'test.ncpkg'; },
    async installPluginPackage() {
      throw new Error('Plugin is incompatible: Host Netcatty version 0.0.0 does not satisfy >=1.2.3');
    },
    async listPlugins() { return [{
      id: 'td.remote', enabled: true, activeVersion: '1.0.0', runtime: { status: 'stopped' },
      manifest: { name: 'TD Remote', main: { native: { api: 2, kind: 'desktop', capabilities: ['lan'] } } },
    }]; },
    getPluginContributions: unsupported, getPluginLogStatus: unsupported,
    listPluginSources: unsupported, listPluginCatalog: unsupported,
  } });
  await renderer.render(<I18nProvider locale="en"><Tabs defaultValue="plugins"><SettingsPluginsTab /></Tabs></I18nProvider>);
  assert.match(renderer.container.textContent!, /TD Remote/);
  assert.match(renderer.container.textContent!, /Install from file/);
  assert.doesNotMatch(renderer.container.textContent!, /Browse|Install Host here/);
  assert.equal(renderer.container.querySelector('form'), null);
  const installButton = [...renderer.container.querySelectorAll('button')].find(b => b.textContent === 'Install from file')!;
  await act(async () => installButton.click());
  const alert = () => renderer.container.querySelector('[role=alert]')?.textContent ?? '';
  assert.match(alert(), /TernDock >=1\.2\.3.*no version number/);
  await renderer.render(<I18nProvider locale="zh-CN"><Tabs defaultValue="plugins"><SettingsPluginsTab /></Tabs></I18nProvider>);
  assert.match(alert(), /TernDock >=1\.2\.3.*未设置版本号/);
  const installed = {
    id: 'td.remote', enabled: false, activeVersion: '1.1.0', otherVersions: ['0.9.0', '1.0.0'], archiveSha256: 'a'.repeat(64),
    runtime: { status: 'stopped' },
    manifest: { name: 'TD Remote', main: { native: { api: 2, kind: 'desktop', capabilities: ['lan'] } } },
  };
  Object.assign(dom.window.netcatty!, {
    async installPluginPackage() { return installed; },
    async listPlugins() { return [installed]; },
  });
  await act(async () => installButton.click());
  assert.match(renderer.container.textContent!, /TD Remote 1\.1\.0 .*请核对权限后启用/);
  assert.equal(alert(), '');
  await act(async () => installButton.click());
  assert.match(renderer.container.textContent!, /相同版本，当前设置保持不变/);
  assert.equal(browserRequests, 0);
  let imports = 0;
  const preview = {
    archiveSha256: 'b'.repeat(64),
    manifest: { id: 'td.remote', version: '1.2.0', publisher: 'TernDock', name: 'TD Remote',
      main: { native: { api: 2, kind: 'desktop', capabilities: ['lan', 'input', 'files'] } } },
  };
  Object.assign(dom.window.netcatty!, {
    async previewLocalPlugin() { return preview; },
    async installPluginPackage(_path: string, options: unknown) {
      imports++;
      assert.deepEqual(options, { enable: false, reviewed: preview });
      return installed;
    },
  });
  await act(async () => installButton.click());
  assert.equal(imports, 0);
  const dialog = () => dom.document.querySelector('[role=dialog]')!;
  assert.equal(dialog().querySelectorAll('strong').length, 2);
  assert.match(dialog().textContent!, /手动确认时默认仅观看.*访问密码/);
  const decide = async (text: string) => {
    const button = [...dialog().querySelectorAll('button')].find(b => b.textContent === text);
    assert.ok(button);
    await act(async () => button.click());
  };
  await decide('取消');
  assert.equal(imports, 0);
  await act(async () => installButton.click());
  await decide('确认安装');
  assert.equal(imports, 1);
  Object.assign(dom.window.netcatty!, { async previewLocalPlugin() { throw new Error('Incomplete or invalid plugin archive'); } });
  await act(async () => installButton.click());
  assert.match(alert(), /重新下载.*未受影响/);
  assert.equal(imports, 1);
  const deleted: string[][] = [];
  Object.assign(dom.window.netcatty!, {
    async uninstallPlugin() { assert.fail('Deleting old versions must not uninstall the extension'); },
    async nativeDesktop(id: string, action: string, request: { versions: string[]; archiveSha256: string }) {
      assert.equal(action, 'removeVersions');
      assert.equal(id, installed.id);
      assert.equal(request.archiveSha256, installed.archiveSha256);
      deleted.push(request.versions);
      installed.otherVersions = installed.otherVersions.filter(v => !request.versions.includes(v));
      return installed;
    },
  });
  const previousButton = async (label: string) => {
    const button = [...renderer.container.querySelectorAll('button')].find(b => b.textContent === label);
    assert.ok(button);
    await act(async () => button.click());
  };
  await previousButton('删除');
  assert.match(dialog().textContent!, /0\.9\.0/);
  await decide('取消');
  assert.equal(deleted.length, 0);
  await previousButton('删除全部旧版本');
  assert.match(dialog().textContent!, /0\.9\.0、1\.0\.0/);
  await decide('删除旧版本');
  assert.deepEqual(deleted, [['0.9.0', '1.0.0']]);
  assert.doesNotMatch(renderer.container.textContent!, /删除全部旧版本/);
  const { standbyNotice } = await import('./DesktopCapabilityReview');
  const id = 'terndock.host';
  assert.match(standbyNotice({ id, standby: 'notInstalled' }, true).label, /未安装/);
  assert.equal(standbyNotice({ id, standby: 'stopped', standbyOwned: true }, true).removable, true);
  assert.equal(standbyNotice({ id, standby: 'available', standbyOwned: false }, true).removable, false);
  assert.match(standbyNotice(undefined, true).label, /如已安装/);
});

test('landing settings entry targets the declared plugin and a manager tab roundtrip clears selection consistently', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>', { pretendToBeVisual: true, url: 'http://localhost' });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  const install = (key: string, value: unknown) => {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  };
  for (const key of ['window', 'document', 'navigator', 'HTMLElement', 'HTMLInputElement', 'Element', 'Node', 'NodeFilter', 'MutationObserver', 'DocumentFragment', 'CustomEvent', 'Event', 'KeyboardEvent', 'MouseEvent']) install(key, key === 'window' ? dom.window : dom.window[key as keyof typeof dom.window]);
  install('getComputedStyle', dom.window.getComputedStyle.bind(dom.window));
  install('requestAnimationFrame', dom.window.requestAnimationFrame.bind(dom.window));
  install('cancelAnimationFrame', dom.window.cancelAnimationFrame.bind(dom.window));
  install('IS_REACT_ACT_ENVIRONMENT', true);
  dom.window.HTMLElement.prototype.scrollIntoView = () => {};
  const { createRoot } = await import('react-dom/client');
  const { I18nProvider } = await import('../../../application/i18n/I18nProvider');
  const { Tabs } = await import('../../ui/tabs');
  const { default: SettingsPluginsTab } = await import('./SettingsPluginsTab');
  const root = createRoot(document.getElementById('root')!);
  const plugin = { id: 'com.example.alpha', enabled: true, activeVersion: '1.0.0', archiveSha256: 'a'.repeat(64),
    source: { id: 'local', kind: 'local', name: 'Local import', origin: null },
    manifest: { manifestVersion: 1, id: 'com.example.alpha', name: 'Alpha', version: '1.0.0', publisher: 'example', engines: { netcatty: '>=0.0.0', api: '>=0.1.0-internal <0.2.0' }, main: { browser: 'index.js' }, contributes: { settings: [{ id: 'com.example.alpha.setting', label: 'Alpha setting', control: 'text', scope: 'application' }] } },
    runtime: { status: 'stopped', kind: null, lastError: null, quarantinedAt: null } };
  Object.assign(dom.window, { netcatty: {
    async getPluginRuntimeStatus() { return { available: true, experimental: true, credentialStorageAvailable: true }; },
    async listPlugins() { return [plugin]; },
    async setPluginEnabled() { throw new Error('Synthetic management failure'); },
    async getPluginLogStatus() { return { saveToDisk: false, verbose: false, droppedRecords: 0, writeErrors: 0, pendingBytes: 0, maxBytes: 3145728, retentionDays: 7 }; },
    async getPluginContributions() { return { locale: 'en', plugins: [{ id: plugin.id, version: '1.0.0', displayName: 'Alpha', description: 'Synthetic plugin', commands: [], keybindings: [], menus: [], views: [], settings: [{ id: 'com.example.alpha.setting', label: 'Alpha setting', control: 'text', scope: 'application', scopeId: 'application', value: 'synthetic', visible: true, configured: true }] }] }; },
    async getPluginScopeCatalog() { return { workspace: [], host: [], session: [], device: [] }; },
    async listPluginSources() { return []; },
    async listPluginCatalog() { return { entries: [], source: 'builtin', error: null }; },
    async getPluginPermissions() { return { grants: [], audit: [] }; },
  } });
  const settle = () => new Promise((resolve) => setTimeout(resolve, 25));
  const selectTab = async (name: string) => {
    const tab = [...document.querySelectorAll<HTMLElement>('[role=dialog] [role=tab]')].find((element) => element.textContent?.startsWith(name))!;
    assert.ok(tab, name);
    await act(async () => { tab.focus(); tab.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); await settle(); });
  };
  try {
    await act(async () => { root.render(<I18nProvider locale="en"><Tabs defaultValue="plugins"><SettingsPluginsTab /></Tabs></I18nProvider>); await settle(); });
    const settings = document.querySelector<HTMLButtonElement>('button[aria-label="Settings for Alpha"]')!;
    assert.ok(settings);
    assert.equal(settings.disabled, false);
    await act(async () => { settings.focus(); settings.click(); await settle(); });
    assert.ok(document.querySelector('[data-plugin-settings-dialog]'));
    assert.ok(document.querySelector('input[aria-label="Alpha setting"]'));
    await act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); await settle(); });
    const browse = [...document.querySelectorAll<HTMLButtonElement>('button')].find(button => button.textContent === 'Browse')!;
    await act(async () => { browse.focus(); browse.click(); await settle(); });
    await selectTab('Official');
    await selectTab('Installed');
    assert.equal(document.querySelector('[data-plugin-detail]'), null, 'returning to Installed shows the grid, not a stale deep-link detail');
    assert.equal(document.querySelector('input[aria-label="Alpha setting"]'), null);
    const card = document.querySelector<HTMLButtonElement>('[data-plugin-card="com.example.alpha"]')!;
    await act(async () => { card.click(); await settle(); });
    assert.ok(document.querySelector('[data-plugin-detail] button[aria-label="Settings for Alpha"]'), 'details offer the same settings entry');
    await act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); await settle(); });
    assert.equal(document.querySelector('[role=dialog]'), null);
    assert.equal(document.activeElement, browse);
    const toggle = document.querySelector<HTMLButtonElement>('button[aria-label="Disable Alpha"]')!;
    await act(async () => { toggle.click(); await settle(); });
    assert.match(document.querySelector('[role=alert]')!.textContent!, /Synthetic management failure/);
    assert.equal(toggle.getAttribute('aria-checked'), 'true', 'failed mutation retains actual host state');
    const refresh = document.querySelector<HTMLButtonElement>('button[aria-label="Refresh installed plugins"]')!;
    await act(async () => { refresh.click(); await settle(); });
    assert.equal(document.querySelector('[role=alert]'), null, 'explicit successful refresh clears an acknowledged manager error');
  } finally {
    await act(async () => root.unmount()); dom.window.close();
    for (const [key, descriptor] of previous) { if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key); }
  }
});
