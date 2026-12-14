import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import path from "node:path";
import original from "../test-support/bridges/aiBridge/sdk/codebuddyDriver.cjs";

const require = createRequire(import.meta.url);

export async function checkCodebuddyAccount(evaluate, profile, env) {
  const root = process.env.NETCATTY_TEST_CODEBUDDY_SDK;
  assert(root, "Set NETCATTY_TEST_CODEBUDDY_SDK to the extracted original agent SDK");
  const sdk = require(path.resolve(root, "lib/query.js"));
  assert.equal(require(path.resolve(root, "package.json")).version, "0.3.258");
  const cli = path.resolve(root, "cli/bin/codebuddy");
  const environment = async (runtime) => {
    const home = path.join(profile, `CodeBuddy ${runtime} account`);
    await mkdir(home);
    return { HOME: home, USERPROFILE: home, CODEBUDDY_BASE_URL: "http://127.0.0.1:1", CODEBUDDY_API_KEY: "netcatty-account-fixture" };
  };
  const args = [await environment("rust"), cli];
  const actual = await evaluate(`netcatty.aiSdkAgentAccountInfo(...${JSON.stringify(args)})`);
  assert.equal(actual.ok, true);
  assert(actual.account && Object.keys(actual.account).length > 0, "Rust returned no CodeBuddy account details");
  assert.equal(Object.hasOwn(actual.account, "token"), false, "The WebView received an account credential");

  const originalEnv = { ...env, ...await environment("original") };
  originalEnv.APPDATA = originalEnv.HOME;
  originalEnv.LOCALAPPDATA = originalEnv.HOME;
  let query;
  const expected = await original.getCodebuddyAccountInfo({
    pathToCodebuddyCode: cli, env: originalEnv,
    queryFn(input) {
      query = sdk.query({ ...input, options: { ...input.options, cwd: originalEnv.HOME, executable: "node" } });
      return query;
    },
  }).finally(() => query?.cleanup());
  assert(expected && Object.hasOwn(expected, "token"), "The original CLI fixture returned no account response");
  delete expected.token;
  assert.deepEqual(actual.account, expected);
  console.log("Windows WebView2 matched the original CodeBuddy account profile and kept the credential in the CLI.");
}
