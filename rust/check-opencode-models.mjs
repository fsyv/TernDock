import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import original from "../test-support/bridges/aiBridge/sdk/opencodeDriver.cjs";

export async function checkOpenCodeModels(evaluate, profile) {
  const binaries = [process.env.NETCATTY_TEST_OPENCODE_V1_BINARY, process.env.NETCATTY_TEST_OPENCODE_V2_BINARY];
  assert(binaries.every(Boolean), "Set NETCATTY_TEST_OPENCODE_V1_BINARY and NETCATTY_TEST_OPENCODE_V2_BINARY");
  const model = { name: "Catalog fixture", limit: { context: 8192, output: 2048 } };
  const modelId = "local-fixture/catalog";
  const baseURL = "http://127.0.0.1:1/v1";
  const config = [
    { model: modelId, enabled_providers: ["local-fixture"], provider: { "local-fixture": {
      name: "Netcatty", npm: "@ai-sdk/openai-compatible", options: { baseURL, apiKey: "fixture" }, models: { catalog: model },
    } } },
    { model: modelId, providers: { "local-fixture": {
      name: "Netcatty", package: "@opencode/ai/providers/openai-compatible", settings: { baseURL, apiKey: "fixture" },
      models: { catalog: { ...model, modelID: "upstream-catalog" } },
    } } },
  ];
  const environment = async (version, runtime) => {
    const home = path.join(profile, `OpenCode ${version} ${runtime}`);
    await mkdir(home);
    const configPath = path.join(home, "opencode.json");
    await writeFile(configPath, JSON.stringify(config[version - 1]));
    return {
      HOME: home, USERPROFILE: home, OPENCODE_CONFIG: configPath,
      OPENCODE_DISABLE_PROJECT_CONFIG: "true", OPENCODE_DISABLE_MODELS_FETCH: "true",
      XDG_CONFIG_HOME: path.join(home, "config"), XDG_DATA_HOME: path.join(home, "data"),
      XDG_STATE_HOME: path.join(home, "state"), XDG_CACHE_HOME: path.join(home, "cache"),
    };
  };
  for (const [index, binary] of binaries.entries()) {
    const version = index + 1;
    const binPath = path.resolve(binary);
    const env = { ...process.env, ...await environment(version, "original") };
    let expected;
    try {
      expected = await original.listOpenCodeModels({ env, binPath, signal: AbortSignal.timeout(70000) });
    } finally {
      original.resetOpenCodeListServerPool();
    }
    assert.equal(expected.currentModelId, modelId);
    assert.deepEqual(expected.models.find(row => row.id === modelId), { id: modelId, name: "Netcatty Catalog fixture" });
    const args = ["opencode", null, null, null, await environment(version, "rust"), binPath, null, true, false];
    const result = await evaluate(`netcatty.aiSdkAgentListModels(...${JSON.stringify(args)})`);
    assert.equal(result.ok, true);
    assert.equal(result.currentModelId, expected.currentModelId, JSON.stringify(result));
    assert.deepEqual(result.models, expected.models);
    console.log(`Windows WebView2 matched the original OpenCode v${version} catalog and default model (${result.models.length} models).`);
  }
}
