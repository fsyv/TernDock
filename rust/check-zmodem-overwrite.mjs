import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmod, mkdir, readFile, readdir, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const quote = (path) => `'${path.replaceAll("'", "'\\''")}'`;

async function selectUploadFile(path) {
  const title = "Select files to upload [(]ZMODEM[)]";
  const end = Date.now() + 10000;
  let dialogId;
  while (Date.now() < end) {
    const result = spawnSync("xdotool", ["search", "--onlyvisible", "--name", title], { encoding: "utf8", timeout: 2000 });
    if (result.status === 0 && result.stdout.trim()) {
      dialogId = result.stdout.trim().split(/\s+/)[0];
      break;
    }
    await delay(80);
  }
  assert(dialogId, "The native ZMODEM upload picker did not open");
  const input = (...args) => execFileSync("xdotool", args, { timeout: 5000 });
  input("windowactivate", "--sync", dialogId, "mousemove", "--window", dialogId, "43", "137", "click", "1");
  await delay(300);
  input("key", "--clearmodifiers", "ctrl+l");
  await delay(220);
  input("key", "--clearmodifiers", "ctrl+a");
  input("type", "--clearmodifiers", path);
  input("key", "--clearmodifiers", "Return");
}

export async function checkZmodemOverwrite(evaluate) {
  const base = process.env.NETCATTY_TEST_ZMODEM_SSH_DIR;
  const port = Number(process.env.NETCATTY_TEST_ZMODEM_SSH_PORT);
  const rz = join(process.env.NETCATTY_TEST_LRZSZ || "/sandbox/lrzsz/usr/bin", "rz");
  assert.match(base ?? "", /^\/tmp\/netcatty-zmodem-ssh\.[A-Za-z0-9]+$/);
  assert(port > 0 && port <= 65535);
  const source = join(base, "local");
  const destination = join(base, "remote");
  await mkdir(source);
  await mkdir(destination);
  const filename = "existing report.bin";
  const localFile = join(source, filename);
  const remoteFile = join(destination, filename);
  const initial = Buffer.from("original-remote-content\n");
  const payload = Buffer.from(Uint8Array.from({ length: 128129 }, (_, index) => (index * 137 + (index >>> 4)) & 255));
  await writeFile(localFile, payload);
  await writeFile(remoteFile, initial);
  await chmod(remoteFile, 0o604);
  const id = "zmodem-overwrite-live-ssh";
  const idArg = JSON.stringify(id);
  const wait = async (expression, explanation) => {
    const end = Date.now() + 18000;
    while (Date.now() < end) {
      const result = await evaluate(expression);
      if (result) return result;
      await delay(110);
    }
    const detail = await evaluate("({ events: window.zOverwrite.events.slice(-6), requests: window.zOverwrite.requests, output: window.zOverwrite.output.slice(-400) })");
    throw new Error(`${explanation} ${JSON.stringify(detail)}`);
  };
  const write = (text) => evaluate(`window.netcatty.writeToSession(${idArg}, ${JSON.stringify(text)})`);
  const start = async (number) => {
    await write(`cd ${quote(destination)} && ${quote(rz)} -q; printf 'RZ-DONE-%s\\n' "$((10+${number}))"\r`);
    await wait(`window.zOverwrite.events.filter(event => event.type === 'detect').length === ${number}`, "The receiver did not start");
    await selectUploadFile(localFile);
    const request = await wait(`window.zOverwrite.requests[${number - 1}]`, "The same-name file was not offered for confirmation");
    assert.equal(request.sessionId, id);
    assert.equal(request.filename, filename);
    return request;
  };
  const respond = (request, action, applyToRest = false) => evaluate(
    `window.netcatty.respondZmodemOverwrite(${JSON.stringify({ requestId: request.requestId, action, applyToRest })})`,
  );
  const complete = (number) => wait(`window.zOverwrite.events.filter(event => event.type === 'complete').length === ${number}`, "The approved batch did not complete");
  const steady = (number) => wait(`window.zOverwrite.output.includes('RZ-DONE-${10 + number}')`, "The remote shell did not resume");
  try {
    const options = { sessionId: id, hostname: "127.0.0.1", port, username: "root", authMethod: "key",
      privateKey: await readFile(join(base, "client"), "utf8"), verifyHostKeys: true, cols: 100, rows: 32 };
    await evaluate(`(() => {
      const api = window.netcatty;
      const id = ${idArg};
      const state = window.zOverwrite = { events: [], requests: [], output: '' };
      state.dispose = [api.onHostKeyVerification(request => {
        if (request.sessionId === id) void api.respondHostKeyVerification(request.requestId, true);
      }), api.onZmodemEvent(id, event => state.events.push(event)),
      api.onZmodemOverwriteRequest(id, request => state.requests.push(request)),
      api.onSessionData(id, data => { state.output += data; api.ackSessionFlow(id, data.length); }, { replayBacklog: true })];
    })()`);
    assert.equal(await evaluate(`window.netcatty.startSSHSession(${JSON.stringify(options)})`), id);
    await write("printf 'SSH-%s\\n' READY\r");
    await wait("window.zOverwrite.output.includes('SSH-READY')", "The real OpenSSH shell did not start");

    const overwrite = await start(1);
    assert.deepEqual(await readFile(remoteFile), initial);
    await respond(overwrite, "overwrite");
    await complete(1);
    await steady(1);
    assert.deepEqual(await readFile(remoteFile), payload);
    assert.equal((await stat(remoteFile)).mode & 0o777, 0o604);
    assert.deepEqual(await readdir(destination), [filename]);

    await writeFile(localFile, "the sender's new version\n");
    const skip = await start(2);
    await respond(skip, "skip", true);
    await complete(2);
    await steady(2);
    assert.deepEqual(await readFile(remoteFile), payload);

    const cancelled = await start(3);
    await respond(cancelled, "cancel");
    await wait("window.zOverwrite.events.some(event => event.error === 'Transfer cancelled')", "Cancel did not end the transfer");
    await steady(3);
    assert.deepEqual(await readFile(remoteFile), payload);

    const stale = await start(4);
    const concurrent = "a concurrent writer's replacement\n";
    await writeFile(remoteFile, concurrent);
    await respond(stale, "overwrite");
    await wait("window.zOverwrite.events.some(event => event.error?.startsWith('Could not replace'))", "A concurrently changed file was not rejected");
    const deadline = Date.now() + 5000;
    while (Date.now() < deadline && (await readdir(destination)).length > 1) await delay(70);
    assert.deepEqual(await readdir(destination), [filename]);
    assert.equal(await readFile(remoteFile, "utf8"), concurrent);
    console.log("Real OpenSSH and lrzsz verified overwrite with mode preservation, skip, cancel and cleanup after a concurrent destination change.");
  } finally {
    await evaluate(`(async () => {
      window.zOverwrite?.dispose.forEach(dispose => dispose());
      await window.netcatty.closeSession(${idArg});
    })()`).catch(() => {});
  }
}
