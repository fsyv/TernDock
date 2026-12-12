import { createHash } from "node:crypto";
import {
  chmodSync, copyFileSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, realpathSync,
  renameSync, rmSync, writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import mosh from "./fetch-mosh-binaries.cjs";
import et from "./fetch-et-binaries.cjs";
import moshRelease from "./resolve-mosh-bin-release.cjs";
import etRelease from "./resolve-et-bin-release.cjs";

const clients = [
  ["mosh", "mosh-client", mosh, moshRelease],
  ["et", "et", et, etRelease],
];
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");

// Validate the fat table and the actual embedded executables on any build
// host. Intel and Apple Silicon slices are both little-endian Mach-O 64.
export function assertUniversalMachO(file) {
  const data = readFileSync(file);
  const missing = new Set([0x01000007, 0x0100000c]); // CPU_TYPE_X86_64, CPU_TYPE_ARM64
  const invalid = () => { throw new Error(`Expected a universal macOS executable (x86_64 + arm64): ${file}`); };
  if (data.length < 8) invalid();
  const magic = data.readUInt32BE(0);
  const wide = magic === 0xcafebabf;
  if (!wide && magic !== 0xcafebabe) invalid();
  const count = data.readUInt32BE(4);
  const stride = wide ? 32 : 20;
  const tableEnd = 8 + count * stride;
  if (tableEnd > data.length) invalid();
  const readSize = index => wide ? Number(data.readBigUInt64BE(index)) : data.readUInt32BE(index);
  for (let entry = 8; entry < tableEnd; entry += stride) {
    const arch = data.readUInt32BE(entry);
    const offset = readSize(entry + 8);
    const size = readSize(entry + (wide ? 16 : 12));
    if (offset < tableEnd || size < 32 || offset + size > data.length
      || data.readUInt32LE(offset) !== 0xfeedfacf
      || data.readUInt32LE(offset + 4) !== arch
      || data.readUInt32LE(offset + 12) !== 2) invalid(); // MH_EXECUTE
    missing.delete(arch);
  }
  if (missing.size) invalid();
}

function readCache(file) {
  if (!lstatSync(file, { throwIfNoEntry: false })?.isFile()) return {};
  try {
    return JSON.parse(readFileSync(file, "utf8")) ?? {};
  } catch {
    return {};
  }
}

// Only the two explicit filenames enter Tauri's Resources directory. Keep
// downloaded archives, ET extras and other platforms out of the macOS app.
export async function prepareMacosResources(root, env = process.env) {
  const base = join(realpathSync(root), "rust", "app", "target", "macos-resources");
  mkdirSync(base, { recursive: true });
  if (realpathSync(base) !== base) throw new Error("Refusing linked resource directory " + base);
  const stage = mkdtempSync(join(base, "stage-"));
  const manifest = join(base, ".verified.json");
  const cached = readCache(manifest);
  const next = {};
  const updates = [];
  const options = { ...env, ET_BIN_OWNER: env.ET_BIN_OWNER || "binaricat" };
  try {
    for (const [name, binary, fetcher, resolver] of clients) {
      const prefix = name.toUpperCase() + "_BIN_";
      const source = sha256(JSON.stringify([resolver.parseRepository(options), env[prefix + "BASE_URL"]]));
      const previous = cached[name];
      const pinned = env[prefix + "RELEASE"] || env[prefix + "RELEASES_JSON"];
      const release = !env.CI && !pinned && previous?.source === source
        ? resolver.validateReleaseTag(previous.release)
        : await resolver.main(options);
      const dir = join(base, name);
      mkdirSync(dir, { recursive: true });
      if (realpathSync(dir) !== dir) throw new Error("Refusing linked client directory " + dir);
      const dest = join(dir, binary);
      const current = lstatSync(dest, { throwIfNoEntry: false });
      if (current && (!current.isFile() || current.nlink !== 1)) throw new Error("Expected a regular file " + dest);
      if (previous?.source === source && previous.release === release && current
        && previous.digest === sha256(readFileSync(dest))) {
        assertUniversalMachO(dest);
        if (process.platform !== "win32") chmodSync(dest, 0o755);
        next[name] = previous;
        continue;
      }

      const download = join(stage, name);
      await fetcher.main(["--platform=darwin", "--arch=universal"], {
        ...options, [prefix + "RES_DIR"]: download, [prefix + "RELEASE"]: release,
        [prefix + "ALLOW_UNVERIFIED"]: "false",
      });
      const isolated = join(stage, binary + ".new");
      copyFileSync(join(download, "darwin-universal", binary), isolated);
      assertUniversalMachO(isolated);
      if (process.platform !== "win32") chmodSync(isolated, 0o755);
      next[name] = { release, source, digest: sha256(readFileSync(isolated)) };
      updates.push([isolated, dest]);
    }
    // A failed download or invalid slice leaves the last good pair intact.
    if (updates.length > 0) {
      const tempManifest = join(stage, "verified.json");
      writeFileSync(tempManifest, JSON.stringify(next));
      for (const [file, dest] of updates) renameSync(file, dest);
      renameSync(tempManifest, manifest);
    }
  } finally {
    if (dirname(realpathSync(stage)) === base) rmSync(stage, { recursive: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === import.meta.filename) {
  await prepareMacosResources(join(import.meta.dirname, ".."));
}
