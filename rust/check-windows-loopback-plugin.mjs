import { readdir } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import assert from "node:assert/strict";

export async function checkLoopbackPlugin(evaluate, eventually, request, archive) {
  const qaId = process.env.TERNDOCK_TEST_INSTALL_ID;
  assert.match(qaId, /^[0-9a-f]{8}$/);
  const runtime = join(process.env.LOCALAPPDATA, "app.terndock.qa" + qaId, "plugin-runtime");
  const profiles = async () => (await readdir(runtime, { withFileTypes: true }))
    .filter(entry => entry.isDirectory() && /^browser-[0-9A-Za-z]{6}$/.test(entry.name));
  const plugin = "org.terndock.loopback";
  const providerId = plugin + ".terminal";
  const invoke = (name, ...args) => evaluate(`netcatty.${name}(...${JSON.stringify(args)})`);
  const list = async () => (await invoke("listPluginExtensionProviders", { kind: "connection" }))
    .filter(item => item.pluginId === plugin).map(item => item.provider.id);
  const policy = async mode => {
    const { policyRevision } = await invoke("getPluginPermissions", plugin);
    await invoke("setPluginPermissionMode", plugin, "provider.connection", mode, policyRevision);
  };
  const start = sessionId => invoke("startPluginConnection", { sessionId, providerId, configuration: {}, columns: 80, rows: 24, deadlineMs: 8000 });
  const control = (id, action, payload = {}) => invoke("controlPluginConnection", id, action, payload);
  const first = "qa-echo-1", second = "qa-echo-2";
  assert(!(await invoke("listPlugins")).some(item => item.id === plugin), "use a clean QA profile");
  const installed = await invoke("installPluginPackage", archive, { enable: false });
  assert.equal(installed.id, plugin);
  try {
    assert.equal(installed.enabled, false);
    assert.deepEqual(await list(), []);
    await invoke("setPluginEnabled", plugin, true);
    assert.deepEqual(await list(), [providerId]);
    await invoke("updatePluginSetting", plugin, plugin + ".greeting", "本地回显");
    await policy("deny");
    await assert.rejects(start(first), /permission.*disabled|denied|not allowed/i);
    const denied = await invoke("getPluginPermissions", plugin);
    assert(denied.audit.some(event => event.permission === "provider.connection" && event.event === "permission.denied"));
    await policy("allow");
    const opened = await start(first);
    assert.equal(opened.status, "connected");
    assert((await profiles()).length > 0, "live guest profile disappeared");
    await evaluate(`(() => {
      const id = ${JSON.stringify(first)};
      window.qaOutput = "";
      window.unsubscribeEcho = netcatty.onSessionData(id, text => {
        window.qaOutput += text;
        netcatty.ackSessionFlow(id, text.length);
      }, { replayBacklog: true });
      return true;
    })()`);
    await eventually(() => evaluate("window.qaOutput"), text => text === "本地回显\r\n", "settings greeting");
    const bytes = Array.from(new TextEncoder().encode("回显✓"));
    await invoke("writePluginConnection", first, bytes.slice(0, 1));
    await invoke("writePluginConnection", first, bytes.slice(1));
    await eventually(() => evaluate("window.qaOutput"), text => text === "本地回显\r\n回显✓", "split UTF-8 echo");
    await control(first, "resize", { columns: 95, rows: 32 });
    await assert.rejects(control(first, "resize", { columns: 0, rows: 32 }));
    await control(first, "signal", { signal: "interrupt" });
    await control(first, "reconnect");
    assert.equal((await control(first, "getStatus")).status, "connected");
    await control(first, "close");
    await evaluate("window.unsubscribeEcho()");
    await assert.rejects(invoke("writePluginConnection", first, [1]));
    assert.equal((await start(second)).status, "connected");
    await invoke("setPluginEnabled", plugin, false);
    assert.deepEqual(await list(), []);
    await assert.rejects(invoke("writePluginConnection", second, [1]));
    await invoke("setPluginEnabled", plugin, true);
    assert.deepEqual(await list(), [providerId]);
    assert.equal((await start(second)).status, "connected");
    await control(second, "close");
    await checkSavedHost(evaluate, eventually, request, providerId);
  } finally {
    await invoke("uninstallPlugin", plugin);
  }
  assert.deepEqual(await list(), []);
  await eventually(profiles, rows => rows.length === 0, "retired WebView2 profiles removed", 12000);
  await delay(500);
  assert.equal((await profiles()).length, 0, "WebView2 recreated a retired profile");
  console.log("Installed SDK provider verified permission denial, settings, split UTF-8, controls, live unload, reactivation and removal.");
}

// The public terminal launch path also validates and probes before opening.
// Seed a saved host in the isolated profile, then use the same card and keyboard
// controls as a user. Observe output without replacing the terminal subscriber.
async function checkSavedHost(evaluate, eventually, request, providerId) {
  const host = { id: "qa-loopback", hostname: "localhost", label: "QA local echo",
    username: "", tags: [], protocol: "plugin:" + providerId, pluginConnection: { providerId, configuration: {} } };
  const update = add => evaluate(`(() => {
    const key = "netcatty_hosts_v1";
    const oldValue = localStorage.getItem(key);
    const rows = JSON.parse(oldValue || "[]").filter(row => row.id !== "qa-loopback");
    if (${add}) rows.push(${JSON.stringify(host)});
    const newValue = JSON.stringify(rows);
    localStorage.setItem(key, newValue);
    window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
  })()`);
  try {
    await evaluate(`document.querySelector('[data-tab-id="vault"]').click()`);
    await update(true);
    await eventually(() => evaluate(`(() => {
      const button = document.querySelector('[data-host-id="qa-loopback"]');
      if (!button?.getClientRects().length) return false;
      button.click();
      return true;
    })()`), Boolean, "saved provider card");
    const id = await eventually(() => evaluate(`document.querySelector('[data-tab-type="session"][data-active="true"]')?.dataset.tabId`),
      value => value && value !== "vault", "saved provider tab");
    await eventually(() => evaluate(`netcatty.controlPluginConnection(${JSON.stringify(id)}, "getStatus").then(r => r.status, () => null)`),
      value => value === "connected", "normal terminal connected");
    await evaluate(`(() => {
      window.qaTyped = "";
      window.stopObserving = netcatty.onSessionData(${JSON.stringify(id)}, text => { window.qaTyped += text; });
      document.querySelector('[data-session-id="${id}"] .xterm-helper-textarea').focus();
    })()`);
    await request("Input.insertText", { text: "键盘✓" });
    await eventually(() => evaluate("window.qaTyped"), text => text.includes("键盘✓"), "normal xterm keyboard echo");
    await evaluate("window.stopObserving()");
    await evaluate(`netcatty.closeSession(${JSON.stringify(id)})`);
    console.log("The saved extension host launched via its card, passed validation and probe and echoed input from xterm.");
  } finally {
    await update(false);
  }
}
