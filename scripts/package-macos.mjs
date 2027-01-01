import { execFileSync, spawnSync } from "node:child_process";
import console from "node:console";
import { accessSync, chmodSync, constants, mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, URL } from "node:url";
import { packageVersion } from "./release-version.mjs";
import { prepareMacosResources } from "./prepare-rust-macos-resources.mjs";
import { prepareMacCrypto } from "./prepare-macos-openssl.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const appRoot = join(root, "rust/app");
const targets = new Map([
  ["arm64", "aarch64-apple-darwin"],
  ["x64", "x86_64-apple-darwin"],
  ["universal", "universal-apple-darwin"],
]);
const clients = ["mosh/mosh-client", "et/et"];

export function macBuildPlan(args, hostArch = process.arch) {
  let tag, arch, smoke = false, qa = false;
  for (const arg of args) {
    if (arg === "--smoke" && !smoke && !qa) smoke = true;
    else if (arg === "--qa" && !qa && !smoke) qa = true;
    else if (arg.startsWith("--arch=") && arch === undefined) arch = arg.slice(7);
    else if (arg.startsWith("v") && tag === undefined) tag = arg;
    else throw new Error("Usage: npm run pack:rust:macos -- vX.Y.Z.R [--qa] [--arch=universal|arm64|x64]");
  }
  if (smoke && arch !== undefined) throw new Error("The smoke test always runs on the native architecture.");
  arch ??= smoke ? hostArch : "universal";
  const target = targets.get(arch);
  if (!target) throw new Error("Unsupported macOS architecture: " + arch);
  const { version, tauriVersion } = smoke && tag === undefined
    ? { version: "0.0.0.0", tauriVersion: "0.0.0" }
    : packageVersion(tag, root);
  const [major, minor, patch, revision] = version.split(".").map(Number);
  // Keep the build increasing when the fork revision resets on an upstream bump.
  // The last field packs two 16-bit components without dropping the revision.
  const shortVersion = [major, minor, patch].join(".");
  const buildVersion = [major, minor, patch * 65536 + revision].join(".");
  return {
    target, arch, smoke, version, tauriVersion, shortVersion, buildVersion,
    productName: qa ? "TernDock QA" : "TernDock",
    identifier: smoke ? "app.terndock.smoke" : qa ? "app.terndock.qa" : "app.terndock.desktop",
    architectures: arch === "universal" ? ["arm64", "x86_64"] : [arch === "arm64" ? "arm64" : "x86_64"],
    image: smoke ? null : (qa ? "TernDock_QA_" : "TernDock_") + version + "_" + arch + ".dmg",
  };
}

export function verifyMacBundle(app, plan, output = readCommand, checkAccess = accessSync) {
  const contents = join(app, "Contents");
  const plist = join(contents, "Info.plist");
  const expected = {
    CFBundleIdentifier: plan.identifier,
    CFBundleName: plan.productName,
    CFBundleDisplayName: plan.productName,
    CFBundleIconFile: "icon.icns",
    CFBundleShortVersionString: plan.shortVersion,
    CFBundleVersion: plan.buildVersion,
    CFBundleExecutable: "terndock",
  };
  for (const [key, value] of Object.entries(expected)) {
    if (output("/usr/bin/plutil", ["-extract", key, "raw", "-o", "-", plist]) !== value) {
      throw new Error("Unexpected " + key + " in " + app);
    }
  }
  // Check the installed icon too. A valid signature alone cannot guarantee
  // that Finder can decode a Retina representation from the named resource.
  const icon = join(contents, "Resources/icon.icns");
  const info = output("/usr/bin/sips", ["-g", "format", "-g", "pixelWidth", "-g", "pixelHeight", icon]);
  if (!/^\s*format: icns\s*$/m.test(info) || !/^\s*pixelWidth: 1024\s*$/m.test(info)
      || !/^\s*pixelHeight: 1024\s*$/m.test(info)) {
    throw new Error("Unexpected macOS app icon in " + app);
  }
  const executable = join(contents, "MacOS/terndock");
  const verify = (file, archs) => {
    checkAccess(file, constants.X_OK);
    // Match the entire slice set. A universal executable also passes
    // -verify_arch for either CPU and could otherwise ship as a thin DMG.
    const actual = output("/usr/bin/lipo", ["-archs", file]).trim().split(/\s+/);
    if (actual.length !== archs.length || !archs.every(arch => actual.includes(arch))) {
      throw new Error(`Unexpected architectures in ${file}: expected ${archs}, got ${actual}`);
    }
    const libraries = output("/usr/bin/otool", ["-arch", "all", "-L", file]).split("\n");
    for (const line of libraries.filter(line => /^\s/.test(line))) {
      if (!/^\s+\/(System\/Library|usr\/lib)\//.test(line)) {
        throw new Error("Unexpected non-system dependency in " + file + ": " + line.trim());
      }
    }
    output("/usr/bin/codesign", ["--verify", "--strict", file]);
  };
  for (const client of clients) verify(join(contents, "Resources", client), ["arm64", "x86_64"]);
  verify(executable, plan.architectures);
  output("/usr/bin/codesign", ["--verify", "--deep", "--strict", app]);
  return executable;
}

