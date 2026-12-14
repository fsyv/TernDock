import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFile, mkdir, readFile, unlink, writeFile } from "node:fs/promises";
import { createConnection, createServer } from "node:net";
import path from "node:path";
import { promisify } from "node:util";
import original from "../test-support/bridges/externalEditorBridge.cjs";

export async function prepareRemoteEditor(profile) {
  const bin = path.join(profile, "远程编辑器 fixture");
  await mkdir(bin);
  const source = path.join(bin, "capture.rs");
  const executable = path.join(bin, "capture.exe");
  const output = path.join(profile, "remote-editor-argv");
  const sshConfig = path.join(profile, "SSH fixture config");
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
    sshConfig,
    remoteListeners: new Map(),
    env: {
      PATH: [bin, process.env.PATH].filter(Boolean).join(path.delimiter),
      NETCATTY_TEST_EDITOR_ARGV: output,
      NETCATTY_TEST_SSH_CONFIG_FILE: sshConfig,
    },
  };
}

export function serveEditorForwards(client, fixture) {
  const { remoteListeners } = fixture;
  const leases = new Set();
  client.on("close", () => {
    for (const port of leases) {
      remoteListeners.get(port)?.close();
      remoteListeners.delete(port);
    }
  });
  client.on("tcpip", (accept, reject, { destIP, destPort }) => {
    if (destIP !== "127.0.0.1" || destPort !== 8077) return reject();
    const channel = accept();
    channel.on("error", () => channel.destroy());
    channel.pipe(channel);
  });
  client.on("request", (accept, reject, kind, { bindAddr, bindPort }) => {
    if (bindAddr !== "127.0.0.1") return reject();
    if (kind === "cancel-tcpip-forward" && leases.delete(bindPort)) {
      remoteListeners.get(bindPort)?.close();
      remoteListeners.delete(bindPort);
      accept();
      return;
    }
    if (kind !== "tcpip-forward" || bindPort !== 0) return reject();
    const listener = createServer(socket => {
      socket.on("error", () => socket.destroy());
      client.forwardOut(bindAddr, listener.address().port, socket.remoteAddress, socket.remotePort, (error, channel) => {
        if (error) return socket.destroy();
        channel.on("error", () => socket.destroy());
        channel.on("close", () => socket.destroy());
        socket.on("close", () => channel.destroy());
        socket.pipe(channel).pipe(socket);
      });
    });
    listener.once("error", reject);
    listener.listen(0, bindAddr, () => {
      const port = listener.address().port;
      remoteListeners.set(port, listener);
      leases.add(port);
      accept(port);
    });
  });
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
    document.querySelector('[data-tab-id="sftp"]').click();
  })()`);
  await eventually(() => evaluate(`(() => {
    const button = document.querySelector('[data-section="sftp-main-split"] > [data-sftp-pane-side="left"] button svg.lucide-plus')
      ?.closest("button");
    if (!button?.getClientRects().length) return false;
    button.click();
    return true;
  })()`), Boolean, "visible New Connection action in the SFTP pane");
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
  })()`), Boolean, "remote file in SFTP pane").catch(async error => {
    const pane = await evaluate(`document.querySelector('[data-section="sftp-main-split"] > [data-sftp-pane-side="left"]')?.innerText.slice(0, 700)`);
    throw new Error(`${error.message}\nSFTP pane: ${pane}`, { cause: error });
  });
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

