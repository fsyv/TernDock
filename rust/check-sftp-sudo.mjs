import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";

async function withOpenSsh(evaluate, container, check) {
  assert.match(container, /^netcatty-rust-linux-[a-f0-9]{8}$/);
  const sockets = new Set();
  const server = createServer(socket => {
    sockets.add(socket);
    const relay = spawn("docker", ["exec", "-i", container, "socat", "STDIO", "TCP4:127.0.0.1:6022"], {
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
  const options = {
    hostname: "127.0.0.1",
    port: server.address().port,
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
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }
}

export async function checkSshUbuntu(evaluate, container, ui, whileConnected) {
  return withOpenSsh(evaluate, container, async (call, options) => {
    const id = "ubuntu-terminal-" + randomUUID();
    const file = "/home/nc-sftp-fixture/TD 回环 " + randomUUID() + ".txt";
    const contents = "来自 TD 的中文\n第二行 🎧\n";
    let sftp;
    let removed = false;
    try {
      await call("startSSHSession", { ...options, sessionId: id, cols: 80, rows: 24 });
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
    }
    if (!ui) return;
    const { checkUbuntuUi } = await import("./check-ssh-ubuntu-ui.mjs");
    await checkUbuntuUi({ ...ui, evaluate, container, options });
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
