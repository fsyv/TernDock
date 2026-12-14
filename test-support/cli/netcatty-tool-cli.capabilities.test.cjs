"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const { spawnSync } = require("node:child_process");
const path = require("node:path");

test("netcatty-tool-cli capabilities lists implemented commands without app connection", () => {
  const cliPath = path.resolve(__dirname, "../../runtime/cli/netcatty-tool-cli.cjs");
  const result = spawnSync(process.execPath, [cliPath, "capabilities", "--json"], {
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr);
  const payload = JSON.parse(result.stdout);
  assert.equal(payload.ok, true);
  assert.ok(payload.capabilities.some((entry) => entry.id === "terminal.execute"));
  assert.ok(payload.capabilities.some((entry) => entry.id === "vault.host.get"));
  assert.ok(payload.capabilities.some((entry) => entry.id === "portforward.rules.list"));
});

test("netcatty-tool-cli capabilities runs from unpacked CLI runtime without app services", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "netcatty-cli-runtime-"));
  try {
    const runtimeDir = path.join(tmpDir, "runtime");
    const cliDir = path.join(runtimeDir, "cli");
    const capabilitiesDir = path.join(runtimeDir, "capabilities");

    fs.mkdirSync(runtimeDir, { recursive: true });
    fs.cpSync(path.resolve(__dirname, "../../runtime/cli"), cliDir, { recursive: true });
    fs.cpSync(path.resolve(__dirname, "../../runtime/capabilities"), capabilitiesDir, { recursive: true });
    fs.cpSync(path.resolve(__dirname, "../../runtime/shared"), path.join(runtimeDir, "shared"), { recursive: true });

    const result = spawnSync(process.execPath, [
      path.join(cliDir, "netcatty-tool-cli.cjs"),
      "capabilities",
      "--json",
    ], {
      encoding: "utf8",
    });

    assert.equal(result.status, 0, result.stderr);
    const payload = JSON.parse(result.stdout);
    assert.equal(payload.ok, true);
    assert.ok(payload.capabilities.some((entry) => entry.id === "terminal.execute"));
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
