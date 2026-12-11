import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";

const runFile = promisify(execFile);
const marketplace = { name: "团队", repo: "fixture/team", autoUpdate: false };
const plugin = { name: "helper", marketplace: marketplace.name };
const existing = { source: { source: "github", repo: "fixture/existing" }, autoUpdate: true };
const initial = { enabledPlugins: { "keep@existing": true }, extraKnownMarketplaces: { existing }, permissionMode: "default" };
const calls = [
  ["MarketplaceInstall", [marketplace]],
  ["MarketplaceInstall", [marketplace]],
  ["PluginInstall", [plugin]],
  ["PluginDisable", [plugin.name, plugin.marketplace]],
  ["PluginEnable", [plugin.name, plugin.marketplace]],
  ["MarketplaceRemove", [{ name: marketplace.name, removePlugins: false }]],
  ["MarketplaceRemove", [{ name: "cached" }]],
  ["MarketplaceRemove", [{ name: "cached" }]],
];

export async function prepareCodebuddySettings(home) {
  const directory = path.join(home, ".codebuddy");
  await mkdir(path.join(directory, "plugins"), { recursive: true });
  await writeFile(path.join(directory, "settings.json"), JSON.stringify({
    ...initial, enabledPlugins: { ...initial.enabledPlugins, "discard@cached": true },
  }));
  await writeFile(path.join(directory, "plugins", "known_marketplaces.json"), JSON.stringify({ existing, cached: existing }));
}

async function readSettings(home) {
  return JSON.parse(await readFile(path.join(home, ".codebuddy", "settings.json"), "utf8"));
}

async function readKnownMarketplaces(home) {
  return JSON.parse(await readFile(path.join(home, ".codebuddy", "plugins", "known_marketplaces.json"), "utf8"));
}

export async function checkCodebuddySettings(evaluate, profile, home) {
  const results = [];
  for (const [index, [method, args]] of calls.entries()) {
    const result = await evaluate(`netcatty.aiSdkAgent${method}(...${JSON.stringify(args)})`);
    assert.equal(result.ok, true, JSON.stringify(result));
    results.push(result.result);
    const settings = await readSettings(home);
    if (index === 0) assert.deepEqual(settings.extraKnownMarketplaces[marketplace.name], {
      source: { source: "github", repo: marketplace.repo }, autoUpdate: false,
    });
    if (index === 3) assert.equal(settings.enabledPlugins["helper@团队"], false);
    if (index === 4) assert.equal(settings.enabledPlugins["helper@团队"], true);
  }
  assert.deepEqual(results.map(({ success }) => success), [true, false, true, true, true, true, true, false]);
  assert.deepEqual(await readSettings(home), { ...initial, enabledPlugins: { ...initial.enabledPlugins, "helper@团队": true } });
  assert.deepEqual(await readKnownMarketplaces(home), { existing });

  if (process.env.NETCATTY_TEST_CODEBUDDY_SDK_PLUGIN) {
    const referenceHome = path.join(profile, "CodeBuddy 原版 SDK 配置");
    await prepareCodebuddySettings(referenceHome);
    const { stdout } = await runFile(process.execPath, ["-e", `
      const sdk = require(process.env.NETCATTY_TEST_CODEBUDDY_SDK_PLUGIN);
      const calls = JSON.parse(process.argv[1]);
      (async () => {
        const results = [];
        for (const [method, args] of calls) {
          const [_, subject, action] = /^(Marketplace|Plugin)(.+)$/.exec(method);
          results.push(await sdk[action.toLowerCase() + subject](...args));
        }
        console.log(JSON.stringify(results));
      })().catch(error => { console.error(error); process.exitCode = 1; });
    `, JSON.stringify(calls)], { env: { ...process.env, HOME: referenceHome, USERPROFILE: referenceHome } });
    assert.deepEqual(results, JSON.parse(stdout));
    assert.deepEqual(await readSettings(home), await readSettings(referenceHome));
    assert.deepEqual(await readKnownMarketplaces(home), await readKnownMarketplaces(referenceHome));
  }

  const cli = path.join(profile, "CodeBuddy MCP 状态.cjs");
  const servers = [{ name: "local-fixture", status: "connected", serverInfo: { name: "local-demo", version: "1" } },
    { name: "disabled-fixture", status: "disabled" }];
  await writeFile(cli, `
    const assert = require('node:assert/strict');
    const args = process.argv.slice(2);
    assert.equal(args[args.indexOf('--tools') + 1], '');
    assert.equal(args[args.indexOf('--permission-mode') + 1], 'dontAsk');
    assert.equal(args.includes('--strict-mcp-config'), false);
    assert.equal(args.includes('--setting-sources'), false);
    assert.equal(process.env.CODEBUDDY_CODE_ENTRYPOINT, 'sdk-ts');
    const requests = ['initialize', 'mcp_status'];
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { type, request, request_id } = JSON.parse(line);
      assert.equal(type, 'control_request');
      assert.deepEqual(request, { subtype: requests.shift() });
      const response = request.subtype === 'initialize' ? {} : { mcp_servers: ${JSON.stringify(servers)} };
      console.log(JSON.stringify({ type: 'control_response', response: { request_id, subtype: 'success', response } }));
    });
  `);
  assert.deepEqual(await evaluate(`netcatty.aiSdkAgentMcpStatus({}, ${JSON.stringify(cli)})`), { ok: true, servers });
  if (process.env.NETCATTY_TEST_CODEBUDDY_CLI) await checkInstalledCli(evaluate, profile, process.env.NETCATTY_TEST_CODEBUDDY_CLI);
  console.log("Windows WebView2 checked CodeBuddy marketplace and plugin settings and the live MCP status protocol.");
}

