import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { copyFile, mkdir, readFile, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";
import original from "../electron/bridges/externalEditorBridge.cjs";

export async function prepareRemoteEditor(profile) {
  const bin = path.join(profile, "远程编辑器 fixture");
  await mkdir(bin);
  const source = path.join(bin, "capture.rs");
  const executable = path.join(bin, "capture.exe");
  const output = path.join(profile, "remote-editor-argv");
  await writeFile(source, `fn main() {
      let output = std::path::PathBuf::from(std::env::var_os("NETCATTY_TEST_EDITOR_ARGV").unwrap());
      let pending = output.with_extension("pending");
      let args: Vec<_> = std::env::args().skip(1).collect();
      std::fs::write(&pending, args.join("\\0")).unwrap();
      std::fs::rename(pending, output).unwrap();
  }`);
  await promisify(execFile)("rustc", [source, "-o", executable], { windowsHide: true, timeout: 30000 });
  await Promise.all(["zed.exe", "Code.exe", "Cursor.exe", "Windsurf.exe"].map(name =>
    copyFile(executable, path.join(bin, name))));
  return {
    executable,
    output,
    env: {
      PATH: [bin, process.env.PATH].filter(Boolean).join(path.delimiter),
      NETCATTY_TEST_EDITOR_ARGV: output,
    },
  };
}

async function capturedArguments(eventually, fixture, label) {
  const args = await eventually(async () => {
    try {
      return (await readFile(fixture.output, "utf8")).split("\0");
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
  }, Boolean, label);
  await unlink(fixture.output);
  return args;
}

export async function checkRemoteEditor(evaluate, eventually, fixture) {
  const expectedEditors = original.detectInstalledEditors({ env: { ...process.env, ...fixture.env } });
  const editors = await evaluate("netcatty.externalEditor.detect()");
  assert.deepEqual(editors, expectedEditors);
  assert(Object.values(editors).every(editor => editor.available));

  const sshTarget = "user@editor-fixture.invalid:2222";
  const defaults = { connectionMode: "direct", directSshTarget: ` ${sshTarget} ` };
  const cases = [
    { editorId: "zed", remotePath: "~/项目//example #%.rs", kind: "file" },
    { editorId: "vscode", remotePath: "/C:/项目/test.rs", kind: "file" },
    { editorId: "cursor", remotePath: "/a//目录/", kind: "dir" },
    { editorId: "windsurf", remotePath: "/", kind: "unknown" },
    { editorId: "custom", executablePath: fixture.executable, remotePath: "/带空格/文件\".rs",
      kind: "file", customArgs: ["--open={sshUri}", "{sshTarget}", "{remotePath}", "{encodedPath}", "{kind}", "ignored\nargument"] },
    { editorId: "custom", executablePath: fixture.executable, remotePath: "~", customArgs: [null, ""] },
  ];
  for (const options of cases) {
    const spec = original.buildLaunchSpec({
      ...options,
      sshTarget,
      executablePath: options.executablePath || editors[options.editorId].detectedPath,
    });
    const result = await evaluate(`netcatty.externalEditor.openRemote(${JSON.stringify({ ...defaults, ...options })})`);
    assert.deepEqual(result, {
      ok: true, editorId: options.editorId, sshTarget, remotePath: options.remotePath,
      displayUri: spec.displayUri, connectionMode: "direct",
    });
    assert.deepEqual(await capturedArguments(eventually, fixture, `${options.editorId} native process arguments`), spec.args);
  }

  for (const [options, error] of [
    [{ remotePath: "relative.rs" }, "Remote path must be absolute"],
    [{ remotePath: "/control\0.rs" }, "Remote path contains invalid control characters"],
    [{ directSshTarget: "invalid target" }, "SSH target contains invalid characters"],
    [{ editorId: "custom", executablePath: "not-a-native-editor.cmd" }, "Windows batch launchers"],
  ]) {
    const payload = { ...defaults, editorId: "zed", remotePath: "/", ...options };
    await assert.rejects(evaluate(`netcatty.externalEditor.openRemote(${JSON.stringify(payload)})`),
      failure => failure.message.includes(error));
  }
  console.log("Windows detected four external editors and launched six direct OpenSSH requests with the original native process arguments.");
}

export async function checkRemoteEditorSettings(evaluate, eventually, fixture) {
  await eventually(() => evaluate(`(() => {
    const tab = document.querySelector('[role="tab"][id$="-trigger-file-associations"]');
    if (!tab) return false;
    tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    return true;
  })()`), Boolean, "original SFTP settings tab");
  const detectedPath = path.join(path.dirname(fixture.executable), "zed.exe");
  await eventually(() => evaluate(`
    document.querySelector('[data-settings-anchor="external-editor-executable"] input')?.placeholder
      === ${JSON.stringify(detectedPath)}
  `), Boolean, "original external editor settings detected Zed");
  await evaluate(`document.querySelector('[data-settings-anchor="external-editor-connection-mode"] [role="combobox"]')
    .dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))`);
  await eventually(() => evaluate(`(() => {
    const option = [...document.querySelectorAll('[role="option"]')]
      .find(item => item.textContent.includes('user@host:port'));
    option?.click();
    return Boolean(option);
  })()`), Boolean, "direct OpenSSH option");
  await eventually(() => evaluate(`JSON.parse(localStorage.getItem('netcatty_external_editor_v1'))?.connectionMode === 'direct'`),
    Boolean, "saved direct OpenSSH mode");
  console.log("The original SFTP settings displayed the detected Zed executable and saved direct OpenSSH mode.");
}

export async function checkRemoteEditorSftp(evaluate, eventually, fixture, sshOptions, knownHost, remotePath) {
  const host = { ...sshOptions, id: "remote-editor-fixture", label: "Remote Editor Fixture", protocol: "ssh", createdAt: Date.now() };
  await evaluate(`(() => {
    for (const [key, item] of Object.entries(${JSON.stringify({ netcatty_hosts_v1: host, netcatty_known_hosts_v1: knownHost })})) {
      const oldValue = localStorage.getItem(key);
      const newValue = JSON.stringify([...JSON.parse(oldValue || "[]"), item]);
      localStorage.setItem(key, newValue);
      window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
    }
    document.querySelector('[data-section="sftp-main-split"] > [data-sftp-pane-side="left"] button svg.lucide-plus')
      .closest("button").click();
  })()`);
  await eventually(() => evaluate(`(() => {
    const choice = [...document.querySelectorAll('[data-host-picker-virtual="sftp"] span')]
      .find(item => item.textContent === ${JSON.stringify(host.label)});
    choice?.click();
    return Boolean(choice);
  })()`), Boolean, "loopback host in original SFTP picker");

  const rowSelector = `[data-sftp-pane-side="left"] [data-entry-name="${path.posix.basename(remotePath)}"]`;
  await eventually(() => evaluate(`(() => {
    const row = [...document.querySelectorAll(${JSON.stringify(rowSelector)})]
      .find(item => item.getClientRects().length && getComputedStyle(item).visibility === 'visible');
    row?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 160, clientY: 220 }));
    return Boolean(row);
  })()`), Boolean, "remote file in SFTP pane");
  await eventually(() => evaluate(`(() => {
    const action = [...document.querySelectorAll('[role="menuitem"]')].find(item => item.textContent.includes('Zed'));
    action?.click();
    return Boolean(action);
  })()`), Boolean, "original Open in Zed action");

  const spec = original.buildLaunchSpec({ editorId: "zed", executablePath: fixture.executable,
    sshTarget: `${host.username}@${host.hostname}:${host.port}`, remotePath, kind: "file" });
  assert.deepEqual(await capturedArguments(eventually, fixture, "SFTP menu launched Zed"), spec.args);
  console.log("The original SFTP context menu opened a Unicode file from a loopback SSH host in the external editor.");
}
