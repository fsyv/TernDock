import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { releaseDirectory, releaseVersion, windowsInstallerName, windowsInstallerPath } from "./windows-release.mjs";

if (process.platform !== "win32" || process.arch !== "x64") {
  throw new Error("Build the Windows x64 installer on Windows x64.");
}

const [explicitTag, ...extra] = process.argv.slice(2);
if (extra.length > 0) throw new Error("Usage: npm run pack:rust:windows -- [vX.Y.Z]");
const tags = explicitTag ? [explicitTag] : execFileSync("git", ["tag", "--points-at", "HEAD"], { encoding: "utf8" })
  .trim().split(/\s+/).filter(tag => /^v[0-9]+\.[0-9]+\.[0-9]+$/.test(tag));
if (tags.length !== 1) throw new Error("Pass the release tag or build from a checkout with one stable tag.");
const version = releaseVersion(tags[0]);
const output = windowsInstallerPath(version);
const env = { ...process.env };
delete env.TAURI_SIGNING_PRIVATE_KEY;
delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
delete env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD;

execFileSync(process.execPath, ["scripts/prepare-rust-windows-resources.mjs"], { env, stdio: "inherit" });
execFileSync(process.execPath, [env.npm_execpath, "run", "build:rust:frontend"], { env, stdio: "inherit" });

const tauri = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
const cargoTarget = resolve(env.CARGO_TARGET_DIR || "rust/app/target");
const overlay = JSON.stringify({ version });
execFileSync(process.execPath, [tauri, "build", "--config", "tauri.release.windows.json", "--config", overlay, "--bundles", "nsis", "--", "--locked"], {
  cwd: "rust/app",
  env: { ...env, CARGO_TARGET_DIR: cargoTarget },
  stdio: "inherit",
});

const compiled = resolve(cargoTarget, "release/bundle/nsis", windowsInstallerName(version));
mkdirSync(releaseDirectory, { recursive: true });
copyFileSync(compiled, output);
rmSync(output + ".sig", { force: true });
console.log("Windows installer: " + output);
