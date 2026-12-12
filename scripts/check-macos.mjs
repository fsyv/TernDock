import { execFileSync } from "node:child_process";
import console from "node:console";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath, URL } from "node:url";
import { assertUniversalMachO, prepareMacosResources } from "./prepare-rust-macos-resources.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const appRoot = join(root, "rust/app");

export function checkMacDependencies(metadata) {
  const app = metadata.resolve.nodes.find(node => node.id === metadata.resolve.root);
  const dependencies = new Set(app.deps.map(dep => dep.name));
  for (const name of ["netcatty_macos_login", "security_framework", "tauri", "portable_pty", "deskferry_sunshine", "deskferry_stream"]) {
    if (!dependencies.has(name)) throw new Error("Missing macOS dependency " + name);
  }
  for (const name of ["netcatty_windows_webview", "netcatty_windows_credentials", "windows_dpapi"]) {
    if (dependencies.has(name)) throw new Error("Windows-only dependency on macOS: " + name);
  }
}

export function checkMacResources(common, macos) {
  // Tauri merges maps by key. No other platform's resource tree may leak in.
  const entries = Object.entries({ ...common.bundle.resources, ...macos.bundle.resources });
  const expected = new Set(["mosh/mosh-client", "et/et"]);
  for (const [from, to] of entries) {
    if (from !== "target/macos-resources/" + to || !expected.delete(to)) {
      throw new Error("Unexpected macOS bundle resource " + from);
    }
  }
  if (expected.size) throw new Error("Missing macOS resources: " + [...expected].join(", "));
  return entries.map(([from]) => join(appRoot, from));
}

async function main() {
  const config = name => JSON.parse(readFileSync(join(appRoot, name), "utf8"));
  const files = checkMacResources(config("tauri.conf.json"), config("tauri.macos.conf.json"));
  for (const target of ["aarch64-apple-darwin", "x86_64-apple-darwin"]) {
    const output = execFileSync("cargo", ["metadata", "--locked", "--format-version=1", "--filter-platform", target], {
      cwd: appRoot, encoding: "utf8", maxBuffer: 32 * 1024 * 1024, stdio: ["ignore", "pipe", "inherit"],
    });
    const metadata = JSON.parse(output);
    checkMacDependencies(metadata);
    console.log(target, "resolved", metadata.resolve.nodes.length, "locked packages");
  }
  await prepareMacosResources(root);
  for (const file of files) assertUniversalMachO(file);
  console.log("Verified macOS resources and locked dependency graphs. Native build and launch are separate checks.");
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
