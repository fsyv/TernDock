import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { copyFile, lstat, mkdir, mkdtemp, readFile, readdir, rename, rm, stat, utimes, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";
import iconv from "iconv-lite";
import ssh2 from "ssh2";
import originalYmodem from "../test-support/bridges/ymodemTransfer.cjs";
import logExport from "../domain/sessionLogExport.shared.cjs";
import originalLogSanitizer from "../domain/terminalLogSanitizer.shared.cjs";
import originalLocalFs from "../test-support/bridges/localFsBridge.cjs";
import originalArchiveCreate from "../test-support/bridges/sftpBridge/archiveCreate.cjs";
import originalArchiveExtract from "../test-support/bridges/sftpBridge/archiveExtract.cjs";
import originalCompressedUpload from "../test-support/bridges/compressUploadBridge.cjs";
import originalScpShell from "../test-support/bridges/sftpBridge/scpShell.cjs";
import originalTotp from "../domain/totp.shared.cjs";
import originalFigSpecs from "../runtime/autocomplete/figSpecs.cjs";
import { checkSshAlgorithms, checkSshRoutes } from "./check-ssh-route.mjs";
import { checkPortForwards } from "./check-port-forward.mjs";
import { checkMonitor } from "./check-monitor.mjs";
import { checkNativeClipboardSaves, checkRdpSystemClient, checkRemoteDesktop, checkVncDesktop } from "./check-remote-desktop.mjs";
import { checkRedirectedDrives } from "./check-rdpdr.mjs";
import { checkRecordingBridge } from "./check-recordings.mjs";
import { checkEditorWindow } from "./check-editor-window.mjs";
import { checkRemoteEditor, checkRemoteEditorBridge, checkRemoteEditorOsc, checkRemoteEditorSettings, checkRemoteEditorSftp, prepareRemoteEditor, serveEditorForwards } from "./check-remote-editor.mjs";
import { checkToolOutputs } from "./check-tool-outputs.mjs";
import { checkWindowsFileDrag } from "./check-windows-file-drag.mjs";
import { checkSignedUpdate, startSignedUpdateFixture } from "./check-windows-update.mjs";
import { checkWindowsPlugins } from "./check-windows-plugins.mjs";
import { checkOAuthCallback } from "./check-oauth-callback.mjs";
import { checkWebDav } from "./check-webdav.mjs";
import { checkS3 } from "./check-s3-sync.mjs";
import { checkNetworkProxy, startPacFixture } from "./check-network-proxy.mjs";
import { checkAiProvider, checkAiPublicWeb } from "./check-ai-provider.mjs";
import { checkMosh } from "./check-mosh.mjs";
import { checkEt } from "./check-et.mjs";
import { checkZmodem } from "./check-zmodem.mjs";
import { checkHostBrowserPanel } from "./check-host-browser-panel.mjs";
import { checkHostBrowserSsh } from "./check-host-browser-ssh.mjs";
import { checkHostBrowserDownloads } from "./check-host-browser-downloads.mjs";
import { checkWindowsHiddenStart, checkWindowsShortcut, checkWindowsTray } from "./check-windows-tray.mjs";
import { prepareLocalKube } from "./check-container-system.mjs";
import { checkTmux } from "./check-tmux.mjs";
import { checkLiveHandoff, checkStreamHandoffs, closeHomeWithMovedTerminal } from "./check-handoff.mjs";
import { checkGeneratedKeys, checkVaultBackups } from "./check-vault-backups.mjs";
import { checkScripts } from "./check-scripts.mjs";
import { checkSftpSudo } from "./check-sftp-sudo.mjs";

const runFile = promisify(execFile);
const fixtureTotp = "otpauth://totp/Fixture?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

function agentString(bytes) {
  const value = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
  const length = Buffer.alloc(4);
  length.writeUInt32BE(value.length);
  return Buffer.concat([length, value]);
}

async function prepareAgentFixture(preferredIdentity, directory) {
  const identity = generateFixtureIdentity();
  const identities = [identity, preferredIdentity].map(({ private: material, public: line }) => ({
    line, key: ssh2.utils.parseKey(material),
  }));
  const prefix = "\\\\.\\pipe\\netcatty-agent-" + randomUUID() + "-";
  const socketPath = prefix + "netcatty-agent-fixture";
  const offered = [];
  const signed = [];
  const bindings = [];
  const peers = new Set();
  const serve = (socket) => {
    peers.add(socket);
    socket.on("close", () => peers.delete(socket));
    socket.on("error", () => {});
    let pending = Buffer.alloc(0);
    socket.on("data", (chunk) => {
      pending = Buffer.concat([pending, chunk]);
      while (pending.length >= 4) {
        const length = pending.readUInt32BE(0);
        assert(length > 0 && length <= 256 * 1024);
        if (pending.length < 4 + length) break;
        const frame = pending.subarray(4, 4 + length);
        pending = pending.subarray(4 + length);
        const response = (bytes) => socket.write(agentString(Buffer.from(bytes)));
        if (frame[0] === 11) {
          const count = Buffer.alloc(4);
          count.writeUInt32BE(identities.length);
          response(Buffer.concat([Buffer.from([12]), count, ...identities.flatMap(({ key }, index) =>
            [agentString(key.getPublicSSH()), agentString("Fixture identity " + index)])]));
        } else if (frame[0] === 27) {
          const nameLength = frame.readUInt32BE(1);
          assert.equal(frame.subarray(5, 5 + nameLength).toString(), "session-bind@openssh.com");
          bindings.push(frame.at(-1));
          response([6]);
        } else if (frame[0] === 13) {
          const keyEnd = 5 + frame.readUInt32BE(1);
          const selected = identities.findIndex(({ key }) => key.getPublicSSH().equals(frame.subarray(5, keyEnd)));
          if (selected < 0) {
            response([5]);
            continue;
          }
          const data = frame.subarray(keyEnd + 4, keyEnd + 4 + frame.readUInt32BE(keyEnd));
          const signature = identities[selected].key.sign(data);
          assert(Buffer.isBuffer(signature));
          signed.push(selected);
          const wire = Buffer.concat([agentString("ssh-ed25519"), agentString(signature)]);
          response(Buffer.concat([Buffer.from([14]), agentString(wire)]));
        } else {
          response([5]);
        }
      }
    });
  };
  const server = createServer(serve);
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });
  const cookie = randomBytes(16);
  const credentials = Buffer.alloc(12, 42);
  const cygwinPeers = new Set();
  let exchanges = 0;
  const cygwin = createServer((socket) => {
    cygwinPeers.add(socket);
    socket.on("error", () => {});
    socket.on("close", () => cygwinPeers.delete(socket));
    const first = exchanges++ % 2 === 0;
    let authenticated = false;
    let pending = Buffer.alloc(0);
    const negotiate = (chunk) => {
      pending = Buffer.concat([pending, chunk]);
      if (!authenticated && pending.length >= 16) {
        assert.deepEqual(pending.subarray(0, 16), cookie);
        pending = pending.subarray(16);
        socket.write(cookie);
        authenticated = true;
      }
      if (authenticated && pending.length >= 12) {
        if (first) assert.deepEqual(pending.subarray(0, 12), Buffer.alloc(12));
        else {
          assert(pending.readUInt32LE(0) > 0);
          assert.deepEqual(pending.subarray(4, 12), credentials.subarray(4));
        }
        socket.off("data", negotiate);
        socket.write(credentials);
        if (!first) serve(socket);
      }
    };
    socket.on("data", negotiate);
  });
  await new Promise((resolve, reject) => {
    cygwin.once("error", reject);
    cygwin.listen(0, "127.0.0.1", resolve);
  });
  const cygwinPath = path.join(directory, "Cygwin agent socket");
  const words = [0, 4, 8, 12].map((offset) => cookie.readUInt32LE(offset).toString(16).padStart(8, "0"));
  await writeFile(cygwinPath, "!<socket >" + cygwin.address().port + " s " + words.join("-") + "\0");
  return {
    path: socketPath, template: prefix + "%r", offered, signed, bindings, cygwinPath,
    preferredKey: preferredIdentity.public,
    close() {
      for (const peer of peers) peer.destroy();
      server.close();
      for (const peer of cygwinPeers) peer.destroy();
      cygwin.close();
    },
  };
}

function openFixtureAgentChannel(ssh) {
  return new Promise((resolve, reject) => {
    const opened = (error, channel) => error ? reject(error) : resolve(channel);
    opened.type = "auth-agent@openssh.com";
    const id = ssh._chanMgr.add(opened);
    assert(id >= 0);
    ssh._protocol.openssh_authAgent(id, 128 * 1024, 32 * 1024);
  });
}

function listThroughAgentChannel(channel) {
  return new Promise((resolve, reject) => {
    let pending = Buffer.alloc(0);
    channel.on("error", reject);
    channel.on("data", (data) => {
      pending = Buffer.concat([pending, data]);
      if (pending.length < 4 || pending.length < 4 + pending.readUInt32BE(0)) return;
      if (pending[4] !== 12) return reject(new Error("Forwarded agent rejected the identity request"));
      resolve(pending.readUInt32BE(5));
    });
    channel.write(agentString(Buffer.from([11])));
  });
}
const keyboardAccounts = new Set(["mfa-first", "mfa-partial", "mfa-retry", "mfa-totp", "mfa-cancel", "mfa-withdrawn"]);

function serveKeyboardFixture(context, state) {
  const { username, method } = context;
  if (!keyboardAccounts.has(username)) return false;
  if (method === "none") {
    context.reject(
      ["mfa-first", "mfa-partial", "mfa-withdrawn"].includes(username) ? ["password", "keyboard-interactive"] : ["keyboard-interactive"],
    );
    return true;
  }
  if (method === "password" && username === "mfa-partial" && context.password === "fixture-login") {
    state.factor = 1;
    context.reject(["keyboard-interactive"], true);
    return true;
  }
  if (method === "password" && username === "mfa-withdrawn") {
    context.reject(["password"]);
    return true;
  }
  if (method !== "keyboard-interactive") {
    context.reject(["keyboard-interactive"]);
    return true;
  }
  const ask = (prompt, callback) =>
    context.prompt([{ prompt, echo: false }], "Fixture authentication", "", callback);
  const compare = (expected) => (answers) => {
    if (Array.isArray(answers) && answers.length === 1 && answers[0] === expected) context.accept();
    else context.reject(["keyboard-interactive"]);
  };
  if (username === "mfa-first") {
    context.prompt([], "Fixture authentication", "Authentication notice", (answers) => {
      if (!Array.isArray(answers) || answers.length !== 0) return context.reject();
      ask("Password:", (passwords) => {
        if (!Array.isArray(passwords) || passwords[0] !== "fixture-login") return context.reject();
        ask("Verification code:", compare("fixture-code"));
      });
    });
  } else if (username === "mfa-partial" && state.factor === 1) {
    ask("Password:", (answers) => {
      if (!Array.isArray(answers) || answers[0] !== "fixture-second") return context.reject();
      state.factor = 2;
      context.reject(["keyboard-interactive"], true);
    });
  } else if (username === "mfa-partial" && state.factor === 2) {
    ask("Secondary code:", compare("fixture-third"));
  } else if (username === "mfa-totp") {
    ask("[OTP Code]:", (answers) => {
      const allowed = [Date.now(), Date.now() - 1000].map((time) => originalTotp.previewTotpText(fixtureTotp, time).code);
      if (Array.isArray(answers) && answers.length === 1 && allowed.includes(answers[0])) context.accept();
      else context.reject(["keyboard-interactive"]);
    });
  } else if (username === "mfa-retry") {
    ask("Password:", compare("fixture-new-password"));
  } else if (username === "mfa-withdrawn") {
    ask("Verification code:", compare("fixture-reconnected"));
  } else {
    ask("Cancellation code:", compare("fixture-unused"));
  }
  return true;
}

async function prepareKeyFixture(directory, subject) {
  const fixturePath = path.join(directory, "key-fixtures");
  await mkdir(fixturePath);
  const encrypted = path.join(fixturePath, "encrypted");
  const ca = path.join(fixturePath, "ca");
  const plainPath = path.join(fixturePath, "subject");
  const phrase = "fixture-key-passphrase";
  const keygen = (args) => runFile("ssh-keygen.exe", args, { windowsHide: true, timeout: 15000 });
  await Promise.all([
    keygen(["-q", "-t", "ed25519", "-a", "8", "-N", phrase, "-f", encrypted]),
    keygen(["-q", "-t", "ed25519", "-N", "", "-f", ca]),
    writeFile(plainPath, subject.private),
    writeFile(plainPath + ".pub", subject.public),
  ]);
  await keygen(["-q", "-s", ca, "-I", "netcatty-cert-test", "-n", "netcatty-certificate-fixture", "-V", "-1m:+10m", plainPath + ".pub"]);
  const encryptedKey = await readFile(encrypted, "utf8");
  const encryptedPath = path.join(fixturePath, "登录密钥");
  await writeFile(encryptedPath, encryptedKey);
  const unreadablePath = path.join(fixturePath, "not-an-identity.txt");
  await writeFile(unreadablePath, "This fixture has no key material.\n");
  const encryptedPublic = ssh2.utils.parseKey(await readFile(encrypted + ".pub", "utf8"));
  const certificate = await readFile(plainPath + "-cert.pub", "utf8");
  const certificatePublic = ssh2.utils.parseKey(certificate);
  assert.equal(typeof encryptedPublic.getPublicSSH, "function");
  assert.equal(typeof certificatePublic.getPublicSSH, "function");
  return { encryptedKey, encryptedPath, unreadablePath, encryptedPublic, plainPath, certificate, certificatePublic, phrase, signedWith: [] };
}

const binary = process.env.NETCATTY_TEST_EXECUTABLE
  ? path.resolve(process.env.NETCATTY_TEST_EXECUTABLE)
  : fileURLToPath(new URL("./app/target/debug/netcatty-desktop.exe", import.meta.url));
if (["--hidden-start", "--tray-lifecycle", "--global-hotkey", "--native-file-drag", "--plugin-byte-streams"]
  .some(flag => process.argv.includes(flag))) {
  // These fixtures need Windows desktop input or a foreground approval window.
  const foregroundInput = ["--global-hotkey", "--native-file-drag", "--plugin-byte-streams"]
    .some(flag => process.argv.includes(flag));
  const script = `
    $ErrorActionPreference = 'Stop'
    Add-Type -TypeDefinition @'
    using System;
    using System.Runtime.InteropServices;
    public static class FixtureSession {
      [DllImport("wtsapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
      private static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr value, out int length);
      [DllImport("wtsapi32.dll")] private static extern void WTSFreeMemory(IntPtr value);
      [DllImport("user32.dll")] private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
      [DllImport("user32.dll")] private static extern bool CloseDesktop(IntPtr desktop);
      public static int State() {
        IntPtr value;
        int length;
        int id = System.Diagnostics.Process.GetCurrentProcess().SessionId;
        if (!WTSQuerySessionInformation(IntPtr.Zero, id, 8, out value, out length)) {
          throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        }
        try { return Marshal.ReadInt32(value); } finally { WTSFreeMemory(value); }
      }
      public static bool CanReadInputDesktop() {
        IntPtr desktop = OpenInputDesktop(0, false, 1);
        if (desktop == IntPtr.Zero) return false;
        CloseDesktop(desktop);
        return true;
      }
    }
'@
    [FixtureSession]::State()
    ${foregroundInput ? "[FixtureSession]::CanReadInputDesktop()" : ""}
  `;
  const { stdout } = await runFile("powershell.exe", ["-NoProfile", "-NonInteractive", "-EncodedCommand",
    Buffer.from(script, "utf16le").toString("base64")], { windowsHide: true, timeout: 15000 });
  const [sessionState, inputDesktop] = stdout.trim().split(/\r?\n/);
  assert.equal(sessionState, "0", "Native desktop acceptance needs an active Windows session (WTS state 0, disconnected is 4)");
  if (foregroundInput) assert.equal(inputDesktop, "True", "The foreground test needs access to the unlocked Windows input desktop");
}
const profile = await mkdtemp(path.join(tmpdir(), "netcatty-rust-check-"));
const externalEditorBridge = process.argv.includes("--remote-editor");
const remoteEditorWindow = process.argv.includes("--remote-editor-window")
  || (externalEditorBridge && process.argv.includes("--editor-window"));
const remoteEditor = externalEditorBridge || remoteEditorWindow ? await prepareRemoteEditor(profile) : null;
const mimoModels = process.argv.includes("--mimo-models");
const openCodeModels = process.argv.includes("--opencode-models");
const copilotModels = process.argv.includes("--copilot-models");
const copilotChat = process.argv.includes("--copilot-chat");
const cursorChat = process.argv.includes("--cursor-chat");
const acpChat = process.argv.includes("--acp-chat");
const codexTools = process.argv.includes("--codex-scoped-tools");
const nativeSdkTools = process.argv.includes("--sdk-scoped-tools");
const aiScopedReads = process.argv.includes("--ai-scoped-reads") ? await import("./check-ai-scoped-reads.mjs") : null;
const externalMcp = process.argv.includes("--external-mcp");
const desktopMcpOnly = process.argv.includes("--external-mcp-rdp-only");
if (process.argv.includes("--mcp-live-scope")) assert(desktopMcpOnly, "Use the isolated desktop MCP fixture");
if (process.argv.includes("--mcp-drop")) assert(process.argv.includes("--mcp-live-scope")
  && !process.argv.some(arg => arg.startsWith("--protocol-soak=")), "Use --mcp-live-scope without --protocol-soak");
const cycleArg = process.argv.find(arg => arg.startsWith("--protocol-cycles="));
const protocolCycles = cycleArg ? Number(cycleArg.split("=")[1]) : 0;
if (cycleArg) {
  assert(desktopMcpOnly && Number.isInteger(protocolCycles) && protocolCycles >= 1 && protocolCycles <= 200,
    "Use --external-mcp-rdp-only --protocol-cycles=1..200 with the isolated Ubuntu xrdp/sshd fixture");
}
const enduranceArg = process.argv.find(arg => arg.startsWith("--protocol-soak="));
const soakSeconds = enduranceArg ? Number(enduranceArg.split("=")[1]) : 0;
if (enduranceArg) {
  assert(desktopMcpOnly && Number.isInteger(soakSeconds) && soakSeconds >= 1 && soakSeconds <= 43200,
    "Use --external-mcp-rdp-only --protocol-soak=1..43200 (seconds) with the isolated Ubuntu xrdp/sshd fixture");
}
const vncMultiOnly = process.argv.includes("--vnc-multi-only");
const sshUbuntuOnly = process.argv.includes("--ssh-ubuntu-only");
const externalMcpHarness = externalMcp ? await import("./check-external-mcp.mjs") : null;
const externalMcpClients = await externalMcpHarness?.prepareExternalMcpClients(profile);
const providerChat = process.argv.includes("--provider-chat");
const rdpClipboard = process.argv.includes("--rdp-clipboard-fixture");
const explorerReveal = process.argv.includes("--explorer-reveal");
const codebuddyAccount = process.argv.includes("--codebuddy-account");
const codebuddySettings = process.argv.includes("--codebuddy-settings") ? await import("./check-codebuddy-settings.mjs") : null;
const codebuddyHome = externalMcpClients?.home ?? path.join(profile, "CodeBuddy 用户配置");
if (codebuddySettings) await codebuddySettings.prepareCodebuddySettings(codebuddyHome);
const vaultRestore = process.argv.includes("--vault-restore");
const protocolPorts = process.argv.includes("--protocol-ports-only");
const loopbackPlugin = process.argv.includes("--plugin-loopback-only");
const cleanInstall = process.argv.includes("--clean-install");
const syncUi = process.argv.find(arg => arg.startsWith("--sync-ui="))?.split("=")[1];
if (syncUi) assert(["webdav", "s3"].includes(syncUi));
const syncOnly = process.argv.includes("--sync-only") || Boolean(syncUi);
// Installed QA builds have a separate executable, Tauri identifier and profile.
const qaId = process.env.TERNDOCK_TEST_INSTALL_ID;
if (qaId) {
  assert.match(qaId, /^[a-f0-9]{8}$/);
  assert.equal(path.basename(binary), "terndock-qa-" + qaId + ".exe");
  assert.equal(process.env.NETCATTY_TEST_PRODUCT_NAME, "TernDock QA " + qaId);
  assert(process.env.NETCATTY_TEST_CLEAN_PROFILE_TOKEN);
}
const installedProfile = process.env.NETCATTY_TEST_CLEAN_PROFILE_TOKEN
  ? path.join(process.env.APPDATA, qaId ? "app.terndock.qa" + qaId : "app.terndock.desktop")
  : null;
if (installedProfile) {
  const token = process.env.NETCATTY_TEST_CLEAN_PROFILE_TOKEN;
  assert.match(token, /^[a-f\d-]{36}$/i);
  assert.equal(await readFile(path.join(installedProfile, ".acceptance-profile"), "utf8"), token);
}
if (protocolPorts) assert(qaId && installedProfile && process.env.NETCATTY_TEST_EXECUTABLE);
if (loopbackPlugin) assert(qaId && installedProfile && process.env.NETCATTY_TEST_LOOPBACK_PACKAGE);
if (cleanInstall) assert(installedProfile && process.env.NETCATTY_TEST_EXECUTABLE);
const sftpRelay = process.argv.includes("--sftp-relay");
if (mimoModels) assert(process.env.NETCATTY_TEST_MIMO_BINARY, "Set NETCATTY_TEST_MIMO_BINARY to the native MiMo CLI");
const probe = createServer();
await new Promise((resolve, reject) => {
  probe.once("error", reject);
  probe.listen(0, "127.0.0.1", resolve);
});
const { port } = probe.address();
await new Promise((resolve) => probe.close(resolve));
const kubeFixture = process.argv.includes("--container-system") ? await prepareLocalKube(profile) : null;
const browserSsh = process.argv.includes("--host-browser-ssh");
const browserDownloads = process.argv.includes("--host-browser-downloads");
const browserTls = process.argv.includes("--host-browser-tls");
const plugins = process.argv.includes("--plugins");
const pluginByteStreams = process.argv.includes("--plugin-byte-streams");
if (browserSsh || browserDownloads || plugins || pluginByteStreams) {
  assert(process.env.NETCATTY_TEST_EXECUTABLE, "Use a browser fixture build with its own Tauri app identifier");
}
if (browserDownloads) {
  assert(process.env.NETCATTY_TEST_DOWNLOAD_DIR, "Set NETCATTY_TEST_DOWNLOAD_DIR to the Windows Downloads known folder");
}

const rdpRecording = process.argv.includes("--rdp-recording-fixture");
const vncRecording = process.argv.includes("--vnc-recording-fixture");
const networkPac = process.argv.includes("--network-pac") ? await startPacFixture() : null;
const aiPublicWeb = process.argv.includes("--ai-public-web");
const autocomplete = process.argv.includes("--autocomplete");
const recordingBridge = rdpRecording || vncRecording || process.argv.includes("--recording-bridge");
const nativeData = (browserTls || recordingBridge || networkPac || aiPublicWeb || autocomplete || remoteEditor || mimoModels || openCodeModels || copilotModels || copilotChat || cursorChat || acpChat || codexTools || nativeSdkTools || externalMcp || aiScopedReads || providerChat || rdpClipboard || explorerReveal || codebuddyAccount || vaultRestore || sftpRelay) && !process.env.NETCATTY_TEST_EXECUTABLE
  ? path.join(externalMcpClients?.home ?? profile, "native-data")
  : null;
const appLaunch = {
  env: {
    ...process.env,
    ...kubeFixture?.env,
    ...remoteEditor?.env,
    ...externalMcpClients?.env,
    WEBVIEW2_USER_DATA_FOLDER: profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=" + port,
  },
  stdio: "inherit",
};
if (externalMcpClients && remoteEditor) {
  appLaunch.env.PATH = [...new Set([externalMcpClients.env.PATH, remoteEditor.env.PATH]
    .flatMap((entries) => entries.split(path.delimiter)))].join(path.delimiter);
}
if (nativeData) appLaunch.env.NETCATTY_TEST_APP_DATA_DIR = nativeData;
if (syncOnly) {
  assert.equal(path.basename(path.dirname(binary)), "debug", "Sync checks need the isolated debug build");
  appLaunch.env.NETCATTY_TEST_APP_DATA_DIR = path.join(profile, "native-data");
}
if (desktopMcpOnly || vncMultiOnly || sshUbuntuOnly) {
  // Never exercise these fixtures in a daily-use profile.
  if (!qaId) assert.equal(path.basename(path.dirname(binary)), "debug");
  if (desktopMcpOnly) assert.match(process.env.NETCATTY_RDP_FIXTURE ?? "", /^netcatty-rust-linux-[0-9a-f]{8}$/);
  if (!qaId) appLaunch.env.NETCATTY_TEST_APP_DATA_DIR = path.join(profile, "native-data");
}
if (codebuddySettings) {
  appLaunch.env.HOME = codebuddyHome;
  appLaunch.env.USERPROFILE = codebuddyHome;
}
if (networkPac) appLaunch.env.NETCATTY_TEST_PAC_URL = networkPac.url;
if (codebuddyAccount) {
  appLaunch.env.APPDATA = profile;
  appLaunch.env.LOCALAPPDATA = profile;
  for (const key of Object.keys(appLaunch.env)) {
    if (key.toUpperCase() === "CODEBUDDY_AUTH_TOKEN") delete appLaunch.env[key];
  }
}
if (copilotModels) {
  for (const key of Object.keys(appLaunch.env)) {
    if (["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_GITHUB_TOKEN", "COPILOT_SDK_AUTH_TOKEN", "COPILOT_CONNECTION_TOKEN"].includes(key.toUpperCase())) {
      delete appLaunch.env[key];
    }
  }
}
if (cleanInstall || browserSsh || plugins || pluginByteStreams || loopbackPlugin) {
  delete appLaunch.env.WEBVIEW2_USER_DATA_FOLDER;
}
if (browserSsh || plugins || pluginByteStreams || loopbackPlugin) {
  appLaunch.env.TMP = profile;
  appLaunch.env.TEMP = profile;
}
const hiddenStart = process.argv.includes("--hidden-start");
const updateFixture = process.argv.includes("--signed-update")
  ? await startSignedUpdateFixture(process.env.NETCATTY_TEST_UPDATE_DIR)
  : null;
