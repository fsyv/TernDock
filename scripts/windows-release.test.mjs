import assert from "node:assert/strict";
import { Buffer } from "node:buffer";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import process from "node:process";
import test from "node:test";
import { fileURLToPath, URL } from "node:url";
import { NtExecutable, NtExecutableResource, Resource } from "resedit";
import { releaseVersion, windowsInstallerName, windowsPackageVersion, windowsRelease } from "./windows-release.mjs";
import { windowsExecutable, windowsInstallerScripts } from "./windows-version-resources.mjs";

test("Copilot CLI remains an optional external tool on Windows", () => {
  for (const config of ["tauri.conf.json", "tauri.windows.conf.json", "tauri.release.windows.json"]) {
    const path = new URL("../rust/app/" + config, import.meta.url);
    const { resources, externalBin } = JSON.parse(readFileSync(path, "utf8")).bundle;
    assert.doesNotMatch(JSON.stringify([resources, externalBin]), /copilot/i);
  }
});

test("local and release NSIS installers follow Windows language without a second prompt", () => {
  const config = name => JSON.parse(readFileSync(new URL("../rust/app/" + name, import.meta.url), "utf8")).bundle.windows?.nsis;
  const local = { ...config("tauri.conf.json"), ...config("tauri.windows.conf.json") };
  const release = { ...local, ...config("tauri.release.windows.json") };
  for (const settings of [local, release]) {
    assert.deepEqual(settings.languages, ["English", "SimpChinese", "TradChinese", "Spanish", "Russian"]);
    assert.equal(settings.displayLanguageSelector, false);
  }
});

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
    'SetCompressor /SOLID "lzma"',
    '!insertmacro MUI_LANGUAGE "SimpChinese"', '!include "SimpChinese.nsh"',
    '!define VERSION "1.2.3+10"', '!define VERSIONWITHBUILD "1.2.3.10"',
    '!define MAINBINARYSRCPATH "C:\\app\\terndock.exe"', '!include "pages\\reinstall.nsh"', compare,
  ].join("\n");
  const release = windowsRelease("v1.2.3.10");
  const { script, page } = windowsInstallerScripts(template, compare, release);
  assert.ok(script.includes('!insertmacro MUI_LANGUAGE "SimpChinese"'));
  assert.ok(script.includes('!include "SimpChinese.nsh"'));
  assert.ok(script.includes('!define VERSION "1.2.3.10"'));
  assert.match(script, /SetCompressor \/SOLID "lzma"\s+SetCompressorDictSize 64/);
  assert.ok(script.includes('!define MAINBINARYSRCPATH "terndock.exe"'));
  assert.ok(script.includes('!include "td-reinstall.nsh"'));
  for (const text of [script, page]) {
    assert.ok(text.includes('${VersionCompare} "${VERSION}" "$ExistingVersion" $VersionCompareResult'));
    assert.ok(text.includes("StrCpy $VersionCompareResult -1"));
    assert.ok(!text.includes("SemverCompare"));
  }
  assert.throws(() => windowsInstallerScripts(template, "", release), /Unexpected Tauri/);
});

