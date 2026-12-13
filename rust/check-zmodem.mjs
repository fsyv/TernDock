import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Transform } from "node:stream";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";

function escapedTelnet(bytes) {
  const output = [];
  for (const byte of bytes) {
    output.push(byte);
    if (byte === 255) output.push(byte);
  }
  return Buffer.from(output);
}

function telnetDecoder() {
  let ignored = 0;
  return (bytes) => {
    const data = [];
    for (const byte of bytes) {
      if (ignored === 2) ignored = 0;
      else if (ignored === 1) {
        if (byte === 255) data.push(byte);
        ignored = byte >= 251 && byte <= 254 ? 2 : 0;
      } else if (byte === 255) ignored = 1;
      else data.push(byte);
    }
    return Buffer.from(data);
  };
}

export async function checkZmodem(evaluate, protocol = "SSH") {
  const telnet = protocol === "Telnet";
  const serial = protocol === "Serial";
  const serialPath = serial ? `\\\\.\\pipe\\netcatty-zmodem-${randomUUID()}` : undefined;
  const container = process.env.NETCATTY_TEST_LRZSZ_CONTAINER;
  const binaries = process.env.NETCATTY_TEST_LRZSZ || "/sandbox/lrzsz/usr/bin";
  if (process.platform === "win32") assert.match(container ?? "", /^netcatty-rust-linux-[a-f0-9]{8}$/);
  const folder = container ? execFileSync("docker", ["exec", container, "mktemp", "-d", "/tmp/netcatty-zmodem-fixture.XXXXXX"], {
    encoding: "utf8", timeout: 8000, windowsHide: true,
  }).trim() : await mkdtemp(join(tmpdir(), "netcatty-zmodem-fixture."));
  if (container) assert.match(folder, /^\/tmp\/netcatty-zmodem-fixture\.[A-Za-z0-9]{6}$/);
  const peers = new Set();
  const processes = new Set();
  let active;
  let shell;
  let blockNextTransfer = false;
  let blocked = false;
  let remotePromptCount = 0;
  const prompt = () => {
    remotePromptCount++;
    shell.write(`\r\nfixture-${remotePromptCount}$ `);
  };
  const run = (binary, args) => {
    const path = `${binaries}/${binary}`;
    return spawn(container ? "docker" : path, container ? ["exec", "-i", "-w", folder, container, path, ...args] : args, {
      cwd: container ? undefined : folder, stdio: ["pipe", "pipe", "pipe"], windowsHide: true,
    });
  };
  const track = client => {
    peers.add(client);
    client.on("error", () => {});
    client.on("close", () => peers.delete(client));
  };
  const startShell = connection => {
    shell = connection;
    const decode = telnet ? telnetDecoder() : bytes => bytes;
    if (telnet) shell.write(Buffer.from([255, 251, 3]));
    prompt();
    let command = "";
    shell.on("data", incoming => {
      const bytes = decode(incoming);
      if (active) {
        if (!blocked || bytes.includes(Buffer.from([0x18, 0x18, 0x18, 0x18, 0x18]))) active.stdin.write(bytes);
        return;
      }
      command += bytes.toString("utf8");
      if (!/[\r\n]/.test(command)) return;
      const [line] = command.split(/[\r\n]/);
      command = "";
      if (line === "status") {
        prompt();
        return;
      }
      if (line === "bare-star") {
        shell.write("literal-and-final *");
        return;
      }
      const download = line === "sz -q actual.bin";
      if (!download && line !== "rz -y" && line !== "rz -y -q") return;
      const child = download ? run("sz", ["-q", "actual.bin"]) : run("rz", ["-q", "-y"]);
      processes.add(child);
      active = child;
      blocked = blockNextTransfer;
      blockNextTransfer = false;
      child.stdin.on("error", () => {});
      const output = telnet ? child.stdout.pipe(new Transform({ transform(bytes, _encoding, callback) {
        callback(null, escapedTelnet(bytes));
      } })) : child.stdout;
      output.pipe(shell, { end: false });
      child.stderr.resume();
      child.on("close", () => {
        processes.delete(child);
        if (active === child) active = undefined;
        if (!shell.destroyed) prompt();
      });
    });
  };
  const server = telnet || serial ? net.createServer(connection => {
    track(connection);
    startShell(connection);
  }) : new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, client => {
    track(client);
    client.on("authentication", auth => {
      if (auth.method === "password" && auth.username === "fixture" && auth.password === "fixture-only") auth.accept();
      else auth.reject(["password"]);
    });
    client.on("ready", () => client.on("session", accept => {
      const session = accept();
      session.on("pty", acceptPty => acceptPty?.());
      session.on("shell", acceptShell => startShell(acceptShell()));
    }));
  });
  if (serialPath) server.listen(serialPath);
  else server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const id = `zmodem-${protocol.toLowerCase()}-fixture`;
  const idJs = JSON.stringify(id);
  const wait = async (expression, explanation) => {
    const end = Date.now() + 15000;
    while (Date.now() < end) {
      const result = await evaluate(expression);
      if (result) return result;
      await delay(100);
    }
    const detail = await evaluate("({ events: window.zFixture.events.slice(-5), output: window.zFixture.output.slice(-300) })");
    throw new Error(`${explanation} ${JSON.stringify(detail)}`);
  };
  const write = text => evaluate(`window.netcatty.writeToSession(${idJs}, ${JSON.stringify(text)})`);
  try {
    await evaluate(`(() => {
      const api = window.netcatty;
      const id = ${idJs};
      const state = window.zFixture = { events: [], output: '' };
      state.dispose = [api.onZmodemEvent(id, event => state.events.push(event)),
        api.onSessionData(id, data => { state.output += data; api.ackSessionFlow(id, data.length); }, { replayBacklog: true })];
    })()`);
    const options = serial ? { sessionId: id, path: serialPath, baudRate: 115200 } : { sessionId: id, hostname: "127.0.0.1", port: server.address().port,
      ...(!telnet && { username: "fixture", password: "fixture-only", authMethod: "password", verifyHostKeys: false }) };
    const starter = serial ? "startSerialSession" : telnet ? "startTelnetSession" : "startSSHSession";
    assert.equal(await evaluate(`window.netcatty.${starter}(${JSON.stringify(options)})`), id);
    await wait("window.zFixture.output.includes('fixture-1$')", `The ${protocol} terminal did not open`);
    await write("bare-star\r");
    await wait("window.zFixture.output.endsWith('literal-and-final *')", "An ordinary star remained buffered as a ZMODEM preamble");
    const payload = Uint8Array.from({ length: 170003 }, (_, index) => (index * 77 + Math.floor(index / 19)) & 255);
    const expected = createHash("sha256").update(payload).digest("hex");
    const files = `(() => {
      const bytes = Uint8Array.from({ length: ${payload.length} }, (_, index) => (index * 77 + Math.floor(index / 19)) & 255);
      return [{ name: 'clipboard.bin', remoteName: 'actual.bin', data: bytes.buffer },
        { name: 'empty.bin', remoteName: 'empty.bin', data: new ArrayBuffer(0) }];
    })()`;
    assert.deepEqual(await evaluate(`window.netcatty.startZmodemDragDropUpload(${idJs}, ${files}, ${JSON.stringify("rz -y -q\r")})`), { success: true });
    await wait("window.zFixture.events.some(event => event.type === 'complete')", "The ZMODEM upload did not finish");
    await wait("window.zFixture.output.includes('fixture-2$')", "The terminal did not resume after transfer");
    const actual = container ? execFileSync("docker", ["exec", container, "sha256sum", `${folder}/actual.bin`], {
      encoding: "utf8", timeout: 8000, windowsHide: true,
    }).split(/\s+/)[0] : createHash("sha256").update(await readFile(join(folder, "actual.bin"))).digest("hex");
    assert.equal(actual, expected);
    const events = await evaluate("window.zFixture.events");
    assert.equal(events[0].transferType, "upload");
    assert(events.some(event => event.filename === "actual.bin" && event.transferred === payload.length));
    assert(events.some(event => event.filename === "empty.bin" && event.total === 0));
    blockNextTransfer = true;
    assert.deepEqual(await evaluate(`window.netcatty.startZmodemDragDropUpload(${idJs}, ${files})`), { success: true });
    await wait("window.zFixture.events.filter(event => event.type === 'detect').length === 2", "The second upload was not detected");
    await evaluate(`window.netcatty.cancelZmodem(${idJs})`);
    await wait("window.zFixture.events.some(event => event.type === 'error' && /cancelled/i.test(event.error))", "The cancelled upload did not report an error");
    await wait("window.zFixture.output.includes('fixture-3$')", "The terminal did not recover after cancel");
    await write("status\r");
    await wait("window.zFixture.output.includes('fixture-4$')", "The terminal stopped accepting input after cancel");
    const rendered = await evaluate("window.zFixture.output");
    assert(!rendered.includes("**\x18B"), "The terminal displayed a protocol preamble");
    assert(!rendered.includes("\x18".repeat(5)), "The terminal displayed a protocol abort sequence");
    console.log(`ZMODEM transferred and verified a binary batch through ${protocol}, cancelled a second transfer and restored terminal output.`);
    if (process.platform === "linux" && !container && protocol === "SSH" && process.argv.includes("--zmodem-dialog")) {
      await delay(1100);
      const download = join(folder, "download");
      await mkdir(download);
      await writeFile(join(download, "actual.bin"), "preserve me");
      await write("sz -q actual.bin\r");
      await wait("window.zFixture.events.some(event => event.type === 'detect' && event.transferType === 'download')", "The remote send was not detected");
      const end = Date.now() + 10000;
      let dialog;
      while (Date.now() < end) {
        const search = spawnSync("xdotool", ["search", "--onlyvisible", "--name", "Select download directory [(]ZMODEM[)]"], { encoding: "utf8", timeout: 2000 });
        if (search.status === 0 && search.stdout.trim()) {
          dialog = search.stdout.trim().split(/\s+/)[0];
          break;
        }
        await delay(100);
      }
      assert(dialog, "The native ZMODEM directory picker did not open");
      // The isolated GTK picker opens on Recent. Switch to its /tmp shortcut
      // so the folder location can be accepted from a browsable directory.
      execFileSync("xdotool", ["windowactivate", "--sync", dialog, "mousemove", "--window", dialog, "43", "137", "click", "1"], { timeout: 4000 });
      await delay(300);
      execFileSync("xdotool", ["key", "--clearmodifiers", "ctrl+l"], { timeout: 4000 });
      await delay(200);
      execFileSync("xdotool", ["key", "--clearmodifiers", "ctrl+a"], { timeout: 4000 });
      execFileSync("xdotool", ["type", "--clearmodifiers", download], { timeout: 4000 });
      execFileSync("xdotool", ["key", "--clearmodifiers", "Return"], { timeout: 4000 });
      await delay(300);
      if (spawnSync("xdotool", ["search", "--onlyvisible", "--name", "Select download directory [(]ZMODEM[)]"], { timeout: 2000 }).status === 0) {
        execFileSync("xdotool", ["key", "--clearmodifiers", "alt+o"], { timeout: 4000 });
      }
      await wait("window.zFixture.events.filter(event => event.type === 'complete').length === 2", "The native ZMODEM download did not finish");
      assert.equal(await readFile(join(download, "actual.bin"), "utf8"), "preserve me");
      assert.equal(createHash("sha256").update(await readFile(join(download, "actual (1).bin"))).digest("hex"), expected);
      await wait("window.zFixture.output.includes('fixture-5$')", "The SSH shell did not resume after downloading");
      console.log("The native folder picker received a real lrzsz download and preserved the pre-existing file under its original name.");
    }
  } finally {
    await evaluate(`(async () => {
      window.zFixture?.dispose.forEach(dispose => dispose());
      await window.netcatty.closeSession(${idJs});
    })()`).catch(() => {});
    for (const client of peers) client.destroy();
    for (const child of processes) child.kill();
    server.close();
    if (container) {
      execFileSync("docker", ["exec", container, "rm", "-rf", "--", folder], { timeout: 8000, windowsHide: true });
    } else {
      await rm(folder, { recursive: true, force: true });
    }
  }
}
