import assert from "node:assert/strict";
import { Buffer } from "node:buffer";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import test from "node:test";
import { fileURLToPath, URL } from "node:url";
import { NtExecutable, NtExecutableResource, Resource } from "resedit";
import { releaseVersion, windowsInstallerName, windowsPackageVersion, windowsRelease } from "./windows-release.mjs";
import { windowsExecutable, windowsInstallerScripts } from "./windows-version-resources.mjs";

test("Windows revisions keep all three upstream components and use numeric Tauri metadata", () => {
  const release = windowsRelease("v1.2.3.1");
  assert.deepEqual(release, { upstreamTag: "v1.2.3", version: "1.2.3.1", tauriVersion: "1.2.3+1" });
  assert.deepEqual(windowsPackageVersion("v1.2.3"), release);
  assert.equal(releaseVersion("v1.2.3"), "1.2.3");
  assert.equal(releaseVersion("v1.2.3.1"), "1.2.3.1");
  assert.equal(windowsInstallerName(release.version), "TernDock_1.2.3.1_x64-setup.exe");
  assert.equal(windowsRelease("v0.0.0.65535").tauriVersion, "0.0.0+65535");
  assert.equal(windowsRelease("v1.2.3.10").tauriVersion, "1.2.3+10");
  for (const bad of [undefined, "1.2.3.1", "v1.2.3", "v1.2.3.0", "v1.2.3.01", "v01.2.3.1", "v1.2.3.1.1",
    "v1.2.3.1-beta", "v1.2.3+1", "v1.2.3.65536", "v65536.2.3.1"]) {
    assert.throws(() => windowsRelease(bad));
  }
});

test("Windows resource staging preserves the native revision and rejects stale application builds", () => {
  const release = windowsRelease("v1.2.3.10");
  const executable = NtExecutable.createEmpty(false, false);
  const resources = NtExecutableResource.from(executable);
  const info = Resource.VersionInfo.create({
    lang: 0,
    fixedInfo: { fileVersionLS: (3 << 16) + 10, productVersionLS: (3 << 16) + 10 },
    strings: [{ lang: 0, codepage: 1200, values: {
      ProductName: "TernDock", FileVersion: release.tauriVersion, ProductVersion: release.tauriVersion,
    } }],
  });
  info.outputToResourceEntries(resources.entries);
  resources.outputResource(executable);
  const bytes = executable.generate();
  assert.throws(() => windowsExecutable(bytes, windowsRelease("v1.2.3.9")), /compiled application/);
  const staged = NtExecutable.from(windowsExecutable(bytes, release));
  const [version] = Resource.VersionInfo.fromEntries(NtExecutableResource.from(staged).entries);
  assert.deepEqual(version.getStringValues({ lang: 0, codepage: 1200 }), {
    ProductName: "TernDock", FileVersion: "1.2.3.10", ProductVersion: "1.2.3.10",
  });
  assert.equal(version.fixedInfo.productVersionLS, (3 << 16) + 10);
  assert.equal(version.fixedInfo.fileVersionLS, (3 << 16) + 10);
});

test("both silent upgrades and interactive reinstall compare all Windows fields", () => {
  const compare = 'nsis_tauri_utils::SemverCompare "${VERSION}" $ExistingVersion\r\n  Pop $VersionCompareResult';
  const template = [
    '!define VERSION "1.2.3+10"', '!define VERSIONWITHBUILD "1.2.3.10"',
    '!define MAINBINARYSRCPATH "C:\\app\\terndock.exe"', '!include "pages\\reinstall.nsh"', compare,
  ].join("\n");
  const release = windowsRelease("v1.2.3.10");
  const { script, page } = windowsInstallerScripts(template, compare, release);
  assert.ok(script.includes('!define VERSION "1.2.3.10"'));
  assert.ok(script.includes('!define MAINBINARYSRCPATH "terndock.exe"'));
  assert.ok(script.includes('!include "td-reinstall.nsh"'));
  for (const text of [script, page]) {
    assert.ok(text.includes('${VersionCompare} "${VERSION}" "$ExistingVersion" $VersionCompareResult'));
    assert.ok(text.includes("StrCpy $VersionCompareResult -1"));
    assert.ok(!text.includes("SemverCompare"));
  }
  assert.throws(() => windowsInstallerScripts(template, "", release), /Unexpected Tauri/);
});

test("manifest maps the signed SemVer to a four-part GitHub tag and installer", t => {
  const base = fileURLToPath(new URL("../rust/app/target/", import.meta.url));
  mkdirSync(base, { recursive: true });
  const cwd = mkdtempSync(join(base, "version-test-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const release = join(cwd, "release/windows-x64");
  mkdirSync(release, { recursive: true });
  mkdirSync(join(cwd, "rust/app"), { recursive: true });
  const base64 = data => Buffer.from(data).toString("base64");
  // Only exercise the manifest's key-ID and version checks with fixture data.
  const pubkey = base64("fixture\n" + base64(Buffer.alloc(42)));
  writeFileSync(join(cwd, "rust/app/tauri.release.windows.json"), JSON.stringify({ plugins: { updater: { pubkey } } }));
  const name = "TernDock_1.2.3.10_x64-setup.exe";
  writeFileSync(join(release, name), "test fixture");
  writeFileSync(join(cwd, "notes.md"), "Revision 10");
  const run = signedVersion => {
    const signature = base64("fixture\n" + base64(Buffer.alloc(74)) + "\ntrusted comment:\tversion:" + signedVersion);
    writeFileSync(join(release, name + ".sig"), signature);
    return spawnSync(process.execPath, [
      fileURLToPath(new URL("./stage-windows-release.mjs", import.meta.url)), "v1.2.3.10", "notes.md",
    ], { cwd, encoding: "utf8" });
  };
  assert.match(run("1.2.3+9").stderr, /does not bind/);
  const result = run("1.2.3+10");
  assert.equal(result.status, 0, result.stderr);
  const manifest = JSON.parse(readFileSync(join(release, "latest.json"), "utf8"));
  assert.equal(manifest.version, "1.2.3+10");
  assert.equal(manifest.displayVersion, "1.2.3.10");
  assert.equal(manifest.platforms["windows-x86_64"].url,
    "https://github.com/fsyv/TernDock/releases/download/v1.2.3.10/" + name);
});