test("only a verified Tauri installer and signed SemVer produce a four-part Windows release", t => {
  const base = fileURLToPath(new URL("../rust/app/target/", import.meta.url));
  mkdirSync(base, { recursive: true });
  const cwd = mkdtempSync(join(base, "version-test-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const release = join(cwd, "release/windows-x64");
  mkdirSync(release, { recursive: true });
  mkdirSync(join(cwd, "rust/app"), { recursive: true });
  // Always use an ephemeral key, even when running on a release builder.
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^TAURI_SIGNING_/i.test(key)));
  const cli = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
  const signer = (...args) => {
    const result = spawnSync(process.execPath, [cli, "signer", ...args, "--password", "test-only"],
      { cwd, env, encoding: "utf8", timeout: 30_000, windowsHide: true });
    assert.equal(result.status, 0, "The local Tauri CLI must generate and sign the temporary fixture.");
  };
  signer("generate", "--ci", "--write-keys", "test.key");
  const pubkey = readFileSync(join(cwd, "test.key.pub"), "utf8").trim();
  const configure = (key, requireSignedVersion = true) => writeFileSync(join(cwd, "rust/app/tauri.release.windows.json"),
    JSON.stringify({ plugins: { updater: { pubkey: key, requireSignedVersion } } }));
  configure(pubkey);
  const name = "TernDock_1.2.3.10_x64-setup.exe";
  const installer = join(release, name);
  const payload = Buffer.alloc(131073, 0x45);
  writeFileSync(installer, payload);
  writeFileSync(join(cwd, "notes.md"), "Revision 10");
  const sign = (version, filename = name) => {
    signer("sign", "--private-key-path", "test.key", "--app-version", version, "release/windows-x64/" + filename);
    return readFileSync(join(release, filename + ".sig"), "utf8").trim();
  };
  const run = signature => {
    writeFileSync(installer + ".sig", signature);
    return spawnSync(process.execPath, [
      fileURLToPath(new URL("./stage-windows-release.mjs", import.meta.url)), "v1.2.3.10", "notes.md",
    ], { cwd, env, encoding: "utf8", windowsHide: true });
  };
  const reject = (signature, reason) => {
    const result = run(signature);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, reason);
    assert.equal(existsSync(join(release, "latest.json")), false);
    assert.equal(existsSync(join(release, "SHA256SUMS.txt")), false);
  };
  const edit = (envelope, change) => {
    const lines = Buffer.from(envelope, "base64").toString().split(/\r?\n/);
    change(lines);
    return Buffer.from(lines.join("\n")).toString("base64");
  };
  const corrupt = (lines, index, offset) => {
    const data = Buffer.from(lines[index], "base64");
    data[offset] ^= 1;
    lines[index] = data.toString("base64");
  };
  const previous = sign("1.2.3+9");
  reject(previous, /does not bind this release version/);
  reject(edit(previous, lines => { lines[2] = lines[2].replace("1.2.3+9", "1.2.3+10"); }), /trusted comment/);
  writeFileSync(join(release, "other.exe"), payload);
  reject(sign("1.2.3+10", "other.exe"), /does not bind this release file/);
  const valid = sign("1.2.3+10");
  reject(edit(valid, lines => { lines.length = 3; }), /Malformed Minisign/);
  reject(edit(valid, lines => corrupt(lines, 1, 0)), /algorithm/);
  reject(edit(valid, lines => corrupt(lines, 1, 2)), /different updater key/);
  reject(edit(valid, lines => corrupt(lines, 3, 17)), /trusted comment/);
  reject(valid + "@", /Malformed updater/);
  configure(pubkey, false);
  reject(valid, /Signed update versions/);
  configure(edit(pubkey, lines => corrupt(lines, 1, 10))); // Same key ID, wrong public key.
  reject(valid, /trusted comment/);
  configure(pubkey);
  writeFileSync(installer, payload.subarray(0, -1));
  reject(valid, /Installer bytes/);
  writeFileSync(installer, payload);
  const result = run(valid);
  assert.equal(result.status, 0, result.stderr);
  const manifest = JSON.parse(readFileSync(join(release, "latest.json"), "utf8"));
  assert.equal(manifest.version, "1.2.3+10");
  assert.equal(manifest.displayVersion, "1.2.3.10");
  assert.equal(manifest.platforms["windows-x86_64"].signature, valid);
  assert.equal(readFileSync(join(release, "SHA256SUMS.txt"), "utf8"),
    createHash("sha256").update(payload).digest("hex") + "  " + name + "\n");
  assert.equal(manifest.platforms["windows-x86_64"].url,
    "https://github.com/fsyv/TernDock/releases/download/v1.2.3.10/" + name);
});