const app = spawn(binary, hiddenStart ? ["--hidden"] : [], appLaunch);

async function closeAuthorizationPopup() {
  const command = `
    $ErrorActionPreference = 'Stop'
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $type = [System.Windows.Automation.AutomationElement]
    $root = $type::RootElement
    $process = [System.Windows.Automation.PropertyCondition]::new($type::ProcessIdProperty, ${app.pid})
    $title = [System.Windows.Automation.PropertyCondition]::new($type::NameProperty, 'TernDock Authorization')
    $match = [System.Windows.Automation.AndCondition]::new($process, $title)
    $scope = [System.Windows.Automation.TreeScope]::Children
    $window = $root.FindFirst($scope, $match)
    if ($null -eq $window) { throw 'Native authorization window not found' }
    $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
    for ($attempt = 0; $attempt -lt 50; $attempt++) {
      if ($null -eq $root.FindFirst($scope, $match)) { exit 0 }
      Start-Sleep -Milliseconds 100
    }
    throw 'Native authorization window did not close'
  `;
  await runFile("powershell.exe", ["-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(command, "utf16le").toString("base64")], {
    windowsHide: true, timeout: 12000,
  });
}
const ended = new Promise((resolve) => app.once("exit", (code, signal) => resolve({ code, signal })));

function acceptWindowsSaveDialog(destination = "", directory = "") {
  const script = `
    $ErrorActionPreference = 'Stop'
    Add-Type -TypeDefinition @'
    using System;
    using System.Runtime.InteropServices;
    using System.Text;

    public static class DialogWindow {
      private delegate bool Visitor(IntPtr hwnd, IntPtr tag);
      [DllImport("user32")] private static extern bool EnumWindows(Visitor visit, IntPtr tag);
      [DllImport("user32")] private static extern bool EnumChildWindows(IntPtr parent, Visitor visit, IntPtr tag);
      [DllImport("user32")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
      [DllImport("user32", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
      [DllImport("user32")] private static extern int GetDlgCtrlID(IntPtr hwnd);
      [DllImport("user32")] private static extern bool IsWindowEnabled(IntPtr hwnd);
      [DllImport("user32", CharSet = CharSet.Unicode, EntryPoint = "SendMessageTimeoutW")]
      private static extern IntPtr ReadText(IntPtr hwnd, uint message, IntPtr length, StringBuilder text, uint flags, uint wait, out IntPtr result);
      [DllImport("user32", CharSet = CharSet.Unicode, EntryPoint = "SendMessageTimeoutW")]
      private static extern IntPtr SetText(IntPtr hwnd, uint message, IntPtr wParam, string text, uint flags, uint wait, out IntPtr result);
      [DllImport("user32", CharSet = CharSet.Unicode, EntryPoint = "SendMessageTimeoutW")]
      private static extern IntPtr Send(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam, uint flags, uint wait, out IntPtr result);
      [DllImport("user32")] private static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
      private static string ClassName(IntPtr hwnd) {
        var name = new StringBuilder(64);
        GetClassName(hwnd, name, name.Capacity);
        return name.ToString();
      }
      public static IntPtr Find(int process) {
        IntPtr result = IntPtr.Zero;
        EnumWindows((hwnd, tag) => {
          uint pid;
          GetWindowThreadProcessId(hwnd, out pid);
          if (pid != process) return true;
          if (ClassName(hwnd) != "#32770") return true;
          result = hwnd;
          return false;
        }, IntPtr.Zero);
        return result;
      }
      public static bool Save(IntPtr dialog, string destination, string directory) {
        IntPtr name = IntPtr.Zero;
        IntPtr save = IntPtr.Zero;
        EnumChildWindows(dialog, (child, tag) => {
          int id = GetDlgCtrlID(child);
          string type = ClassName(child);
          if (id == 1001 && type == "Edit") name = child;
          if (id == 1 && type == "Button") save = child;
          return name == IntPtr.Zero || save == IntPtr.Zero;
        }, IntPtr.Zero);
        if (name == IntPtr.Zero || save == IntPtr.Zero || !IsWindowEnabled(save)) return false;
        IntPtr result;
        var text = new StringBuilder(1024);
        if (ReadText(name, 0x000D, new IntPtr(text.Capacity), text, 2, 1000, out result) == IntPtr.Zero || result == IntPtr.Zero)
          return false;
        if (!String.IsNullOrEmpty(directory)) {
          string fileName = String.IsNullOrEmpty(destination) ? System.IO.Path.GetFileName(text.ToString()) : destination;
          destination = System.IO.Path.Combine(directory, fileName);
        }
        if (String.IsNullOrEmpty(destination)) {
          if (SetText(name, 0x000C, IntPtr.Zero, text.ToString(), 2, 1000, out result) == IntPtr.Zero)
            return false;
        } else {
          if (Send(name, 0x00B1, IntPtr.Zero, new IntPtr(-1), 2, 1000, out result) == IntPtr.Zero ||
              SetText(name, 0x00C2, new IntPtr(1), destination, 2, 1000, out result) == IntPtr.Zero)
            return false;
        }
        return PostMessage(save, 0x00F5, IntPtr.Zero, IntPtr.Zero);
      }
    }
'@
    $deadline = [DateTime]::UtcNow.AddSeconds(7)
    do {
      $handle = [DialogWindow]::Find(${app.pid})
      if ($handle -ne [IntPtr]::Zero -and [DialogWindow]::Save($handle, $env:NETCATTY_TEST_SAVE_FILENAME, $env:NETCATTY_TEST_SAVE_DIRECTORY)) {
        exit 0
      }
      Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'Netcatty Save File dialog controls did not become available'
  `;
  return promisify(execFile)("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64"),
  ], { timeout: 11000, windowsHide: true, env: { ...process.env, NETCATTY_TEST_SAVE_FILENAME: path.basename(destination), NETCATTY_TEST_SAVE_DIRECTORY: directory } }).catch((error) => {
    throw new Error("Windows Save File automation failed: " + (error.stderr?.trim() || error.code || error.signal), { cause: error });
  });
}

async function checkExplorerSelection(file, reveal) {
  const powershell = (script, environment = {}) => runFile("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64"),
  ], { timeout: 11000, windowsHide: true, env: { ...process.env, ...environment } });
  const before = await powershell(`
    $shell = New-Object -ComObject Shell.Application
    @($shell.Windows()) | ForEach-Object { $_.HWND }
  `);
  await reveal();
  const selection = await powershell(`
    $file = $env:NETCATTY_TEST_EXPLORER_FILE
    $directory = [IO.Path]::GetDirectoryName($file)
    $existing = $env:NETCATTY_TEST_EXPLORER_WINDOWS -split ','
    $shell = New-Object -ComObject Shell.Application
    $deadline = [DateTime]::UtcNow.AddSeconds(7)
    do {
      foreach ($window in @($shell.Windows())) {
        try {
          if ($window.Document.Folder.Self.Path -ne $directory) { continue }
          $selected = @($window.Document.SelectedItems()) | ForEach-Object { $_.Path }
          if ($selected -contains $file) {
            if ([string]$window.HWND -notin $existing) {
              try { $window.Quit() } catch {}
            }
            [Console]::WriteLine('Selected')
            exit 0
          }
        } catch { continue }
      }
      Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
  `, {
    NETCATTY_TEST_EXPLORER_FILE: file,
    NETCATTY_TEST_EXPLORER_WINDOWS: before.stdout.trim().split(/\s+/).join(","),
  });
  assert.equal(selection.stdout.trim(), "Selected", "Explorer did not select " + file);
  console.log("Explorer selected the exact fixture path:", file);
}

const sourceMtime = 1_600_000_001;

function serveFixtureFiles(sftp, storage) {
  const { STATUS_CODE: status } = ssh2.utils.sftp;
  const { files, modes, directories } = storage;
  const mtimes = storage.mtimes ??= new Map();
  const open = new Map();
  let nextHandle = 1;
  const attributes = (bytes, name) => ({
    mode: modes.get(name) ?? 0o100644,
    size: bytes.length,
    uid: 1000,
    gid: 1000,
    mtime: mtimes.get(name) ?? 1_700_000_000,
    atime: 1_700_000_000,
  });
  const directoryAttributes = { ...attributes(Buffer.alloc(0)), mode: 0o40755 };
  const getHandle = (rid, name) => {
    const handle = Buffer.alloc(4);
    handle.writeUInt32BE(nextHandle++);
    open.set(handle.toString("hex"), { name, listed: false });
    sftp.handle(rid, handle);
  };
  sftp.on("REALPATH", (rid, filename) => sftp.name(rid, [{
    filename: filename === "." ? "/" : filename,
    longname: "",
    attrs: {},
  }]));
  sftp.on("OPENDIR", (rid, directory) => {
    if (directories.has(directory)) getHandle(rid, directory);
    else sftp.status(rid, status.NO_SUCH_FILE);
  });
  sftp.on("READDIR", (rid, handle) => {
    const dir = open.get(handle.toString("hex"));
    if (!dir || dir.listed) {
      sftp.status(rid, dir ? status.EOF : status.FAILURE);
      return;
    }
    dir.listed = true;
    const children = [
      ...[...files].map(([name, bytes]) => [name, attributes(bytes, name)]),
      ...[...directories].filter((name) => name !== "/").map((name) => [name, directoryAttributes]),
    ].filter(([name]) => path.posix.dirname(name) === dir.name);
    sftp.name(rid, children.map(([name, attrs]) => ({
      filename: path.posix.basename(name),
      longname: path.posix.basename(name),
      attrs,
    })));
  });
  for (const event of ["STAT", "LSTAT"]) {
    sftp.on(event, (rid, filename) => {
      const bytes = files.get(filename);
      if (directories.has(filename)) sftp.attrs(rid, directoryAttributes);
      else if (bytes) sftp.attrs(rid, attributes(bytes, filename));
      else sftp.status(rid, status.NO_SUCH_FILE);
    });
  }
  sftp.on("OPEN", (rid, filename, flags) => {
    const modes = ssh2.utils.sftp.OPEN_MODE;
    if (storage.downloadProbe?.name === filename) storage.downloadProbe.opens += 1;
    if (!directories.has(path.posix.dirname(filename))) {
      sftp.status(rid, status.NO_SUCH_FILE);
      return;
    }
    if ((flags & modes.EXCL) && files.has(filename)) {
      sftp.status(rid, status.FAILURE);
      return;
    }
    if ((flags & modes.TRUNC) || ((flags & modes.CREAT) && !files.has(filename))) {
      files.set(filename, Buffer.alloc(0));
    }
    if (files.has(filename)) {
      if (filename.startsWith("/tree/.netcatty-")) {
        setTimeout(() => getHandle(rid, filename), 500);
      } else {
        getHandle(rid, filename);
      }
    } else {
      sftp.status(rid, status.NO_SUCH_FILE);
    }
  });
  sftp.on("READ", (rid, handle, offset, length) => {
    const name = open.get(handle.toString("hex"))?.name;
    const bytes = files.get(name);
    const position = Number(offset);
    const probe = storage.downloadProbe;
    const respond = () => {
      if (!bytes || position >= bytes.length) sftp.status(rid, status.EOF);
      else sftp.data(rid, bytes.subarray(position, position + length));
      if (probe?.name === name) probe.afterRead?.();
    };
    if (probe?.name === name && probe.failAt !== undefined) {
      setTimeout(() => {
        if (position >= probe.failAt) sftp.status(rid, status.FAILURE, "Temporary test read failure");
        else respond();
      }, 200);
    } else {
      respond();
    }
  });
  sftp.on("WRITE", (rid, handle, offset, bytes) => {
    const name = open.get(handle.toString("hex"))?.name;
    if (!name) {
      sftp.status(rid, status.FAILURE);
      return;
    }
    const old = files.get(name);
    const position = Number(offset);
    if (name.startsWith("/resume/.netcatty-")) {
      storage.resumeWrites.push(position);
      if (storage.resumeFailureAfter !== undefined && position >= storage.resumeFailureAfter) {
        setTimeout(() => sftp.status(rid, status.FAILURE, "Temporary test write failure"), 55);
        return;
      }
    }
    const updated = Buffer.alloc(Math.max(old.length, position + bytes.length));
    old.copy(updated);
    bytes.copy(updated, position);
    files.set(name, updated);
    if (name.startsWith("/tree/.netcatty-")) {
      setTimeout(() => sftp.status(rid, status.OK), 65);
    } else if (name.startsWith("/resume/.netcatty-")) {
      setTimeout(() => sftp.status(rid, status.OK), storage.resumeWriteDelay ?? 65);
    } else if (storage.holdWrites?.has(name)) {
      storage.holdWrites.get(name).push(() => sftp.status(rid, status.OK));
    } else {
      sftp.status(rid, status.OK);
    }
  });
  sftp.on("MKDIR", (rid, directory) => {
    if (directories.has(directory) || !directories.has(path.posix.dirname(directory))) {
      sftp.status(rid, status.FAILURE);
    } else {
      directories.add(directory);
      sftp.status(rid, status.OK);
    }
  });
  sftp.on("CLOSE", (rid, handle) => {
    open.delete(handle.toString("hex"));
    sftp.status(rid, status.OK);
  });
  sftp.on("SETSTAT", (rid, filename, attrs) => {
    if (files.has(filename) && attrs.mode !== undefined) {
      modes.set(filename, 0o100000 | (attrs.mode & 0o7777));
    }
    if (files.has(filename) && attrs.mtime !== undefined) mtimes.set(filename, attrs.mtime);
    sftp.status(rid, status.OK);
  });
  sftp.on("FSETSTAT", (rid, handle, attrs) => {
    const name = open.get(handle.toString("hex"))?.name;
    if (!name || !files.has(name)) {
      sftp.status(rid, status.NO_SUCH_FILE);
      return;
    }
    if (attrs.size !== undefined) {
      const contents = Buffer.alloc(Number(attrs.size));
      files.get(name).copy(contents);
      files.set(name, contents);
    }
    sftp.status(rid, status.OK);
  });
  sftp.on("RENAME", (rid, oldPath, newPath) => {
    const bytes = files.get(oldPath);
    if (!bytes) {
      sftp.status(rid, status.NO_SUCH_FILE);
      return;
    }
    if (files.has(newPath) || directories.has(newPath)) {
      sftp.status(rid, status.FAILURE);
      return;
    }
    files.set(newPath, bytes);
    files.delete(oldPath);
    if (modes.has(oldPath)) {
      modes.set(newPath, modes.get(oldPath));
      modes.delete(oldPath);
    }
    if (mtimes.has(oldPath)) {
      mtimes.set(newPath, mtimes.get(oldPath));
      mtimes.delete(oldPath);
    }
    sftp.status(rid, status.OK);
  });
  sftp.on("REMOVE", (rid, filename) => {
    modes.delete(filename);
    mtimes.delete(filename);
    sftp.status(rid, files.delete(filename) ? status.OK : status.NO_SUCH_FILE);
  });
  sftp.on("RMDIR", (rid, directory) => {
    if (!directories.has(directory)) {
      sftp.status(rid, status.NO_SUCH_FILE);
    } else if (directory === "/" || [...directories, ...files.keys()].some((p) => p !== directory && path.posix.dirname(p) === directory)) {
      sftp.status(rid, status.FAILURE, "Directory is not empty");
    } else {
      directories.delete(directory);
      sftp.status(rid, status.OK);
    }
  });
}

async function eventually(read, predicate, label, timeout = 10000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await read();
    if (predicate(value)) return value;
    await delay(100);
  }
  throw new Error("Timed out waiting for " + label);
}

