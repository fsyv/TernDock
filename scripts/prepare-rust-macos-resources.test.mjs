import assert from "node:assert/strict";
import { Buffer } from "node:buffer";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync, existsSync, mkdtempSync, readFileSync, readdirSync, realpathSync,
  rmSync, statSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import process from "node:process";
import test from "node:test";
import { assertUniversalMachO, prepareMacosResources } from "./prepare-rust-macos-resources.mjs";

function tempRoot(t) {
  const parent = realpathSync(tmpdir());
  const root = mkdtempSync(join(parent, "terndock-macos-"));
  t.after(() => {
    assert.equal(dirname(realpathSync(root)), parent);
    rmSync(root, { recursive: true });
  });
  return root;
}

function executable(wide = false) {
  const data = Buffer.alloc(256);
  data.writeUInt32BE(wide ? 0xcafebabf : 0xcafebabe);
  data.writeUInt32BE(2, 4);
  for (const [index, arch] of [0x01000007, 0x0100000c].entries()) {
    const entry = 8 + index * (wide ? 32 : 20);
    const offset = 128 + index * 64;
    data.writeUInt32BE(arch, entry);
    if (wide) {
      data.writeBigUInt64BE(BigInt(offset), entry + 8);
      data.writeBigUInt64BE(64n, entry + 16);
    } else {
      data.writeUInt32BE(offset, entry + 8);
      data.writeUInt32BE(64, entry + 12);
    }
    data.writeUInt32LE(0xfeedfacf, offset);
    data.writeUInt32LE(arch, offset + 4);
    data.writeUInt32LE(2, offset + 12);
  }
  return data;
}

test("macOS universal validation checks actual Mach-O slices, CPU types and bounds", t => {
  const file = join(tempRoot(t), "client");
  for (const wide of [false, true]) {
    writeFileSync(file, executable(wide));
    assertUniversalMachO(file);
  }
  for (const bytes of [
    Buffer.from("MZ"),
    executable().subarray(0, 16),
    executable().subarray(128), // thin executable
    executable().subarray(0, 224), // truncated second slice
  ]) {
    writeFileSync(file, bytes);
    assert.throws(() => assertUniversalMachO(file), /universal macOS executable/);
  }
  for (const [index, value] of [[196, 0x01000007], [204, 6], [128, 0]]) {
    const damaged = executable();
    damaged.writeUInt32LE(value, index);
    writeFileSync(file, damaged);
    assert.throws(() => assertUniversalMachO(file), /universal macOS executable/);
  }
});

test("macOS fetch isolates both clients, checks hashes, caches downloads and keeps a good pair on failure", async t => {
  const root = tempRoot(t);
  const target = join(root, "rust/app/target/macos-resources");
  const mosh = join(target, "mosh/mosh-client");
  const et = join(target, "et/et");
  const assets = new Map();
  function archive(name, contents) {
    const dir = mkdtempSync(join(root, "input-"));
    writeFileSync(join(dir, name), contents, { mode: 0o644 });
    writeFileSync(join(dir, "stray.dll"), "unexpected");
    execFileSync("tar", ["-czf", "bundle.tar.gz", "-C", dir, "."], { cwd: root });
    assets.set(name + "-darwin-universal.tar.gz", readFileSync(join(root, "bundle.tar.gz")));
  }
  archive("mosh-client", executable());
  archive("et", executable(true));
  let requests = 0;
  let checksums = true;
  const server = createServer((req, res) => {
    requests++;
    if (req.url === "/SHA256SUMS") {
      res.end(checksums ? [...assets].map(([name, bytes]) =>
        createHash("sha256").update(bytes).digest("hex") + "  " + name).join("\n") : "");
    } else {
      res.end(assets.get(req.url.slice(1)));
    }
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const url = "http://127.0.0.1:" + server.address().port;
  const env = {
    MOSH_BIN_BASE_URL: url, MOSH_BIN_RELEASE: "moshcatty-0.1.8",
    ET_BIN_BASE_URL: url, ET_BIN_RELEASE: "et-bin-1",
    GITHUB_REPOSITORY: "fork/TernDock",
  };
  await prepareMacosResources(root, env);
  assert.equal(requests, 4);
  assert.deepEqual(readFileSync(mosh), executable());
  assert.deepEqual(readFileSync(et), executable(true));
  assert.deepEqual(readdirSync(dirname(mosh)), ["mosh-client"]);
  assert.deepEqual(readdirSync(dirname(et)), ["et"]);
  assert.ok(!existsSync(join(root, "resources")));
  if (process.platform !== "win32") {
    assert.equal(statSync(et).mode & 0o777, 0o755);
    chmodSync(mosh, 0o644);
  }
  const offline = { MOSH_BIN_BASE_URL: url, ET_BIN_BASE_URL: url };
  await prepareMacosResources(root, offline);
  assert.equal(requests, 4);
  if (process.platform !== "win32") assert.equal(statSync(mosh).mode & 0o777, 0o755);

  writeFileSync(et, "corrupted");
  await prepareMacosResources(root, env);
  assert.equal(requests, 6);
  assert.deepEqual(readFileSync(et), executable(true));
  checksums = false;
  await assert.rejects(prepareMacosResources(root, {
    ...env, ET_BIN_RELEASE: "et-bin-2", ET_BIN_ALLOW_UNVERIFIED: "true",
  }), /SHA256/);
  checksums = true;
  archive("mosh-client", executable(true));
  archive("et", Buffer.from("wrong binary"));
  await assert.rejects(prepareMacosResources(root, {
    ...env, MOSH_BIN_RELEASE: "moshcatty-0.1.9", ET_BIN_RELEASE: "et-bin-2",
  }), /universal macOS executable/);
  assert.deepEqual(readFileSync(mosh), executable());
  assert.deepEqual(readFileSync(et), executable(true));
  assert.ok(!readdirSync(target).some(name => name.startsWith("stage-")));
});
