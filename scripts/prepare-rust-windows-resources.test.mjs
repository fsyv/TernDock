import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync,
  realpathSync, rmSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import process from "node:process";
import test from "node:test";
import { prepareWindowsResources } from "./prepare-rust-windows-resources.mjs";

function tempRoot(t) {
  const parent = realpathSync(tmpdir());
  const root = mkdtempSync(join(parent, "terndock-resources-"));
  t.after(() => {
    assert.equal(dirname(realpathSync(root)), parent);
    rmSync(root, { recursive: true });
  });
  return root;
}

function write(file, data) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, data);
}

test("offline local clients remain untouched, but cannot override a required release", async t => {
  const root = tempRoot(t);
  const mosh = join(root, "resources/mosh/win32-x64/mosh-client.exe");
  write(mosh, "local client");
  write(join(root, "resources/et/win32-x64/et.exe"), "local ET");
  await prepareWindowsResources(root, {});
  await assert.rejects(prepareWindowsResources(root, { MOSH_BIN_RELEASE: "moshcatty-0.1.7" }), /below minimum/);
  await assert.rejects(prepareWindowsResources(root, { CI: "true", MOSH_BIN_RELEASES_JSON: "[]" }), /could not find/);
  assert.equal(readFileSync(mosh, "utf8"), "local client");
  assert.ok(!existsSync(join(root, "rust")));
});

test("verified archives are reused offline, refreshed on release or file change, and preserved on bad downloads", async t => {
  const root = tempRoot(t);
  const et = join(root, "resources/et/win32-x64");
  const cache = join(root, "rust/app/target/windows-resources");
  const assets = new Map();
  function archive(name, entries) {
    const src = mkdtempSync(join(root, "archive-"));
    for (const [file, data] of Object.entries(entries)) write(join(src, file), data);
    execFileSync("tar", ["-czf", "bundle.tar.gz", "-C", src, "."], { cwd: root });
    assets.set(name, readFileSync(join(root, "bundle.tar.gz")));
  }
  archive("mosh-client-win32-x64.tar.gz", { "mosh-client.exe": "mosh" });
  archive("et-win32-x64.tar.gz", { "et.exe": "ET 1", "et-dlls/needed.dll": "needed" });
  let requests = 0;
  const mirror = createServer((req, res) => {
    requests++;
    if (req.url === "/SHA256SUMS") {
      res.end([...assets].map(([file, bytes]) =>
        createHash("sha256").update(bytes).digest("hex") + "  " + file).join("\n"));
    } else { res.end(assets.get(req.url.slice(1))); }
  });
  await new Promise(resolve => mirror.listen(0, "127.0.0.1", resolve));
  t.after(() => mirror.close());
  const url = "http://127.0.0.1:" + mirror.address().port;
  const env = {
    MOSH_BIN_BASE_URL: url, MOSH_BIN_RELEASE: "moshcatty-0.1.8",
    ET_BIN_BASE_URL: url, ET_BIN_RELEASE: "et-bin-1",
  };
  await prepareWindowsResources(root, env);
  assert.equal(requests, 4);
  await prepareWindowsResources(root, env);
  assert.equal(requests, 4);
  write(join(et, "et-dlls/needed.dll"), "modified");
  await prepareWindowsResources(root, env);
  assert.equal(requests, 6);
  assert.equal(readFileSync(join(et, "et-dlls/needed.dll"), "utf8"), "needed");
  const saved = readdirSync(cache).find(name => name.startsWith("et-previous-"));
  assert.equal(readFileSync(join(cache, saved, "win32-x64/et-dlls/needed.dll"), "utf8"), "modified");

  archive("et-win32-x64.tar.gz", { "et.exe": "ET 2" });
  env.ET_BIN_RELEASE = "et-bin-2";
  await prepareWindowsResources(root, env);
  assert.equal(requests, 8);
  assert.deepEqual(readdirSync(et), ["et.exe"]);
  assert.equal(readFileSync(join(et, "et.exe"), "utf8"), "ET 2");
  env.ET_BIN_BASE_URL += "/missing";
  env.ET_BIN_ALLOW_UNVERIFIED = "true";
  await assert.rejects(prepareWindowsResources(root, env), /SHA256/);
  assert.equal(readFileSync(join(et, "et.exe"), "utf8"), "ET 2");
  assert.ok(!readdirSync(cache).some(name => name.startsWith("download-")));
});

