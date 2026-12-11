import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";

export async function checkSftpSudo(evaluate, container) {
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
  const directory = "/home/nc-sftp-fixture/Netcatty-sftp-acceptance";
  const target = directory + "/copy's 中文 " + randomUUID();
  const protectedFile = directory + "/root-only/内容.txt";
  const sessions = [];
  let terminal;
  try {
    const plain = await call("openSftp", options);
    sessions.push(plain);
    await assert.rejects(call("readSftp", plain, protectedFile, "utf-8"), /permission|denied/i);
    assert.deepEqual(await call("sameHostCopyDirectory", plain, directory + "/copy source", target, "utf-8", randomUUID()), { success: true });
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
    await Promise.all(sessions.map(session => call("closeSftp", session).catch(() => {})));
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }
}