function readCommand(command, args) {
  return execFileSync(command, args, { encoding: "utf8" }).trim();
}

// Local builds have no distribution credentials. Sign nested executables first.
function signLocalBundle(app) {
  for (const client of clients) {
    const file = join(app, "Contents/Resources", client);
    chmodSync(file, 0o755);
    readCommand("/usr/bin/codesign", ["--force", "--timestamp=none", "--sign", "-", file]);
  }
  readCommand("/usr/bin/codesign", ["--force", "--timestamp=none", "--sign", "-", app]);
}

export function smokeCheck(executable, env, run = spawnSync) {
  const result = run(executable, [], {
    encoding: "utf8", timeout: 90000, killSignal: "SIGKILL",
    env: { ...env, TERNDOCK_MACOS_SMOKE: "1" },
  });
  if (result.error) throw result.error;
  if (result.status !== 0 || !result.stderr?.split(/\r?\n/).includes("TERNDOCK_MACOS_MAIN_RENDERER_READY")) {
    throw new Error("Main WebView did not report readiness and exit normally. " + (result.stderr ?? "").slice(-1500));
  }
}

// DiskImages can still hold a newly created file for a moment after
// hdiutil create exits. A busy image is never treated as a verified one.
export async function verifyMacImage(image, run = readCommand, wait = delay) {
  for (let attempt = 0; ; attempt++) {
    try {
      return run("/usr/bin/hdiutil", ["verify", image]);
    } catch (error) {
      if (attempt >= 3 || !/resource (?:temporarily unavailable|busy)|资源暂时不可用|资源忙/i.test(error?.stderr ?? "")) throw error;
      await wait(250 * 2 ** attempt);
    }
  }
}

export async function buildImage(app, plan) {
  const directory = join(root, "release/macos");
  mkdirSync(directory, { recursive: true });
  const temp = mkdtempSync(join(directory, ".package-"));
  const payload = join(temp, "payload");
  const mount = join(temp, "mount");
  const image = join(temp, plan.image);
  const destination = join(directory, plan.image);
  let mounted = false;
  try {
    mkdirSync(payload);
    mkdirSync(mount);
    readCommand("/usr/bin/ditto", [app, join(payload, plan.productName + ".app")]);
    symlinkSync("/Applications", join(payload, "Applications"));
    readCommand("/usr/bin/hdiutil", ["create", "-volname", plan.productName, "-format", "UDZO", "-srcfolder", payload, image]);
    await verifyMacImage(image);
    readCommand("/usr/bin/hdiutil", ["attach", "-readonly", "-nobrowse", "-mountpoint", mount, image]);
    mounted = true;
    verifyMacBundle(join(mount, plan.productName + ".app"), plan);
    readCommand("/usr/bin/hdiutil", ["detach", mount]);
    mounted = false;
    renameSync(image, destination);
    console.log("Verified local macOS disk image " + destination);
  } finally {
    if (mounted) readCommand("/usr/bin/hdiutil", ["detach", mount]);
    if (dirname(realpathSync(temp)) === realpathSync(directory)) rmSync(temp, { recursive: true });
  }
}

