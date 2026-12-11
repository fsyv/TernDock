import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";

export async function checkWindowsPlugins(evaluate, eventually, cdp, installedProfile = null) {
  const hello = "com.netcatty.hello";
  const smoke = "com.netcatty.runtime-smoke-browser";
  const page = "com.netcatty.hello-world-v2";
  const fixture = process.env.NETCATTY_TEST_PLUGIN_PACKAGES;
  const fixtureData = process.env.NETCATTY_TEST_PLUGIN_DATA;
  assert(fixture && fixtureData, "Use isolated Windows plugin fixture paths");
  if (installedProfile) {
    assert.equal(path.resolve(fixtureData), path.resolve(installedProfile));
  } else {
    assert.match(path.basename(fixtureData), /^app\.netcatty\.rust\.acceptance\.[a-z0-9-]+$/i);
  }
  assert.equal((await evaluate("netcatty.getPluginRuntimeStatus()")).available, true);
  async function install(filename, enable) {
    return evaluate(`netcatty.installPluginPackage(${JSON.stringify(path.join(fixture, filename))}, ${JSON.stringify({ enable })})`);
  }
  async function invoke(method, ...args) {
    return evaluate(`netcatty.${method}(...${JSON.stringify(args)})`);
  }
  for (const plugin of await invoke("listPlugins")) {
    if ([hello, smoke, page].includes(plugin.id)) await invoke("uninstallPlugin", plugin.id);
  }
  await invoke("configurePluginLogs", { saveToDisk: false, verbose: false });
  const installed = await install("hello.ncpkg", false);
  assert.equal(installed.id, hello);
  assert.equal(installed.enabled, false);
  assert.equal((await invoke("getPluginContributions", { locale: "en" })).plugins.some(plugin => plugin.id === hello), false);
  assert.equal((await invoke("setPluginEnabled", hello, true)).enabled, true);
  const contributions = await invoke("getPluginContributions", { locale: "zh-CN" });
  const translated = contributions.plugins.find(plugin => plugin.id === hello);
  assert.equal(translated.displayName, "你好，Netcatty");
  assert.equal(translated.commands[0].id, `${hello}.sayHello`);
  assert.equal(translated.menus[0].location, "commandPalette");
  assert.equal((await invoke("listPluginSources"))[0].kind, "official");
  assert.deepEqual((await invoke("getPluginLogStatus")).verbose, false);
  await invoke("configurePluginLogs", { saveToDisk: true, verbose: true });
  assert.deepEqual(await invoke("executePluginCommand", `${hello}.sayHello`), { greeting: "Hello from Netcatty" });
  assert.deepEqual(await invoke("updatePluginSetting", hello, `${hello}.greeting`, "已保存的问候"), { restartRequired: false });
  assert.equal((await invoke("restartPlugin", hello)).runtime.status, "running");
  assert.deepEqual(await invoke("executePluginCommand", `${hello}.sayHello`), { greeting: "已保存的问候" });
  await invoke("resetPluginSetting", hello, `${hello}.greeting`);
  assert.deepEqual(await invoke("executePluginCommand", `${hello}.sayHello`), { greeting: "Hello from Netcatty" });
  const policy = await invoke("getPluginPermissions", hello);
  await invoke("setPluginPermissionMode", hello, "settings.read", "deny", policy.policyRevision);
  await assert.rejects(invoke("executePluginCommand", `${hello}.sayHello`), /permission.*disabled|plugin operation failed/i);
  const denied = await invoke("getPluginPermissions", hello);
  assert(denied.audit.some(event => event.permission === "settings.read" && event.event === "permission.denied"));
  await assert.rejects(invoke("setPluginPermissionMode", hello, "settings.read", "allow", policy.policyRevision), /changed/i);
  await invoke("setPluginPermissionMode", hello, "settings.read", "ask", denied.policyRevision);
  const asking = invoke("executePluginCommand", `${hello}.sayHello`);
  void asking.catch(() => {});
  await eventually(() => evaluate(`Boolean([...document.querySelectorAll('[role="dialog"] button')].some(button => /^(Allow this operation|允许此次操作)$/.test(button.textContent)))`),
    Boolean, "original permission prompt");
  await evaluate(`[...document.querySelectorAll('[role="dialog"] button')].find(button => /^(Allow this operation|允许此次操作)$/.test(button.textContent)).click()`);
  assert.deepEqual(await asking, { greeting: "Hello from Netcatty" });
  const confirmed = await invoke("getPluginPermissions", hello);
  await invoke("setPluginPermissionMode", hello, "settings.read", "allow", confirmed.policyRevision);
  const providers = await invoke("listPluginTerminalProviders", { kind: "terminal.completion" });
  assert(providers.some(provider => provider.provider.id === `${hello}.completion`));
  const completions = await invoke("providePluginTerminal", {
    requestId: "netcatty-acceptance-completion", kind: "terminal.completion", operation: "provideCompletions",
    session: { sessionId: "netcatty-acceptance-terminal", protocol: "local", status: "connecting" },
    payload: { input: "netcatty-he", cursor: 11, hostOs: "windows", maximum: 10 },
  });
  assert.equal(completions.find(result => result.pluginId === hello)?.result?.items?.[0]?.text, "netcatty-hello");
  const logged = await eventually(async () => (await readFile(path.join(fixtureData, "plugins", "logs", "host-v1", "runtime.jsonl"), "utf8").catch(() => "")),
    text => text.includes("Hello from Netcatty"), "opt-in plugin diagnostic log");
  assert(logged.includes("plugin-authored-unverified"));
  await invoke("configurePluginLogs", { saveToDisk: false, verbose: false });
  assert.equal((await invoke("setPluginEnabled", hello, false)).enabled, false);
  await assert.rejects(invoke("executePluginCommand", `${hello}.sayHello`), /not enabled/i);
  assert.equal(await invoke("uninstallPlugin", hello), true);
  assert.equal((await invoke("listPlugins")).some(plugin => plugin.id === hello), false);

  const guest = await install("browser.ncpkg", true);
  assert.equal(guest.id, smoke);
  assert.equal(guest.runtime.status, "running");
  const persisted = await eventually(async () => {
    const file = path.join(fixtureData, "plugins", "guest-data", `${smoke}-storage.json`);
    return JSON.parse(await readFile(file, "utf8").catch(() => "{}"))["smoke.activation"];
  }, Boolean, "original browser plugin storage");
  assert.deepEqual(persisted, { kind: "browser", ready: true });
  assert.equal(await invoke("uninstallPlugin", smoke), true);
  const forest = await install("forest.ncpkg", true);
  const themes = await invoke("getPluginThemes");
  const entry = themes.entries.find(entry => entry.ref.pluginId === forest.id);
  assert(entry);
  const applied = await invoke("applyPluginTheme", { mode: entry.palette.base, choice: { ref: entry.ref }, expectedRevision: themes.selection.revision });
  assert.equal(applied.selection.revision, themes.selection.revision + 1);
  await invoke("applyPluginTheme", { mode: entry.palette.base, choice: null, expectedRevision: applied.selection.revision });
  assert.equal(await invoke("uninstallPlugin", forest.id), true);
  const views = await install("hello-views.ncpkg", true);
  assert.equal(views.id, page);
  const pageKey = "plugin-vault:" + page + ".vault";
  const navSelector = JSON.stringify(`[data-vault-nav-item="${pageKey}"] button`);
  const pageSelector = JSON.stringify(`[data-plugin-vault-page="${pageKey}"]`);
  await cdp("DOM.enable", {});
  await evaluate(`document.querySelector('[data-tab-id="vault"]')?.click()`);
  await eventually(() => evaluate(`(() => {
    const panel = document.querySelector(${pageSelector});
    if (panel?.getClientRects().length) return true;
    const nav = document.querySelector(${navSelector}) ?? [...document.querySelectorAll('button[title]')]
      .find(button => /^(Hello · Vault|你好 · Vault 页面)/.test(button.title));
    if (nav?.getClientRects().length) nav.click();
    return false;
  })()`), Boolean, "original Vault plugin navigation")
    .catch(async error => {
      console.error("Vault navigation:", await evaluate(`[...document.querySelectorAll('[data-vault-nav-item], button[title*="Vault"]')]
        .map(node => ({ id: node.dataset.vaultNavItem, title: node.title, shown: Boolean(node.getClientRects().length) }))`));
      throw error;
    });
  const locate = async (id) => {
    const { documents, strings } = await cdp("DOMSnapshot.captureSnapshot", { computedStyles: [] });
    for (const { nodes } of documents) {
      const index = nodes.attributes.findIndex(attributes => attributes.some((name, offset) =>
        offset % 2 === 0 && strings[name] === "id" && strings[attributes[offset + 1]] === id));
      if (index !== -1) return { backendNodeId: nodes.backendNodeId[index], nodeName: strings[nodes.nodeName[index]] };
    }
    return null;
  };
  const greeting = await eventually(async () => {
    await evaluate(`(() => {
      const surfaces = document.querySelectorAll('[role="dialog"][data-host-security-surface]');
      const prompt = [...surfaces].find(node => node.textContent.includes(${JSON.stringify(page)}));
      const allow = [...(prompt?.querySelectorAll('button') ?? [])].find(button =>
        /^(Allow this operation|允许此次操作)$/.test(button.textContent.trim()));
      if (allow && !allow.disabled) allow.click();
    })()`);
    return locate("button");
  }, node => node?.nodeName === "BUTTON", "original host-rendered plugin button", 18000)
    .catch(async error => {
      console.error("Plugin vault page:", await evaluate(`(() => {
        const panel = document.querySelector(${pageSelector});
        return { text: panel?.innerText, surface: Boolean(panel?.querySelector('[data-plugin-remote-surface]')),
          viewError: Boolean(panel?.querySelector('[data-plugin-view-error]')),
          html: panel?.innerHTML.slice(0, 750),
          topTab: document.querySelector('[data-tab-id="vault"]')?.dataset.state,
          prompt: document.querySelector('[role="dialog"]')?.innerText };
      })()`));
      throw error;
    });
  const button = await cdp("DOM.resolveNode", { backendNodeId: greeting.backendNodeId });
  await cdp("Runtime.callFunctionOn", { objectId: button.object.objectId, functionDeclaration: "function() { this.click(); }", userGesture: true });
  await eventually(async () => {
    const result = await locate("result");
    if (!result) return "";
    const node = await cdp("DOM.resolveNode", { backendNodeId: result.backendNodeId });
    return (await cdp("Runtime.callFunctionOn", { objectId: node.object.objectId, functionDeclaration: "function() { return this.textContent; }",
      returnByValue: true })).result.value;
  }, text => /\b1\b/.test(text), "the plugin page's updated click count");
  assert.equal(await invoke("uninstallPlugin", views.id), true);
  console.log("Original .ncpkg packages installed, the offline WebView2 runtime activated, and plugin command, settings, storage, restart, disable and uninstall worked.");
  console.log("Original plugin permissions, completion, opt-in logs, theme selection and the isolated host-rendered Vault page completed through the retained UI.");
}
