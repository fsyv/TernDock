import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import ssh2 from "ssh2";
import originalEnv from "../test-support/bridges/systemManager/tmuxEnv.cjs";
import originalTmux from "../test-support/bridges/systemManager/tmuxOps.cjs";
import { listen } from "./check-ssh-route.mjs";

const run = promisify(execFile);
const fixtureRoot = "/tmp/netcatty-tmux-fixture";
const socket = `${fixtureRoot}/tmux-0/fixture socket`;
const interactiveShell = `
import fcntl, os, pty, select, signal, struct, termios
pid, master = pty.fork()
if pid == 0:
    os.execv('/bin/bash', ['bash', '--noprofile', '--norc', '-i'])
fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 90, 0, 0))
try:
    while True:
        ready, _, _ = select.select([0, master], [], [])
        if 0 in ready:
            data = os.read(0, 65536)
            if not data: break
            os.write(master, data)
        if master in ready:
            try: data = os.read(master, 65536)
            except OSError: break
            if not data: break
            os.write(1, data)
finally:
    os.close(master)
    try: os.killpg(pid, signal.SIGHUP)
    except ProcessLookupError: pass
    _, status = os.waitpid(pid, 0)
raise SystemExit(os.waitstatus_to_exitcode(status))
`;

async function waitFor(read, label) {
  const deadline = Date.now() + 16000;
  while (Date.now() < deadline) {
    const result = await read();
    if (result) return result;
    await delay(55);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

export async function checkTmux(evaluate, connectWebView) {
  const container = process.env.NETCATTY_TMUX_FIXTURE;
  assert.match(container || "", /^netcatty-rust-tmux-[0-9a-f]{8}$/, "Select the disposable tmux test container");
  const dockerArgs = ["exec", "-e", `TMUX_TMPDIR=${fixtureRoot}`, "-e", "TERM=xterm", container];
  const native = async (...args) => (await run("docker", [...dockerArgs, ...args], { timeout: 10000 })).stdout.trimEnd();
  const tmux = (...args) => native("tmux", "-u", "-S", socket, ...args);
  await native("sh", "-c", `mkdir -p -m 700 '${fixtureRoot}/tmux-0'`);
  await native("python3", "-c", `import socket; s=socket.socket(socket.AF_UNIX); s.bind('${fixtureRoot}/tmux-0/00-stale')`).catch(async (error) => {
    if (!String(error.stderr).includes("Address already in use")) throw error;
  });

  const key = generateFixtureIdentity().private;
  const peers = new Set();
  const commands = [];
  const activeShells = new Set();
  let peerCount = 0;
  let shellCount = 0;
  const server = new ssh2.Server({ hostKeys: [key] }, (peer) => {
    peerCount++;
    peers.add(peer);
    peer.on("error", () => {});
    peer.on("close", () => peers.delete(peer));
    peer.on("authentication", (auth) => {
      if (auth.method === "password" && auth.password === "tmux-local-fixture") auth.accept();
      else auth.reject(["password"]);
    });
    peer.on("session", (accept) => {
      const session = accept();
      session.on("pty", (acceptPty) => acceptPty?.());
      session.on("shell", (acceptShell) => {
        shellCount++;
        const channel = acceptShell();
        const args = [...dockerArgs];
        args.splice(1, 0, "-i");
        const child = spawn("docker", [...args, "python3", "-c", interactiveShell], { windowsHide: true });
        activeShells.add(child);
        channel.pipe(child.stdin);
        child.stdin.on("error", () => {});
        child.stdout.pipe(channel, { end: false });
        child.stderr.pipe(channel.stderr, { end: false });
        child.on("error", (error) => channel.stderr.write(error.message));
        child.on("close", (code) => {
          activeShells.delete(child);
          if (!channel.writable) return;
          channel.exit(code ?? 1);
          channel.end();
        });
        channel.on("close", () => child.stdin.end());
      });
      session.on("exec", (acceptExec, _reject, { command }) => {
        commands.push(command);
        const channel = acceptExec();
        const child = spawn("docker", [...dockerArgs, "/bin/sh", "-c", command], { windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
        child.stdout.pipe(channel, { end: false });
        child.stderr.pipe(channel.stderr, { end: false });
        child.on("error", (error) => channel.stderr.write(error.message));
        child.on("close", (code) => {
          if (!channel.writable) return;
          channel.exit(code ?? 1);
          channel.end();
        });
        channel.on("close", () => { if (child.exitCode === null) child.kill(); });
      });
    });
  });
  const port = await listen(server);
  const sessionId = "tmux-host-fixture";
  const endpoint = { hostname: "127.0.0.1", port, username: "fixture", password: "tmux-local-fixture", authMethod: "password", verifyHostKeys: false };
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const action = async (payload) => {
    const result = await invoke("tmuxAction", { sessionId, ...payload });
    assert.equal(result.success, true, result.error);
  };

  try {
    await invoke("startSSHSession", { ...endpoint, sessionId });
    const version = await native("tmux", "-V");
    assert.deepEqual(await invoke("listTmuxSessions", sessionId), { success: true, sessions: [], tmuxVersion: version });
    await tmux("new-session", "-d", "-s", "fixture-main", "-n", "base window");
    const initial = await invoke("listTmuxSessions", sessionId);
    assert.deepEqual(initial, { success: true, tmuxVersion: version, sessions: originalEnv.parseListOutput(await tmux("list-sessions")) });

    const create = await invoke("createTmuxSession", { sessionId, name: "fixture-created", command: "printf 'NETCATTY_STARTUP\\n'" });
    assert.deepEqual(create, { success: true, name: "fixture-created" });
    await waitFor(async () => (await tmux("capture-pane", "-p", "-t", "fixture-created")).includes("\nNETCATTY_STARTUP\n"), "startup command output");

    await action({ action: "renameSession", sessionName: "fixture-main", newName: "fixture-renamed" });
    await action({ action: "createWindow", sessionName: "fixture-renamed", windowName: "new 窗口" });
    const windows = await invoke("listTmuxWindows", { sessionId, sessionName: "fixture-renamed" });
    assert.deepEqual(windows, { success: true, windows: originalTmux.parseTmuxWindows(await tmux("list-windows", "-t", "fixture-renamed", "-F", "#{window_index}\t#{window_name}\t#{window_panes}\t#{window_active}\t#{window_layout}")) });
    assert.equal(windows.windows.length, 2);
    const windowIndex = windows.windows.find((window) => window.name === "new 窗口").index;
    const splitCountBefore = commands.filter((command) => command.includes("split-window")).length;
    await action({ action: "splitPane", sessionName: "fixture-renamed", windowIndex, direction: "horizontal" });
    assert.equal(commands.filter((command) => command.includes("split-window")).length, splitCountBefore + 1);
    const panes = await invoke("listTmuxPanes", { sessionId, sessionName: "fixture-renamed", windowIndex });
    assert.deepEqual(panes, { success: true, panes: originalTmux.parseTmuxPanes(await tmux("list-panes", "-t", `fixture-renamed:${windowIndex}`, "-F", "#{pane_index}\t#{pane_title}\t#{pane_current_command}\t#{pane_active}\t#{pane_pid}\t#{pane_width}\t#{pane_height}")) });
    assert.equal(panes.panes.length, 2);
    const paneIndex = panes.panes.find((pane) => pane.active).index;
    await action({ action: "sendKeys", sessionName: "fixture-renamed", windowIndex, paneIndex, keys: "printf '%s\\n' 'NETCATTY_KEYS_中文';" });
    await waitFor(async () => (await tmux("capture-pane", "-p", "-t", `fixture-renamed:${windowIndex}.${paneIndex}`)).includes("\nNETCATTY_KEYS_中文\n"), "pane command output");
    await action({ action: "renameWindow", sessionName: "fixture-renamed", windowIndex, newName: "renamed 窗口" });
    await action({ action: "selectWindow", sessionName: "fixture-renamed", windowIndex });
    assert.equal(await tmux("display-message", "-p", "-t", `fixture-renamed:${windowIndex}`, "#{window_name}"), "renamed 窗口");

    await native("sh", "-c", `(sleep 60 | script -qefc "tmux -S '${socket}' attach-session -t fixture-renamed" /dev/null) </dev/null >/dev/null 2>&1 &`);
    const clients = await waitFor(async () => {
      const output = await invoke("listTmuxClients", { sessionId, sessionName: "fixture-renamed" });
      return output.clients?.length ? output.clients : undefined;
    }, "attached tmux client");
    assert.deepEqual(clients, originalTmux.parseTmuxClients(await tmux("list-clients", "-F", "#{client_name}\t#{client_tty}\t#{client_activity}\t#{client_session}"), "fixture-renamed"));
    await action({ action: "detachSession", sessionName: "fixture-renamed" });
    assert.deepEqual(await invoke("listTmuxClients", { sessionId, sessionName: "fixture-renamed" }), { success: true, clients: [] });
    await action({ action: "killPane", sessionName: "fixture-renamed", windowIndex, paneIndex });
    await action({ action: "killWindow", sessionName: "fixture-renamed", windowIndex });
    await action({ action: "killSession", sessionName: "fixture-created" });
    assert.equal(await tmux("list-sessions", "-F", "#{session_name}"), "fixture-renamed");

    const counters = () => ({ peers: peerCount, shells: shellCount });
    await checkTmuxUi(evaluate, connectWebView, endpoint, key, tmux, native, counters);
    await action({ action: "killServer" });
    assert.deepEqual(await invoke("listTmuxSessions", sessionId), { success: true, sessions: [], tmuxVersion: version });
    console.log("Real Linux tmux over SSH passed named and stale sockets, original parser comparisons, session startup, window and pane actions, and original WebView creation and attach. The native popup reused the SSH transport and detached without closing the source terminal.");
  } finally {
    await invoke("closeSession", sessionId).catch(() => {});
    await tmux("kill-server").catch(() => {});
    for (const peer of peers) peer.end();
    for (const child of activeShells) child.stdin.end();
    server.close();
  }
}

async function checkTmuxUi(evaluate, connectWebView, endpoint, key, tmux, native, counters) {
  const publicKey = ssh2.utils.parseKey(key).getPublicSSH();
  const host = { ...endpoint, id: "tmux-ui-fixture", label: "Tmux UI Fixture", protocol: "ssh", createdAt: Date.now() };
  const knownHost = { id: "tmux-ui-pinned", hostname: endpoint.hostname, port: endpoint.port, keyType: "ssh-ed25519",
    fingerprint: `SHA256:${createHash("sha256").update(publicKey).digest("base64").replace(/=+$/, "")}`,
    publicKey: `ssh-ed25519 ${publicKey.toString("base64")}`, addedAt: Date.now(),
  };
  const click = (selector, filter = /./) => evaluate(`(() => {
    const target = [...document.querySelectorAll(${JSON.stringify(selector)})].find((element) =>
      element.getClientRects().length > 0 && ${filter}.test(element.title || element.getAttribute('aria-label') || element.textContent.trim() || 'fixture')
    );
    target?.click();
    return Boolean(target);
  })()`);
  let uiSession;
  let popup;
  try {
    await evaluate(`(() => {
      const saved = window.tmuxFixtureStorage = {};
      for (const [key, item] of Object.entries(${JSON.stringify({ netcatty_hosts_v1: host, netcatty_known_hosts_v1: knownHost })})) {
        const oldValue = saved[key] = localStorage.getItem(key);
        const newValue = JSON.stringify([...(JSON.parse(oldValue || '[]')), item]);
        localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
      }
    })()`);
    await waitFor(() => click("button", /^(Hosts|主机|主機)$/i), "Hosts navigation");
    await waitFor(() => click('[data-host-id="tmux-ui-fixture"]'), "fixture host card");
    uiSession = await waitFor(() => evaluate(`(async () => {
      const terminals = [...document.querySelectorAll('[data-session-id]')].filter((element) =>
        element.getClientRects().length > 0 && element.querySelector('.xterm-screen'));
      for (const terminal of terminals) {
        if ((await window.netcatty.getSessionRemoteInfo(terminal.dataset.sessionId)).success) return terminal.dataset.sessionId;
      }
    })()`), "original tmux fixture terminal");
    await waitFor(() => click("button[aria-label]", /^(System|系统|系統)$/i), "System sidebar button");
    await waitFor(() => click('[role="tab"]', /^tmux$/i), "tmux tab");
    const section = '[data-section="system-manager-tmux"]';
    await waitFor(() => evaluate(`document.querySelector('${section}')?.innerText.includes('fixture-renamed')`), "real tmux session card");
    await waitFor(() => click(`${section} button[aria-label]`, /^(New|新建|新增)$/i), "New tmux session button");
    await waitFor(() => evaluate('Boolean(document.querySelector("#tmux-new-session-name"))'), "New tmux session input");
    await evaluate(`(() => {
      const input = document.querySelector('#tmux-new-session-name');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(input, 'fixture-ui-created');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await waitFor(() => click('[role="dialog"] button', /^(Create|创建|建立)$/i), "Create tmux session button");
    await waitFor(() => evaluate(`document.querySelector('${section}')?.innerText.includes('fixture-ui-created')`), "created tmux session in sidebar");
    assert((await tmux("list-sessions", "-F", "#{session_name}")).split("\n").includes("fixture-ui-created"));
    const before = counters();
    const placement = await evaluate(`(() => {
      const panel = document.querySelector('[data-section="system-manager-panel"]').getBoundingClientRect();
      return {
        avoid: { x: screenX + panel.x, y: screenY + panel.y, right: screenX + panel.right, bottom: screenY + panel.bottom },
        widthLeft: panel.left, widthRight: innerWidth - panel.right,
      };
    })()`);
    await waitFor(() => evaluate(`(() => {
      const row = [...document.querySelectorAll('${section} [role="button"]')].find((row) => row.textContent.includes('fixture-ui-created'));
      const attach = [...(row?.querySelectorAll('button[aria-label]') ?? [])].find((button) => /^(Attach|附加)$/i.test(button.getAttribute('aria-label')));
      attach?.click();
      return Boolean(attach);
    })()`), "Attach action on the created session");
    popup = await connectWebView("#/terminal-popup");
    const attached = await waitFor(() => tmux("list-clients", "-F", "#{client_session}").then((result) => result.includes("fixture-ui-created")), "interactive tmux attach on its discovered socket");
    assert(attached);
    assert.deepEqual(counters(), { peers: before.peers, shells: before.shells + 1 });
    await waitFor(() => popup.evaluate(`Boolean(document.querySelector('[data-section="terminal-popup"] .xterm-helper-textarea')?.getClientRects().length)`), "popup xterm input");
    const bounds = await popup.evaluate(`({ x: screenX, y: screenY, right: screenX + outerWidth, bottom: screenY + outerHeight })`);
    if (Math.max(placement.widthLeft, placement.widthRight) >= 480) {
      const avoid = placement.avoid;
      assert(bounds.right <= avoid.x + 2 || bounds.x >= avoid.right - 2 || bounds.bottom <= avoid.y + 2 || bounds.y >= avoid.bottom - 2,
        `Popup overlaps the source System panel: ${JSON.stringify({ bounds, avoid })}`);
    }
    await popup.evaluate('document.querySelector(".xterm-helper-textarea").focus()');
    await popup.request("Input.insertText", { text: `echo popup-tmux-ok > ${fixtureRoot}/popup-marker` });
    await popup.request("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", text: "\r", windowsVirtualKeyCode: 13 });
    await popup.request("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
    assert.equal(await waitFor(() => native("cat", `${fixtureRoot}/popup-marker`).catch(() => ""), "command from the tmux popup"), "popup-tmux-ok");
    const popupClosed = new Promise((resolve) => popup.socket.addEventListener("close", () => resolve(true), { once: true }));
    await popup.evaluate(`document.querySelector('[data-section="terminal-popup-titlebar"] button[aria-label="Close"]').click()`).catch(() => {});
    assert.equal(await Promise.race([popupClosed, delay(8000).then(() => false)]), true);
    await waitFor(() => tmux("list-clients", "-F", "#{client_session}").then((result) => !result.includes("fixture-ui-created")), "tmux client detached after the popup closed");
    assert.equal(await evaluate(`window.netcatty.getSessionRemoteInfo(${JSON.stringify(uiSession)}).then((result) => result.success)`), true);
  } finally {
    if (popup?.socket.readyState === WebSocket.OPEN) {
      void popup.evaluate("window.netcatty.windowClose()").catch(() => {});
      popup.socket.close();
    }
    if (uiSession) await evaluate(`document.querySelector(${JSON.stringify(`[data-tab-id="${uiSession}"] button[aria-label]`)})?.click()`).catch(() => {});
    await evaluate(`(() => {
      for (const [key, newValue] of Object.entries(window.tmuxFixtureStorage ?? {})) {
        const oldValue = localStorage.getItem(key);
        if (newValue === null) localStorage.removeItem(key);
        else localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
      }
    })()`).catch(() => {});
  }
}