// Compile just the observer preference into the debug probe. Use the real
// adapter and key so React's independent startup effects agree on the mode.
export async function smokeObserverInit() {
  const { build } = await import("esbuild");
  const result = await build({
    stdin: {
      resolveDir: root,
      contents: `
        import { localStorageAdapter } from "./infrastructure/persistence/localStorageAdapter";
        import { STORAGE_KEY_AI_PERMISSION_MODE } from "./infrastructure/config/storageKeys";
        localStorageAdapter.writeString(STORAGE_KEY_AI_PERMISSION_MODE, "observer");
      `,
    },
    bundle: true, write: false, platform: "browser", format: "iife", minify: true,
  });
  return result.outputFiles[0].text.trim();
}

// Keep Finder shortcuts bound to the profile that owns their opaque IDs.
// A QA install alongside the production app must not take over its documents.
export function finderAssociations(plan) {
  if (plan.smoke) return [];
  const identifier = plan.identifier + ".remote-app";
  return [{
    ext: [plan.identifier === "app.terndock.qa" ? "tdremoteqa" : "tdremote"],
    name: plan.productName + " Remote App", rank: "Owner", role: "Viewer",
    contentTypes: [identifier], exportedType: { identifier, conformsTo: ["public.data"] },
  }];
}

async function main() {
  if (process.platform !== "darwin") throw new Error("Use npm run check:rust:macos on this host. AppKit and the Apple SDK are required to build the app.");
  const plan = macBuildPlan(process.argv.slice(2));
  const env = { ...process.env, CARGO_TARGET_DIR: resolve(process.env.CARGO_TARGET_DIR || join(appRoot, "target")) };
  for (const key of Object.keys(env)) {
    if (/^(APPLE_|TAURI_SIGNING_|TERNDOCK_MACOS_SMOKE$)/.test(key)) delete env[key];
  }
  readCommand("/usr/bin/xcrun", ["--sdk", "macosx", "--show-sdk-path"]);
  env.MACOSX_DEPLOYMENT_TARGET = "13.0";
  const installed = new Set(readCommand("rustup", ["target", "list", "--installed"]).split(/\s+/));
  const required = plan.architectures.map(arch => (arch === "arm64" ? "aarch64" : arch) + "-apple-darwin");
  const missing = required.filter(triple => !installed.has(triple));
  if (missing.length) throw new Error("Missing Rust targets. Run rustup target add " + missing.join(" "));
  await prepareMacosResources(root, env);
  prepareMacCrypto(plan.architectures, env);
  execFileSync(process.execPath, [env.npm_execpath, "run", "build:rust:frontend"], { cwd: root, env, stdio: "inherit" });
  if (plan.smoke) env.TERNDOCK_MACOS_OBSERVER_INIT = await smokeObserverInit();
  const tauri = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
  const overlay = JSON.stringify({
    version: plan.tauriVersion, identifier: plan.identifier, productName: plan.productName,
    bundle: { macOS: { bundleVersion: plan.buildVersion }, fileAssociations: finderAssociations(plan) },
  });
  execFileSync(process.execPath, [
    tauri, "build", ...(plan.smoke ? ["--debug"] : []), "--target", plan.target,
    "--config", overlay, "--bundles", "app", "--", "--locked",
  ], { cwd: appRoot, env, stdio: "inherit" });
  const app = join(env.CARGO_TARGET_DIR, plan.target, plan.smoke ? "debug" : "release", "bundle/macos", plan.productName + ".app");
  // Tauri 2.13 maps the full SemVer (including +revision) to the short
  // version and only exposes a configuration key for CFBundleVersion.
  const plist = join(app, "Contents/Info.plist");
  const current = readCommand("/usr/bin/plutil", ["-extract", "CFBundleShortVersionString", "raw", "-o", "-", plist]);
  if (current !== plan.tauriVersion && current !== plan.shortVersion) {
    throw new Error("Unexpected embedded Tauri version: " + current);
  }
  readCommand("/usr/bin/plutil", ["-replace", "CFBundleShortVersionString", "-string", plan.shortVersion, plist]);
  signLocalBundle(app);
  const executable = verifyMacBundle(app, plan);
  if (plan.smoke) {
    smokeCheck(executable, env);
    console.log("TernDock main WebView mounted in a separate macOS test profile and exited cleanly.");
  } else {
    await buildImage(app, plan);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main();
}