test("Sunshine bundle excludes and preserves obsolete files and survives failed staging", {
  skip: process.platform !== "win32",
}, t => {
  const root = tempRoot(t);
  const target = join(root, "target");
  const bundle = join(target, "bundle");
  const scripts = join(root, "scripts");
  mkdirSync(scripts);
  copyFileSync(join(import.meta.dirname, "../rust/sunshine-player/scripts/build-player.ps1"),
    join(scripts, "build-player.ps1"));
  write(join(scripts, "verify-player.ps1"), `
    param($StageDir)
    if ((Get-Content -LiteralPath (Join-Path $StageDir 'terndock-stream.exe') -Raw) -ne 'player') {
      throw 'The check must run on the staged player'
    }
    if ($env:FAIL_VERIFY) { throw 'Player did not start' }
  `);
  write(join(scripts, "stage-native-notices.ps1"), `
    param($StageDir, $FfmpegDir, $OpenSslRoot, [string[]]$DllNames)
    if ($DllNames.Count -ne 8 -or $env:FAIL_NOTICES) { throw 'Notices failed' }
    Set-Content -LiteralPath (Join-Path $StageDir 'DependencyVersions.json') -Value '{}'
  `);
  for (const file of ["avcodec-62.dll", "avutil-60.dll", "swscale-9.dll", "swresample-6.dll",
    "libcrypto-3-x64.dll", "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"]) {
    write(join(root, "bin", file), "new");
  }
  write(join(root, "THIRD_PARTY_NOTICES.md"), "notices");
  write(join(target, "x86_64-pc-windows-msvc/release/terndock-stream.exe"), "player");
  write(join(bundle, "avcodec-61.dll"), "previous");
  write(join(bundle, "avcodec-62.dll"), "old");
  write(join(bundle, "custom/file.txt"), "local");
  function run(fail, runtime = "", failVerify = false) {
    return spawnSync("pwsh.exe", ["-NoProfile", "-NonInteractive", "-Command", `
      $env:PATH = ''
      function cargo { $global:LASTEXITCODE = 0 }
      & ./scripts/build-player.ps1 -OpenSslRoot $PWD.Path -VisualCppRuntimeDir (Join-Path $PWD.Path 'bin')
    `], {
      cwd: root, encoding: "utf8", timeout: 15000,
      env: { ...process.env, DESKFERRY_FFMPEG_DIR: root, TERNDOCK_FFMPEG_RUNTIME: runtime,
        FAIL_NOTICES: fail ? "true" : "", FAIL_VERIFY: failVerify ? "true" : "" },
    });
  }
  const failure = run(true);
  assert.match(failure.stderr, /Notices failed/);
  const brokenRuntime = run(false, "", true);
  assert.notEqual(brokenRuntime.status, 0);
  assert.match(brokenRuntime.stderr, /Player did not start/);
  assert.equal(readFileSync(join(bundle, "avcodec-62.dll"), "utf8"), "old");
  const success = run(false);
  assert.equal(success.status, 0, success.stderr);
  assert.equal(readFileSync(join(bundle, "avcodec-62.dll"), "utf8"), "new");
  assert.ok(existsSync(join(bundle, "DependencyVersions.json")));
  assert.ok(!existsSync(join(bundle, "avcodec-61.dll")));
  assert.ok(!existsSync(join(bundle, "custom")));
  const saved = readdirSync(target).find(name => name.startsWith("bundle-previous-"));
  assert.equal(readFileSync(join(target, saved, "avcodec-61.dll"), "utf8"), "previous");
  assert.equal(readFileSync(join(target, saved, "custom/file.txt"), "utf8"), "local");
  const runtime = join(root, "runtime");
  write(join(runtime, "bin/avcodec-62.dll"), "decoder");
  assert.notEqual(run(false, runtime).status, 0, "partial runtime must not mix with SDK DLLs");
  assert.equal(readFileSync(join(bundle, "avcodec-62.dll"), "utf8"), "new");
  for (const name of ["avutil-60.dll", "swscale-9.dll", "swresample-6.dll"]) {
    write(join(runtime, "bin", name), "decoder");
  }
  const compact = run(false, runtime);
  assert.equal(compact.status, 0, compact.stderr);
  assert.equal(readFileSync(join(bundle, "avcodec-62.dll"), "utf8"), "decoder");
  assert.equal(readFileSync(join(bundle, "libcrypto-3-x64.dll"), "utf8"), "new");
  assert.ok(!readdirSync(target).some(name => name.startsWith("stage-")));
});
