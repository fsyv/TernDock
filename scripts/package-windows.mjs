import { execFileSync } from "node:child_process";
import console from "node:console";
import { mkdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import process from "node:process";
import { releaseDirectory, windowsInstallerName, windowsInstallerPath, windowsPackageVersion } from "./windows-release.mjs";
import { stageWindowsInstaller } from "./windows-version-resources.mjs";

if (process.platform !== "win32" || process.arch !== "x64") {
  throw new Error("Build the Windows x64 installer on Windows x64.");
}

const [explicitTag, ...extra] = process.argv.slice(2);
if (extra.length > 0) throw new Error("Usage: npm run pack:rust:windows -- [vX.Y.Z.R]");
const release = windowsPackageVersion(explicitTag);
const { version } = release;
const destination = process.env.TERNDOCK_CANDIDATE_DIR || releaseDirectory;
const output = process.env.TERNDOCK_CANDIDATE_DIR
  ? resolve(destination, windowsInstallerName(version)) : windowsInstallerPath(version);
const env = { ...process.env };
delete env.TAURI_SIGNING_PRIVATE_KEY;
delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
delete env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD;

execFileSync(process.execPath, ["scripts/prepare-rust-windows-resources.mjs"], { env, stdio: "inherit" });
execFileSync("pwsh.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "rust/sunshine-player/scripts/build-player.ps1"], { env, stdio: "inherit" });
execFileSync(process.execPath, [env.npm_execpath, "run", "build:rust:frontend"], { env, stdio: "inherit" });

const tauri = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
const cargoTarget = resolve(env.CARGO_TARGET_DIR || "rust/app/target");
const overlay = JSON.stringify({ version: release.tauriVersion });
execFileSync(process.execPath, [tauri, "build", "--config", "tauri.release.windows.json", "--config", overlay, "--bundles", "nsis", "--", "--locked"], {
  cwd: "rust/app",
  env: { ...env, CARGO_TARGET_DIR: cargoTarget },
  stdio: "inherit",
});

mkdirSync(destination, { recursive: true });
stageWindowsInstaller(cargoTarget, release, output);
rmSync(output + ".sig", { force: true });
console.log("Windows installer: " + output);
