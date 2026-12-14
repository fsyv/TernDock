import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { writeFile } from "node:fs/promises";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";

async function fixtureRelay(container, endpoint) {
  assert.match(container, /^netcatty-rust-linux-[a-f0-9]{8}$/);
  const sockets = new Set();
  let connections = 0;
  const server = createServer(socket => {
    connections++;
    sockets.add(socket);
    const relay = spawn("docker", ["exec", "-i", container, "socat", "STDIO", endpoint], {
      windowsHide: true,
      stdio: ["pipe", "pipe", "ignore"],
    });
    socket.on("error", () => {});
    relay.stdin.on("error", () => socket.destroy());
    relay.on("error", () => socket.destroy());
    socket.once("close", () => {
      sockets.delete(socket);
      relay.kill();
    });
    socket.pipe(relay.stdin);
    relay.stdout.pipe(socket);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return {
    port: server.address().port,
    get connections() { return connections; },
    async close() {
      for (const socket of sockets) socket.destroy();
      await new Promise(resolve => server.close(resolve));
    },
  };
}

async function withOpenSsh(evaluate, container, check) {
  const relay = await fixtureRelay(container, "TCP4:127.0.0.1:6022");
  const options = {
    hostname: "127.0.0.1",
    port: relay.port,
    username: "nc-sftp-fixture",
    password: "NetcattyFixtureOnly0846",
    authMethod: "password",
    verifyHostKeys: false,
    fileProtocol: "sftp",
  };
  const call = async (method, ...params) => {
    const result = await evaluate(`netcatty.${method}(...${JSON.stringify(params)})
      .then(value => ({ value }), error => ({ failure: error?.message || String(error) }))`);
    if ("failure" in result) throw new Error(result.failure);
    return result.value;
  };
  try {
    return await check(call, options, evaluate);
  } finally {
    await relay.close();
  }
}

// Only the disposable VNC fixture's Unix socket is exposed to the loopback
// adapter. Neither the native X server nor the SSH daemon listens on the LAN.
async function x11Fixture(container) {
  const probe = 'import ctypes as c;x=c.CDLL("libX11.so.6");x.XOpenDisplay.restype=c.c_void_p;' +
    'd=c.c_void_p(x.XOpenDisplay(None));assert d.value;print("TD_X_%d_%d"%(x.XDisplayWidth(d,0),x.XDisplayHeight(d,0)));x.XCloseDisplay(d)';
  const expected = execFileSync("docker", ["exec", "-e", "DISPLAY=:97", container, "python3", "-c", probe],
    { windowsHide: true, timeout: 5000, encoding: "utf8" }).trim();
  assert.match(expected, /^TD_X_\d+_\d+$/);
  const display = await fixtureRelay(container, "UNIX-CONNECT:/tmp/.X11-unix/X97");
  return {
    config: { x11Forwarding: true, x11Display: "127.0.0.1:" + display.port },
    async verify(input, expect) {
      await input("python3 -c '" + probe + "'\r");
      await expect(expected + "\n");
      assert.equal(display.connections, 1);
      console.log("The SSH X11 channel reached the isolated TigerVNC display and matched its Xlib dimensions.");
    },
    close: display.close,
  };
}

export async function checkSshUbuntu(evaluate, container, ui, whileConnected) {
  return withOpenSsh(evaluate, container, async (call, options) => {
    const id = "ubuntu-terminal-" + randomUUID();
    const file = "/home/nc-sftp-fixture/TD 回环 " + randomUUID() + ".txt";
    const contents = "来自 TD 的中文\n第二行 🎧\n";
    let sftp;
    let removed = false;
    const display = process.argv.includes("--ssh-x11") ? await x11Fixture(container) : null;
    try {
      await call("startSSHSession", { ...options, ...display?.config, sessionId: id, cols: 80, rows: 24 });
      await evaluate(`(() => {
        const api = window.netcatty, id = ${JSON.stringify(id)};
        const state = window.tdSshUbuntu = { output: "", exit: null };
        const offData = api.onSessionData(id, text => {
          state.output += text;
          api.ackSessionFlow(id, text.length);
        }, { replayBacklog: true });
        const offExit = api.onSessionExit(id, event => { state.exit = event.exitCode; });
        window.tdSshUbuntuCleanup = () => { offData(); offExit(); delete window.tdSshUbuntu; delete window.tdSshUbuntuCleanup; };
      })()`);
      const input = text => evaluate(`netcatty.writeToSession(${JSON.stringify(id)}, ${JSON.stringify(text)})`);
      const expect = async (needle) => {
        const until = Date.now() + 8000;
        do {
          const state = await evaluate("window.tdSshUbuntu");
          if (typeof needle === "number" ? state.exit === needle : state.output.replaceAll("\r", "").includes(needle)) return;
          await new Promise(resolve => setTimeout(resolve, 70));
        } while (Date.now() < until);
        assert.fail("No Ubuntu SSH result for " + JSON.stringify(needle));
      };
      await input("printf 'TD_%s_%s\\n' \"$(uname -s)\" '中文正常'\r");
      await expect("TD_Linux_中文正常\n");
      await evaluate(`netcatty.resizeSession(${JSON.stringify(id)}, 113, 37)`);
      // resizeSession sends an asynchronous notification. Give the remote PTY
      // a bounded window to apply it, without resending the resize request.
      await input("for i in $(seq 1 40); do size=$(stty size); [ \"$size\" = '37 113' ] && break; sleep 0.05; done; printf 'TD_SIZE_%s\\n' \"$size\"\r");
      await expect("TD_SIZE_37 113\n");
      await input("printf 'TD_%s\\n' STARTED; sleep 15\r");
      await expect("TD_STARTED\n");
      await input("\x03");
      await input("printf 'TD_%s\\n' RESUMED\r");
      await expect("TD_RESUMED\n");
      await display?.verify(input, expect);
      console.log("Ubuntu OpenSSH shell verified Linux output, UTF-8, PTY resize to 113x37, Ctrl+C and input recovery.");
      sftp = await call("openSftpForSession", id, { reuseExactSessionOnly: true, fileProtocol: "sftp" });
      await call("writeSftp", sftp, file, contents);
      await input("printf 'TD_FILE_%s\\n' \"$(wc -c < '" + file + "')\"\r");
      await expect("TD_FILE_" + Buffer.byteLength(contents) + "\n");
      if (whileConnected) {
        await whileConnected(async round => {
          await evaluate("window.tdSshUbuntu.output = ''");
          await input("printf 'TD_ALIVE_%s\\n' " + round + "\r");
          await expect("TD_ALIVE_" + round + "\n");
          assert.equal(await call("readSftp", sftp, file, "utf-8"), contents);
        });
      }
      await input("exit 0\r");
      await expect(0);
      assert.equal(await call("readSftp", sftp, file, "utf-8"), contents);
      await call("deleteSftp", sftp, file, "utf-8", "file");
      removed = true;
      assert.equal(await call("lstatSftp", sftp, file, "utf-8"), null);
      console.log("Ubuntu SFTP reused the terminal connection, matched the file byte count and Unicode data after shell exit, and removed the temporary file.");
    } finally {
      if (sftp) {
        if (!removed) await call("deleteSftp", sftp, file, "utf-8", "file").catch(() => {});
        await call("closeSftp", sftp).catch(() => {});
      }
      await evaluate("window.tdSshUbuntuCleanup?.()").catch(() => {});
      await call("closeSession", id).catch(() => {});
      await display?.close();
    }
    if (!ui) return;
    const { checkUbuntuUi } = await import("./check-ssh-ubuntu-ui.mjs");
    await checkUbuntuUi({ ...ui, evaluate, container, options });
  });
}

// No renderer lease is taken here. A queued transfer has to survive closing
// its SFTP pane on its own, even while a preceding transfer is being cancelled.
export function checkQueuedSftp(evaluate, container, profile, eventually) {
  return withOpenSsh(evaluate, container, async (call, options) => {
    const prefix = "td-queue-" + randomUUID();
    const remote = "/home/nc-sftp-fixture/" + prefix;
    const source = path.join(profile, prefix + ".bin");
    const next = path.join(profile, prefix + ".txt");
    const expected = "queued 中文 👋\n".repeat(1800);
    const bytes = 16 * 1024 * 1024;
    await writeFile(source, Buffer.alloc(bytes, 0x73));
    await writeFile(next, expected);
    const reader = await call("openSftp", options);
    const session = await call("openSftp", options);
    const active = prefix + "-active", queued = prefix + "-queued", skipped = prefix + "-skipped";
    let finished = false;
    const upload = (transferId, sourcePath, name) => ({
      transferId, sourcePath, sourceType: "local", targetType: "sftp", targetSftpId: session,
      targetPath: remote + "/" + name, resumable: true, globalConcurrency: 1,
    });
    const original = "keep this version";
    await call("mkdirSftp", reader, remote, "utf-8");
    try {
      await call("writeSftp", reader, remote + "/original", original, "utf-8");
      await evaluate(`(() => {
        const api = window.netcatty;
        const state = window.tdQueue = { events: [] };
        state.off = api.onGlobalSftpTransferEvent(e => {
          if (e.transferId === ${JSON.stringify(active)} && e.type === "progress" && e.checkpointBytes > 0) {
            state.pause ??= api.pauseTransfer(e.transferId);
          }
          state.events.push([e.transferId, e.type]);
        });
        state.active = api.startStreamTransfer(${JSON.stringify(upload(active, source, "original"))});
      })()`);
      await eventually(() => evaluate("!!tdQueue.pause"), Boolean, "OpenSSH upload checkpoint");
      const paused = await evaluate("tdQueue.pause");
      assert.equal(paused.success, true);
      assert(paused.checkpointBytes > 0 && paused.checkpointBytes < bytes);
      await evaluate(`void (tdQueue.next = netcatty.startStreamTransfer(${JSON.stringify(upload(queued, next, "next"))}))`);
      await eventually(() => evaluate("tdQueue.events"), events => events.some(([id, kind]) =>
        id === queued && kind === "queued"), "second upload queued");
      await evaluate(`void (tdQueue.skipped = netcatty.startStreamTransfer(${JSON.stringify(upload(skipped, next, "skipped"))}))`);
      await eventually(() => evaluate("tdQueue.events"), events => events.some(([id, kind]) =>
        id === skipped && kind === "queued"), "third upload queued");
      const closed = await call("closeSftp", session);
      assert.equal((await call("cancelTransfer", skipped)).success, true);
      assert.equal((await evaluate("tdQueue.skipped")).cancelled, true);
      assert.equal((await call("cancelTransfer", active)).success, true);
      const result = await evaluate("Promise.all([tdQueue.active, tdQueue.next])");
      finished = true;
      assert.equal(result[0].cancelled, true);
      assert.deepEqual(result[1], { transferId: queued, totalBytes: Buffer.byteLength(expected) });
      assert.equal(closed.deferred, true);
      assert.equal(closed.leaseCount, 3);
      const events = await eventually(() => evaluate("tdQueue.events"), rows =>
        [active, queued, skipped].every(id => rows.some(([key, kind]) =>
          key === id && ["completed", "cancelled", "failed"].includes(kind))), "one terminal event per transfer");
      for (const [id, expectedEnd] of [[active, "cancelled"], [skipped, "cancelled"], [queued, "completed"]]) {
        assert.deepEqual(events.filter(([key, kind]) => key === id && ["cancelled", "completed", "failed"].includes(kind)),
          [[id, expectedEnd]]);
      }
      assert(!events.some(([id, kind]) => id === skipped && kind === "started"));
      assert.equal(await call("readSftp", reader, remote + "/original", "utf-8"), original);
      assert.equal(await call("readSftp", reader, remote + "/next", "utf-8"), expected);
      assert.deepEqual((await call("listSftp", reader, remote, "utf-8")).map(f => f.name).sort(), ["next", "original"]);
      await assert.rejects(call("listSftp", session, remote, "utf-8"), /session not found/i);
      console.log("OpenSSH: closed the SFTP pane during a paused upload, cancelled it and verified queued data, original contents, staging cleanup and final session release.");
    } finally {
      if (!finished) {
        await Promise.all([skipped, queued, active].map(id => call("cancelTransfer", id).catch(() => {})));
        await evaluate("Promise.allSettled([window.tdQueue?.active, window.tdQueue?.skipped, window.tdQueue?.next])").catch(() => {});
      }
      await evaluate("window.tdQueue?.off?.()");
      await call("setGlobalTransferConcurrency", 2);
      await call("closeSftp", session);
      try {
        for (const name of ["original", "next", "skipped"]) {
          const file = remote + "/" + name;
          if (await call("lstatSftp", reader, file, "utf-8")) await call("deleteSftp", reader, file, "utf-8", "file");
        }
        await call("deleteSftp", reader, remote, "utf-8", "directory");
      } finally {
        await call("closeSftp", reader);
      }
    }
  });
}

export async function checkSftpSudo(evaluate, container) {
  return withOpenSsh(evaluate, container, checkSudo);
}

async function checkSudo(call, options, evaluate) {
  const directory = "/home/nc-sftp-fixture/Netcatty-sftp-acceptance";
  const target = directory + "/copy's 中文 " + randomUUID();
  const protectedFile = directory + "/root-only/内容.txt";
  const sessions = [];
  let terminal;
  let copiedDirectory = false;
  try {
    const plain = await call("openSftp", options);
    sessions.push(plain);
    await assert.rejects(call("readSftp", plain, protectedFile, "utf-8"), /permission|denied/i);
    assert.deepEqual(await call("sameHostCopyDirectory", plain, directory + "/copy source", target, "utf-8", randomUUID()), { success: true });
    copiedDirectory = true;
    const copied = await evaluate(`netcatty.readSftpBinary(...${JSON.stringify([plain, target + "/数据.txt", "utf-8"])})
      .then(buffer => Array.from(new Uint8Array(buffer)))`);
    assert.deepEqual(copied, [...Buffer.from([1, 0, 255]), ...Buffer.from("fixture")]);
    assert.deepEqual(await call("listSftp", plain, target + "/empty folder", "utf-8"), []);
    assert.deepEqual(await call("sameHostCopyDirectory", plain, directory + "/copy source", target, "utf-8"), { success: false });

    // The shell optimization must address the exact path that SFTP checked.
    // A backslash is part of a filename on this POSIX host.
    const literal = target + "/empty folder\\child";
    const distinct = target + "/empty folder/child";
    await call("mkdirSftp", plain, distinct, "utf-8");
    try {
      assert.deepEqual(await call("sameHostCopyDirectory", plain, directory + "/copy source/empty folder",
        literal, "utf-8", randomUUID()), { success: true });
      assert.deepEqual(await call("listSftp", plain, literal, "utf-8"), []);
      assert.deepEqual(await call("listSftp", plain, distinct, "utf-8"), []);
    } finally {
      if (await call("lstatSftp", plain, literal, "utf-8")) await call("deleteSftp", plain, literal, "utf-8", "directory");
      await call("deleteSftp", plain, distinct, "utf-8", "directory");
    }

    const fresh = await call("openSftp", { ...options, sudo: true });
    sessions.push(fresh);
    assert.equal(await call("readSftp", fresh, protectedFile, "utf-8"), "privileged fixture only\n");
    await assert.rejects(call("openSftp", { ...options, sudo: true, fileProtocol: "scp" }), /Sudo Mode.*SCP/);
    terminal = "sudo-terminal-" + randomUUID();
    await call("startSSHSession", { ...options, sessionId: terminal, cols: 80, rows: 24 });
    await assert.rejects(call("openSftpForSession", terminal, {
      reuseExactSessionOnly: true, fileProtocol: "sftp", sudo: true, password: "wrong-fixture-password",
    }), /rejected the configured password/);
    const reused = await call("openSftpForSession", terminal, {
      reuseExactSessionOnly: true, fileProtocol: "sftp", sudo: true, password: options.password,
    });
    sessions.push(reused);
    await call("closeSession", terminal);
    terminal = undefined;
    assert.equal(await call("readSftp", reused, protectedFile, "utf-8"), "privileged fixture only\n");
    console.log("Real OpenSSH SFTP verified ordinary restrictions, native sudo, same-host directory copy, wrong-password recovery, and terminal reuse.");
  } finally {
    if (terminal) await call("closeSession", terminal).catch(() => {});
    if (copiedDirectory) {
      await call("deleteSftp", sessions[0], target + "/数据.txt", "utf-8", "file");
      await call("deleteSftp", sessions[0], target + "/empty folder", "utf-8", "directory");
      await call("deleteSftp", sessions[0], target, "utf-8", "directory");
    }
    await Promise.all(sessions.map(session => call("closeSftp", session).catch(() => {})));
  }
}
