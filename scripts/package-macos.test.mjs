import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { basename, join } from "node:path";
import test from "node:test";
import { URL } from "node:url";
import { runInNewContext } from "node:vm";
import { finderAssociations, macBuildPlan, smokeCheck, smokeObserverInit, verifyMacBundle, verifyMacImage } from "./package-macos.mjs";
import { checkMacDependencies, checkMacResources } from "./check-macos.mjs";
import { windowsPackageVersion, windowsInstallerName } from "./windows-release.mjs";

test("DMG verification retries transient file contention without accepting corrupt images", async () => {
  const waits = [];
  const wait = ms => waits.push(ms);
  const failure = stderr => Object.assign(new Error(stderr), { stderr });
  const busy = failure("hdiutil: verify failed - 资源暂时不可用");
  await verifyMacImage("QA.dmg", (command, args) => {
    assert.equal(command, "/usr/bin/hdiutil");
    assert.deepEqual(args, ["verify", "QA.dmg"]);
    if (!waits.length) throw busy;
  }, wait);
  assert.deepEqual(waits, [250]);
  await assert.rejects(verifyMacImage("bad.dmg", () => { throw failure("invalid checksum"); }, wait), /checksum/);
  assert.deepEqual(waits, [250]);
  await assert.rejects(verifyMacImage("QA.dmg", () => { throw busy; }, wait), /资源暂时不可用/);
  assert.deepEqual(waits, [250, 250, 500, 1000]);
});

const config = name => JSON.parse(readFileSync(new URL("../rust/app/" + name, import.meta.url), "utf8"));

test("macOS shares Windows stable versions, and smoke runs use a separate native profile", () => {
  const plan = macBuildPlan(["v1.2.3.5"]);
  assert.equal(plan.version, windowsPackageVersion("v1.2.3.5").version);
  assert.equal(plan.tauriVersion, "1.2.3+5");
  assert.equal(plan.shortVersion, "1.2.3");
  assert.equal(plan.buildVersion, "1.2.196613");
  assert.equal(macBuildPlan(["v1.2.3"]).version, "1.2.3.1");
  assert.equal(macBuildPlan(["v1.2.3.65535"]).buildVersion, "1.2.262143");
  assert.equal(macBuildPlan(["v1.2.4.1"]).buildVersion, "1.2.262145");
  assert.equal(windowsInstallerName(plan.version), "TernDock_1.2.3.5_x64-setup.exe");
  assert.equal(plan.image, "TernDock_1.2.3.5_universal.dmg");
  assert.equal(plan.identifier, config("tauri.release.windows.json").identifier);
  assert.equal(plan.target, "universal-apple-darwin");
  const qa = macBuildPlan(["v1.2.4.1", "--qa", "--arch=arm64"]);
  assert.equal(qa.identifier, "app.terndock.qa");
  assert.equal(qa.image, "TernDock_QA_1.2.4.1_arm64.dmg");
  assert.equal(qa.smoke, false);
  assert.equal(qa.productName, "TernDock QA");
  assert.deepEqual(finderAssociations(qa)[0].ext, ["tdremoteqa"]);
  assert.deepEqual(finderAssociations(plan)[0].ext, ["tdremote"]);
  for (const build of [plan, qa]) {
    const [type] = finderAssociations(build);
    assert.deepEqual(type.contentTypes, [build.identifier + ".remote-app"]);
    assert.equal(type.exportedType.identifier, type.contentTypes[0]);
  }
  assert.equal(plan.productName, "TernDock");
  assert.throws(() => macBuildPlan(["--qa", "--smoke"]));
  assert.throws(() => macBuildPlan(["--smoke", "--qa"]));
  for (const [arch, triple] of [["x64", "x86_64"], ["arm64", "aarch64"]]) {
    const smoke = macBuildPlan(["--smoke"], arch);
    assert.equal(smoke.identifier, "app.terndock.smoke");
    assert.equal(smoke.target, triple + "-apple-darwin");
    assert.equal(smoke.image, null);
    assert.deepEqual(finderAssociations(smoke), []);
    const thin = macBuildPlan(["v1.2.3", "--arch=" + arch]);
    assert.equal(thin.target, smoke.target);
    assert.equal(thin.image, "TernDock_1.2.3.1_" + arch + ".dmg");
  }
  for (const args of [["v1.2.3-beta"], ["v1.2.3.0"], ["v1.2.3.65536"], ["v1.02.3"], ["v1.2.3", "v2.3.4"], ["--arch=../a"], ["--smoke", "--arch=arm64"]]) {
    assert.throws(() => macBuildPlan(args));
  }
});

test("platform maps leave the Mac bundle free of Windows resources and archives", () => {
  const common = config("tauri.conf.json");
  const mac = config("tauri.macos.conf.json");
  assert.deepEqual(checkMacResources(common, mac).map(file => basename(file)).sort(), ["et", "mosh-client"]);
  for (const os of ["windows", "linux"]) {
    const foreign = config("tauri." + os + ".conf.json");
    assert.equal(foreign.bundle.resources["../../resources/mosh"], "mosh");
    assert.equal(foreign.bundle.resources["../../resources/et"], "et");
    assert.throws(() => checkMacResources(foreign, mac), /Unexpected/);
  }
  assert.throws(() => checkMacResources(common, { bundle: {} }), /Missing/);
  const win = config("tauri.windows.conf.json");
  assert.ok(Object.values(win.bundle.resources).includes("conpty/"));
  assert.equal(mac.bundle.macOS.minimumSystemVersion, "13.0");
  const plist = readFileSync(new URL("../rust/app/Info.plist", import.meta.url), "utf8");
  assert.match(plist, /<key>NSLocalNetworkUsageDescription<\/key>\s*<string>[^<]+<\/string>/);
});