export async function checkRemoteEditorOsc(evaluate, eventually, fixture, sshOptions) {
  const previous = fixture.terminal;
  await evaluate(`([...document.querySelectorAll('button')].find(button =>
    /^(Hosts|主机|主機)$/i.test(button.getAttribute('aria-label') || button.title || button.textContent.trim())
  )).click()`);
  await eventually(() => evaluate(`(() => {
    const host = document.querySelector('[data-host-id="remote-editor-fixture"]');
    host?.click();
    return Boolean(host);
  })()`), Boolean, "original remote editor host card");
  const stream = await eventually(() => fixture.terminal, value => value && value !== previous,
    "terminal shell for OSC external editor");
  const tab = await eventually(() => evaluate(`([...document.querySelectorAll('[data-tab-id]')]
    .find(tab => tab.textContent.includes('Remote Editor Fixture')))?.getAttribute('data-tab-id')`),
    Boolean, "original SSH terminal tab");
  const remotePath = "/用户项目/代码 #1.rs";
  const emitRequest = () => stream.write(`\x1b]7337;open-editor;v=1;editor=zed;kind=file;path_b64=${Buffer.from(remotePath).toString("base64url")}\x07`);
  const button = label => `([...document.querySelectorAll('button')].find(button =>
    ${label}.test(button.textContent.trim()) && button.getClientRects().length > 0))`;
  const choose = async label => eventually(() => evaluate(`(() => {
    const target = ${button(label)};
    target?.click();
    return Boolean(target);
  })()`), Boolean, "external editor confirmation");
  const deny = /^(Deny|拒绝|拒絕|Denegar|Запретить)$/i;
  const once = /^(Allow Once|仅允许本次|僅允許本次|Permitir una vez|Разрешить один раз)$/i;
  try {
    emitRequest();
    await eventually(() => evaluate(`Boolean(${button(once)}) && document.body.innerText.includes(${JSON.stringify(remotePath)})`),
      Boolean, "terminal asked before opening the remote path");
    await assert.rejects(readFile(fixture.output), { code: "ENOENT" });
    await choose(deny);
    await eventually(() => evaluate(`!${button(once)}`), Boolean, "dismissed external editor confirmation");
    await assert.rejects(readFile(fixture.output), { code: "ENOENT" });

    emitRequest();
    await choose(once);
    const expected = original.buildLaunchSpec({ editorId: "zed", executablePath: fixture.executable,
      sshTarget: `${sshOptions.username}@${sshOptions.hostname}:${sshOptions.port}`, remotePath, kind: "file" });
    assert.deepEqual(await capturedArguments(eventually, fixture, "approved OSC editor launch"), expected.args);
  } finally {
    await evaluate(`document.querySelector(${JSON.stringify(`[data-tab-id="${tab}"] button[aria-label]`)})?.click()`);
  }
  console.log("The original SSH terminal denied an OSC external editor request, then opened the approved Unicode path.");
}

export async function checkRemoteEditorBridge(evaluate, eventually, fixture, sshOptions, knownHost, file) {
  const status = () => evaluate("netcatty.externalEditor.getBridgeConfigStatus()");
  assert.equal((await status()).sshConfigPath, fixture.sshConfig, "use the isolated debug OpenSSH config");
  const config = "# Retain the existing configuration\r\nHost *\r\n    ProxyCommand none\r\n";
  await writeFile(fixture.sshConfig, config);
  const installed = await evaluate("netcatty.externalEditor.installBridgeConfig()");
  assert.equal(installed.upToDate, true);
  const newConfig = await readFile(fixture.sshConfig, "utf8");
  assert(newConfig.includes(config.slice(config.indexOf("Host *"))));
  assert(newConfig.indexOf("Host *.netcatty") < newConfig.indexOf("Host *\r\n"));

  const hostId = "remote-editor-bridge-fixture";
  const options = { ...sshOptions, hostId, knownHosts: [knownHost] };
  const id = await evaluate(`netcatty.openSftp(${JSON.stringify(options)})`);
  const payload = {
    ...sshOptions, hostId, password: undefined, editorId: "zed", connectionMode: "bridge", sftpId: id,
    bridgeHost: "original-editor-fixture.netcatty", remotePath: file.path, kind: "file",
  };
  const invoke = () => evaluate(`netcatty.externalEditor.openRemote(${JSON.stringify(payload)})`);
  const run = promisify(execFile);
  const sshArgs = ["-F", fixture.sshConfig, "-o", "ConnectTimeout=8", "-o", "IdentityAgent=none", payload.bridgeHost];
  const processOptions = { cwd: path.dirname(fixture.sshConfig), windowsHide: true, timeout: 20000 };
  const ssh = () => run("ssh.exe", [...sshArgs, "netcatty-editor-fixture"], processOptions);
  try {
    const launched = await invoke();
    assert.equal(launched.connectionMode, "bridge");
    assert.equal(launched.sshTarget, payload.bridgeHost);
    const argv = await capturedArguments(eventually, fixture, "SFTP bridge launch arguments");
    assert.deepEqual(argv, [`ssh://${payload.bridgeHost}${file.path}`]);
    const command = await ssh();
    assert.equal(command.stdout, "bridge stdout 中文\n");
    assert.equal(command.stderr, "bridge stderr\n");

    const batch = path.join(processOptions.cwd, "bridge-sftp.batch");
    await writeFile(batch, `get ${file.path} bridge-received.bin\n`);
    await run("sftp.exe", ["-b", batch, ...sshArgs], processOptions);
    assert.deepEqual(await readFile(path.join(processOptions.cwd, "bridge-received.bin")), file.contents);
    await checkOpenSshForwards(eventually, fixture, sshArgs, processOptions);

    await assert.rejects(run("ssh.exe", ["-F", fixture.sshConfig, "unregistered.netcatty", "netcatty-editor-fixture"], processOptions),
      failure => failure.stderr.includes("No authorized active TernDock SSH connection"));
  } finally {
    await evaluate(`netcatty.closeSftp(${JSON.stringify(id)})`);
  }
  await assert.rejects(invoke(), /No active SSH connection/);
  await assert.rejects(ssh(), failure => failure.stderr.includes("No authorized active TernDock SSH connection"));
  const reconnected = await evaluate(`netcatty.openSftp(${JSON.stringify(options)})`);
  try {
    assert.equal((await ssh()).stdout, "bridge stdout 中文\n");
  } finally {
    await evaluate(`netcatty.closeSftp(${JSON.stringify(reconnected)})`);
  }
  const removed = await evaluate("netcatty.externalEditor.removeBridgeConfig()");
  assert.equal(removed.installed, false);
  assert.equal(await readFile(fixture.sshConfig, "utf8"), original.removeSshBridgeConfigContent(newConfig));
  fixture.discoveryPath = installed.discoveryPath;
  console.log("Windows OpenSSH and SFTP reused the active TernDock SSH connection, worked after reconnect, and preserved the existing SSH config.");
}