async function checkInstalledCli(evaluate, profile, cli) {
  const home = path.join(profile, "CodeBuddy CLI 独立配置");
  const server = path.join(home, "mcp-fixture.cjs");
  await mkdir(home);
  await writeFile(server, `
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { id, method, params } = JSON.parse(line);
      if (id === undefined) return;
      const result = method === 'initialize'
        ? { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'netcatty-mcp-fixture', version: '1.0.0' } }
        : method === 'tools/list' ? { tools: [] } : {};
      console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
    });
  `);
  const proxy = "http://127.0.0.1:1";
  const isolated = {
    HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
    CODEBUDDY_API_KEY: "fixture-test-key", CODEBUDDY_AUTH_TOKEN: "fixture-test-token", CODEBUDDY_BASE_URL: proxy,
    HTTP_PROXY: proxy, HTTPS_PROXY: proxy, ALL_PROXY: proxy,
    CODEBUDDY_DISABLE_AUTO_MEMORY: "1", DISABLE_AUTOUPDATER: "1", CODEBUDDY_FORCE_HEADLESS_BUNDLE: "1",
  };
  const options = {
    cwd: home, env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, TEMP: home, TMP: home, ...isolated },
    timeout: 15000, windowsHide: true,
  };
  await runFile(process.execPath, [cli, "mcp", "add", "--scope", "user", "netcatty-local-fixture", "--", process.execPath, server], options);
  const health = await runFile(process.execPath, [cli, "mcp", "list"], options);
  assert.match(health.stdout, /netcatty-local-fixture: .*Connected/);
  const reference = await new Promise((resolve, reject) => {
    const child = execFile(process.execPath, [cli, "--input-format=stream-json", "--output-format=stream-json", "--verbose"], {
      ...options, env: { ...options.env, CODEBUDDY_CODE_ENTRYPOINT: "sdk-ts" },
    }, (error, stdout) => {
      if (error) return reject(error);
      const packet = stdout.trim().split(/\r?\n/).map((line) => {
        try { return JSON.parse(line); } catch { return {}; }
      }).find((packet) => packet.type === "control_response" && packet.response?.request_id === "fixture");
      resolve(packet?.response);
    });
    child.stdin.on("error", reject);
    child.stdin.end(JSON.stringify({ type: "control_request", request_id: "fixture", request: { subtype: "mcp_status" } }) + "\n");
  });
  const result = await evaluate(`netcatty.aiSdkAgentMcpStatus(${JSON.stringify(isolated)}, ${JSON.stringify(cli)})`);
  assert.equal(result.ok, true, result.error);
  if (reference?.subtype === "error") {
    assert.match(reference.error, /Unknown control request subtype: mcp_status/);
    assert.deepEqual(result.servers, []);
    console.log("The pinned CodeBuddy CLI connected to a real local MCP peer and returned the original empty SDK status list for its unsupported control request.");
  } else {
    assert.equal(reference?.subtype, "success");
    assert.deepEqual(result.servers, reference.response.mcp_servers ?? []);
    assert.match(JSON.stringify(result.servers), /netcatty-local-fixture/);
    console.log("The pinned CodeBuddy CLI connected to the real local MCP peer and reported its server metadata.");
  }
}