async function connectWebView(route = "", matchesTarget = (url) => /^https?:\/\/tauri\.localhost\//.test(url)) {
  const page = await eventually(async () => {
    try {
      const response = await fetch("http://127.0.0.1:" + port + "/json/list", {
        signal: AbortSignal.timeout(500),
      });
      return (await response.json()).find((target) =>
        target.type === "page" && matchesTarget(target.url)
        && (!route || new URL(target.url).hash === route)
      );
    } catch {
      return null;
    }
  }, (page) => Boolean(page?.webSocketDebuggerUrl), "WebView2 debug target", 15000);
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  let lastMessage = 0;
  const replies = new Map();
  const missingCallbacks = [];
  socket.addEventListener("message", ({ data }) => {
    const { id, result, error, method, params } = JSON.parse(data);
    replies.get(id)?.(result, error);
    if (method === "Runtime.consoleAPICalled" && params.type === "warning") {
      const missing = params.args[0]?.value?.toString().match(/^\[TAURI\] Couldn't find callback id (\d+)/);
      if (missing) missingCallbacks.push(missing[1]);
      if (missing && process.argv.includes("--trace-callbacks")) {
        for (const frame of (params.stackTrace?.callFrames ?? []).slice(-4)) {
          void request("Debugger.getScriptSource", {scriptId:frame.scriptId}).then(({scriptSource}) => {
            // Only log event names. Emitted scripts also contain their payload.
            const event = scriptSource.length < 20000 && scriptSource.match(/netcatty:[a-zA-Z0-9:-]+/g);
            console.log("Late callback", missing[1], frame.functionName, event?.[0] ?? "-", scriptSource.length);
          }).catch(() => {});
        }
      }
    }
    if (process.argv.includes("--inspect")) {
      if (method === "Runtime.consoleAPICalled" && ["warning", "error"].includes(params.type)) {
        console.error(params.args.map((arg) => arg.value ?? arg.description).join(" "));
      }
      if (method === "Log.entryAdded" && /full.?screen/i.test(params.entry.text)) {
        console.error("WebView fullscreen:", params.entry.text);
      }
      if (method === "Runtime.exceptionThrown") {
        console.error(params.exceptionDetails.exception?.description || params.exceptionDetails.text);
      }
      if (method === "Network.loadingFailed" && !params.canceled) {
        console.error("WebView request failed", params.errorText, params.blockedReason, params.corsErrorStatus);
      }
    }
  });
  const request = (method, params) => new Promise((resolve, reject) => {
    const id = ++lastMessage;
    const timeout = new Error("Timed out waiting for CDP " + method);
    const timer = setTimeout(() => {
      replies.delete(id);
      if (process.argv.includes("--inspect")) console.warn(timeout.stack);
      reject(timeout);
    }, (plugins || pluginByteStreams) && method === "Runtime.evaluate" ? 60000 : 12000);
    replies.set(id, (result, error) => {
      clearTimeout(timer);
      replies.delete(id);
      if (error) reject(new Error(error.message));
      else resolve(result);
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => {
    const result = await request("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
      userGesture: true,
    });
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description || result.result.description || result.result.value || result.exceptionDetails.text);
    }
    return result.result.value;
  };
  if (process.argv.includes("--trace-callbacks")) await request("Debugger.enable", {});
  await request("Runtime.enable", {});
  if (process.argv.includes("--inspect")) {
    await request("Network.enable", {});
    await request("Log.enable", {});
  }
  return { socket, request, evaluate, missingCallbacks };
}

async function interfaceReady(evaluate) {
  try {
    return await evaluate('Boolean(window.netcatty && document.querySelector("#root button"))');
  } catch (error) {
    if (/default execution context|Execution context was destroyed|target navigated/i.test(error.message)) return false;
    throw error;
  }
}

let socket;
let restartedSocket;
let restartedApp;
let relayRestart;
let sshFixture;
let agentFixture;
let telnetFixture;
const telnetClients = new Set();
let serialFixture;
let serialPeer;
const sshClients = new Set();
const archiveChildren = new Set();
windowsChecks: try {
  const { socket: webview, request, evaluate, missingCallbacks } = await connectWebView();
  socket = webview;
  assert.equal(await eventually(
    () => interfaceReady(evaluate),
    Boolean,
    "original React interface",
  ), true);
  const info = await evaluate("window.netcatty.getAppInfo()");
  assert.equal(info.name, process.env.NETCATTY_TEST_PRODUCT_NAME || "TernDock");
  assert.match(info.version, /^\d+\.\d+\.\d+/);
  assert.equal(info.platform, "win32");
  if (syncOnly) {
    if (syncUi) {
      const { checkSyncSettings } = await import("./check-windows-sync.mjs");
      await checkSyncSettings(syncUi, evaluate, connectWebView, eventually);
      break windowsChecks;
    }
    await checkWebDav(evaluate, profile);
    await checkS3(evaluate, profile);
    await checkOAuthCallback(evaluate);
    break windowsChecks;
  }
  if (loopbackPlugin || protocolPorts) {
    if (protocolPorts) {
      const { checkProtocolPorts } = await import("./check-windows-protocol-ports.mjs");
      await checkProtocolPorts(evaluate, eventually, request);
    } else {
      const { checkLoopbackPlugin } = await import("./check-windows-loopback-plugin.mjs");
      await checkLoopbackPlugin(evaluate, eventually, request, process.env.NETCATTY_TEST_LOOPBACK_PACKAGE);
    }
    void evaluate("netcatty.setCloseToTray(false).then(() => netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(8000).then(() => null)]), { code: 0, signal: null });
    assert.deepEqual(missingCallbacks, [], "late callback from a disposed connection");
    break windowsChecks;
  }
  if (cleanInstall) {
    const { checkCleanInstall } = await import("./check-windows-clean-install.mjs");
    const restart = async () => {
      void evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
      assert.deepEqual(await Promise.race([ended, delay(8000).then(() => null)]), { code: 0, signal: null });
      restartedApp = spawn(binary, appLaunch);
      const stopped = new Promise(resolve => restartedApp.once("exit", (code, signal) => resolve({ code, signal })));
      const next = await connectWebView();
      restartedSocket = next.socket;
      await eventually(() => interfaceReady(next.evaluate), Boolean, "reopened Vault");
      return { ...next, stopped };
    };
    await checkCleanInstall({ evaluate, connectWebView, eventually, restart, profile });
    break windowsChecks;
  }
  if (cursorChat || acpChat || codexTools || nativeSdkTools || copilotChat || providerChat || externalMcp || aiScopedReads || desktopMcpOnly || vncMultiOnly || sshUbuntuOnly) {
    await eventually(
      () => evaluate("window.netcatty.aiPrivacyStatus()"),
      (status) => status.ok,
      "the original interface to initialize AI privacy settings",
    );
  }
  if (vncMultiOnly || sshUbuntuOnly) {
    if (vncMultiOnly) {
      const { checkVncMulti } = await import("./check-vnc-multi.mjs");
      if (vncRecording || process.argv.includes("--vnc-fixture")) {
        await checkVncDesktop({ request, evaluate }, process.env.NETCATTY_VNC_FIXTURE,
          { recording: vncRecording ? { profile, acceptWindowsSaveDialog } : undefined });
      }
      await checkVncMulti({ evaluate, request, serveFixtureFiles });
    }
    if (sshUbuntuOnly) {
      if (process.argv.includes("--sftp-sudo")) await checkSftpSudo(evaluate, process.env.NETCATTY_SFTP_FIXTURE);
      const { checkSshUbuntu, checkQueuedSftp } = await import("./check-sftp-sudo.mjs");
      if (process.argv.includes("--sftp-queue")) await checkQueuedSftp(evaluate, process.env.NETCATTY_SFTP_FIXTURE, profile, eventually);
      await checkSshUbuntu(evaluate, process.env.NETCATTY_SFTP_FIXTURE, { profile, nativeRoot: qaId ? installedProfile : undefined, eventually, request });
    }
    void evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(8000).then(() => null)]), { code: 0, signal: null });
    assert.deepEqual(missingCallbacks, [], "late callback after closing an office or SSH session");
    break windowsChecks;
  }
  if (desktopMcpOnly) {
    const { checkExternalMcpDesktop } = await import("./check-external-mcp.mjs");
    const { checkSunshinePairTab } = await import("./check-sunshine-pair-tab.mjs");
    const probeAddress = process.env.TERNDOCK_SUNSHINE_PROBE_HOST;
    if (probeAddress) {
      const host = await evaluate(`window.__TAURI__.core.invoke("sunshine", { action:"probe",
        input:{hostId:"td-live-probe",address:${JSON.stringify(probeAddress)},port:47989} })`);
      assert.ok(host.name);
      console.log("TernDock reached the specified Sunshine host via serverinfo. Probe only.");
    }
    if (protocolCycles) {
      const { checkSshUbuntu } = await import("./check-sftp-sudo.mjs");
      for (let round = 1; round <= protocolCycles; round++) {
        await checkSshUbuntu(evaluate, process.env.NETCATTY_RDP_FIXTURE);
        await checkRemoteDesktop({ request, evaluate }, process.env.NETCATTY_RDP_FIXTURE, { drag: true, drop: round % 10 === 0 });
        if (process.argv.includes("--cycle-resources")) {
          // Compare the same idle state after each closed desktop. Explicit GC
          // is opt-in so ordinary reconnect tests retain real timing.
          const { stdout } = await runFile("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command",
            `$app = Get-Process -Id ${app.pid} -ErrorAction Stop
            [pscustomobject]@{handles=$app.HandleCount;privateBytes=$app.PrivateMemorySize64;threads=$app.Threads.Count} | ConvertTo-Json -Compress`,
          ], { timeout: 8000, windowsHide: true });
          await request("HeapProfiler.collectGarbage");
          const heap = await request("Runtime.getHeapUsage");
          const dom = await request("Memory.getDOMCounters");
          console.log("Closed desktop resources", JSON.stringify({ round, ...JSON.parse(stdout),
            jsBytes: heap.usedSize, buffers: heap.backingStorageSize, ...dom }));
        }
        console.log("Protocol cycle " + round + "/" + protocolCycles + " passed");
      }
    }
    const saveFixture = rdpClipboard ? { acceptSaveDialog: acceptWindowsSaveDialog, profile, transferFiles: true } : undefined;
    if (saveFixture) await checkNativeClipboardSaves({ evaluate }, saveFixture);
    if (recordingBridge) await checkRecordingBridge({ evaluate }, installedProfile ?? nativeData);
    await checkRemoteDesktop({ request, evaluate }, process.env.NETCATTY_RDP_FIXTURE, {
      saveFixture,
      recording: rdpRecording ? { profile, acceptWindowsSaveDialog } : undefined,
      openPeer: process.argv.includes("--rdp-copy-window") ? () => connectWebView("#/session-window") : undefined,
      drag: process.argv.includes("--rdp-drag"),
      drop: process.argv.includes("--rdp-drop"),
      driveProfile: process.argv.includes("--rdp-drive-fixture") ? profile : undefined,
      inspectScope: async (screen, id, verifyPeer, reconnect) => {
        if (verifyPeer) {
          // The main window is the MCP broker. It must target the copy even
          // while the original desktop is present with the same host label.
          await checkExternalMcpDesktop(screen, id, undefined, verifyPeer);
          return;
        }
        if (soakSeconds) {
          const { checkSshUbuntu } = await import("./check-sftp-sudo.mjs");
          await checkSshUbuntu(screen, process.env.NETCATTY_RDP_FIXTURE, undefined,
            checkSsh => checkExternalMcpDesktop(screen, id, { checkSsh, seconds: soakSeconds }));
        } else {
          await checkExternalMcpDesktop(screen, id, undefined, undefined,
            process.argv.includes("--mcp-drop") ? reconnect : undefined);
        }
        await checkSunshinePairTab(screen, id, profile);
      },
    });
    void evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(8000).then(() => null)]), { code: 0, signal: null });
    assert.deepEqual(missingCallbacks, [], "late callback after closing a remote desktop session");
    break windowsChecks;
  }
  if (remoteEditor) await checkRemoteEditor(evaluate, eventually, remoteEditor);
  if (openCodeModels) {
    const { checkOpenCodeModels } = await import("./check-opencode-models.mjs");
    await checkOpenCodeModels(evaluate, profile);
  }
  if (copilotModels) {
    const { checkCopilotModels } = await import("./check-copilot-models.mjs");
    await checkCopilotModels(evaluate, profile, appLaunch.env);
  }
  if (copilotChat) {
    const { checkCopilotChat } = await import("./check-copilot-chat.mjs");
    await checkCopilotChat(evaluate, eventually, profile);
  }
  if (cursorChat) {
    const { checkCursorChat } = await import("./check-cursor-chat.mjs");
    await checkCursorChat(evaluate, eventually, profile);
  }
  if (acpChat) {
    const { checkAcpChat } = await import("./check-acp-chat.mjs");
    await checkAcpChat(evaluate, eventually, profile);
  }
  if (providerChat) {
    const { checkProviderChat } = await import("./check-provider-chat.mjs");
    await checkProviderChat(evaluate, eventually, profile);
  }
  if (codebuddyAccount) {
    const { checkCodebuddyAccount } = await import("./check-codebuddy-account.mjs");
    await checkCodebuddyAccount(evaluate, profile, appLaunch.env);
  }
  if (codebuddySettings) await codebuddySettings.checkCodebuddySettings(evaluate, profile, codebuddyHome);
  if (process.argv.includes("--codebuddy-forms")) {
    const { checkCodebuddyForms } = await import("./check-codebuddy-forms.mjs");
    await checkCodebuddyForms(evaluate, eventually, profile);
  }
  if (mimoModels) {
    const home = path.join(profile, "mimo-cli 配置");
    await mkdir(home);
    const config = path.join(home, "mimocode.json");
    await writeFile(config, JSON.stringify({ model: "netcatty-fixture/catalog", enabled_providers: ["netcatty-fixture"],
      provider: { "netcatty-fixture": { name: "Netcatty", npm: "@ai-sdk/openai-compatible",
        options: { baseURL: "http://127.0.0.1:1/v1", apiKey: "local-model-fixture" },
        models: { catalog: { name: "Windows catalog fixture" } } } },
    }));
    const environment = { HOME: home, USERPROFILE: home, MIMOCODE_HOME: home, MIMOCODE_CONFIG: config,
      XDG_CONFIG_HOME: path.join(home, "config"), XDG_DATA_HOME: path.join(home, "data"),
      XDG_STATE_HOME: path.join(home, "state"), XDG_CACHE_HOME: path.join(home, "cache"),
      MIMOCODE_DISABLE_PROJECT_CONFIG: "1" };
    const args = ["mimo", null, null, null, environment, path.resolve(process.env.NETCATTY_TEST_MIMO_BINARY), null, true, false];
    const result = await evaluate(`netcatty.aiSdkAgentListModels(...${JSON.stringify(args)})`);
    assert.equal(result.currentModelId, "netcatty-fixture/catalog", JSON.stringify(result));
    assert.deepEqual(result.models, [{ id: "netcatty-fixture/catalog", name: "Netcatty Windows catalog fixture" }]);
    console.log("Windows WebView2 read the configured model from the native MiMo Code CLI.");
  }
  if (process.argv.includes("--tool-outputs")) await checkToolOutputs(evaluate, profile);
  if (updateFixture) {
    await checkSignedUpdate({ evaluate, ended, connectWebView, eventually, fixture: updateFixture, profile });
    break windowsChecks;
  }
  if (process.argv.includes("--vault-backups")) {
    await checkVaultBackups(evaluate, process.env.NETCATTY_TEST_VAULT_DIR, eventually);
  }
  if (process.argv.includes("--generate-keys")) await checkGeneratedKeys(evaluate);
  if (process.argv.includes("--scripts")) await checkScripts(evaluate, eventually, profile);
  if (process.argv.includes("--staged-uploads")) {
    const bytes = Buffer.alloc(1_318_391);
    for (let offset = 0; offset < bytes.length; offset++) bytes[offset] = offset % 239;
    const uploaded = await evaluate(`(async () => {
      const data = new Uint8Array(${bytes.length});
      for (let i = 0; i < data.length; i++) data[i] = i % 239;
      return netcatty.stageUploadFile(new File([data], "中文附件.bin"), "drop-fixture");
    })()`);
    assert.equal(path.basename(uploaded), "中文附件.bin");
    assert.deepEqual(await readFile(uploaded), bytes);
    assert.deepEqual(await evaluate(`netcatty.deleteTempFile(${JSON.stringify(uploaded)})`), { success: true });
    await assert.rejects(stat(uploaded), { code: "ENOENT" });
    const cancelled = await evaluate(`(async () => {
      let entered;
      const streaming = new Promise(resolve => { entered = resolve; });
      const file = {
        name: "stalled.bin", size: 5,
        stream: () => new ReadableStream({ pull() { entered(); } }),
      };
      const pending = netcatty.stageUploadFile(file, "cancel-fixture").then(() => "completed", error => error.message);
      await streaming;
      return { cancel: await netcatty.cancelStagedUploadFile("cancel-fixture"), result: await pending };
    })()`);
    assert.deepEqual(cancelled, { cancel: { success: true }, result: "Upload staging cancelled" });
    console.log("WebView2 streamed a multi-chunk File into an owned staging file, verified its bytes, and cancelled an incomplete upload.");
  }
  if (plugins) await checkWindowsPlugins(evaluate, eventually, request, installedProfile);
  if (pluginByteStreams) {
    const { checkWindowsByteStreams } = await import("./check-windows-byte-streams.mjs");
    await checkWindowsByteStreams(evaluate, eventually, profile, port);
  }
  if (plugins || pluginByteStreams) {
    assert.deepEqual(missingCallbacks, [], "late Tauri callback during installed plugin lifecycle");
  }
  if (process.argv.includes("--mosh")) await checkMosh(evaluate);
  if (process.argv.includes("--et")) await checkEt(evaluate);
  if (process.argv.includes("--zmodem")) {
    await checkZmodem(evaluate);
    await checkZmodem(evaluate, "Telnet");
    await checkZmodem(evaluate, "Serial");
  }
  if (browserTls || process.argv.includes("--host-browser-panel")) {
    const certificate = browserTls
      ? await (await import("./check-provider-fixture.mjs")).selfSignedLoopbackCertificate(profile, "host-browser")
      : undefined;
    await checkHostBrowserPanel(evaluate, { isolatedStorage: false, certificate });
  }
  if (browserSsh || browserDownloads) {
    if (browserSsh) await checkHostBrowserSsh(evaluate, profile);
    if (browserDownloads) {
      await checkHostBrowserDownloads(evaluate, process.env.NETCATTY_TEST_DOWNLOAD_DIR, acceptWindowsSaveDialog,
        explorerReveal ? checkExplorerSelection : undefined);
    }
    void evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(6000).then(() => null)]), { code: 0, signal: null });
    break windowsChecks;
  }
  if (hiddenStart) {
    await checkWindowsHiddenStart({ evaluate, app, appLaunch, binary, eventually });
  }
  if (process.argv.includes("--tray-lifecycle")) {
    await checkWindowsTray({ evaluate, connectWebView, app, appLaunch, binary, eventually });
  }
  if (process.argv.includes("--global-hotkey")) {
    await checkWindowsShortcut({ evaluate, connectWebView, app, eventually });
  }
  const invalidLink = await evaluate("window.netcatty.openExternal('file:///C:/').then(() => '', error => error.message)");
  assert.match(invalidLink, /invalid URL/i);
  const googleValidation = await evaluate(`Promise.all([
    window.netcatty.googleExchangeCodeForTokens({}).catch(error => error.message),
    window.netcatty.googleRefreshAccessToken({clientId: 'fixture-client'}).catch(error => error.message),
    window.netcatty.googleDriveUpdateSyncFile({accessToken: 'fixture-access', fileId: 'fixture-id'}).catch(error => error.message),
    window.netcatty.googleDriveDownloadSyncFile({}).catch(error => error.message)
  ])`);
  assert.deepEqual(googleValidation, ["Missing Google clientId", "Missing refreshToken", "Missing syncedFile", "Missing accessToken"]);
  const oneDriveValidation = await evaluate(`Promise.all([
    window.netcatty.onedriveExchangeCodeForTokens({}).catch(error => error.message),
    window.netcatty.onedriveRefreshAccessToken({clientId: 'fixture-client'}).catch(error => error.message),
    window.netcatty.onedriveUploadSyncFile({accessToken: 'fixture-access'}).catch(error => error.message),
    window.netcatty.onedriveDeleteSyncFile({accessToken: 'fixture-access'}).catch(error => error.message)
  ])`);
  assert.deepEqual(oneDriveValidation, ["Missing OneDrive clientId", "Missing refreshToken", "Missing syncedFile", "Missing fileId"]);
  const githubValidation = await evaluate(`Promise.all([
    window.netcatty.githubPollDeviceFlowToken({}).catch(error => error.message),
    window.netcatty.githubDownloadGistRawContent({accessToken: 'fixture-token', rawUrl: 'https://github.com/raw'})
      .catch(error => error.message)
  ])`);
  assert.deepEqual(githubValidation, ["Missing deviceCode", "GitHub Gist raw URL must use gist.githubusercontent.com"]);
  if (process.argv.includes("--webdav")) await checkWebDav(evaluate, profile);
  if (process.argv.includes("--s3")) await checkS3(evaluate, profile);
  if (networkPac || process.argv.includes("--network-proxy")) {
    await checkNetworkProxy(evaluate, profile, undefined, networkPac);
  }
  if (process.argv.includes("--ai-provider")) await checkAiProvider(evaluate);
  if (aiPublicWeb) await checkAiPublicWeb(evaluate);
  if (process.argv.includes("--sftp-sudo")) await checkSftpSudo(evaluate, process.env.NETCATTY_SFTP_FIXTURE);
  if (process.argv.includes("--oauth-callback")) {
    await checkOAuthCallback(evaluate);
    const auth = await evaluate("window.netcatty.prepareOAuthCallback()");
    const popupUrl = auth.redirectUri + "?code=popup-code&state=popup-state";
    const approval = evaluate(`window.netcatty.awaitOAuthCallback('popup-state', ${JSON.stringify(auth.sessionId)})`)
      .then(value => ({ value }), error => ({ error }));
    try {
      await delay(120);
      await evaluate(`(window.open(${JSON.stringify(popupUrl)}, '_blank'), true)`);
      const peer = await connectWebView("", (url) => url === popupUrl);
      try {
        await eventually(() => peer.evaluate("document.title"),
          (title) => title === "Authorization Complete", "the original authorization result page");
        assert.equal(await peer.evaluate("typeof window.netcatty"), "undefined");
        assert.deepEqual(await approval, { value: { code: "popup-code", state: "popup-state" } });
        await closeAuthorizationPopup();
      } finally {
        peer.socket.close();
      }
    } finally {
      await evaluate(`window.netcatty.cancelOAuthCallback(${JSON.stringify(auth.sessionId)})`);
    }
    console.log("The active OAuth callback opened in a native authorization window without the app bridge.");
  }
  const shell = await evaluate("window.netcatty.getDefaultShell()");
  assert.match(shell, /powershell|pwsh/i);
  console.log("Original interface loaded in WebView2. Shell:", shell);
  const rdpDrive = process.argv.includes("--rdp-drive-fixture");
  const rdpCopyWindow = process.argv.includes("--rdp-copy-window");
  if (rdpDrive || process.argv.includes("--rdpdr")) await checkRedirectedDrives({ evaluate }, profile);
  if (recordingBridge) await checkRecordingBridge({ evaluate }, nativeData);
  const clipboardSave = rdpClipboard || process.argv.includes("--rdp-clipboard-save");
  const clipboardFixture = { acceptSaveDialog: acceptWindowsSaveDialog, profile, transferFiles: rdpClipboard };
  if (clipboardSave) {
    await checkNativeClipboardSaves({ evaluate }, clipboardFixture);
  }
  if (rdpDrive || rdpClipboard || rdpRecording || rdpCopyWindow || process.argv.includes("--rdp-fixture")) {
    const externalDesktop = process.argv.includes("--external-mcp-rdp");
    const inspectScope = (externalDesktop || aiScopedReads) ? async (screenEvaluate, sessionId) => {
      if (aiScopedReads) await aiScopedReads.checkAiScopedDesktop(screenEvaluate, sessionId);
      if (externalDesktop) {
        const harness = await import("./check-external-mcp.mjs");
        await harness.checkExternalMcpDesktop(screenEvaluate, sessionId);
      }
    } : undefined;
    await checkRemoteDesktop({ request, evaluate }, process.env.NETCATTY_RDP_FIXTURE,
      { saveFixture: clipboardSave ? clipboardFixture : undefined, driveProfile: rdpDrive ? profile : undefined,
        recording: rdpRecording ? { profile, acceptWindowsSaveDialog } : undefined,
        openPeer: rdpCopyWindow ? () => connectWebView("#/session-window") : undefined,
        inspectScope });
  }
  if (vncRecording || process.argv.includes("--vnc-fixture")) {
    await checkVncDesktop({ request, evaluate }, process.env.NETCATTY_VNC_FIXTURE,
      { recording: vncRecording ? { profile, acceptWindowsSaveDialog } : undefined });
  }
  if (process.argv.includes("--rdp-system-client")) {
    await checkRdpSystemClient({ evaluate }, process.env.NETCATTY_RDP_FIXTURE);
  }

  if (process.argv.includes("--inspect")) {
    console.log(await evaluate(
      '[...document.querySelectorAll("button")].map(b => b.getAttribute("aria-label") || b.title || b.textContent).filter(Boolean).slice(0, 80)',
    ));
  }

  assert.equal(await evaluate(`(() => {
    const button = [...document.querySelectorAll("button")].find((button) =>
      ["终端", "Terminal"].includes(button.textContent.trim())
    );
    button?.click();
    return Boolean(button);
  })()`), true);
  await eventually(
    () => evaluate('Boolean(document.querySelector(".xterm-helper-textarea"))'),
    Boolean,
    "xterm rendered after clicking the original terminal button",
  );
  await delay(1000);
  await evaluate('document.querySelector(".xterm-helper-textarea").focus()');
  const marker = path.join(profile, "terminal-ui-marker.txt");
  const prompt = autocomplete ? "function global:prompt { 'PS ' + $PWD.Path + '> ' }; " : "";
  const command = prompt + "Set-Content -LiteralPath '" + marker.replaceAll("'", "''") + "' -Value ('界面输入成功:' + $PID)";
  await request("Input.insertText", { text: command });
  await request("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", text: "\r", windowsVirtualKeyCode: 13 });
  await request("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  let uiShellPid;
  try {
    const inputResult = await eventually(async () => {
      try {
        return await readFile(marker, "utf8");
      } catch (error) {
        if (error.code === "ENOENT") return null;
        throw error;
      }
    }, (text) => /^界面输入成功:(\d+)$/.test(text?.trim() || ""), "PowerShell command from original xterm UI");
    uiShellPid = Number(inputResult.trim().split(":")[1]);
    process.kill(uiShellPid, 0);
  } catch (error) {
    console.error("Interface state:", await evaluate(
      '({ body: document.body.innerText.slice(-2000), active: document.activeElement?.className, terminals: document.querySelectorAll(".xterm").length })',
    ));
    throw error;
  }
  console.log("The original terminal button and xterm accepted and executed a PowerShell command.");
  if (codexTools) {
    const terminalId = await evaluate(`document.querySelector('[data-tab-type="session"][data-state="active"]')?.dataset.tabId`);
    assert(terminalId, "the original PowerShell session is active");
    const { checkCodexScopedTools } = await import("./check-codex-scoped-tools.mjs");
    await checkCodexScopedTools(evaluate, eventually, profile, terminalId);
  }
  if (nativeSdkTools) {
    const terminalId = await evaluate(`document.querySelector('[data-tab-type="session"][data-state="active"]')?.dataset.tabId`);
    assert(terminalId, "the original PowerShell session is active");
    const { checkSdkScopedTools } = await import("./check-sdk-scoped-tools.mjs");
    await checkSdkScopedTools(evaluate, eventually, profile, terminalId);
  }
  if (aiScopedReads) {
    const terminalId = await evaluate(`document.querySelector('[data-tab-type="session"][data-state="active"]')?.dataset.tabId`);
    assert(terminalId, "the original PowerShell session is active");
    await aiScopedReads.checkAiScopedTerminal(evaluate, terminalId, eventually);
    if (process.argv.includes("--ai-vault-writes")) {
      await aiScopedReads.checkAiVaultWrites(evaluate, terminalId, eventually);
    }
    if (process.argv.includes("--ai-terminal-exec")) {
      await aiScopedReads.checkAiReviewedCommand(evaluate, terminalId, eventually);
    }
  }
  if (externalMcp) {
    const terminalId = await evaluate(`document.querySelector('[data-tab-type="session"][data-state="active"]')?.dataset.tabId`);
    assert(terminalId, "the original PowerShell session is active");
    await externalMcpHarness.checkExternalMcp(evaluate, eventually, terminalId, externalMcpClients);
  }
  if (autocomplete) {
    await delay(250);
    await request("Input.insertText", { text: "git --vers" });
    await eventually(
      () => evaluate(`[...document.querySelectorAll("span")].some(element =>
        element.textContent === "--version" && element.getClientRects().length > 0)`),
      Boolean, "the original Git option completion popup",
    );
    const cancel = { key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2 };
    await request("Input.dispatchKeyEvent", { type: "rawKeyDown", ...cancel });
    await request("Input.dispatchKeyEvent", { type: "keyUp", ...cancel });
    console.log("The original xterm completion popup suggested Git's --version option.");
  }
  if (process.argv.includes("--window-zoom")) {
    const keyCode = { "=": ["Equal", 187], "-": ["Minus", 189], "0": ["Digit0", 48] };
    const press = async (key) => {
      const [code, windowsVirtualKeyCode] = keyCode[key];
      const event = { key, code, windowsVirtualKeyCode, modifiers: 2 };
      await request("Input.dispatchKeyEvent", { ...event, type: "rawKeyDown" });
      await request("Input.dispatchKeyEvent", { ...event, type: "keyUp" });
    };
    const scale = () => evaluate("window.devicePixelRatio");
    const fontSize = () => evaluate(`parseFloat(localStorage.getItem('netcatty_term_font_size_v1') ?? '14')`);
    // Zoom also fires resize, which restores focus when the terminal tab is active.
    const terminalTab = await evaluate(`document.querySelector('[data-tab-type="session"][data-state="active"]')?.dataset.tabId`);
    assert(terminalTab, "the PowerShell session tab is active");
    const vaultTab = '[data-tab-type="root"][data-tab-id="vault"]';
    await evaluate(`document.querySelector(${JSON.stringify(vaultTab)}).click()`);
    await eventually(() => evaluate(`(() => {
      const tab = document.querySelector(${JSON.stringify(vaultTab)});
      return tab?.dataset.state === "active" && !document.activeElement?.closest(".xterm");
    })()`), Boolean, "the Vaults tab to own workspace shortcuts");
    const originalScale = await scale();
    const expectScale = (factor) => eventually(scale,
      (value) => Math.abs(value / originalScale - factor) < 0.01, `workspace zoom ${factor}`);
    await press("=");
    await expectScale(1.1);
    await press("=");
    await expectScale(1.25);
    await press("-");
    await expectScale(1.1);
    await press("0");
    await expectScale(1);
    await press("-");
    await expectScale(0.9);
    await press("0");
    await expectScale(1);

    const terminalSelector = `[data-tab-type="session"][data-tab-id="${terminalTab}"]`;
    await evaluate(`document.querySelector(${JSON.stringify(terminalSelector)}).click()`);
    await eventually(() => evaluate(`(() => {
      const tab = document.querySelector(${JSON.stringify(terminalSelector)});
      return tab?.dataset.state === "active" && Boolean(document.activeElement?.matches(".xterm-helper-textarea"));
    })()`), Boolean, "the original PowerShell terminal to regain keyboard focus");
    const initialFont = await fontSize();
    await press("=");
    await eventually(fontSize, (size) => size > initialFont, "terminal font increase");
    assert.equal(await scale(), originalScale);
    await press("-");
    await eventually(fontSize, (size) => size === initialFont, "terminal font restored");
    assert.equal(await scale(), originalScale);
    console.log("Ctrl+=, Ctrl+- and Ctrl+0 followed the original workspace zoom steps. With xterm focused, the shortcuts resized only the terminal font.");
  }
  const movedFixture = process.argv.includes("--live-handoff")
    ? await checkLiveHandoff({ request, evaluate }, connectWebView, profile, uiShellPid)
    : undefined;

  const localFile = path.join(profile, "测试文件.bin");
  const localFileResult = await evaluate(`(async () => {
    const api = window.netcatty;
    const file = ${JSON.stringify(localFile)};
    const dir = ${JSON.stringify(profile)};
    await api.writeLocalFile(file, Uint8Array.of(0, 13, 128, 255).buffer);
    const entry = (await api.listLocalDir(dir)).find((entry) => entry.name === "测试文件.bin");
    const tail = new Uint8Array(await api.readLocalFile(file, { maxBytes: 2 }));
    await api.deleteLocalFile(file, "file");
    return { entry, tail: Array.from(tail) };
  })()`);
  assert.equal(localFileResult.entry.size, "4 bytes");
  assert.deepEqual(localFileResult.tail, [128, 255]);
  console.log("Local file listing, binary write and bounded tail read passed.");

  const archiveFixture = path.join(profile, "archive-fixture");
  const archiveContents = Buffer.from("归档内容\n");
  await mkdir(path.join(archiveFixture, "中文", "空目录"), { recursive: true });
  await writeFile(path.join(archiveFixture, "中文", "说明.txt"), archiveContents);
  const archiveFormats = [
    ["tar", ["-cf"]], ["tgz", ["-czf"]], ["tbz2", ["-cjf"]],
    ["txz", ["-cJf"]], ["tzst", ["--zstd", "-cf"]], ["zip", ["-a", "-cf"]],
  ];
  for (const [extension, flags] of archiveFormats) {
    const folder = path.join(profile, "extract-" + extension);
    await mkdir(path.join(folder, "中文"), { recursive: true });
    await writeFile(path.join(folder, "中文", "说明.txt"), "previous");
    const archive = path.join(folder, "fixture." + extension);
    await runFile("tar.exe", [...flags, archive, "-C", archiveFixture, "."], { windowsHide: true });
    assert.deepEqual(await evaluate(`window.netcatty.extractLocalArchive(${JSON.stringify(archive)})`), {
      success: true,
    });
    assert.deepEqual(await readFile(path.join(folder, "中文", "说明.txt")), archiveContents);
    assert((await stat(path.join(folder, "中文", "空目录"))).isDirectory());
  }
  const singleGzip = path.join(profile, "独立文本.txt.gz");
  await writeFile(singleGzip, gzipSync(archiveContents));
  assert.deepEqual(await evaluate(`window.netcatty.extractLocalArchive(${JSON.stringify(singleGzip)})`), { success: true });
  assert.deepEqual(await readFile(path.join(profile, "独立文本.txt")), archiveContents);
  console.log("Native extraction restored six multi-file archive formats and a standalone gzip file.");

  const logDirectory = path.join(profile, "session-logs");
  const logFixture = {
    terminalData: "old status\r\x1b[2K\x1b[31m终端 <script>\x1b[0m\r\n",
    hostLabel: "实验<终端>",
    directory: logDirectory,
    startTime: new Date(2026, 5, 7, 8, 9, 10).valueOf(),
  };
  const savedLogs = await evaluate(`Promise.all(
    ["txt", "raw", "html"].map((format) =>
      window.netcatty.autoSaveSessionLog({ ...${JSON.stringify(logFixture)}, format }),
    ),
  )`);
  const expectedContents = [
    originalLogSanitizer.terminalDataToPlainText(logFixture.terminalData),
    logFixture.terminalData,
    logExport.terminalDataToHtml(logFixture.terminalData, logFixture.hostLabel, logFixture.startTime),
  ];
  for (const [index, extension] of ["txt", "log", "html"].entries()) {
    const expected = path.join(logDirectory, "实验_终端_", "2026-06-07T08-09-10." + extension);
    assert.deepEqual(savedLogs[index], { success: true, filePath: expected });
    assert.equal(await readFile(expected, "utf8"), expectedContents[index]);
  }
  const unrelatedLog = path.join(logDirectory, "实验_终端_", "unrelated.log");
  await writeFile(unrelatedLog, "keep me");
  const clearedLogs = await evaluate(`window.netcatty.clearSessionLogsDir(${JSON.stringify(logDirectory)})`);
  assert.deepEqual(clearedLogs, { success: true, deletedCount: 3, failedCount: 0 });
  assert.equal(await readFile(unrelatedLog, "utf8"), "keep me");
  for (const log of savedLogs) await assert.rejects(readFile(log.filePath), { code: "ENOENT" });
  console.log("Session log autosave matched original text, raw ANSI and HTML, and cleanup preserved unrelated files.");

  const credential = await evaluate(`(async () => {
    const api = window.netcatty;
    const input = "Netcatty fixture 密码";
    const encrypted = await api.credentialsEncrypt(input);
    const encryptedAgain = await api.credentialsEncrypt(encrypted);
    const decrypted = await api.credentialsDecrypt(encrypted);
    return {
      available: await api.credentialsAvailable(),
      protected: encrypted.startsWith("enc:v1:AQAAANCMnd8"),
      noDoubleWrap: encryptedAgain === encrypted,
      roundtrip: decrypted === input,
    };
  })()`);
  assert.deepEqual(credential, { available: true, protected: true, noDoubleWrap: true, roundtrip: true });
  console.log("Windows credential encryption passed round trip and double-wrap protection.");

  const liveLogDirectory = path.join(profile, explorerReveal ? "Logs, 中文终端" : "live-logs");
  await evaluate(`(async () => {
    const api = window.netcatty;
    const id = await api.startLocalSession({
      cols: 90, rows: 24,
      sessionLog: { enabled: true, directory: ${JSON.stringify(liveLogDirectory)}, format: "txt", timestampsEnabled: true },
    });
    const observed = window.netcattyTest = { id, output: "", exit: null };
    api.onSessionData(id, (data) => {
      observed.output += data;
      api.ackSessionFlow(id, data.length);
      if (data.includes("\x1b[6n")) api.writeToSession(id, "\x1b[1;1R");
    }, { replayBacklog: true });
    api.onSessionExit(id, (event) => { observed.exit = event; });
    api.writeToSession(id, "Write-Output ('RUST_' + 'PTY_' + [char]0x4f60 + [char]0x597d)\\r");
  })()`);
  const read = () => evaluate("window.netcattyTest");
  try {
    await eventually(read, (state) => state.output.includes("RUST_PTY_你好"), "Unicode output");
  } catch (error) {
    console.error("Observed PTY:", await read());
    throw error;
  }
  const liveLog = await evaluate("window.netcatty.prepareSessionLog({ sessionId: window.netcattyTest.id })");
  assert.equal(liveLog.success, true, liveLog.error);
  assert.match(path.basename(liveLog.filePath), /^\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}\.txt$/);
  assert.equal(path.basename(path.dirname(liveLog.filePath)), "Local");
  assert.match(await readFile(liveLog.filePath, "utf8"), /\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3}\] RUST_PTY_你好/);
  if (explorerReveal) {
    await checkExplorerSelection(liveLog.filePath, async () => {
      const revealed = await evaluate("window.netcatty.revealSessionLog({ sessionId: window.netcattyTest.id })");
      assert.deepEqual(revealed, { success: true, filePath: liveLog.filePath });
    });
  }
  assert.deepEqual(
    await evaluate(`window.netcatty.clearSessionLogsDir(${JSON.stringify(liveLogDirectory)})`),
    { success: true, deletedCount: 0, failedCount: 0 },
  );
  if (process.argv.includes("--flow-leases")) {
    const leaseResult = await evaluate(`(async () => {
      const api = window.netcatty;
      const state = window.netcattyTest;
      const { id } = state;
      const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      const held = () => !state.output.includes("FLOW_HELD_OUTPUT");
      const markers = [];
      const remove = api.onTerminalOutputDrainRequest(id, async ({ requestId, sessionId }) => {
        await delay(25);
        markers.push({ sessionId, held: held() });
        api.respondTerminalOutputDrain(requestId);
      });
      const first = await api.acquireSessionFlowPauseLease(id);
      const second = await api.acquireSessionFlowPauseLease(id);
      try {
        const firstWait = await api.waitSessionFlowPauseLease(id, first.leaseId);
        api.writeToSession(id, "Write-Output ('FLOW_' + 'HELD_OUTPUT')\\r");
        const directResume = await api.setSessionFlowPausedAndWait(id, false);
        await api.releaseSessionFlowPauseLease(id, first.leaseId);
        const staleWait = await api.waitSessionFlowPauseLease(id, first.leaseId);
        const secondWait = await api.waitSessionFlowPauseLease(id, second.leaseId);
        const released = await api.releaseSessionFlowPauseLease(id, second.leaseId, { keepPaused: true });
        await delay(150);
        const heldAfterRelease = held();
        const directWait = await api.setSessionFlowPausedAndWait(id, true);
        return { id, firstWait, directResume, staleWait, secondWait, released, heldAfterRelease, directWait, markers };
      } finally {
        await api.releaseSessionFlowPauseLease(id, first.leaseId);
        await api.releaseSessionFlowPauseLease(id, second.leaseId);
        await api.setSessionFlowPausedAndWait(id, false);
        remove();
      }
    })()`);
    for (const key of ["firstWait", "secondWait", "directResume", "released", "directWait"]) {
      assert.deepEqual(leaseResult[key], { success: true }, key);
    }
    assert.deepEqual(leaseResult.staleWait, { success: false, error: "Invalid terminal flow pause lease" });
    assert.equal(leaseResult.heldAfterRelease, true);
    assert.deepEqual(leaseResult.markers, Array.from({ length: 3 }, () => ({ sessionId: leaseResult.id, held: true })));
    await eventually(read, (state) => state.output.includes("FLOW_HELD_OUTPUT"), "output resumed after releasing the final pause");
    console.log("Local PTY honored independent pause leases, ordered renderer drains, stale lease rejection and keep-paused release.");
  }
  let manualPath;
  if (process.argv.includes("--native-log-dialog")) {
    const [choice] = await Promise.all([
      evaluate(`window.netcatty.chooseManualSessionLogPath({
        sessionId: window.netcattyTest.id, sessionName: "Manual fixture",
        preferredDirectory: ${JSON.stringify(profile)}, format: "raw",
      })`),
      acceptWindowsSaveDialog(),
    ]);
    assert.equal(choice.success, true, choice.error);
    manualPath = choice.filePath;
    assert.equal(path.dirname(manualPath), profile);
    assert.match(path.basename(manualPath), /^Manual fixture_\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}\.log$/);
    const start = await evaluate(`window.netcatty.startManualSessionLog({
      sessionId: window.netcattyTest.id, selectionToken: ${JSON.stringify(choice.selectionToken)},
      initialLine: "fixture> ",
    })`);
    assert.deepEqual(start, { success: true, started: true, filePath: manualPath });
    await evaluate(`window.netcatty.writeToSession(window.netcattyTest.id, "Write-Output ('MANUAL_' + 'RECORDED')\\r")`);
    await eventually(read, (state) => state.output.includes("MANUAL_RECORDED"), "manual log fixture output");
    const prepared = await evaluate("window.netcatty.prepareSessionLog({ sessionId: window.netcattyTest.id })");
    assert.deepEqual(prepared, { success: true, filePath: manualPath });
    assert.match(await readFile(manualPath, "utf8"), /^fixture> [\s\S]*MANUAL_RECORDED/);
    assert.deepEqual(
      await evaluate("window.netcatty.stopManualSessionLog({ sessionId: window.netcattyTest.id })"),
      { success: true, stopped: true, filePath: manualPath },
    );
    console.log("Native file picker, manual recording alongside automatic logging, and manual stop passed.");
  }

  await evaluate(`(() => {
    const { id } = window.netcattyTest;
    window.netcatty.resizeSession(id, 111, 32);
  })()`);
  await eventually(async () => {
    await evaluate(`window.netcatty.writeToSession(window.netcattyTest.id, "'PTY_WIDTH:' + \\$Host.UI.RawUI.WindowSize.Width\\r")`);
    await delay(170);
    return read();
  }, (state) => state.output.includes("PTY_WIDTH:111"), "resized PTY");

  await evaluate(`window.netcatty.writeToSession(window.netcattyTest.id, "Write-Output ('WAIT_' + 'START'); Start-Sleep -Seconds 30\\r")`);
  await eventually(read, (state) => state.output.includes("WAIT_START"), "running command");
  await evaluate("window.netcatty.interruptSession(window.netcattyTest.id)");
  await delay(400);
  await evaluate(`window.netcatty.writeToSession(window.netcattyTest.id, "Write-Output ('CTRL_' + 'C_OK'); exit 7\\r")`);
  const result = await eventually(read, (state) => Boolean(state.exit), "natural process exit");
  assert.match(result.output, /CTRL_C_OK/);
  assert.equal(result.exit.exitCode, 7);
  assert.equal(result.exit.reason, "exited");
  const finalLog = await evaluate("window.netcatty.prepareSessionLog({ sessionId: window.netcattyTest.id })");
  if (manualPath) {
    assert.equal(finalLog.filePath, manualPath);
    assert.doesNotMatch(await readFile(finalLog.filePath, "utf8"), /CTRL_C_OK/);
  } else {
    assert.deepEqual(finalLog, liveLog);
  }
  assert.match(await readFile(liveLog.filePath, "utf8"), /CTRL_C_OK/);
  console.log("Unicode, resize, Ctrl+C, final output and exit code passed.");

  await evaluate(`(async () => {
    const api = window.netcatty;
    const id = await api.startLocalSession({ cols: 90, rows: 28 });
    const observed = window.netcattyTest = { id, output: "", units: 0, exit: null };
    api.onSessionData(id, (data) => {
      observed.units += data.length;
      observed.output = (observed.output + data).slice(-65536);
      api.ackSessionFlow(id, data.length);
      if (data.includes("\x1b[6n")) api.writeToSession(id, "\x1b[1;1R");
    }, { replayBacklog: true });
    api.onSessionExit(id, (event) => { observed.exit = event; });
    api.writeToSession(id, "function prompt { 'FLOOD_' + 'PROMPT> ' }; while (\\$true) { [Console]::WriteLine(('flood-你好' * 100)) }\\r");
  })()`);
  await eventually(read, (state) => state.units >= 1_048_576, "sustained terminal output", 18000);
  await evaluate("window.netcatty.interruptSession(window.netcattyTest.id)");
  await eventually(read, (state) => state.output.includes("FLOOD_PROMPT>"), "PowerShell prompt after interrupt", 18000);
  await evaluate(`window.netcatty.writeToSession(window.netcattyTest.id, "Write-Output ('FLOOD_' + 'INTERRUPTED'); exit\\r")`);
  const stoppedFlood = await eventually(read, (state) => Boolean(state.exit), "flood interrupted");
  assert.match(stoppedFlood.output, /FLOOD_INTERRUPTED/);
  console.log("Ctrl+C interrupted a session after it delivered over one million UTF-16 units.");

  await evaluate(`(async () => {
    const api = window.netcatty;
    const id = await api.startLocalSession({ cols: 90, rows: 24 });
    const observed = window.netcattyTest = { id, output: "" };
    api.onSessionData(id, (data) => {
      observed.output += data;
      api.ackSessionFlow(id, data.length);
      if (data.includes("\x1b[6n")) api.writeToSession(id, "\x1b[1;1R");
    }, { replayBacklog: true });
    api.writeToSession(id, "'CHILD_PID:' + \\$PID; Start-Sleep -Seconds 30\\r");
  })()`);
  const active = await eventually(read, (state) => /CHILD_PID:(\d+)/.test(state.output), "child PID");
  const pid = Number(active.output.match(/CHILD_PID:(\d+)/)[1]);
  process.kill(pid, 0);
  await evaluate("window.netcatty.closeSession(window.netcattyTest.id)");
  await eventually(() => {
    try {
      process.kill(pid, 0);
      return false;
    } catch (error) {
      if (error.code === "ESRCH") return true;
      throw error;
    }
  }, Boolean, "closed PowerShell process");
  console.log("Closing the local session terminated PowerShell.");

  await evaluate("window.netcatty.openSettingsWindow()");
  await eventually(async () => {
    const response = await fetch("http://127.0.0.1:" + port + "/json/list", {
      signal: AbortSignal.timeout(500),
    });
    return (await response.json()).some((target) =>
      target.type === "page" && target.url?.endsWith("#/settings"));
  }, Boolean, "original settings window");
  if (remoteEditor || vaultRestore) {
    const settings = await connectWebView("#/settings");
    try {
      if (remoteEditor) await checkRemoteEditorSettings(settings.evaluate, eventually, remoteEditor);
      if (vaultRestore) {
        const { checkVaultRestore } = await import("./check-vault-restore.mjs");
        const verification = /^(?:TernDock|Netcatty) Windows Verification ([a-f\d]{8})$/i.exec(info.name);
        assert(nativeData || verification || installedProfile, "Vault restore needs an isolated Windows profile");
        const directory = nativeData || installedProfile || path.join(process.env.APPDATA, `app.terndock.acceptance.win-${verification[1]}`);
        await checkVaultRestore(evaluate, settings.evaluate, eventually, directory);
      }
    } finally {
      settings.socket.close();
    }
  }
  await evaluate("window.netcatty.closeSettingsWindow()");
  console.log("The original settings route opened in a separate WebView2 window.");

  let telnetWire = Buffer.alloc(0);
  let loginStep = 0;
  let logEchoed = false;
  const echoCommand = "fixture-programmatic-unformatted";
  const sanitizedCommand = "fixture-programmatic-display";
  telnetFixture = createServer((client) => {
    telnetClients.add(client);
    client.on("error", () => {});
    client.once("close", () => telnetClients.delete(client));
    client.write(Buffer.from([255]));
    const banner = setTimeout(() => {
      client.write(Buffer.concat([
        Buffer.from([253, 31, 255, 253, 1, 255, 252, 1, 255, 250, 24, 1, 255, 240]),
        iconv.encode("用户名：", "gb18030"),
      ]));
    }, 30);
    client.on("close", () => clearTimeout(banner));
    client.on("data", (chunk) => {
      telnetWire = Buffer.concat([telnetWire, chunk]);
      if (loginStep === 0 && telnetWire.includes("fixture-user\r\n")) {
        loginStep = 1;
        client.write(iconv.encode("\r\n密码：", "gb18030"));
      }
      if (loginStep === 1 && telnetWire.includes("fixture-secret\r\n")) {
        loginStep = 2;
        client.write(iconv.encode("\r\n欢迎登录\r\nfixture# ", "gb18030"));
      }
      if (!logEchoed && telnetWire.includes(echoCommand + "\r\n")) {
        logEchoed = true;
        client.write(Buffer.from(echoCommand.slice(0, -6)));
        setTimeout(() => client.write(Buffer.from(echoCommand.slice(-6) + "\r\n")), 40);
      }
    });
  });
  await new Promise((resolve, reject) => {
    telnetFixture.once("error", reject);
    telnetFixture.listen(0, "127.0.0.1", resolve);
  });
  const telnetPort = telnetFixture.address().port;
  const telnetSession = `(async () => {
    const api = window.netcatty;
    const id = "fixture-telnet";
    const observed = window.netcattyTest = { id, output: "", echo: null, login: null };
    api.onTelnetEchoMode(id, (mode) => { observed.echo = mode; });
    api.onTelnetAutoLoginComplete(id, (event) => { observed.login = event; });
    await api.startTelnetSession({
      sessionId: id,
      hostname: "127.0.0.1",
      port: ${telnetPort},
      username: "fixture-user",
      password: "fixture-secret",
      charset: "zh_CN.GBK",
      bootEpoch: 7,
      cols: 255,
      rows: 24,
      sessionLog: { enabled: true, directory: ${JSON.stringify(liveLogDirectory)}, format: "raw" },
    });
    api.onSessionData(id, (data) => {
      observed.output += data;
      api.ackSessionFlow(id, data.length);
    }, { replayBacklog: true });
  })()`;
  await evaluate(telnetSession);
  const telnetResult = await eventually(read, (value) => value.login && value.output.includes("欢迎登录"), "Telnet auto-login");
  assert.equal(telnetResult.login.bootEpoch, 7);
  assert.deepEqual(telnetResult.echo, { sessionId: "fixture-telnet", remoteEcho: false, localEcho: true });
  assert.equal(await evaluate("window.netcatty.getTelnetEchoMode('fixture-telnet').then(value => value.success)"), true);
  assert(telnetWire.includes(Buffer.from([255, 250, 31, 0, 255, 255, 0, 24, 255, 240])));
  assert(telnetWire.includes(Buffer.from("XTERM-256COLOR")));
  await evaluate(`(() => {
    const api = window.netcatty;
    api.resizeSession("fixture-telnet", 84, 39);
    api.writeToSession("fixture-telnet", "测试\\n");
    api.writeToSession("fixture-telnet", String.fromCharCode(255, 13), { binary: true });
    api.writeToSession("fixture-telnet", ${JSON.stringify(echoCommand + "\n")}, {
      logRewrite: { sentCommand: ${JSON.stringify(echoCommand)}, displayCommand: ${JSON.stringify(sanitizedCommand)} },
    });
  })()`);
  await eventually(() => telnetWire, (wire) => (
    wire.includes(Buffer.from([255, 250, 31, 0, 84, 0, 39, 255, 240])) &&
    wire.includes(iconv.encode("测试\r\n", "gb18030")) &&
    wire.includes(Buffer.from([255, 255, 13]))
  ), "Telnet text/binary writes and NAWS resize");
  await eventually(read, (value) => value.output.includes(echoCommand), "Telnet split command echo for recording");
  const telnetLog = await evaluate("window.netcatty.prepareSessionLog({ sessionId: 'fixture-telnet' })");
  assert.equal(telnetLog.success, true, telnetLog.error);
  const telnetLogContents = await readFile(telnetLog.filePath, "utf8");
  assert(telnetLogContents.includes("欢迎登录"));
  assert(telnetLogContents.includes(sanitizedCommand));
  assert(!telnetLogContents.includes(echoCommand));
  assert(!telnetLogContents.includes("fixture-secret"));
  await evaluate("window.netcatty.closeSession('fixture-telnet', { bootEpoch: 7 })");
  await eventually(() => telnetClients.size, (size) => size === 0, "Telnet socket close");
  console.log("Loopback Telnet passed fragmented negotiation, echo events, GB18030 auto-login, resize and binary input.");

  const pipePath = "\\\\.\\pipe\\netcatty-verify-" + randomUUID();
  let serialWire = Buffer.alloc(0);
  let serialLogin = 0;
  serialFixture = createServer((client) => {
    serialPeer = client;
    client.on("error", () => {});
    client.on("data", (chunk) => {
      serialWire = Buffer.concat([serialWire, chunk]);
      if (serialLogin === 0 && serialWire.includes("serial-user\r")) {
        serialLogin = 1;
        client.write(iconv.encode("\r\n密码：", "gb18030"));
      }
      if (serialLogin === 1 && serialWire.includes("serial-secret\r")) {
        serialLogin = 2;
        client.write(iconv.encode("\r\n串口终端# ", "gb18030"));
      }
    });
  });
  await new Promise((resolve, reject) => {
    serialFixture.once("error", reject);
    serialFixture.listen(pipePath, resolve);
  });
  assert.equal(await evaluate("window.netcatty.listSerialPorts().then(Array.isArray)"), true);
  await evaluate(`(async () => {
    const api = window.netcatty;
    const id = "fixture-serial";
    const observed = window.netcattyTest = { id, output: "", login: null };
    api.onTelnetAutoLoginComplete(id, (event) => { observed.login = event; });
    await api.startSerialSession({
      sessionId: id,
      path: ${JSON.stringify(pipePath)},
      charset: "GB18030",
      username: "serial-user",
      password: "serial-secret",
      bootEpoch: 9,
    });
    api.onSessionData(id, (data) => {
      observed.output += data;
      api.ackSessionFlow(id, data.length);
    }, { replayBacklog: true });
  })()`);
  await eventually(() => serialPeer, Boolean, "serial pipe peer");
  serialPeer.write(iconv.encode("用户名：", "gb18030"));
  const serialResult = await eventually(read, (state) => state.login && state.output.includes("串口终端"), "serial auto-login");
  assert.equal(serialResult.login.bootEpoch, 9);
  await evaluate(`(() => {
    const api = window.netcatty;
    api.writeToSession("fixture-serial", "你好\\r");
    api.writeToSession("fixture-serial", "\\x7f", { serialEraseChar: "好" });
    api.writeToSession("fixture-serial", String.fromCharCode(255, 13), { binary: true });
  })()`);
  await eventually(() => serialWire, (wire) => (
    wire.includes(iconv.encode("你好\r", "gb18030")) &&
    wire.includes(Buffer.from([127, 127, 255, 13]))
  ), "serial text encoding, byte backspace and binary writes");

  const serialSourceFile = path.join(profile, "serial-upload.bin");
  const serialContents = Buffer.alloc(3891).map((_, offset) => offset % 251);
  await writeFile(serialSourceFile, serialContents);
  const originalReceiveDir = await mkdtemp(path.join(profile, "original-receive-"));
  const fromRust = evaluate(
    "window.netcatty.sendSerialYmodem('fixture-serial', " + JSON.stringify(serialSourceFile) + ")",
  );
  await delay(175);
  const [rustSent, originalReceived] = await Promise.all([
    fromRust,
    originalYmodem.receiveYmodemFiles(serialPeer, { destinationDir: originalReceiveDir, timeoutMs: 3000 }),
  ]);
  assert.equal(rustSent.success, true);
  assert.deepEqual(await readFile(originalReceived.filePath), serialContents);

  const rustReceiveDir = await mkdtemp(path.join(profile, "rust-receive-"));
  const fromOriginal = originalYmodem.sendYmodemBuffer(serialPeer, {
    filename: "serial-download.bin",
    buffer: serialContents,
    timeoutMs: 3000,
  });
  const [originalSent, rustReceived] = await Promise.all([
    fromOriginal,
    evaluate("window.netcatty.receiveSerialYmodem('fixture-serial', " + JSON.stringify(rustReceiveDir) + ")"),
  ]);
  assert.equal(originalSent.writtenBytes, serialContents.length);
  assert.equal(rustReceived.success, true);
  assert.deepEqual(await readFile(rustReceived.filePath), serialContents);

  const pendingSerial = evaluate(
    "window.netcatty.sendSerialYmodem('fixture-serial', " + JSON.stringify(serialSourceFile) + ")",
  );
  await delay(175);
  await evaluate("window.netcatty.interruptSession('fixture-serial')");
  assert.equal((await pendingSerial).code, "YMODEM_CANCELLED");
  await eventually(() => serialWire, (wire) => wire.includes(Buffer.from([24, 24, 24, 24, 24, 8, 8, 8, 8, 8])),
    "YMODEM cancellation on the wire");
  const serialPeerClosed = new Promise((resolve) => serialPeer.once("close", resolve));
  await evaluate("window.netcatty.closeSession('fixture-serial', { bootEpoch: 9 })");
  assert.equal(await Promise.race([serialPeerClosed.then(() => true), delay(3000).then(() => false)]), true);
  console.log("Windows serial pipe passed auto-login, GB18030, binary writes and bidirectional YMODEM against the original Electron peer.");
  const fixtureKey = generateFixtureIdentity().private;
  const fixtureIdentity = generateFixtureIdentity();
  if (process.argv.includes("--agent-auth")) agentFixture = await prepareAgentFixture(fixtureIdentity, profile);
  const keyFixture = process.argv.includes("--key-auth")
    ? await prepareKeyFixture(profile, fixtureIdentity)
    : undefined;
  let autocompleteFixture;
  if (autocomplete) {
    const directory = path.join(profile, "autocomplete's fixture");
    await mkdir(path.join(directory, "Rev Folder"), { recursive: true });
    await writeFile(path.join(directory, "Rev 资料.txt"), "fixture");
    await writeFile(path.join(directory, "ignore.txt"), "fixture");
    const local = await evaluate(`window.netcatty.listAutocompleteLocalDir(${JSON.stringify(directory)}, true, 'rEV', 1)`);
    assert.deepEqual(local, { success: true, entries: [{ name: "Rev Folder", type: "directory" }] });
    const runtimeDir = fileURLToPath(new URL("../runtime/", import.meta.url));
    for (const os of ["windows", "macos"]) {
      assert.deepEqual(await evaluate(`window.netcatty.listFigSpecs('${os}')`), await originalFigSpecs.listFigSpecs(runtimeDir, os));
      assert.deepEqual(await evaluate(`window.netcatty.loadFigSpec('date', '${os}')`), await originalFigSpecs.loadFigSpec(runtimeDir, "date", os));
    }
    assert.equal(await evaluate("window.netcatty.loadFigSpec('../git', 'windows')"), null);

    const { stdout } = await runFile("git.exe", ["--exec-path"], { windowsHide: true });
    const bash = path.join(path.resolve(stdout.trim(), "..", "..", ".."), "bin", "bash.exe");
    const remote = "/" + directory[0].toLowerCase() + directory.slice(2).replaceAll("\\", "/");
    const script = await readFile(new URL("./app/src/ssh/directory_completion.sh", import.meta.url), "utf8");
    const quote = (text) => "'" + text.replaceAll("'", "'\\''") + "'";
    const command = `exec sh -c ${quote(script)} sh ${quote(remote)} 'rev' 0 2 0`;
    autocompleteFixture = { bash, command, remote };
  }
  let remoteArchives;
  if (process.argv.includes("--archive-exec")) {
    const { stdout } = await runFile("git.exe", ["--exec-path"], { windowsHide: true });
    const gitRoot = path.resolve(stdout.trim(), "..", "..", "..");
    const bash = path.join(gitRoot, "bin", "bash.exe");
    assert((await stat(bash)).isFile());
    const remoteWorkspace = path.join(profile, "remote archive's workspace");
    const member = "资料 and notes";
    await mkdir(path.join(remoteWorkspace, member, "empty"), { recursive: true });
    await writeFile(path.join(remoteWorkspace, member, "readme.txt"), archiveContents);
    const posix = (absolute) => "/" + absolute[0].toLowerCase() + absolute.slice(2).replaceAll("\\", "/");
    const creates = ["tar.gz", "zip"].map((format) => ({
      directory: posix(remoteWorkspace), paths: [member], archiveName: "归档." + format, format,
    }));
    const extracts = creates.map(({ archiveName, format }) => {
      const folder = path.join(profile, "remote-extract-" + format);
      return { folder, path: posix(path.join(folder, archiveName)), archiveName };
    });
    const packedMember = "cancel-packed";
    await writeFile(path.join(remoteWorkspace, packedMember), archiveContents);
    const packedCommand = (name, format) =>
      "cd " + originalScpShell.shellQuotePath(posix(remoteWorkspace), "utf-8") +
      " && export COPYFILE_DISABLE=1 && exec tar " + format + " " +
      originalScpShell.shellQuotePath("./" + name, "utf-8");
    const packedCancel = new Set(["-czf -", "-cf -"].map((format) => packedCommand(packedMember, format)));
    const scpDirectory = path.join(profile, "scp fixture's workspace");
    await mkdir(scpDirectory);
    const scpRead = "报告 and John's notes.txt";
    await writeFile(path.join(scpDirectory, scpRead), archiveContents);
    const scpRemote = posix(scpDirectory);
    const scpHome = 'if command -v base64 >/dev/null 2>&1; then printf "B64:"; printf "%s" "$HOME" | base64 | tr -d "\\r\\n"; elif command -v openssl >/dev/null 2>&1; then printf "B64:"; printf "%s" "$HOME" | openssl base64 | tr -d "\\r\\n"; else printf "RAW:%s" "$HOME"; fi';
    const scpCommands = new Set([
      "command -v scp >/dev/null 2>&1 || which scp >/dev/null 2>&1",
      "tar --version",
      originalScpShell.buildListCommand(scpRemote),
      originalScpShell.buildRealpathCommand(scpRemote),
      originalScpShell.buildScpSinkCommand(scpRemote),
    ]);
    const scpStage = scpRemote + "/.netcatty-STAGE.scp-part";
    const scpPaths = [scpRead, "edited.txt", "uploaded.bin", "relayed.bin", "renamed.bin", "new-folder"]
      .map((name) => scpRemote + "/" + name);
    const quote = originalScpShell.shellQuote;
    scpCommands.add(originalScpShell.buildStatCommand(scpStage));
    scpCommands.add("mkdir -p -- " + quote(scpRemote) + " && (umask 077; set -C; : > " + quote(scpStage) + ")");
    scpCommands.add(originalScpShell.buildUnlinkCommand(scpStage));
    scpCommands.add(`touch -d @${sourceMtime} -- ${quote(scpStage)} 2>/dev/null || touch -t "$(date -u -r ${sourceMtime} +%Y%m%d%H%M.%S 2>/dev/null || date -u -d @${sourceMtime} +%Y%m%d%H%M.%S 2>/dev/null)" -- ${quote(scpStage)} 2>/dev/null || true`);
    for (const file of scpPaths) {
      scpCommands.add(originalScpShell.buildStatCommand(file));
      scpCommands.add(originalScpShell.buildRealpathCommand(file));
      scpCommands.add(originalScpShell.buildScpSourceCommand(file));
      scpCommands.add(originalScpShell.buildUnlinkCommand(file));
      for (const mode of ["0644", "0664", "0755", "0777"]) {
        const target = quote(file);
        scpCommands.add("[ ! -L " + target + " ] && [ ! -d " + target + " ] && chmod " +
          mode + " -- " + quote(scpStage) + " && mv -f -- " + quote(scpStage) + " " + target);
      }
    }
    const [, scpEdited, scpUploaded, scpRelayed, scpRenamed, scpFolder] = scpPaths;
    scpCommands.add(originalScpShell.buildRenameCommand(scpRelayed, scpRenamed));
    scpCommands.add(originalScpShell.buildChmodCommand(scpRenamed, "0640"));
    scpCommands.add(originalScpShell.buildMkdirCommand(scpFolder));
    scpCommands.add("[ ! -L " + quote(scpFolder) + " ] && [ -d " + quote(scpFolder) +
      " ] && " + originalScpShell.buildDeleteCommand(scpFolder, { recursive: true }));
    const scp = {
      directory: scpDirectory, remote: scpRemote, commands: scpCommands, home: scpHome, read: scpPaths[0],
      edited: scpEdited, upload: scpUploaded, relay: scpRelayed, renamed: scpRenamed, folder: scpFolder,
      cancelling: scpRemote + "/interrupted.bin",
      sftpRequests: 0,
    };
    const uploadDirectory = path.join(profile, "remote compressed's workspace");
    const folderName = "发布 notes";
    const folderPath = path.join(profile, folderName);
    const installed = path.join(uploadDirectory, folderName);
    await mkdir(path.join(folderPath, "nested", "empty"), { recursive: true });
    await mkdir(installed, { recursive: true });
    await writeFile(path.join(folderPath, "nested", "新增.txt"), archiveContents);
    await writeFile(path.join(folderPath, "replace.txt"), "replacement");
    await writeFile(path.join(folderPath, ".DS_Store"), "excluded");
    await writeFile(path.join(folderPath, "nested", "._resource"), "excluded");
    await writeFile(path.join(installed, "replace.txt"), "previous");
    await writeFile(path.join(installed, "keep.txt"), "preserved");
    const targetPath = posix(uploadDirectory);
    const compressed = new Map(["compressed-ok", "compressed-cancel", "compressed-invalid"].map((compressionId) => {
      const options = { compressionId, folderName, folderPath, targetPath, totalBytes: archiveContents.length + 11 };
      const archivePath = originalCompressedUpload._buildRemoteArchivePathForTests(targetPath, folderName, compressionId);
      const command = originalCompressedUpload._buildAtomicRemoteExtractionCommandForTests({
        compressionId, archivePath, targetDir: targetPath, folderName,
      });
      const diskArchive = path.join(uploadDirectory, path.posix.basename(archivePath));
      return [compressionId, { options, archivePath, command, diskArchive }];
    }));
    const scpCompression = { compressionId: "scp-compressed", folderName, folderPath, targetPath: scpRemote };
    const scpArchive = originalCompressedUpload._buildRemoteArchivePathForTests(
      scpRemote, folderName, scpCompression.compressionId,
    );
    scp.commands.add(originalScpShell.buildStatCommand(scpArchive));
    scp.commands.add(originalScpShell.buildUnlinkCommand(scpArchive));
    scp.commands.add("[ ! -L " + quote(scpArchive) + " ] && [ ! -d " + quote(scpArchive) +
      " ] && chmod 0600 -- " + quote(scpStage) + " && mv -f -- " + quote(scpStage) + " " + quote(scpArchive));
    scp.commands.add(originalCompressedUpload._buildAtomicRemoteExtractionCommandForTests({
      ...scpCompression, archivePath: scpArchive, targetDir: scpRemote,
    }));
    scp.compression = scpCompression;
    const allowed = new Set([
      ...creates.map((options) => originalArchiveCreate.buildCreateArchiveCommand(options)),
      originalArchiveCreate.buildCreateArchiveCommand({ ...creates[0], overwrite: true }),
      ...extracts.map(({ path }) => originalArchiveExtract.buildExtractCommand(path)),
      "if tar -czf - -C /dev ./null >/dev/null 2>&1; then printf NC_PACK_GZIP; elif tar -cf - -C /dev ./null >/dev/null 2>&1; then printf NC_PACK_TAR; else printf NC_PACK_UNSUPPORTED; fi",
      ...["-czf -", "-cf -"].map((format) => packedCommand(member, format)),
      ...packedCancel,
      "tar --version",
      ...[...compressed.values()].map(({ command }) => command),
    ]);
    remoteArchives = {
      remoteWorkspace, bash, creates, extracts, member, allowed, packedCancel, packedMember,
      compressed, uploadDirectory, installed, scp,
    };
  }
  const sftpStorage = {
    files: new Map([["/原文件.txt", Buffer.from("原始文件\n")]]),
    modes: new Map(),
    directories: new Set(["/"]),
    resumeWrites: [],
    resumeFailureAfter: undefined,
    holdWrites: new Map(),
  };
  if (remoteArchives) sftpStorage.directories.add(remoteArchives.compressed.get("compressed-ok").options.targetPath);
  const knownPublicIdentity = ssh2.utils.parseKey(fixtureIdentity.public);
  const remoteEditorPath = "/远程 #编辑.txt";
  let editorTransport;
  let recoveryTransport;
  let authenticationAttempts = 0;
  const keyboardMethods = new Map();
  sshFixture = new ssh2.Server({ hostKeys: [fixtureKey] }, (client) => {
    let scpOnly = false;
    const keyboard = { factor: 0 };
    sshClients.add(client);
    client.on("error", () => {});
    client.on("close", () => sshClients.delete(client));
    if (remoteEditor) serveEditorForwards(client, remoteEditor);
    client.on("authentication", (context) => {
      authenticationAttempts += 1;
      if (agentFixture && context.username === "netcatty-agent-fixture") {
        if (context.method === "publickey") {
          const key = context.key.data;
          const preferred = key.equals(knownPublicIdentity.getPublicSSH());
          agentFixture.offered.push(preferred);
          if (preferred && (!context.signature || knownPublicIdentity.verify(context.blob, context.signature) === true)) {
            agentFixture.connection = client;
            context.accept();
            return;
          }
        }
        context.reject(["publickey"]);
        return;
      }
      if (process.argv.includes("--keyboard-auth") && serveKeyboardFixture(context, keyboard)) {
        const recorded = keyboardMethods.get(context.username) ?? [];
        recorded.push(context.method);
        keyboardMethods.set(context.username, recorded);
        return;
      }
      if (keyFixture && ["netcatty-encrypted-fixture", "netcatty-certificate-fixture"].includes(context.username)) {
        const useCertificate = context.username === "netcatty-certificate-fixture";
        if (context.method === "publickey") {
          const candidates = useCertificate
            ? [[keyFixture.certificatePublic, knownPublicIdentity, "certificate"]]
            : [[keyFixture.encryptedPublic, keyFixture.encryptedPublic, "encrypted"], [knownPublicIdentity, knownPublicIdentity, "plain"]];
          const allowed = candidates.find(([key]) => context.key.algo === key.type && context.key.data.equals(key.getPublicSSH()));
          let signature = context.signature;
          if (useCertificate && signature?.length > 64) {
            // The certificate appears in the request, while the Ed25519 subject
            // algorithm appears in the signature field. ssh2 preserves this
            // field when the two algorithm names differ.
            const algorithmLength = signature.readUInt32BE(0);
            const lengthOffset = 4 + algorithmLength;
            if (signature.subarray(4, lengthOffset).toString() === "ssh-ed25519" &&
                signature.length === lengthOffset + 4 + 64 && signature.readUInt32BE(lengthOffset) === 64) {
              signature = signature.subarray(lengthOffset + 4);
            }
          }
          if (allowed && (!signature || allowed[1].verify(context.blob, signature) === true)) {
            if (context.signature) keyFixture.signedWith.push(allowed[2]);
            context.accept();
            return;
          }
        }
        context.reject(["publickey"]);
        return;
      }
      if (context.method === "password" &&
          (context.username === "netcatty-fixture" ||
           (externalMcp && context.username === "netcatty-reconnect-fixture") ||
           (remoteArchives && context.username === "netcatty-scp-fixture")) &&
          context.password === "fixture-password") {
        scpOnly = context.username === "netcatty-scp-fixture";
        if (context.username === "netcatty-reconnect-fixture") recoveryTransport = client;
        context.accept();
      } else if (context.method === "publickey" &&
          context.username === "netcatty-fixture" &&
          context.key.algo === knownPublicIdentity.type &&
          context.key.data.equals(knownPublicIdentity.getPublicSSH()) &&
          (!context.signature || knownPublicIdentity.verify(context.blob, context.signature))) {
        context.accept();
      } else {
        context.reject(["password", "publickey"]);
      }
    });
    client.on("session", (accept) => {
      const session = accept();
      session.on("sftp", (accept, reject) => {
        if (scpOnly) {
          remoteArchives.scp.sftpRequests++;
          reject();
        } else {
          const sftp = accept();
          if (remoteEditor) {
            sftp.once("end", () => sftp.end());
            sftp.on("OPEN", (_request, file) => {
              if (file === remoteEditorPath) editorTransport = client;
            });
          }
          serveFixtureFiles(sftp, sftpStorage);
        }
      });
      session.on("exec", (accept, reject, { command }) => {
        if (autocompleteFixture?.command === command) {
          const stream = accept();
          runFile(autocompleteFixture.bash, ["--noprofile", "--norc", "-c", "export PATH=/usr/bin:/bin; " + command],
            { windowsHide: true, encoding: "buffer", timeout: 2500 }).then(({ stdout }) => {
            stream.write(stdout);
            stream.exit(0);
            stream.end();
          }, (error) => {
            stream.stderr.write(error.message);
            stream.exit(1);
            stream.end();
          });
          return;
        }
        if (remoteEditor && command === "netcatty-editor-fixture") {
          const stream = accept();
          stream.write("bridge stdout 中文\n");
          stream.stderr.write("bridge stderr\n");
          stream.exit(0);
          stream.end();
          return;
        }
        if (scpOnly) {
          const scp = remoteArchives.scp;
          if (command === scp.home) {
            const stream = accept();
            stream.write("B64:" + Buffer.from(scp.remote).toString("base64"));
            stream.exit(0);
            stream.end();
            return;
          }
          if (command === originalScpShell.buildScpSourceCommand(scp.cancelling)) {
            const stream = accept();
            let acknowledgements = 0;
            stream.on("data", (data) => {
              for (const byte of data) {
                assert.equal(byte, 0);
                if (++acknowledgements === 1) stream.write("C0644 8192 interrupted.bin\n");
                if (acknowledgements === 2) {
                  stream.write(Buffer.alloc(4096, 42));
                  scp.downloadOpened = true;
                }
              }
            });
            return;
          }
          const normalized = command.replace(/\.netcatty-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\.scp-part/g, ".netcatty-STAGE.scp-part");
          if (!scp.commands.has(normalized)) {
            if (process.argv.includes("--inspect")) console.error("SCP fixture rejected:", normalized);
            reject();
            return;
          }
          const stream = accept();
          const child = spawn(remoteArchives.bash, ["--noprofile", "--norc", "-c", 'export PATH="/usr/bin:/bin:$PATH"; ' + command], {
            windowsHide: true, stdio: ["pipe", "pipe", "pipe"],
          });
          archiveChildren.add(child);
          child.stdin.on("error", () => {});
          stream.pipe(child.stdin);
          child.stdout.pipe(stream, { end: false });
          child.stderr.pipe(stream.stderr, { end: false });
          child.on("error", (error) => stream.stderr.write(error.message));
          child.on("close", (code) => {
            archiveChildren.delete(child);
            stream.exit(code ?? 127);
            stream.end();
          });
          stream.on("close", () => {
            if (child.exitCode === null && child.signalCode === null) child.kill();
          });
          return;
        }
        // The fixture runs only these predetermined commands in its temporary workspace.
        if (!remoteArchives?.allowed.has(command)) {
          if (remoteArchives && process.argv.includes("--inspect")) {
            const actual = command.split("\n");
            const mismatches = [...remoteArchives.allowed].map((allowed) => {
              const expected = allowed.split("\n");
              return actual.findIndex((line, index) => line !== expected[index]);
            });
            console.error("Remote archive fixture rejected a command. First differing lines:", mismatches);
          }
          reject();
          return;
        }
        const stream = accept();
        if (remoteArchives.packedCancel.has(command)) {
          stream.write(Buffer.from("partial fixture output"));
          remoteArchives.cancelStarted = true;
          return;
        }
        const launch = () => {
          const child = spawn(remoteArchives.bash, ["--noprofile", "--norc", "-s"], {
            windowsHide: true,
            stdio: ["pipe", "pipe", "pipe"],
          });
          archiveChildren.add(child);
          child.stdin.on("error", () => {});
          // Info-ZIP for Windows omits -y. This regular-file fixture needs no link handling.
          const environment = [
            'export PATH="/usr/bin:/bin:$PATH"',
            "zip() {",
            "  local args=() arg",
            '  for arg in "$@"; do',
            '    if [ "$arg" != "-y" ]; then args+=("$arg"); fi',
            "  done",
            '  command zip "${args[@]}"',
            "}",
          ].join("\n");
          child.stdin.end(environment + "\n" + command + "\n");
          child.stdout.on("data", (data) => stream.write(data));
          child.stderr.on("data", (data) => stream.stderr.write(data));
          child.on("error", (error) => stream.stderr.write(error.message));
          child.on("close", (code) => {
            archiveChildren.delete(child);
            stream.exit(code ?? 127);
            stream.end();
          });
          stream.on("close", () => {
            if (child.exitCode === null && child.signalCode === null) child.kill();
          });
        };
        const compressed = [...remoteArchives.compressed.values()].find((entry) => entry.command === command);
        if (!compressed) {
          launch();
          return;
        }
        const bytes = sftpStorage.files.get(compressed.archivePath);
        assert(bytes?.length > 0);
        const content = compressed.options.compressionId === "compressed-invalid" ? Buffer.from("invalid gzip") : bytes;
        writeFile(compressed.diskArchive, content).then(() => {
          if (compressed.options.compressionId === "compressed-ok") compressed.allowExtraction = launch;
          else launch();
        }).catch((error) => {
          stream.stderr.write(error.message);
          stream.exit(1);
          stream.end();
        });
      });
      session.on("pty", (accept) => accept?.());
      session.on("auth-agent", (accept) => {
        if (agentFixture) agentFixture.forwardRequests = (agentFixture.forwardRequests ?? 0) + 1;
        accept?.();
      });
      session.on("shell", (accept) => {
        const stream = accept();
        if (remoteEditor) remoteEditor.terminal = stream;
        stream.write("RUST_SSH_你好\r\n");
        stream.on("data", (data) => {
          if (data.toString("utf8").includes("fixture-exit")) {
            stream.write("RUST_SSH_INPUT\r\n");
            stream.exit(9);
            stream.end();
          }
        });
      });
    });
  });
  await new Promise((resolve, reject) => {
    sshFixture.once("error", reject);
    sshFixture.listen(0, "127.0.0.1", resolve);
  });
  const sshOptions = {
    hostname: "127.0.0.1",
    port: sshFixture.address().port,
    username: "netcatty-fixture",
    authMethod: "password",
    password: "fixture-password",
    cols: 90,
    rows: 24,
  };
  const rejectUntrusted = await evaluate(`(async () => {
    const api = window.netcatty;
    let prompt;
    const remove = api.onHostKeyVerification((request) => {
      prompt = request;
      void api.respondHostKeyVerification(request.requestId, false);
    });
    try {
      await api.startSSHSession(${JSON.stringify(sshOptions)});
      return { connected: true };
    } catch {
      return { connected: false, prompt };
    } finally {
      remove();
    }
  })()`);
  assert.equal(rejectUntrusted.connected, false);
  assert.equal(rejectUntrusted.prompt?.status, "unknown");
  assert.match(rejectUntrusted.prompt?.fingerprint, /^SHA256:/);
  assert.equal(authenticationAttempts, 0);

  if (process.argv.includes("--ssh-route")) {
    await checkSshAlgorithms(evaluate);
    await checkSshRoutes(evaluate, profile, sshOptions, rejectUntrusted.prompt.fingerprint);
  }
  if (process.argv.includes("--port-forward")) {
    const inspectActive = externalMcp ? (rule) => externalMcpHarness.checkExternalMcpPortForward(evaluate, rule) : undefined;
    const verifyExternalChanges = externalMcp
      ? (rule, fixture) => externalMcpHarness.checkExternalMcpForwardChanges(evaluate, rule, fixture) : undefined;
    await checkPortForwards(evaluate, inspectActive, verifyExternalChanges);
  }
  if (["--monitor", "--system-manager", "--container-system", "--accelerators"].some((flag) => process.argv.includes(flag))) {
    await checkMonitor(evaluate, {
      testSystem: process.argv.includes("--system-manager"),
      testContainers: process.argv.includes("--container-system"),
      testAccelerators: process.argv.includes("--accelerators"),
      kubeFixture,
      connectHandoff: movedFixture ? connectWebView : undefined,
    });
  }
  if (process.argv.includes("--tmux-fixture")) await checkTmux(evaluate, connectWebView);
  if (externalMcp || aiScopedReads) {
    const sessionId = await evaluate(`(async () => {
      const api = window.netcatty;
      const unsubscribe = api.onHostKeyVerification(request => void api.respondHostKeyVerification(request.requestId, true));
      try { return await api.startSSHSession(${JSON.stringify(sshOptions)}); }
      finally { unsubscribe(); }
    })()`);
    try {
      const established = authenticationAttempts;
      if (externalMcp) await externalMcpHarness.checkExternalMcpSftp(evaluate, eventually, sessionId, profile);
      if (aiScopedReads) {
        if (process.argv.includes("--ai-sftp-writes")) {
          await aiScopedReads.checkAiScopedSftpWrites(evaluate, sessionId, eventually, profile);
        }
        await aiScopedReads.checkAiScopedSftp(evaluate, sessionId);
      }
      assert.equal(authenticationAttempts, established, "The AI SFTP tools reused the original SSH transport");
    } finally {
      await evaluate(`window.netcatty.closeSession(${JSON.stringify(sessionId)})`);
    }
    if (externalMcp) await externalMcpHarness.checkExternalMcpHost(evaluate, eventually, {
      ...sshOptions, username: "netcatty-reconnect-fixture",
    }, () => {
      if (!recoveryTransport) return false;
      const transport = recoveryTransport;
      recoveryTransport = null;
      transport.end();
      return true;
    });
  }

  await evaluate(`(async () => {
    const api = window.netcatty;
    const remove = api.onHostKeyVerification((request) => {
      void api.respondHostKeyVerification(request.requestId, true);
    });
    try {
      const id = await api.startSSHSession({
        ...${JSON.stringify(sshOptions)},
        sessionLog: { enabled: true, directory: ${JSON.stringify(liveLogDirectory)}, format: "html" },
      });
      const observed = window.netcattyTest = { id, output: "", exit: null };
      if (${autocomplete}) {
        observed.completions = await api.listAutocompleteRemoteDir(id, ${JSON.stringify(autocompleteFixture?.remote)}, false, "REV", 2);
      }
      api.onSessionData(id, (data) => {
        observed.output += data;
        api.ackSessionFlow(id, data.length);
      }, { replayBacklog: true });
      api.onSessionExit(id, (event) => { observed.exit = event; });
      observed.borrowedSftp = await api.openSftpForSession(id, ${JSON.stringify(sshOptions)});
      const split = await api.startSSHSession({
        ...${JSON.stringify(sshOptions)},
        password: "deliberately-wrong",
        sourceSessionId: id,
      });
      await api.closeSession(split);
      observed.splitReusedTransport = true;
      try {
        await api.openSftpForSession(id, { username: "different-account" });
        observed.endpointMismatchRejected = false;
      } catch {
        observed.endpointMismatchRejected = true;
      }
      if (${process.argv.includes("--flow-leases")}) {
        const lease = await api.acquireSessionFlowPauseLease(id);
        const removeDrain = api.onTerminalOutputDrainRequest(id, ({ requestId }) => api.respondTerminalOutputDrain(requestId));
        try {
          api.writeToSession(id, "fixture-exit\\r");
          const drained = await api.waitSessionFlowPauseLease(id, lease.leaseId);
          await new Promise((resolve) => setTimeout(resolve, 150));
          observed.outputHeld = drained.success && !observed.output.includes("RUST_SSH_INPUT") && !observed.exit;
        } finally {
          await api.releaseSessionFlowPauseLease(id, lease.leaseId);
          removeDrain();
        }
      } else {
        api.writeToSession(id, "fixture-exit\\r");
      }
    } finally {
      remove();
    }
  })()`);
  const sshResult = await eventually(read, (state) => Boolean(state.exit), "SSH session exit");
  assert.match(sshResult.output, /RUST_SSH_你好/);
  assert.match(sshResult.output, /RUST_SSH_INPUT/);
  assert.equal(sshResult.exit.exitCode, 9);
  assert.equal(sshResult.endpointMismatchRejected, true);
  assert.equal(sshResult.splitReusedTransport, true);
  if (autocomplete) {
    assert.equal(sshResult.completions?.success, true, sshResult.completions?.error);
    assert.deepEqual(sshResult.completions.entries.toSorted((a, b) => a.type.localeCompare(b.type)), [
      { name: "Rev Folder", type: "directory" },
      { name: "Rev 资料.txt", type: "file" },
    ]);
    console.log("Original Fig catalogs and Windows and SSH directory autocomplete passed in WebView2.");
  }
  if (process.argv.includes("--flow-leases")) assert.equal(sshResult.outputHeld, true);
  const sshLog = await evaluate("window.netcatty.prepareSessionLog({ sessionId: window.netcattyTest.id })");
  assert.equal(sshLog.success, true, sshLog.error);
  const sshLogContents = await readFile(sshLog.filePath, "utf8");
  assert.match(sshLogContents, /^<!DOCTYPE html>/);
  assert.match(sshLogContents, /RUST_SSH_你好/);
  assert.equal(await evaluate(`(async () => {
    const api = window.netcatty;
    try {
      return (await api.getSftpHomeDir(window.netcattyTest.borrowedSftp)).homeDir;
    } finally {
      await api.closeSftp(window.netcattyTest.borrowedSftp);
    }
  })()`), "/");
  console.log("Loopback SSH passed host-key rejection before auth, consent, password auth, input and exit.");
  console.log("SFTP reused the authenticated terminal and remained usable after the terminal exited.");

  const source = path.join(profile, "upload.bin");
  const destination = path.join(profile, "download.bin");
  const transferContents = Buffer.alloc(190_123).map((_, offset) => offset % 251);
  await writeFile(source, transferContents);
  await utimes(source, sourceMtime + 0.75, sourceMtime + 0.75);
  // Keep the directory used by the original file pane independent of the
  // WebView cache and other fixtures. Virtualized rows outside the viewport
  // are deliberately absent from the DOM.
  const paneSource = path.join(profile, "sftp-pane-source");
  const tree = path.join(paneSource, "transfer-tree");
  const largeTreeFile = path.join(tree, "blocker.bin");
  await mkdir(path.join(tree, "中文", "空目录"), { recursive: true });
  await writeFile(path.join(tree, "中文", "说明.txt"), "目录传输");
  await utimes(path.join(tree, "中文", "说明.txt"), sourceMtime, sourceMtime);
  await writeFile(largeTreeFile, Buffer.alloc(870_000, 0x35));
  const treeScan = await evaluate(`(async () => {
    const api = window.netcatty;
    const rows = [];
    let progress;
    const ret = await api.listLocalTree(${JSON.stringify(tree)}, {
      onEntries: (batch) => rows.push(...batch),
      onProgress: (stats) => { progress = stats; },
    });
    let cancellation;
    try {
      await api.listLocalTree(${JSON.stringify(tree)}, {
        scanId: "cancel-tree",
        onProgress: () => void api.cancelLocalTreeScan("cancel-tree"),
      });
    } catch (error) {
      cancellation = error.code;
    }
    return { rows, progress, ret, cancellation };
  })()`);
  assert.deepEqual(treeScan.ret, []);
  assert.equal(treeScan.cancellation, "ERR_LOCAL_TREE_CANCELLED");
  assert.deepEqual(treeScan.progress, { fileCount: 2, directoryCount: 3, entryCount: 5 });
  const originalTree = await originalLocalFs.collectLocalTreeEntries(tree);
  const scanIdentity = ({ localPath, relativePath, type, size }) => ({ localPath, relativePath, type, size });
  assert.deepEqual(treeScan.rows.map(scanIdentity), originalTree.map(scanIdentity));
  const sftpResult = await evaluate(`(async () => {
    const api = window.netcatty;
    const options = ${JSON.stringify({
      ...sshOptions,
      authMethod: "key",
      password: undefined,
      privateKey: fixtureIdentity.private,
    })};
    options.knownHosts = [{
      hostname: options.hostname,
      port: options.port,
      keyType: "ssh-ed25519",
      fingerprint: ${JSON.stringify(rejectUntrusted.prompt.fingerprint)},
    }];
    const id = await api.openSftp(options);
    try {
      const home = await api.getSftpHomeDir(id);
      const original = await api.listSftp(id, "/");
      const before = await api.readSftp(id, "/原文件.txt");
      await api.writeSftp(id, "/原文件.txt", "新内容\\r\\n");
      await api.renameSftp(id, "/原文件.txt", "/新文件.txt");
      const after = await api.readSftp(id, "/新文件.txt");
      const metadata = await api.statSftp(id, "/新文件.txt");
      await api.deleteSftp(id, "/新文件.txt", "auto", "file");
      const deleted = await api.lstatSftp(id, "/新文件.txt");
      const upload = await api.startStreamTransfer({
        transferId: "fixture-upload",
        sourceType: "local",
        targetType: "sftp",
        sourcePath: ${JSON.stringify(source)},
        targetPath: "/上传.bin",
        targetSftpId: id,
      });
      const download = await api.startStreamTransfer({
        transferId: "fixture-download",
        sourceType: "sftp",
        targetType: "local",
        sourcePath: "/上传.bin",
        targetPath: ${JSON.stringify(destination)},
        sourceSftpId: id,
      });
      const treeStatus = await api.retainSftpTransferSession(id, "test-tree-lease");
      const deferred = await api.closeSftp(id);
      const events = [];
      const unsubscribe = api.onGlobalSftpTransferEvent((event) => events.push(event));
      let treeTransfer;
      try {
        await api.setGlobalTransferConcurrency(1);
        const rows = ${JSON.stringify(treeScan.rows)};
        const prefix = "transfer-tree";
        for (const row of rows) {
          if (row.type === "directory") await api.mkdirSftp(id, "/tree" + row.relativePath.slice(prefix.length));
        }
        const blocker = rows.find((row) => row.relativePath.endsWith("blocker.bin"));
        const document = rows.find((row) => row.relativePath.endsWith("说明.txt"));
        const startUpload = (transferId, entry, targetPath) => api.startStreamTransfer({
          transferId, sourceType: "local", targetType: "sftp", sourcePath: entry.localPath,
          targetPath, targetSftpId: id, totalBytes: entry.size,
          parentTaskId: "fixture-tree-task", directoryEntryIndex: rows.indexOf(entry),
          directoryEntryIdentity: entry.relativePath, lifecycleEpoch: 3,
        });
        const waitUntil = async (predicate) => {
          const deadline = Date.now() + 3500;
          while (!predicate() && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 20));
          if (!predicate()) throw new Error("SFTP transfer queue did not publish the expected event");
        };
        const blocking = startUpload("tree-blocker", blocker, "/tree/queued-blocker.bin");
        await waitUntil(() => events.some((event) => event.transferId === "tree-blocker" && event.type === "started"));
        const deferredLeaf = startUpload("tree-deferred", document, "/tree/中文/deferred.txt");
        await waitUntil(() => events.some((event) => event.transferId === "tree-deferred" && event.type === "queued"));
        const tasks = [
          blocking, deferredLeaf,
          startUpload("tree-cancel", document, "/tree/cancelled.txt"),
          startUpload("tree-leaf", document, "/tree/中文/说明.txt"),
        ];
        await waitUntil(() => events.filter((event) => event.type === "queued").length === 4);
        const prioritized = await api.prioritizeTransfer("tree-leaf");
        await api.cancelTransfer("tree-cancel");
        const results = await Promise.all(tasks);
        const prestartOptions = [document, "/tree/中文/prestart.txt"];
        await api.cancelTransfer("tree-prestart");
        const prestart = await startUpload("tree-prestart", ...prestartOptions);
        await api.cancelTransfer("tree-prestart");
        await api.clearPendingTransferCancel("tree-prestart");
        const retried = await startUpload("tree-prestart", ...prestartOptions);
        const stoppedTransfer = startUpload("tree-in-flight", blocker, "/tree/in-flight.bin");
        await waitUntil(() => events.some((event) => event.transferId === "tree-in-flight" && event.type === "started"));
        await new Promise((resolve) => setTimeout(resolve, 150));
        await api.cancelTransfer("tree-in-flight");
        const stopped = await stoppedTransfer;
        const topLevel = await api.listSftp(id, "/tree");
        await api.chmodSftp(id, "/tree/中文/deferred.txt", "600");
        const overwrite = await startUpload("tree-overwrite", document, "/tree/中文/deferred.txt");
        const overwritten = await api.statSftp(id, "/tree/中文/deferred.txt");
        const childEntries = await api.listSftp(id, "/tree/中文");
        const leaf = await api.readSftp(id, "/tree/中文/说明.txt");
        const empty = await api.listSftp(id, "/tree/中文/空目录");
        const cancelledTarget = await api.lstatSftp(id, "/tree/cancelled.txt");
        await waitUntil(() => events.some((event) => event.transferId === "tree-leaf" && event.type === "completed"));
        treeTransfer = { results, prestart, retried, prioritized, leaf, empty, cancelledTarget, stopped, topLevel, overwrite, overwritten, childEntries, events };
      } finally {
        unsubscribe();
        await api.setGlobalTransferConcurrency(2);
        await api.releaseSftpTransferSession(id, "test-tree-lease");
      }
      let removed = false;
      try {
        await api.listSftp(id, "/");
      } catch {
        removed = true;
      }
      return { home, original, before, after, metadata, deleted, upload, download, treeStatus, deferred, removed, treeTransfer };
    } finally {
      await api.closeSftp(id);
    }
  })()`);
  assert.deepEqual(sftpResult.home, { homeDir: "/", success: true });
  assert.equal(sftpResult.original[0].name, "原文件.txt");
  assert.equal(sftpResult.original[0].type, "file");
  assert.equal(sftpResult.before, "原始文件\n");
  assert.equal(sftpResult.after, "新内容\n");
  assert.equal(sftpResult.metadata.permissions, "644");
  assert.equal(sftpResult.deleted, null);
  assert.deepEqual(sftpResult.upload, { transferId: "fixture-upload", totalBytes: transferContents.length });
  assert.deepEqual(sftpResult.download, { transferId: "fixture-download", totalBytes: transferContents.length });
  assert.deepEqual(await readFile(destination), transferContents);
  assert.deepEqual(sftpResult.treeStatus, { success: true });
  assert.deepEqual(sftpResult.deferred, { success: true, deferred: true, leaseCount: 1 });
  assert(sftpResult.removed);
  const {
    results: queued, prioritized, prestart, retried, leaf, empty, cancelledTarget,
    stopped, topLevel, overwrite, overwritten, childEntries, events,
  } = sftpResult.treeTransfer;
  assert.deepEqual(prioritized, { success: true });
  assert.equal(queued[0].totalBytes, 870_000);
  assert.equal(queued[1].totalBytes, Buffer.byteLength("目录传输"));
  assert.equal(queued[2].cancelled, true);
  assert.equal(queued[3].totalBytes, Buffer.byteLength("目录传输"));
  assert.equal(prestart.cancelled, true);
  assert.equal(retried.totalBytes, Buffer.byteLength("目录传输"));
  assert.equal(leaf, "目录传输");
  assert.deepEqual(empty, []);
  assert.equal(cancelledTarget, null);
  assert.equal(stopped.cancelled, true);
  assert(topLevel.every((file) => !/^in-flight|^\.netcatty-/.test(file.name)));
  assert.equal(overwrite.totalBytes, Buffer.byteLength("目录传输"));
  assert.equal(overwritten.permissions, "600");
  assert(childEntries.every((file) => !file.name.startsWith(".netcatty-")));
  assert.deepEqual(events.filter((event) => event.type === "started").map((event) => event.transferId), [
    "tree-blocker", "tree-leaf", "tree-deferred", "tree-prestart", "tree-in-flight", "tree-overwrite",
  ]);
  const completedChild = events.find((event) => event.transferId === "tree-leaf" && event.type === "completed");
  assert.equal(completedChild.parentTaskId, "fixture-tree-task");
  assert.equal(completedChild.directoryEntryIdentity, "transfer-tree/中文/说明.txt");
  assert.equal(completedChild.lifecycleEpoch, 3);
  console.log("SFTP uploaded a nested directory and empty folder, preserved transfer session leases and honoured queue cancellation and priority.");

  const otherPaneTarget = path.join(profile, "sftp-pane-target");
  await mkdir(otherPaneTarget);
  const editorFixturePath = path.join(paneSource, "editor-window.txt");
  if (process.argv.includes("--editor-window")) await writeFile(editorFixturePath, "original-editor-content");
  await runFile("tar.exe", ["-czf", path.join(paneSource, "panel-fixture.tgz"), "-C", archiveFixture, "."], {
    windowsHide: true,
  });
  if (process.argv.includes("--native-file-drag")) {
    await checkWindowsFileDrag({ evaluate }, app.pid, profile);
    void evaluate("netcatty.setCloseToTray(false).then(() => netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([ended, delay(6000).then(() => null)]), { code: 0, signal: null });
    break windowsChecks;
  }
  assert.equal(await evaluate(`(() => {
    const tab = document.querySelector('[data-tab-id="sftp"]');
    tab?.click();
    return Boolean(tab);
  })()`), true);
  for (const [side, directory] of [["left", paneSource], ["right", otherPaneTarget]]) {
    const pane = `[data-section="sftp-main-split"] > [data-sftp-pane-side="${side}"]`;
    await eventually(() => evaluate(`(() => {
      const visible = (element) => element.getClientRects().length > 0 && getComputedStyle(element).visibility === "visible";
      const pane = document.querySelector(${JSON.stringify(pane)});
      if (Array.from(pane?.querySelectorAll('[data-section="terminal-sftp-path"]') ?? []).some(visible)) return true;
      // The left pane opens automatically. Opening its picker here races the
      // initial connection and can create a second local tab.
      if (${JSON.stringify(side)} === "left") return false;
      const picker = Array.from(document.querySelectorAll('[data-host-picker-virtual="sftp"]')).find(visible);
      if (picker) {
        const label = Array.from(picker.querySelectorAll("span")).find((candidate) =>
          /^(Local filesystem|本地文件系统|本機檔案系統|Sistema de archivos local|Локальная файловая система)$/i.test(candidate.textContent.trim())
        );
        label?.click();
        return false;
      }
      const button = Array.from(pane?.querySelectorAll("button") ?? []).find((candidate) =>
        visible(candidate) && /^(Select host|选择主机|選擇主機|Seleccionar host|Выберите хост)$/i.test(candidate.textContent.trim())
      );
      button?.click();
      return false;
    })()`), Boolean, `SFTP ${side} pane connected to local files`);
    const pathSelector = pane + ' [data-section="terminal-sftp-path"]';
    await eventually(() => evaluate(`(() => {
      const breadcrumb = document.querySelector(${JSON.stringify(pathSelector)});
      if (!breadcrumb) return false;
      breadcrumb.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, button: 0 }));
      return true;
    })()`), Boolean, `SFTP ${side} path editor`);
    await eventually(() => evaluate(`(() => {
      const input = document.querySelector(${JSON.stringify(pathSelector + " input")});
      if (!input) return false;
      input.select();
      return document.activeElement === input;
    })()`), Boolean, `SFTP ${side} editable path`);
    await request("Input.insertText", { text: directory });
    await eventually(() => evaluate(`document.querySelector(${JSON.stringify(pathSelector + " input")})?.value === ${JSON.stringify(directory)}`), Boolean, `SFTP ${side} path input value`);
    const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 };
    await request("Input.dispatchKeyEvent", { type: "rawKeyDown", ...enter });
    await request("Input.dispatchKeyEvent", { type: "keyUp", ...enter });
    await eventually(() => evaluate(`
      !document.querySelector(${JSON.stringify(pathSelector + " input")}) &&
      document.querySelector(${JSON.stringify(pathSelector)})?.innerText.includes(${JSON.stringify(path.basename(directory))}) &&
      !document.querySelector(${JSON.stringify(pane + " .animate-spin")}) &&
      (${JSON.stringify(side)} === "right" || !!document.querySelector(${JSON.stringify(pane + ' [data-entry-name="transfer-tree"]')}))
    `), Boolean, `SFTP ${side} opened fixture directory`);
  }
  await eventually(() => evaluate(`(() => {
    const row = document.querySelector('[data-sftp-pane-side="left"] [data-entry-name="transfer-tree"]');
    if (!row) return false;
    row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 160, clientY: 220 }));
    return true;
  })()`), Boolean, "nested transfer directory row");
  await eventually(() => evaluate(`(() => {
    const action = [...document.querySelectorAll('[role="menuitem"]')].find((item) =>
      /^(Copy to other pane|复制到另一侧|複製到另一側|Copiar al otro panel|Копировать в другую панель)$/i.test(item.textContent.trim())
    );
    action?.click();
    return Boolean(action);
  })()`), Boolean, "Copy to other pane action");
  const otherPaneFile = path.join(otherPaneTarget, "transfer-tree", "中文", "说明.txt");
  await eventually(async () => {
    try {
      return await readFile(otherPaneFile, "utf8");
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
  }, (value) => value === "目录传输", "folder copy from the original SFTP file panel");
  const largeSource = await readFile(largeTreeFile);
  assert.equal(Math.floor((await stat(otherPaneFile)).mtimeMs / 1000), sourceMtime, "Local copy preserves the source timestamp");
  await eventually(async () => {
    try {
      return await readFile(path.join(otherPaneTarget, "transfer-tree", "blocker.bin"));
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
  }, (data) => data?.equals(largeSource), "the larger file from the original SFTP folder copy");
  console.log("The original two-pane SFTP file browser copied a directory using its context menu.");
  await eventually(() => evaluate(`(() => {
    const row = document.querySelector('[data-sftp-pane-side="left"] [data-entry-name="panel-fixture.tgz"]');
    if (!row) return false;
    row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 160, clientY: 220 }));
    return true;
  })()`), Boolean, "archive in the original local file pane");
  await eventually(() => evaluate(`(() => {
    const action = [...document.querySelectorAll('[role="menuitem"]')].find((item) =>
      /^(Extract here|解压到当前目录|解壓到目前目錄|Extraer aquí|Распаковать здесь)$/i.test(item.textContent.trim())
    );
    action?.click();
    return Boolean(action);
  })()`), Boolean, "Extract here action");
  const extractedFromPane = path.join(paneSource, "中文", "说明.txt");
  await eventually(async () => {
    try {
      return await readFile(extractedFromPane);
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
  }, (value) => Boolean(value?.equals(archiveContents)), "file extracted through the original SFTP pane");
  assert((await stat(path.join(paneSource, "中文", "空目录"))).isDirectory());
  console.log("The original file pane extracted a real archive using its context menu.");
  if (process.argv.includes("--editor-window")) {
    await checkEditorWindow({ evaluate, request }, connectWebView, {
      name: path.basename(editorFixturePath), input: "original-editor-content",
      readSource: () => readFile(editorFixturePath, "utf8"),
    });
  }
  if (remoteEditor) {
    const remotePath = remoteEditorPath;
    sftpStorage.files.set(remotePath, Buffer.from("Remote editor fixture\n"));
    const key = ssh2.utils.parseKey(fixtureKey).getPublicSSH();
    const knownHost = {
      id: "remote-editor-fixture-key", hostname: sshOptions.hostname, port: sshOptions.port,
      keyType: "ssh-ed25519", fingerprint: rejectUntrusted.prompt.fingerprint,
      publicKey: `ssh-ed25519 ${key.toString("base64")}`, addedAt: Date.now(),
    };
    await checkRemoteEditorSftp(evaluate, eventually, remoteEditor, sshOptions, knownHost, remotePath);
    if (remoteEditorWindow) {
      await checkEditorWindow({ evaluate, request }, connectWebView, {
        name: path.posix.basename(remotePath), input: "Remote editor fixture",
        readSource: () => sftpStorage.files.get(remotePath)?.toString("utf8"),
        beforeFirstSave: async () => {
          const opened = editorTransport;
          assert(opened && sshClients.has(opened), "The remote editor used a live SSH connection");
          opened.end();
          await eventually(() => !sshClients.has(opened), Boolean, "dropped SSH transport for the detached editor");
        },
      });
      assert(editorTransport && sshClients.has(editorTransport), "The remote editor reopened the SSH connection");
    }
    if (externalEditorBridge) {
      const bridgeFile = { path: "/remote-editor-bridge.bin", contents: Buffer.from([0, 13, 10, 255, 19, 1]) };
      sftpStorage.files.set(bridgeFile.path, bridgeFile.contents);
      await checkRemoteEditorBridge(evaluate, eventually, remoteEditor, sshOptions, knownHost, bridgeFile);
      await checkRemoteEditorOsc(evaluate, eventually, remoteEditor, sshOptions);
    }
  }

  console.log("Loopback SFTP passed direct key authentication, directory listing, Unicode paths, editing, rename and delete.");
  assert.equal(sftpStorage.mtimes.get("/上传.bin"), sourceMtime, "SFTP upload preserves the source timestamp");
  assert.equal(Math.floor((await stat(destination)).mtimeMs / 1000), sourceMtime, "SFTP download preserves the source timestamp");
  console.log("SFTP streamed upload and download matched every byte and preserved source timestamps.");

  if (process.argv.includes("--external-editor")) {
    const call = (method, ...args) => evaluate(`window.netcatty[${JSON.stringify(method)}](...${JSON.stringify(args)})`);
    const key = randomUUID();
    const name = `外部编辑-${key}.txt`;
    const remotePath = `/${name}`;
    const original = Buffer.from("远端原文\r\n");
    const updated = Buffer.from("外部编辑器原子保存\r\n");
    const customRoot = path.join(profile, "external-edits");
    const custom = await call("setCustomTempDir", customRoot);
    assert.deepEqual(custom, { ok: true, path: path.join(customRoot, "TernDock") });
    assert.equal((await call("getTempDirInfo")).isCustom, true);
    const session = await call("openSftp", {
      ...sshOptions, authMethod: "key", password: undefined, privateKey: fixtureIdentity.private,
      knownHosts: [{ hostname: sshOptions.hostname, port: sshOptions.port, keyType: "ssh-ed25519", fingerprint: rejectUntrusted.prompt.fingerprint }],
    });
    await evaluate(`(() => {
      const events = [];
      const release = [window.netcatty.onFileWatchSynced(event => events.push(event)), window.netcatty.onFileWatchError(event => events.push(event))];
      window.externalEditFixture = { events, release };
      return true;
    })()`);
    try {
      sftpStorage.files.set(remotePath, original);
      const download = await call("downloadSftpToTempWithProgress", session, remotePath, name, "auto", `external-${key}`);
      assert.equal(download.cancelled, false);
      assert.deepEqual(await readFile(download.localPath), original);
      assert(download.localPath.startsWith(custom.path + path.sep));
      assert.equal((await call("registerTempFile", session, download.localPath)).success, true);
      const started = await call("startFileWatch", download.localPath, remotePath, session, "auto");
      assert.deepEqual(await call("startFileWatch", download.localPath, remotePath, session, "auto"), { watchId: started.watchId, reused: true });
      assert.equal((await call("listFileWatches")).length, 1);
      const pending = download.localPath + ".pending";
      await writeFile(pending, updated, { flag: "wx" });
      await rename(pending, download.localPath);
      const reports = await eventually(() => evaluate("window.externalEditFixture.events"), (events) => events.length > 0, "external editor save notification");
      assert.equal(reports[0].watchId, started.watchId);
      assert.equal(reports[0].bytesWritten, updated.length, reports[0].error);
      assert.deepEqual(sftpStorage.files.get(remotePath), updated);
      assert.deepEqual(await call("clearTempDir"), { deletedCount: 0, failedCount: 0 });
      assert.deepEqual(await call("stopFileWatch", started.watchId, true), { success: true });
      assert.deepEqual(await call("listFileWatches"), []);
      await eventually(() => stat(download.localPath).then(() => false, (error) => error.code === "ENOENT"), Boolean, "editor temp file retired");
      console.log("A Windows editor's atomic save uploaded the exact bytes into the real SFTP session, while Temp Directory cleanup preserved the open copy.");
    } finally {
      await call("closeSftp", session).catch(() => {});
      await call("resetCustomTempDir").catch(() => {});
      await evaluate("window.externalEditFixture.release.forEach(off => off())").catch(() => {});
      sftpStorage.files.delete(remotePath);
    }
  }

  const resumeContents = Buffer.alloc(2_560_033).map((_, index) => (index * 7) % 251);
  const resumeSource = path.join(profile, "resume-source.bin");
  const resumeDest = "/resume/paused.bin";
  await writeFile(resumeSource, resumeContents);
  const resumeSshOptions = {
    ...sshOptions,
    authMethod: "key",
    password: undefined,
    privateKey: fixtureIdentity.private,
    knownHosts: [{
      hostname: sshOptions.hostname,
      port: sshOptions.port,
      keyType: "ssh-ed25519",
      fingerprint: rejectUntrusted.prompt.fingerprint,
    }],
  };
  if (agentFixture) {
    const route = {
      identityAgent: agentFixture.template, username: "netcatty-agent-fixture",
      hostname: sshOptions.hostname, port: sshOptions.port,
    };
    const options = {
      ...resumeSshOptions, ...route, privateKey: undefined, password: undefined,
      authMethod: "key", useSshAgent: true, identitiesOnly: true, agentPublicKeys: [agentFixture.preferredKey],
    };
    assert.deepEqual(await evaluate(`window.netcatty.checkSshAgent(${JSON.stringify(route)})`),
      { running: true, startupType: "running", error: null });
    assert.equal((await evaluate(`window.netcatty.checkSshAgent(${JSON.stringify(agentFixture.path + "-missing")})`)).running, false);

    const id = await evaluate(`window.netcatty.openSftp(${JSON.stringify(options)})`);
    assert.deepEqual(agentFixture.signed, [1]);
    assert.deepEqual(agentFixture.offered, [true, true]);
    assert(agentFixture.bindings.includes(0));
    const closed = await evaluate(`window.netcatty.closeSftp(${JSON.stringify(id)})`);
    assert.equal(closed.success, true);

    const ref = path.join(profile, "agent identity.pub");
    await writeFile(ref, agentFixture.preferredKey);
    const viaFile = await evaluate(`window.netcatty.openSftp(${JSON.stringify({
      ...options, agentPublicKeys: [], identityFilePaths: [ref],
    })})`);
    assert.equal(agentFixture.signed.at(-1), 1);
    await evaluate(`window.netcatty.closeSftp(${JSON.stringify(viaFile)})`);
    const viaCygwin = await evaluate(`window.netcatty.openSftp(${JSON.stringify({
      ...options, identityAgent: agentFixture.cygwinPath,
    })})`);
    assert.equal(agentFixture.signed.at(-1), 1);
    await evaluate(`window.netcatty.closeSftp(${JSON.stringify(viaCygwin)})`);

    const offers = agentFixture.offered.length;
    const emptySelector = await evaluate(`window.netcatty.openSftp(${JSON.stringify({
      ...options, agentPublicKeys: [generateFixtureIdentity().public], identityFilePaths: [],
    })}).then(() => "", (error) => error.message)`);
    assert.match(emptySelector, /no SSH Agent identities match/i);
    assert.equal(agentFixture.offered.length, offers);

    const terminal = await evaluate(`window.netcatty.startSSHSession(${JSON.stringify({
      ...options, agentForwarding: true, sessionId: "agent-forward-fixture",
    })})`);
    assert.equal(agentFixture.forwardRequests, 1);
    const connection = agentFixture.connection;
    const borrowed = await evaluate(`window.netcatty.openSftpForSession(${JSON.stringify(terminal)})`);
    const forwardedChannel = await openFixtureAgentChannel(connection);
    assert.equal(await listThroughAgentChannel(forwardedChannel), 2);
    assert(agentFixture.bindings.includes(1));
    const forwardedClosed = new Promise((resolve) => forwardedChannel.once("close", resolve));
    await evaluate(`window.netcatty.closeSession(${JSON.stringify(terminal)})`);
    assert.equal(await Promise.race([forwardedClosed.then(() => true), delay(5000).then(() => false)]), true);
    await assert.rejects(openFixtureAgentChannel(connection), /administratively prohibited|channel open failure/i);
    assert.deepEqual(await evaluate(`window.netcatty.getSftpHomeDir(${JSON.stringify(borrowed)})`),
      { success: true, homeDir: "/" });
    await evaluate(`window.netcatty.closeSftp(${JSON.stringify(borrowed)})`);
    console.log("System SSH Agent passed named-pipe status, strict identity selection, signed login and forwarding shutdown.");
  }
  if (keyFixture) {
    const keyLogin = {
      ...resumeSshOptions, password: undefined, privateKey: undefined, username: "netcatty-encrypted-fixture",
    };
    const open = (options, terminal = false) => evaluate(`(() => {
      const api = window.netcatty;
      const requests = [];
      const rejected = [];
      const cancelled = [];
      const remove = [
        api.onPassphraseRequest((request) => requests.push(request)),
        api.onPassphraseAuthFailed((request) => rejected.push(request)),
        api.onPassphraseCancelled((request) => cancelled.push(request)),
      ];
      window.keyFixture = { requests, rejected, cancelled, stop: () => remove.forEach((off) => off()) };
      window.keyFixture.result = api[${JSON.stringify(terminal ? "startSSHSession" : "openSftp")}](${JSON.stringify({ ...keyLogin, ...options })})
        .then((id) => ({ id }), (error) => ({ error: error.message }));
    })()`);
    const activePrompt = async (index) => {
      const requests = await eventually(() => evaluate("window.keyFixture.requests"),
        (requests) => requests.length > index, "SSH key passphrase request");
      await eventually(() => evaluate('!!document.querySelector("#passphrase-input")'), Boolean,
        "original key passphrase dialog");
      return requests[index];
    };
    const submit = (value) => evaluate(`(async () => {
      const input = document.querySelector("#passphrase-input");
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, ${JSON.stringify(value)});
      input.dispatchEvent(new InputEvent("input", { bubbles: true }));
      await new Promise((resolve) => setTimeout(resolve, 0));
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true }));
    })()`);
    const keyButton = (source) => evaluate(`(() => {
      const modal = document.querySelector("#passphrase-input").closest("[role=dialog]");
      [...modal.querySelectorAll("button")].find((button) => new RegExp(${JSON.stringify(source)}).test(button.textContent.trim())).click();
    })()`);
    const finished = async (expected) => {
      const result = await evaluate("window.keyFixture.result");
      if (expected) {
        assert.match(result.error, expected);
      } else {
        assert(result.id, JSON.stringify(result).slice(0, 200));
        assert.deepEqual(await evaluate(`window.netcatty.getSftpHomeDir(${JSON.stringify(result.id)})`),
          { success: true, homeDir: "/" });
        await evaluate(`window.netcatty.closeSftp(${JSON.stringify(result.id)})`);
      }
      await evaluate("window.keyFixture.stop()");
      await eventually(() => evaluate('!!document.querySelector("#passphrase-input")'), (visible) => !visible,
        "closed key passphrase dialog");
    };

    await open({
      privateKey: keyFixture.encryptedKey.replace(/\r?\n/g, "\\n"), passphrase: "fixture-stale-passphrase",
      keyId: "fixture-encrypted", keyLabel: "Fixture encrypted key",
    });
    const initial = await activePrompt(0);
    assert.equal(initial.passphraseInvalid, true);
    assert.equal(initial.keyName, "Fixture encrypted key");
    assert.equal(await evaluate('document.querySelector("#passphrase-input").closest("[role=dialog]").querySelector("input[type=checkbox]").checked'), false);
    await submit("fixture-entered-wrong");
    const retried = await activePrompt(1);
    assert.notEqual(initial.requestId, retried.requestId);
    assert.equal(retried.passphraseInvalid, true);
    assert((await evaluate("window.keyFixture.rejected")).some((event) => event.keyIds.includes("fixture-encrypted")));
    await submit(keyFixture.phrase);
    await finished();
    assert.equal(keyFixture.signedWith.at(-1), "encrypted");

    await open({ identityFilePaths: [keyFixture.unreadablePath, keyFixture.encryptedPath, keyFixture.plainPath] });
    const skip = await activePrompt(0);
    assert.equal(skip.keyPath, keyFixture.encryptedPath);
    await keyButton("^(跳过|Skip)$");
    await finished();
    assert.equal(keyFixture.signedWith.at(-1), "plain");

    await open({ identityFilePaths: [keyFixture.encryptedPath] });
    const pending = await activePrompt(0);
    await keyButton("^(取消|Cancel)$");
    await finished(/passphrase entry cancelled/i);
    assert.equal((await evaluate(`window.netcatty.respondPassphraseSkip(${JSON.stringify(pending.requestId)})`)).success, false);

    await open({ identityFilePaths: [keyFixture.encryptedPath], sessionId: "key-boot-abort" }, true);
    const abandoned = await activePrompt(0);
    await evaluate("window.netcatty.closeSession('key-boot-abort')");
    await finished(/SSH connection cancelled/i);
    assert((await evaluate("window.keyFixture.cancelled")).some((event) => event.requestId === abandoned.requestId));

    await open({ identityFilePaths: [keyFixture.encryptedPath] });
    await activePrompt(0);
    await evaluate('document.querySelector("#passphrase-input").closest("[role=dialog]").querySelector("input[type=checkbox]").click()');
    await submit(keyFixture.phrase);
    await finished();
    await open({ identityFilePaths: [keyFixture.encryptedPath] });
    await finished();
    assert.equal((await evaluate("window.keyFixture.requests")).length, 1);
    assert.equal(keyFixture.signedWith.at(-1), "encrypted");

    await open({
      username: "netcatty-certificate-fixture", authMethod: "certificate",
      privateKey: fixtureIdentity.private, certificate: keyFixture.certificate,
    });
    await finished();
    assert.equal(keyFixture.signedWith.at(-1), "certificate");

    await open({
      username: "netcatty-certificate-fixture", authMethod: "certificate",
      identityFilePaths: [keyFixture.plainPath],
    });
    await finished();
    assert.equal(keyFixture.signedWith.at(-1), "certificate");

    const signedBefore = keyFixture.signedWith.length;
    await open({
      username: "netcatty-certificate-fixture", authMethod: "certificate",
      privateKey: keyFixture.encryptedKey, passphrase: keyFixture.phrase, certificate: keyFixture.certificate,
    });
    await finished(/certificate does not match the selected private key/i);
    assert.equal(keyFixture.signedWith.length, signedBefore);
    console.log("Original passphrase dialog passed stale and wrong answers, retry, skip and cancel. Signed OpenSSH certificates worked with inline and referenced identities.");
  }
  if (process.argv.includes("--keyboard-auth")) {
    const start = (username, options = {}) => evaluate(`(() => {
      const api = window.netcatty;
      const id = ${JSON.stringify("keyboard-" + username)};
      const requests = [];
      const stop = api.onKeyboardInteractive((request) => {
        if (request.sessionId === id) requests.push(request);
      });
      window.keyboardFixture = { requests, stop };
      window.keyboardFixture.result = api.openSftp(${JSON.stringify({
        ...resumeSshOptions, authMethod: "password", privateKey: undefined,
        username, sessionId: "keyboard-" + username, ...options,
      })}).then((id) => ({ id }), (error) => ({ error: error.message }));
    })()`);
    const awaitPrompt = async (index, label) => {
      const requests = await eventually(
        () => evaluate("window.keyboardFixture.requests"), (requests) => requests.length > index,
        "SSH keyboard prompt " + label,
      );
      await eventually(() => evaluate(`(() => {
        const input = document.querySelector("#ki-prompt-0");
        const label = input?.closest('[role=dialog]')?.querySelector('label[for="ki-prompt-0"]');
        return Boolean(input && label?.textContent.trim() === ${JSON.stringify(label)});
      })()`), Boolean, "original SSH authentication dialog " + label);
      return requests[index];
    };
    const submit = (answer) => evaluate(`(() => {
      const input = document.querySelector("#ki-prompt-0");
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(input, ${JSON.stringify(answer)});
      input.dispatchEvent(new InputEvent("input", { bubbles: true }));
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true }));
    })()`);
    const complete = async () => {
      const result = await evaluate("window.keyboardFixture.result");
      assert(result.id, JSON.stringify(result));
      await evaluate(`window.netcatty.closeSftp(${JSON.stringify(result.id)})`);
      await evaluate("window.keyboardFixture.stop()");
      await eventually(() => evaluate('!!document.querySelector("#ki-prompt-0")'), (visible) => !visible,
        "authentication dialog closed");
    };

    await start("mfa-first", { requiresMfa: true, password: "fixture-login" });
    const verification = await awaitPrompt(0, "Verification code");
    assert.equal(verification.scope, "external");
    assert.equal(verification.savedPassword, null);
    assert.equal(verification.allowSavePassword, false);
    const malformed = await evaluate(`window.netcatty.respondKeyboardInteractive(${JSON.stringify(verification.requestId)}, [])`);
    assert.equal(malformed.success, false);
    await submit("fixture-code");
    await complete();
    assert.deepEqual(keyboardMethods.get("mfa-first"), ["none", "keyboard-interactive"]);

    await start("mfa-partial", { password: "fixture-login" });
    const secondary = await awaitPrompt(0, "Password");
    assert.equal(secondary.savedPassword, null);
    assert.equal(secondary.allowSavePassword, false);
    await submit("fixture-second");
    const third = await awaitPrompt(1, "Secondary code");
    assert.equal(third.savedPassword, null);
    assert.equal(third.allowSavePassword, false);
    await submit("fixture-third");
    await complete();
    assert.deepEqual(keyboardMethods.get("mfa-partial"), ["none", "password", "keyboard-interactive", "keyboard-interactive"]);

    await start("mfa-retry", { password: "fixture-old-password" });
    const retry = await awaitPrompt(0, "Password");
    assert.equal(retry.savedPassword, null);
    assert.equal(retry.allowSavePassword, true);
    await submit("fixture-new-password");
    await complete();

    await start("mfa-withdrawn", { password: "fixture-login" });
    const redial = await awaitPrompt(0, "Verification code");
    assert.equal(redial.savedPassword, null);
    await submit("fixture-reconnected");
    await complete();
    assert.deepEqual(keyboardMethods.get("mfa-withdrawn"), ["none", "password", "none", "keyboard-interactive"]);

    await start("mfa-totp", { totp: { uri: fixtureTotp } });
    await complete();
    assert.deepEqual(await evaluate("window.keyboardFixture.requests"), []);
    const authenticatedTerminal = await evaluate(`window.netcatty.startSSHSession(${JSON.stringify({
      ...resumeSshOptions, username: "mfa-totp", authMethod: "password", privateKey: undefined,
      totp: { uri: fixtureTotp }, sessionId: "mfa-reusable-terminal",
    })})`);
    const previousAttempts = authenticationAttempts;
    const borrowedSftp = await evaluate(`window.netcatty.openSftpForSession(${JSON.stringify(authenticatedTerminal)})`);
    assert.equal(authenticationAttempts, previousAttempts);
    await evaluate(`window.netcatty.closeSession(${JSON.stringify(authenticatedTerminal)})`);
    assert.deepEqual(await evaluate(`window.netcatty.getSftpHomeDir(${JSON.stringify(borrowedSftp)})`),
      { success: true, homeDir: "/" });
    await evaluate(`window.netcatty.closeSftp(${JSON.stringify(borrowedSftp)})`);

    await start("mfa-cancel");
    const abort = await awaitPrompt(0, "Cancellation code");
    await evaluate(`(() => {
      const dialog = document.querySelector("#ki-prompt-0").closest("[role=dialog]");
      [...dialog.querySelectorAll("button")].find((button) => /^(取消|Cancel)$/.test(button.textContent.trim())).click();
    })()`);
    assert.match((await evaluate("window.keyboardFixture.result")).error, /authentication cancelled/i);
    assert.equal((await evaluate(`window.netcatty.respondKeyboardInteractive(${JSON.stringify(abort.requestId)}, ["fixture-unused"])`)).success, false);
    await evaluate("window.keyboardFixture.stop()");
    await eventually(() => evaluate('!!document.querySelector("#ki-prompt-0")'), (visible) => !visible,
      "cancelled authentication dialog closed");
    console.log("Original authentication dialog passed MFA-first, consecutive factors, saved-password correction, TOTP and cancellation.");
  }
  if (remoteArchives) {
    const id = await evaluate(`window.netcatty.openSftp(${JSON.stringify(resumeSshOptions)})`);
    try {
      for (const [index, options] of remoteArchives.creates.entries()) {
        const create = (options) =>
          evaluate(`window.netcatty.createSftpArchive(${JSON.stringify(id)}, ${JSON.stringify(options)})`);
        assert.deepEqual(await create(options), { success: true });
        const conflict = await create(options);
        assert.equal(conflict.success, false);
        assert.equal(conflict.code, "EEXIST");
        if (index === 0) {
          assert.deepEqual(await create({ ...options, overwrite: true }), { success: true });
        }
        const { folder, path: remote, archiveName } = remoteArchives.extracts[index];
        await mkdir(folder);
        await copyFile(path.join(remoteArchives.remoteWorkspace, archiveName), path.join(folder, archiveName));
        assert.deepEqual(await evaluate(
          `window.netcatty.extractSftpArchive(${JSON.stringify(id)}, ${JSON.stringify(remote)})`,
        ), { success: true });
        assert.deepEqual(await readFile(path.join(folder, remoteArchives.member, "readme.txt")), archiveContents);
        assert((await stat(path.join(folder, remoteArchives.member, "empty"))).isDirectory());
      }
      const localDirectory = path.join(profile, "packed-download");
      await mkdir(localDirectory);
      const remoteDirectory = remoteArchives.creates[0].directory;
      const request = {
        transferId: "packed-fixture",
        sftpId: id,
        remoteDirectory,
        names: [remoteArchives.member],
        localDirectory,
        encoding: "utf-8",
      };
      const target = path.join(localDirectory, remoteArchives.member);
      const result = await evaluate(`(async () => {
        const api = window.netcatty;
        const options = ${JSON.stringify(request)};
        const events = [];
        const unsubscribe = await window.__TAURI__.event.listen("netcatty:transfer:global", ({ payload }) => {
          if (payload.transferId === options.transferId) events.push(payload.type);
        });
        const registration = await api.registerPackedDownload({
          transferId: options.transferId,
          fileName: options.names[0],
          sourcePath: options.remoteDirectory + "/" + options.names[0],
          targetPath: ${JSON.stringify(target)},
          packedTargetPaths: [${JSON.stringify(target)}],
        });
        const queued = await api.listActivePackedDownloads();
        const progress = [];
        const completed = await api.downloadPackedSftp(options, (event) => progress.push(event));
        const after = await api.listActivePackedDownloads();
        await new Promise((resolve) => setTimeout(resolve, 100));
        unsubscribe();
        return { registration, queued, progress, completed, after, events };
      })()`);
      assert.equal(result.registration.success, true);
      assert(result.queued.some((row) => row.transferId === request.transferId && row.type === "queued"));
      assert.deepEqual(result.completed, { status: "completed" }, JSON.stringify(result.progress));
      assert(result.progress.some((event) => event.phase === "extracting" && event.bytes > 0));
      for (const event of ["queued", "started", "progress", "completed"]) assert(result.events.includes(event));
      assert(!result.after.some((row) => row.transferId === request.transferId));
      assert.deepEqual(await readFile(path.join(target, "readme.txt")), archiveContents);
      assert((await stat(path.join(target, "empty"))).isDirectory());
      assert.deepEqual(await evaluate(
        `window.netcatty.downloadPackedSftp(${JSON.stringify({ ...request, transferId: "packed-conflict" })})`,
      ), { status: "fallback", reason: "conflict" });
      assert.deepEqual(await readFile(path.join(target, "readme.txt")), archiveContents);
      const cancelled = { ...request, transferId: "packed-cancel", names: [remoteArchives.packedMember] };
      await evaluate(`(() => {
        const api = window.netcatty;
        const options = ${JSON.stringify(cancelled)};
        window.packedProgress = [];
        window.packedFinished = api.downloadPackedSftp(options, (event) => window.packedProgress.push(event));
      })()`);
      await eventually(
        () => remoteArchives.cancelStarted && evaluate("window.packedProgress"), (events) =>
          events && events.some((event) => event.phase === "receiving"),
        "packed download receive phase",
      );
      await evaluate("window.netcatty.cancelPackedSftp('packed-cancel')");
      assert.deepEqual(await evaluate("window.packedFinished"), { status: "cancelled" });
      assert.deepEqual(await readdir(localDirectory), [remoteArchives.member]);

      const compressed = remoteArchives.compressed.get("compressed-ok");
      const cancelledUpload = remoteArchives.compressed.get("compressed-cancel");
      const corrupt = remoteArchives.compressed.get("compressed-invalid");
      const startCompression = (job) => evaluate(`(async () => {
        const options = ${JSON.stringify({ ...job.options, sftpId: id })};
        const events = [];
        const unsubscribe = await window.__TAURI__.event.listen("netcatty:transfer:global", ({ payload }) => {
          if (payload.transferId === options.compressionId) events.push(payload);
        });
        window.compressedUpload = { events };
        window.compressedUpload.result = window.netcatty.startCompressedUpload(options).finally(() => {
          setTimeout(unsubscribe, 200);
        });
      })()`);
      const waitCompressionEvent = (type, phase, epoch) => eventually(
        () => evaluate("window.compressedUpload.events"),
        (events) => events.some((event) => event.type === type && event.phase === phase &&
          (epoch === undefined || event.lifecycleEpoch === epoch)),
        "compressed upload " + phase + " " + type,
      );
      const holdArchive = (job) => {
        const writes = [];
        sftpStorage.holdWrites.set(job.archivePath, writes);
        return {
          wait: () => eventually(() => writes.length, (count) => count > 0, "compressed archive SFTP write"),
          release: () => {
            sftpStorage.holdWrites.delete(job.archivePath);
            writes.forEach((acknowledge) => acknowledge());
          },
        };
      };
      assert.deepEqual(await evaluate(`window.netcatty.checkCompressedUploadSupport(${JSON.stringify(id)})`), {
        supported: true, localTar: true, remoteTar: true,
      });
      const firstUpload = holdArchive(compressed);
      await startCompression(compressed);
      await firstUpload.wait();
      await evaluate("void (window.compressedUpload.pause = window.netcatty.pauseCompressedUpload('compressed-ok'))");
      await waitCompressionEvent("pausing", "uploading");
      firstUpload.release();
      const paused = await evaluate("window.compressedUpload.pause");
      assert.equal(paused.success, true);
      assert.equal(paused.deferred, false);
      assert.equal(await readFile(path.join(remoteArchives.installed, "replace.txt"), "utf8"), "previous");
      assert.equal((await evaluate("window.netcatty.resumeCompressedUpload('compressed-ok')")).success, true);
      await eventually(() => compressed.allowExtraction, Boolean, "remote compressed archive extraction");
      const deferred = await evaluate("window.netcatty.pauseCompressedUpload('compressed-ok')");
      assert.equal(deferred.success, true);
      assert.equal(deferred.deferred, true);
      compressed.allowExtraction();
      await waitCompressionEvent("paused", "extracting", deferred.lifecycleEpoch);
      assert.equal(await readFile(path.join(remoteArchives.installed, "replace.txt"), "utf8"), "replacement");
      assert.equal((await evaluate("window.netcatty.resumeCompressedUpload('compressed-ok')")).success, true);
      assert.deepEqual(await evaluate("window.compressedUpload.result"), { compressionId: "compressed-ok", success: true });
      await waitCompressionEvent("completed", "extracting");
      assert.deepEqual(await readFile(path.join(remoteArchives.installed, "nested", "新增.txt")), archiveContents);
      assert((await stat(path.join(remoteArchives.installed, "nested", "empty"))).isDirectory());
      assert.deepEqual((await readdir(remoteArchives.installed)).sort(), ["keep.txt", "nested", "replace.txt"]);
      assert.equal(await readFile(path.join(remoteArchives.installed, "keep.txt"), "utf8"), "preserved");

      const interrupted = holdArchive(cancelledUpload);
      await startCompression(cancelledUpload);
      await interrupted.wait();
      assert.equal((await evaluate("window.netcatty.cancelCompressedUpload('compressed-cancel')")).success, true);
      interrupted.release();
      assert.equal((await evaluate("window.compressedUpload.result")).cancelled, true);
      assert(!sftpStorage.files.has(cancelledUpload.archivePath));
      assert(!cancelledUpload.allowExtraction);

      await startCompression(corrupt);
      assert.match((await evaluate("window.compressedUpload.result")).error, /remote command exited/i);
      assert(!sftpStorage.files.has(corrupt.archivePath));
      assert(!sftpStorage.files.has(compressed.archivePath));
      assert.deepEqual(await readdir(remoteArchives.uploadDirectory), [compressed.options.folderName]);
      assert.deepEqual(await readFile(path.join(remoteArchives.installed, "nested", "新增.txt")), archiveContents);

      const scp = remoteArchives.scp;
      const scpOptions = {
        ...resumeSshOptions, username: "netcatty-scp-fixture", authMethod: "password", password: "fixture-password",
      };
      const scpOpen = (protocol) => evaluate(
        `window.netcatty.openSftp(${JSON.stringify({ ...scpOptions, fileProtocol: protocol })})`,
      );
      const denied = scp.sftpRequests;
      const forcedSftpError = await evaluate(`window.netcatty.openSftp(${JSON.stringify({ ...scpOptions, fileProtocol: "sftp" })})
        .then(() => "", (error) => error.message)`);
      assert.match(forcedSftpError, /refused the SFTP subsystem/);
      assert.equal(scp.sftpRequests, denied + 1);
      const forced = await scpOpen("scp");
      assert.equal(scp.sftpRequests, denied + 1);
      try {
        const result = await evaluate(`(async () => {
          const api = window.netcatty;
          const id = ${JSON.stringify(forced)};
          const path = ${JSON.stringify(scp.read)};
          return {
            home: await api.getSftpHomeDir(id),
            entries: await api.listSftp(id, ${JSON.stringify(scp.remote)}),
            attrs: await api.statSftp(id, path),
            bytes: [...new Uint8Array(await api.readSftpBinary(id, path))],
          };
        })()`);
        assert.deepEqual(result.home, { success: true, homeDir: scp.remote });
        assert.equal(result.entries[0].name, path.posix.basename(scp.read));
        assert.equal(result.attrs.size, archiveContents.length);
        assert.deepEqual(Buffer.from(result.bytes), archiveContents);
        if (aiScopedReads) {
          const chat = "catty-scoped-scp-fixture";
          const scope = [{ sessionId: forced, protocol: "sftp", connected: true }];
          try {
            assert.equal((await evaluate(`netcatty.aiMcpUpdateSessions(${JSON.stringify(scope)}, ${JSON.stringify(chat)})`)).ok, true);
            const call = (name, params) => evaluate(`netcatty.aiCapability(${JSON.stringify("netcatty/sftp/" + name)},
              ${JSON.stringify({ sessionId: forced, ...params })}, ${JSON.stringify(chat)})`);
            assert.deepEqual(await call("home"), { ok: true, homeDir: scp.remote });
            assert.equal((await call("stat", { path: scp.read })).stat.size, archiveContents.length);
            assert.equal(scp.sftpRequests, denied + 1, "the scoped operation honored the selected SCP backend");
          } finally {
            await evaluate(`netcatty.aiPrivacyClearSession(${JSON.stringify(chat)})`);
          }
        }
      } finally {
        await evaluate(`window.netcatty.closeSftp(${JSON.stringify(forced)})`);
      }
      const scpId = await scpOpen("auto");
      assert.equal(scp.sftpRequests, denied + 2);
      const transfer = (options) => evaluate(`window.netcatty.startStreamTransfer(${JSON.stringify(options)})`);
      const localUpload = path.join(profile, "scp-source.bin");
      const localDownload = path.join(profile, "scp-restored.bin");
      const binaryContents = Buffer.concat([archiveContents, Buffer.from([0, 1, 2, 255])]);
      await writeFile(localUpload, binaryContents);
      await utimes(localUpload, sourceMtime, sourceMtime);
      await writeFile(localDownload, "previous local copy");
      try {
        assert.equal(await evaluate(`window.netcatty.writeSftp(${JSON.stringify(scpId)}, ${JSON.stringify(scp.edited)}, 'new text\\r\\n')`), true);
        assert.equal(await readFile(path.join(scp.directory, "edited.txt"), "utf8"), "new text\n");
        assert.deepEqual(await transfer({
          transferId: "scp-upload", sourceType: "local", targetType: "sftp", sourcePath: localUpload,
          targetPath: scp.upload, targetSftpId: scpId, resumable: true,
        }), { transferId: "scp-upload", totalBytes: binaryContents.length });
        assert.deepEqual(await readFile(path.join(scp.directory, "uploaded.bin")), binaryContents);
        assert.equal(Math.floor((await stat(path.join(scp.directory, "uploaded.bin"))).mtimeMs / 1000), sourceMtime);
        assert.deepEqual(await transfer({
          transferId: "scp-download", sourceType: "sftp", targetType: "local", sourcePath: scp.upload,
          sourceSftpId: scpId, targetPath: localDownload, resumable: true,
        }), { transferId: "scp-download", totalBytes: binaryContents.length });
        assert.deepEqual(await readFile(localDownload), binaryContents);
        assert.equal(Math.floor((await stat(localDownload)).mtimeMs / 1000), sourceMtime);
        const cancelDownload = {
          transferId: "scp-interrupted", sourceType: "sftp", targetType: "local", sourcePath: scp.cancelling,
          sourceSftpId: scpId, targetPath: localDownload, resumable: true,
        };
        await evaluate(`void (window.scpInterrupted = window.netcatty.startStreamTransfer(${JSON.stringify(cancelDownload)}))`);
        await eventually(() => scp.downloadOpened, Boolean, "SCP download to reach its data phase");
        assert.equal((await evaluate("window.netcatty.pauseTransfer('scp-interrupted')")).success, false);
        assert.equal((await evaluate("window.netcatty.cancelTransfer('scp-interrupted')")).success, true);
        assert.equal((await evaluate("window.scpInterrupted")).cancelled, true);
        assert.deepEqual(await readFile(localDownload), binaryContents);
        assert.deepEqual(await transfer({
          transferId: "scp-to-sftp", sourceType: "sftp", targetType: "sftp", sourcePath: scp.upload,
          sourceSftpId: scpId, targetSftpId: id, targetPath: "/scp-passed.bin",
        }), { transferId: "scp-to-sftp", totalBytes: binaryContents.length });
        assert.deepEqual(sftpStorage.files.get("/scp-passed.bin"), binaryContents);
        assert.equal(sftpStorage.mtimes.get("/scp-passed.bin"), sourceMtime);
        assert.deepEqual(await transfer({
          transferId: "sftp-to-scp", sourceType: "sftp", targetType: "sftp", sourcePath: "/scp-passed.bin",
          sourceSftpId: id, targetSftpId: scpId, targetPath: scp.relay,
        }), { transferId: "sftp-to-scp", totalBytes: binaryContents.length });
        assert.deepEqual(await evaluate(`(async () => {
          const api = window.netcatty;
          const id = ${JSON.stringify(scpId)};
          const renamed = ${JSON.stringify(scp.renamed)};
          const folder = ${JSON.stringify(scp.folder)};
          return [
            await api.renameSftp(id, ${JSON.stringify(scp.relay)}, renamed),
            await api.chmodSftp(id, renamed, '640'),
            await api.mkdirSftp(id, folder),
            await api.deleteSftp(id, folder, 'utf-8', 'directory'),
          ];
        })()`), [true, true, true, true]);
        assert.deepEqual(await readFile(path.join(scp.directory, "renamed.bin")), binaryContents);
        assert.equal(Math.floor((await stat(path.join(scp.directory, "renamed.bin"))).mtimeMs / 1000), sourceMtime);
        assert.deepEqual(await evaluate(`window.netcatty.checkCompressedUploadSupport(${JSON.stringify(scpId)})`), {
          supported: true, localTar: true, remoteTar: true,
        });
        assert.deepEqual(await evaluate(
          `window.netcatty.startCompressedUpload(${JSON.stringify({ ...scp.compression, sftpId: scpId })})`,
        ), { compressionId: "scp-compressed", success: true });
        const unpacked = path.join(scp.directory, scp.compression.folderName, "nested");
        assert.deepEqual(await readFile(path.join(unpacked, "新增.txt")), archiveContents);
        assert((await stat(path.join(unpacked, "empty"))).isDirectory());
        assert((await readdir(scp.directory)).every((name) => !name.endsWith(".scp-part")));
      } finally {
        await evaluate(`window.netcatty.closeSftp(${JSON.stringify(scpId)})`);
      }
      const term = await evaluate(`window.netcatty.startSSHSession(${JSON.stringify(scpOptions)})`);
      const systemAuth = authenticationAttempts;
      try {
        const opened = await evaluate(`window.netcatty.openSftpForSession(${JSON.stringify(term)}, { fileProtocol: "auto" })`);
        assert.equal(authenticationAttempts, systemAuth);
        await evaluate(`window.netcatty.closeSession(${JSON.stringify(term)})`);
        assert.deepEqual(await evaluate(`window.netcatty.getSftpHomeDir(${JSON.stringify(opened)})`),
          { success: true, homeDir: scp.remote });
        await evaluate(`window.netcatty.closeSftp(${JSON.stringify(opened)})`);
      } finally {
        await evaluate(`window.netcatty.closeSession(${JSON.stringify(term)})`).catch(() => {});
      }
    } finally {
      await evaluate(`window.netcatty.closeSftp(${JSON.stringify(id)})`);
    }
    console.log("Remote archive creation and extraction used validated SSH commands, preserved directory contents and confirmed overwrite conflicts.");
    console.log("Packed SFTP download verified UTF-8 files, empty directories, transfer events, conflict fallback and cancellation.");
    console.log("Compressed SFTP upload used the original merge command and passed upload pause, deferred extraction pause, cancellation and failed archive rollback.");
    console.log("SCP passed forced mode, automatic fallback, file metadata and editing, byte-exact upload/download and mixed SCP/SFTP copies.");
  }
  await evaluate(`(async () => {
    const api = window.netcatty;
    const id = await api.openSftp(${JSON.stringify(resumeSshOptions)});
    await api.mkdirSftp(id, "/resume");
    const events = [];
    const unsubscribe = api.onGlobalSftpTransferEvent((event) => events.push(event));
    window.resumeFixture = {
      id, events, unsubscribe,
      options: {
        sourceType: "local", targetType: "sftp", sourcePath: ${JSON.stringify(resumeSource)},
        transferId: "pause-fixture", targetPath: ${JSON.stringify(resumeDest)},
        targetSftpId: id, resumable: true, lifecycleEpoch: 7,
      },
    };
    window.resumeFixture.running = api.startStreamTransfer(window.resumeFixture.options);
  })()`);
  const readResumeEvents = () => evaluate("window.resumeFixture.events");
  await eventually(readResumeEvents, (events) => events.some((event) =>
    event.transferId === "pause-fixture" && event.type === "progress" && event.checkpointBytes > 0
  ), "resumable upload checkpoint");
  const paused = await evaluate("window.netcatty.pauseTransfer('pause-fixture')");
  assert.equal(paused.success, true, paused.reason);
  assert.equal(paused.lifecycleEpoch, 8);
  assert(paused.checkpointBytes > 0 && paused.checkpointBytes < resumeContents.length);
  assert.match(paused.sourceFingerprint, new RegExp(`^sha256:p${paused.checkpointBytes}:[0-9a-f]{64}$`));
  const temporaryResumeFile = () =>
    [...sftpStorage.files].find(([name]) => name.startsWith("/resume/.netcatty-"));
  assert.equal(temporaryResumeFile()?.[1].length, paused.checkpointBytes);
  await delay(260);
  assert.equal(temporaryResumeFile()?.[1].length, paused.checkpointBytes);
  assert.equal(sftpStorage.files.has(resumeDest), false);
  const resumed = await evaluate("window.netcatty.resumeTransfer('pause-fixture')");
  assert.deepEqual(resumed, { success: true, lifecycleEpoch: 9 });
  assert.deepEqual(await evaluate("window.resumeFixture.running"), {
    transferId: "pause-fixture", totalBytes: resumeContents.length,
  });
  assert.deepEqual(sftpStorage.files.get(resumeDest), resumeContents);
  assert.equal(temporaryResumeFile(), undefined);

  const recoveredDest = "/resume/recovered.bin";
  const recoveryOptions = await evaluate(`({
    ...window.resumeFixture.options, transferId: "recover-fixture", targetPath: ${JSON.stringify(recoveredDest)},
  })`);
  await evaluate(`(() => { window.resumeFixture.interrupted = window.netcatty.startStreamTransfer(
    ${JSON.stringify(recoveryOptions)},
  ); })()`);
  await eventually(readResumeEvents, (events) => events.some((event) =>
    event.transferId === "recover-fixture" && event.type === "progress" && event.checkpointBytes > 0
  ), "upload's first checkpoint before interruption");
  sftpStorage.resumeFailureAfter = 0;
  const interrupted = await evaluate("window.resumeFixture.interrupted");
  assert.match(interrupted.error, /Temporary test write failure/);
  assert(interrupted.checkpointBytes > 0 && interrupted.checkpointBytes < resumeContents.length);
  const failure = await eventually(readResumeEvents, (events) => events.some((event) =>
    event.transferId === "recover-fixture" && event.type === "failed"
  ), "failed upload checkpoint").then((events) => events.find((event) => event.transferId === "recover-fixture" && event.type === "failed"));
  const [stagePath, stageBytes] = temporaryResumeFile();
  assert(stageBytes.length >= interrupted.checkpointBytes);
  assert(stageBytes.subarray(0, interrupted.checkpointBytes).equals(resumeContents.subarray(0, interrupted.checkpointBytes)));
  assert.equal(sftpStorage.files.has(recoveredDest), false);
  const newSftpId = await evaluate(`(async () => {
    const api = window.netcatty;
    await api.closeSftp(window.resumeFixture.id);
    return await api.openSftp(${JSON.stringify(resumeSshOptions)});
  })()`);
  assert.notEqual(newSftpId, recoveryOptions.targetSftpId);
  sftpStorage.resumeFailureAfter = undefined;
  const resumedOptions = {
    ...recoveryOptions, targetSftpId: newSftpId, checkpointBytes: interrupted.checkpointBytes,
    sourceFingerprint: failure.sourceFingerprint, lifecycleEpoch: failure.lifecycleEpoch + 1,
  };
  const mixed = Buffer.from(stageBytes);
  mixed[0] ^= 255;
  sftpStorage.files.set(stagePath, mixed);
  const refused = await evaluate(`window.netcatty.startStreamTransfer(${JSON.stringify(resumedOptions)})`);
  assert.match(refused.error, /checkpoint does not match the source/);
  assert.equal(sftpStorage.files.has(recoveredDest), false);
  sftpStorage.files.set(stagePath, stageBytes);
  sftpStorage.resumeWrites.length = 0;
  const completedResume = await evaluate(`window.netcatty.startStreamTransfer(${JSON.stringify(resumedOptions)})`);
  assert.deepEqual(completedResume, { transferId: "recover-fixture", totalBytes: resumeContents.length });
  assert.equal(sftpStorage.resumeWrites[0], interrupted.checkpointBytes);
  assert.deepEqual(sftpStorage.files.get(recoveredDest), resumeContents);
  assert.equal(temporaryResumeFile(), undefined);
  console.log("SFTP paused at a durable offset, accepted a clean checkpoint across connections and refused a corrupted staging file.");

  const snapshotPath = "/resume/growing.log";
  const snapshotTarget = path.join(profile, "远端日志.log");
  const emptySnapshotTarget = path.join(profile, "空快照.log");
  const snapshotTransfer = {
    transferId: "download-snapshot", sourceType: "sftp", targetType: "local",
    sourcePath: snapshotPath, targetPath: snapshotTarget, sourceSftpId: newSftpId,
    totalBytes: resumeContents.length, resumable: true,
  };
  const download = (options) => evaluate(`netcatty.startStreamTransfer(${JSON.stringify(options)})`);
  const grown = Buffer.concat([resumeContents, Buffer.from("new log tail\n")]);
  const oldFingerprint = (bytes) => `sha256:${createHash("sha256").update(bytes).digest("hex")}`;
  await writeFile(snapshotTarget, "prior download");
  sftpStorage.files.set(snapshotPath, resumeContents);
  sftpStorage.downloadProbe = { name: snapshotPath, opens: 0, failAt: 320 * 1024 };
  const interruptedDownload = await download(snapshotTransfer);
  assert.match(interruptedDownload.error, /Temporary test read failure|failure/i);
  assert(interruptedDownload.checkpointBytes > 0 && interruptedDownload.checkpointBytes < resumeContents.length);
  assert.equal(await readFile(snapshotTarget, "utf8"), "prior download");

  sftpStorage.files.set(snapshotPath, grown);
  sftpStorage.downloadProbe = { name: snapshotPath, opens: 0 };
  const recoveredDownloadId = await evaluate(`netcatty.openSftp(${JSON.stringify(resumeSshOptions)})`);
  try {
    const eventStart = (await readResumeEvents()).length;
    assert.deepEqual(await download({
      ...snapshotTransfer, sourceSftpId: recoveredDownloadId, checkpointBytes: interruptedDownload.checkpointBytes,
      sourceFingerprint: oldFingerprint(resumeContents),
    }), { transferId: snapshotTransfer.transferId, totalBytes: resumeContents.length });
    const resumedProgress = await eventually(readResumeEvents, (events) => events.slice(eventStart).some((event) =>
      event.transferId === snapshotTransfer.transferId && event.type === "progress"
    ), "download resume progress");
    assert.equal(resumedProgress.slice(eventStart).find((event) =>
      event.transferId === snapshotTransfer.transferId && event.type === "progress"
    ).checkpointBytes, interruptedDownload.checkpointBytes);
    assert.deepEqual(await readFile(snapshotTarget), resumeContents);

    assert.deepEqual(await download({
      ...snapshotTransfer, transferId: "legacy-full-download-snapshot", sourceSftpId: recoveredDownloadId,
      sourceFingerprint: oldFingerprint(grown),
    }), { transferId: "legacy-full-download-snapshot", totalBytes: resumeContents.length });
    assert.deepEqual(await readFile(snapshotTarget), resumeContents);

    sftpStorage.downloadProbe.opens = 0;
    assert.deepEqual(await download({
      ...snapshotTransfer, transferId: "empty-download-snapshot", sourceSftpId: recoveredDownloadId,
      targetPath: emptySnapshotTarget, totalBytes: 0, sourceFingerprint: oldFingerprint(Buffer.alloc(0)),
    }), { transferId: "empty-download-snapshot", totalBytes: 0 });
    assert.equal(sftpStorage.downloadProbe.opens, 0);
    assert.equal((await stat(emptySnapshotTarget)).size, 0);

    sftpStorage.files.set(snapshotPath, resumeContents);
    sftpStorage.downloadProbe.afterRead = () => {
      const rewritten = Buffer.from(grown);
      rewritten[0] ^= 255;
      sftpStorage.files.set(snapshotPath, rewritten);
      sftpStorage.downloadProbe.afterRead = undefined;
    };
    const changed = await download({
      ...snapshotTransfer, transferId: "rewritten-download-snapshot", sourceSftpId: recoveredDownloadId, resumable: false,
    });
    assert.match(changed.error, /source changed/);
    assert.deepEqual(await readFile(snapshotTarget), resumeContents);
  } finally {
    sftpStorage.downloadProbe = undefined;
    await evaluate(`netcatty.closeSftp(${JSON.stringify(recoveredDownloadId)})`);
  }
  console.log("SFTP resumed a bounded download across connections, kept an empty snapshot empty, and preserved the destination after a remote rewrite.");

  if (sftpRelay) {
    const { checkSftpRelay } = await import("./check-sftp-relay.mjs");
    relayRestart = await checkSftpRelay({
      evaluate, eventually, profile, sourceId: newSftpId, sourceStorage: sftpStorage,
      source: resumeSshOptions, hostKey: fixtureKey, contents: resumeContents, serveFiles: serveFixtureFiles,
      restart: process.argv.includes("--restart-resume"),
    });
  }

  let restartTransfer;
  if (process.argv.includes("--restart-resume")) {
    const restartOptions = {
      ...recoveryOptions, targetSftpId: newSftpId, transferId: "restart-fixture",
      targetPath: "/resume/restart.bin",
    };
    await evaluate(`(() => { window.resumeFixture.restarting = window.netcatty.startStreamTransfer(
      ${JSON.stringify(restartOptions)},
    ); })()`);
    await eventually(readResumeEvents, (events) => events.some((event) =>
      event.transferId === "restart-fixture" && event.type === "progress" && event.checkpointBytes > 0
    ), "checkpoint before closing the application");
    const beforeRestart = await evaluate("window.netcatty.pauseTransfer('restart-fixture')");
    assert.equal(beforeRestart.success, true, beforeRestart.reason);
    assert(beforeRestart.checkpointBytes > 0 && beforeRestart.checkpointBytes < resumeContents.length);
    restartTransfer = {
      ...restartOptions, checkpointBytes: beforeRestart.checkpointBytes,
      sourceFingerprint: beforeRestart.sourceFingerprint, lifecycleEpoch: beforeRestart.lifecycleEpoch + 1,
    };
  } else {
    await evaluate(`(async () => {
      window.resumeFixture.unsubscribe();
      await window.netcatty.closeSftp(${JSON.stringify(newSftpId)});
    })()`);
  }

  if (process.argv.includes("--stream-handoff")) {
    await checkStreamHandoffs({ request, evaluate }, connectWebView);
  }
  const shutdownMarker = path.join(profile, "session-log-finalized.txt");
  await evaluate(`(() => {
    const api = window.netcatty;
    api.onFinalizeSessionLogs(async () => {
      await new Promise((resolve) => setTimeout(resolve, 150));
      await api.writeLocalFile(
        ${JSON.stringify(shutdownMarker)}, new TextEncoder().encode("最终记录已保存").buffer,
      );
    });
  })()`);
  if (movedFixture) {
    await evaluate("window.netcatty.setCloseToTray(false)");
    await closeHomeWithMovedTerminal({ evaluate, socket: webview }, connectWebView, profile, uiShellPid, movedFixture);
  } else {
    void evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
  }
  const exit = await Promise.race([ended, delay(6000).then(() => null)]);
  if (!exit && process.argv.includes("--tray-lifecycle")) {
    const pages = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1000) })
      .then(response => response.json()).catch(() => []);
    const logsFlushed = await stat(shutdownMarker).then(() => true, () => false);
    console.error("Window shutdown state", { logsFlushed, remainingPages: pages.map(page => page.title) });
  }
  assert.deepEqual(exit, { code: 0, signal: null });
  if (remoteEditor?.discoveryPath) {
    await assert.rejects(stat(remoteEditor.discoveryPath), { code: "ENOENT" });
  }
  assert.throws(() => process.kill(uiShellPid, 0), { code: "ESRCH" });
  assert.equal(await readFile(shutdownMarker, "utf8"), "最终记录已保存");
  console.log("Desktop waited for the session log finalizer, then closed and terminated the local shell.");
  if (restartTransfer) {
    assert.equal(temporaryResumeFile()?.[1].length, restartTransfer.checkpointBytes);
    restartedApp = spawn(binary, appLaunch);
    const restartedEnded = new Promise((resolve) => restartedApp.once("exit", (code, signal) => resolve({ code, signal })));
    const webview = await connectWebView();
    restartedSocket = webview.socket;
    await eventually(() => interfaceReady(webview.evaluate),
      Boolean, "restarted Netcatty interface");
    sftpStorage.resumeWrites.length = 0;
    const completed = await webview.evaluate(`(async () => {
      const api = window.netcatty;
      const id = await api.openSftp(${JSON.stringify(resumeSshOptions)});
      try {
        return await api.startStreamTransfer({ ...${JSON.stringify(restartTransfer)}, targetSftpId: id });
      } finally {
        await api.closeSftp(id);
      }
    })()`);
    assert.deepEqual(completed, { transferId: "restart-fixture", totalBytes: resumeContents.length });
    assert.equal(sftpStorage.resumeWrites[0], restartTransfer.checkpointBytes);
    assert.deepEqual(sftpStorage.files.get(restartTransfer.targetPath), resumeContents);
    assert.equal(temporaryResumeFile(), undefined);
    if (relayRestart) await relayRestart.resume(webview.evaluate);
    void webview.evaluate("window.netcatty.setCloseToTray(false).then(() => window.netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([restartedEnded, delay(6000).then(() => null)]), { code: 0, signal: null });
    console.log("A fresh desktop process resumed the upload at the previous durable offset.");
  }
} finally {
  relayRestart?.close();
  updateFixture?.close();
  networkPac?.close();
  kubeFixture?.close();
  serialPeer?.destroy();
  serialFixture?.close();
  for (const client of telnetClients) client.destroy();
  telnetFixture?.close();
  for (const client of sshClients) client.end();
  for (const child of archiveChildren) child.kill();
  sshFixture?.close();
  agentFixture?.close();
  socket?.close();
  restartedSocket?.close();
  for (const child of [app, restartedApp]) {
    if (!child?.pid || child.exitCode !== null || child.signalCode !== null) continue;
    const stopped = new Promise(resolve => child.once("exit", () => resolve(true)));
    child.kill();
    assert(await Promise.race([stopped, delay(8000, false, { ref: false })]), "fixture did not exit");
  }
  // Only remove the fresh mkdtemp directory owned by this process, never
  // NETCATTY_TEST_EXECUTABLE's installation or its persistent profile.
  const root = await lstat(profile);
  assert(root.isDirectory() && !root.isSymbolicLink());
  assert.equal(path.dirname(path.resolve(profile)), path.resolve(tmpdir()));
  assert.match(path.basename(profile), /^netcatty-rust-check-[A-Za-z0-9]{6}$/);
  await rm(profile, { recursive: true, maxRetries: 10, retryDelay: 120 });
}
