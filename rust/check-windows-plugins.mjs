import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";

export async function checkWindowsPlugins(evaluate, eventually, cdp) {
  const hello = "com.netcatty.hello";
  const smoke = "com.netcatty.runtime-smoke-browser";
  const fixture = process.env.NETCATTY_TEST_PLUGIN_PACKAGES;
  const fixtureData = process.env.NETCATTY_TEST_PLUGIN_DATA;
  assert(fixture && fixtureData, "Use isolated Windows plugin fixture paths");
  assert.match(path.basename(fixtureData), /^app\.netcatty\.rust\.acceptance\.[a-z0-9-]+$/i);
  assert.equal((await evaluate("netcatty.getPluginRuntimeStatus()")).available, true);
  async function install(filename, enable) {
    return evaluate(`netcatty.installPluginPackage(${JSON.stringify(path.join(fixture, filename))}, ${JSON.stringify({ enable })})`);
  }
  async function invoke(method, ...args) {
    return evaluate(`netcatty.${method}(...${JSON.stringify(args)})`);
  }
  for (const plugin of await invoke("listPlugins")) {
    if (plugin.id === hello || plugin.id === smoke) await invoke("uninstallPlugin", plugin.id);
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
  const clickPage = `(() => {
    const nav = [...document.querySelectorAll('button[title]')].find(button => /^(Hello · Vault|你好 · Vault 页面)/.test(button.title));
    if (!nav) return false;
    nav.click();
    return true;
  })()`;
  await eventually(() => evaluate(clickPage), Boolean, "original Vault plugin navigation");
  const locate = async (id) => {
    const { root } = await cdp("DOM.getDocument", { depth: -1, pierce: true });
    const pending = [root];
    while (pending.length) {
      const node = pending.pop();
      const attributes = node.attributes ?? [];
      if (attributes.some((key, index) => index % 2 === 0 && key === "id" && attributes[index + 1] === id)) return node;
      pending.push(...(node.children ?? []), ...(node.shadowRoots ?? []));
    }
    return null;
  };
  const greeting = await eventually(() => locate("button"), node => node?.nodeName === "BUTTON", "original host-rendered plugin button", 18000);
  const button = await cdp("DOM.resolveNode", { backendNodeId: greeting.backendNodeId });
  await cdp("Runtime.callFunctionOn", { objectId: button.object.objectId, functionDeclaration: "function() { this.click(); }", userGesture: true });
  await eventually(() => locate("result"), node => node?.children?.some(child => /\b1\b/.test(child.nodeValue)), "the plugin page's updated click count");
  assert.equal(await invoke("uninstallPlugin", views.id), true);
  console.log("Original .ncpkg packages installed, the offline WebView2 runtime activated, and plugin command, settings, storage, restart, disable and uninstall worked.");
  console.log("Original plugin permissions, completion, opt-in logs, theme selection and the isolated host-rendered Vault page completed through the retained UI.");
}
