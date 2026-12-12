import { warn } from "node:console";
import { createHash } from "node:crypto";
import {
  existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync,
  realpathSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";
import mosh from "./fetch-mosh-binaries.cjs";
import et from "./fetch-et-binaries.cjs";
import moshRelease from "./resolve-mosh-bin-release.cjs";
import etRelease from "./resolve-et-bin-release.cjs";

const sha256 = data => createHash("sha256").update(data).digest("hex");

// Upstream checksums cover archives. Record the extracted tree as well, including ET's optional DLLs.
function treeDigest(dir, exe, fetcher) {
  const binary = lstatSync(join(dir, exe), { throwIfNoEntry: false });
  if (!binary?.isFile() || !binary.size) return null;
  fetcher.assertExtractedTreeSafe(dir);
  return sha256(JSON.stringify(readdirSync(dir, { recursive: true }).sort().map(name => {
    const file = join(dir, name);
    return [name, lstatSync(file).isDirectory() ? null : sha256(readFileSync(file))];
  })));
}

function readManifest(file, resolver) {
  if (!existsSync(file)) return;
  try {
    const cached = JSON.parse(readFileSync(file, "utf8"));
    resolver.validateReleaseTag(cached.release);
    return cached;
  } catch {
    warn("Ignoring invalid Windows resource metadata at " + file);
  }
}

function replaceResource(fresh, dest, cache, name) {
  mkdirSync(dirname(dest), { recursive: true });
  if (realpathSync(dirname(dest)) !== dirname(dest)) throw new Error("Refusing linked parent of " + dest);
  let previous;
  if (existsSync(dest)) {
    previous = join(mkdtempSync(join(cache, name + "-previous-")), "win32-x64");
    renameSync(dest, previous);
  }
  try {
    renameSync(fresh, dest);
  } catch (error) {
    if (previous) renameSync(previous, dest);
    throw error;
  }
  if (previous) warn("Previous Windows resources preserved at " + previous);
}

export async function prepareWindowsResources(root, env) {
  root = realpathSync(root);
  const cache = join(root, "rust", "app", "target", "windows-resources");
  const options = { ...env, ET_BIN_OWNER: env.ET_BIN_OWNER || "binaricat" };
  for (const [name, exe, fetcher, resolver] of [
    ["mosh", "mosh-client.exe", mosh, moshRelease],
    ["et", "et.exe", et, etRelease],
  ]) {
    const prefix = name.toUpperCase() + "_BIN_";
    const dest = join(root, "resources", name, "win32-x64");
    const manifest = join(cache, name + ".json");
    for (const dir of [dest, cache]) {
      if (existsSync(dir) && realpathSync(dir) !== dir) throw new Error("Refusing linked directory " + dir);
    }
    const current = treeDigest(dest, exe, fetcher);
    const pinned = env[prefix + "RELEASE"] || env[prefix + "RELEASES_JSON"];
    const custom = ["BASE_URL", "REPO", "OWNER"].some(key => env[prefix + key]);
    if (!env.CI && !pinned && !custom && current && !existsSync(manifest)) {
      // Older local builds and manually provisioned clients have no provenance. Never mark them verified.
      warn(`Using local ${exe} without release metadata. Set ${prefix}RELEASE to verify a release.`);
      continue;
    }
    const source = sha256(JSON.stringify([resolver.parseRepository(options), env[prefix + "BASE_URL"]]));
    const cached = readManifest(manifest, resolver);
    // CI follows upstream. An unchanged local build can reuse a previously verified release offline.
    const release = !env.CI && !pinned && cached?.source === source
      ? cached.release : await resolver.main(options);
    if (current && cached?.release === release && cached.source === source && cached.digest === current) continue;

    // The fetchers replace their entire output directory. Never point them at a user's existing files.
    mkdirSync(cache, { recursive: true });
    if (realpathSync(cache) !== cache) throw new Error("Refusing linked cache " + cache);
    const stage = mkdtempSync(join(cache, "download-"));
    try {
      await fetcher.main(["--platform=win32", "--arch=x64"], {
        ...options, [prefix + "RELEASE"]: release, [prefix + "RES_DIR"]: stage,
        [prefix + "ALLOW_UNVERIFIED"]: "false",
      });
      const fresh = join(stage, "win32-x64");
      const digest = treeDigest(fresh, exe, fetcher);
      if (!digest) throw new Error("Missing Windows resource " + exe);
      if (digest !== current) replaceResource(fresh, dest, cache, name);
      writeFileSync(manifest, JSON.stringify({ release, source, digest }));
    } finally {
      if (dirname(realpathSync(stage)) === realpathSync(cache)) rmSync(stage, { recursive: true });
    }
  }
}

if (process.argv[1] && realpathSync(process.argv[1]) === import.meta.filename) {
  if (process.platform !== "win32" || process.arch !== "x64") {
    throw new Error("Build the Windows x64 installer on Windows x64.");
  }
  await prepareWindowsResources(join(import.meta.dirname, ".."), process.env);
}