test("Darwin dependency graph needs keychain and login support and excludes Windows-only clients", () => {
  const deps = ["netcatty_macos_login", "security_framework", "tauri", "portable_pty", "deskferry_sunshine", "deskferry_stream"].map(name => ({ name }));
  const metadata = { resolve: { root: "desktop", nodes: [{ id: "desktop", deps }] } };
  checkMacDependencies(metadata);
  deps.push({ name: "windows_dpapi" });
  assert.throws(() => checkMacDependencies(metadata), /Windows-only/);
  deps.shift();
  assert.throws(() => checkMacDependencies(metadata), /Missing/);
});

test("native bundle checks reject a different version, missing architecture, or invalid code signature", () => {
  const app = join("local build", "TernDock.app");
  const plan = macBuildPlan(["v1.2.3.5"]);
  const values = { CFBundleIdentifier: plan.identifier, CFBundleExecutable: "terndock", CFBundleName: "TernDock", CFBundleDisplayName: "TernDock", CFBundleIconFile: "icon.icns",
    CFBundleShortVersionString: plan.shortVersion, CFBundleVersion: plan.buildVersion };
  const run = (program, args) => {
    if (program.endsWith("/plutil")) return values[args[1]];
    if (program.endsWith("/sips")) {
      assert.equal(args.at(-1), join(app, "Contents/Resources/icon.icns"));
      return "  format: icns\n  pixelWidth: 1024\n  pixelHeight: 1024";
    }
    if (program.endsWith("/lipo")) return "x86_64 arm64";
    return "";
  };
  assert.throws(() => verifyMacBundle(app, plan, (program, args) =>
    program.endsWith("/sips") ? "format: icns\npixelWidth: 1024\npixelHeight: 16" : run(program, args),
  () => {}), /app icon/);
  const checked = [];
  const slices = [];
  const exe = verifyMacBundle(app, plan, (program, args) => {
    if (program.endsWith("/lipo")) {
      assert.equal(args[0], "-archs");
      slices.push(args[1]);
    }
    return run(program, args);
  }, file => checked.push(file));
  assert.equal(exe, join(app, "Contents/MacOS/terndock"));
  assert.equal(checked.length, 3);
  assert.deepEqual(slices, checked);
  for (const [arch, cpu, other] of [["arm64", "arm64", "x86_64"], ["x64", "x86_64", "arm64"]]) {
    const thin = macBuildPlan(["v1.2.3.5", "--arch=" + arch]);
    const verify = (appCpu, clientCpus = "x86_64 arm64") => verifyMacBundle(app, thin, (program, args) => {
      if (program.endsWith("/lipo")) return args[1] === exe ? appCpu : clientCpus;
      return run(program, args);
    }, () => {});
    assert.equal(verify(cpu), exe);
    assert.throws(() => verify(other), /Unexpected architectures/);
    assert.throws(() => verify("arm64 x86_64"), /Unexpected architectures/);
    assert.throws(() => verify(cpu, cpu), /Unexpected architectures/);
  }
  assert.throws(() => verifyMacBundle(app, { ...plan, shortVersion: "1.2.4" }, run), /CFBundleShortVersionString/);
  assert.throws(() => verifyMacBundle(app, { ...plan, buildVersion: "5" }, run), /CFBundleVersion/);
  assert.throws(() => verifyMacBundle(app, plan, (program, args) => {
    if (program.endsWith("/otool")) return "terndock:\n\t/opt/homebrew/lib/libcrypto.3.dylib (compatibility version 3.0.0)";
    return run(program, args);
  }, () => {}), /non-system dependency/);
  for (const tool of ["codesign", "lipo"]) {
    assert.throws(() => verifyMacBundle(app, plan, (program, args) => {
      if (program.endsWith("/" + tool)) throw new Error("tool rejected bundle");
      return run(program, args);
    }, () => {}), /rejected bundle/);
  }
});

test("startup requires the main WebView acknowledgement and a clean exit within the watchdog", () => {
  const stderr = "TERNDOCK_MACOS_MAIN_RENDERER_READY\n";
  smokeCheck("app", {}, (exe, args, options) => {
    assert.equal(options.env.TERNDOCK_MACOS_SMOKE, "1");
    assert.ok(options.timeout > 0 && options.timeout <= 90000);
    return { status: 0, stderr };
  });
  for (const result of [{ status: 0, stderr: "" }, { status: 1, stderr }, { error: new Error("timeout") }]) {
    assert.throws(() => smokeCheck("app", {}, () => result));
  }
});

test("MCP smoke bootstrap writes only the observer preference before React mounts", async () => {
  const values = new Map();
  const init = await smokeObserverInit();
  runInNewContext(init, {
    localStorage: {
      getItem: key => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
    setTimeout: () => 1,
  });
  assert.equal(values.size, 1);
  assert.deepEqual([...values.values()], ["observer"]);
});
