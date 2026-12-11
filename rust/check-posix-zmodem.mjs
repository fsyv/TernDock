import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const shellQuote = (value) => `'${value.replaceAll("'", "'\\''")}'`;

export async function checkPtyZmodem(evaluate, id, protocol) {
  const binary = join(process.env.NETCATTY_TEST_LRZSZ || "/sandbox/lrzsz/usr/bin", "rz");
  const folder = await mkdtemp(join(tmpdir(), "netcatty-zmodem-pty-"));
  const idArg = JSON.stringify(id);
  const wait = async (expression, message) => {
    const end = Date.now() + 15000;
    while (Date.now() < end) {
      const result = await evaluate(expression);
      if (result) return result;
      await delay(100);
    }
    const details = await evaluate("({ output: window.ptyZmodem.output.slice(-350), events: window.ptyZmodem.events.slice(-5) })");
    throw new Error(`${protocol}: ${message} ${JSON.stringify(details)}`);
  };
  const write = (text) => evaluate(`window.netcatty.writeToSession(${idArg}, ${JSON.stringify(text)})`);
  try {
    await evaluate(`(() => {
      const api = window.netcatty;
      const id = ${idArg};
      const state = window.ptyZmodem = { events: [], output: '' };
      state.dispose = [api.onZmodemEvent(id, event => state.events.push(event)),
        api.onSessionData(id, data => { state.output += data; api.ackSessionFlow(id, data.length); }, { replayBacklog: true }),
        api.onSessionExit(id, event => { state.exit = event; })];
    })()`);
    if (protocol === "local") {
      const options = { sessionId: id, shell: "/bin/bash", shellArgs: ["--noprofile", "--norc"], cwd: folder,
        env: { PS1: "fixture-pty$ " }, cols: 80, rows: 24 };
      assert.equal(await evaluate(`window.netcatty.startLocalSession(${JSON.stringify(options)})`), id);
      await wait("window.ptyZmodem.output.includes('fixture-pty$')", "the local shell did not start");
    }
    const payload = Uint8Array.from({ length: 227321 }, (_, index) => (index * 91 + (index >>> 4)) & 255);
    const command = `(cd ${shellQuote(folder)} && ${shellQuote(binary)} -q -y)\r`;
    const request = evaluate(`(() => {
      const contents = Uint8Array.from({ length: ${payload.length} }, (_, index) => (index * 91 + (index >>> 4)) & 255);
      return window.netcatty.startZmodemDragDropUpload(${idArg}, [
        { name: 'source.dat', remoteName: 'received.dat', data: contents.buffer },
        { name: 'empty.dat', remoteName: 'empty.dat', data: new ArrayBuffer(0) },
      ], ${JSON.stringify(command)});
    })()`);
    assert.deepEqual(await request, { success: true });
    await wait("window.ptyZmodem.events.some(event => event.type === 'complete')", "the ZMODEM batch did not finish");
    assert.deepEqual(new Uint8Array(await readFile(join(folder, "received.dat"))), payload);
    assert.equal((await readFile(join(folder, "empty.dat"))).length, 0);
    await write("printf 'PTY-%s\\n' ZMODEM-READY\r");
    await wait("window.ptyZmodem.output.includes('PTY-ZMODEM-READY')", "the terminal did not resume after the transfer");
    // eslint-disable-next-line no-control-regex -- CAN is part of the ZMODEM frame.
    assert(!/\*\*\x18B|\x18{5}/.test(await evaluate("window.ptyZmodem.output")), "protocol framing reached the terminal");
    if (protocol === "local") {
      await write("printf '%s%s' 'tail-' 'before-exit'; exit 7\r");
      const exit = await wait("window.ptyZmodem.exit", "the local terminal did not report exit");
      assert.equal(exit.exitCode, 7);
      assert((await evaluate("window.ptyZmodem.output")).includes("tail-before-exit"));
    }
    console.log(`A real lrzsz peer verified the ${protocol} PTY upload and subsequent shell command.`);
  } finally {
    await evaluate(`(async () => {
      window.ptyZmodem?.dispose.forEach(dispose => dispose());
      if (${protocol === "local"}) await window.netcatty.closeSession(${idArg});
      else window.netcatty.cancelZmodem(${idArg});
    })()`).catch(() => {});
    await rm(folder, { recursive: true, force: true });
  }
}
