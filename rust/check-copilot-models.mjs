import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import original from "../test-support/bridges/aiBridge/sdk/copilotDriver.cjs";

export async function checkCopilotModels(evaluate, profile, env) {
  const environment = async (runtime) => {
    const home = path.join(profile, `Copilot ${runtime} 配置`);
    await mkdir(home);
    return {
      HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
      COPILOT_HOME: home, GH_CONFIG_DIR: path.join(home, "gh"),
      COPILOT_DISABLE_KEYTAR: "1", COPILOT_TELEMETRY_DISABLED: "1",
    };
  };
  // Supply the test CLI explicitly, just like an external installation.
  const cliPath = fileURLToPath(new URL("../node_modules/@github/copilot-win32-x64/copilot.exe", import.meta.url));
  const args = ["copilot", null, null, null, await environment("rust"), cliPath, null, true, false];
  const result = await evaluate(`netcatty.aiSdkAgentListModels(...${JSON.stringify(args)})`);
  assert.equal(result.ok, true);
  assert.equal(result.currentModelId, null);
  const runtimeEnv = { ...env, ...await environment("original") };
  const expected = await original.listCopilotModels({ cliPath, runtimeEnv, signal: AbortSignal.timeout(10000) });
  assert(expected.length > 0, "The original Copilot SDK returned no models");
  assert.deepEqual(result.models, expected, JSON.stringify(result));
  console.log(`Windows WebView2 matched the original GitHub Copilot catalog (${result.models.length} models).`);
}