async function checkOpenSshForwards(eventually, fixture, sshArgs, options) {
  const echo = createServer(socket => {
    socket.on("error", () => socket.destroy());
    socket.pipe(socket);
  });
  const listen = (server) => new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve(server.address().port));
  });
  const reservation = createServer();
  const localPort = await listen(reservation);
  await new Promise(resolve => reservation.close(resolve));
  const echoPort = await listen(echo);
  const alias = sshArgs.at(-1);
  const child = spawn("ssh.exe", [...sshArgs.slice(0, -1), "-o", "ExitOnForwardFailure=yes", "-N",
    "-L", `127.0.0.1:${localPort}:127.0.0.1:8077`, "-R", `127.0.0.1:0:127.0.0.1:${echoPort}`, alias],
  { cwd: options.cwd, windowsHide: true, stdio: ["ignore", "ignore", "pipe"] });
  const ended = once(child, "close");
  let diagnostics = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", data => { diagnostics += data; });
  const exchange = async port => {
    const socket = createConnection({ host: "127.0.0.1", port, signal: AbortSignal.timeout(6000) });
    socket.on("error", () => {});
    const bytes = Buffer.from([1, 0, 255, 128, 13, 10]);
    try {
      await once(socket, "connect");
      socket.write(bytes);
      const seen = [];
      let length = 0;
      while (length < bytes.length) {
        const [chunk] = await once(socket, "data");
        seen.push(chunk);
        length += chunk.length;
      }
      assert.deepEqual(Buffer.concat(seen), bytes);
    } finally {
      socket.destroy();
    }
  };
  try {
    const remotePort = await eventually(() => {
      if (child.exitCode !== null) throw new Error(diagnostics);
      return fixture.remoteListeners.keys().next().value;
    }, Boolean, "OpenSSH requested a remote listening port");
    await exchange(localPort);
    await exchange(remotePort);
  } finally {
    if (child.exitCode === null) child.kill();
    await ended;
    echo.close();
  }
  await eventually(() => fixture.remoteListeners.size === 0, Boolean, "OpenSSH released the remote listening port");
  console.log("The external editor bridge relayed binary data through OpenSSH local and reverse TCP forwarding.");
}
