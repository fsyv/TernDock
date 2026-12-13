import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";

export async function checkMosh(evaluate) {
  const loopback = "127.0.0.1";
  const fixtureContainer = process.env.NETCATTY_TEST_MOSH_CONTAINER;
  const containerPort = 60137;
  if (process.platform === "win32") {
    assert.match(fixtureContainer || "", /^netcatty-rust-mosh-[a-f0-9]{8}$/);
  }
  const mapped = fixtureContainer && execFileSync("docker", ["port", fixtureContainer, containerPort + "/udp"], {
    encoding: "utf8", timeout: 8000, windowsHide: true,
  }).trim().match(/^127\.0\.0\.1:(\d+)$/);
  assert(!fixtureContainer || mapped, "The Mosh test container must publish a loopback UDP port");
  const sockets = new Set();
  const launchers = new Set();
  let passwordAttempts = 0;
  let handshakes = 0;
  let expectedKey;
  const server = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, client => {
    sockets.add(client);
    client.on("error", () => {});
    client.on("close", () => sockets.delete(client));
    client.on("authentication", auth => {
      if (auth.method === "password") passwordAttempts++;
      if (auth.method === "password" && auth.username === "mosh-fixture" && auth.password === "loopback-only") auth.accept();
      else auth.reject(["password"]);
    });
    client.on("ready", () => client.on("session", accept => {
      const session = accept();
      session.on("pty", acceptPty => acceptPty?.());
      session.on("exec", (acceptExec, reject, info) => {
        if (!info.command.includes("exec mosh-server new -s -c 256")) {
          reject();
          return;
        }
        handshakes++;
        const channel = acceptExec();
        channel.write("MOSH IP " + loopback + "\n");
        const binary = fixtureContainer ? "docker" : process.env.NETCATTY_TEST_MOSH_SERVER || "/usr/bin/mosh-server";
        const libraries = process.env.NETCATTY_TEST_MOSH_LIBRARY_PATH;
        const args = fixtureContainer ? [
          "exec", "-e", "LANG=C.UTF-8", "-e", "TERM=xterm-256color", "-e", "SHELL=/bin/sh",
          "-e", "MOSH_SERVER_NETWORK_TMOUT=8", "-e", "LD_LIBRARY_PATH=/mosh-fixture",
          fixtureContainer, "/mosh-fixture/mosh-server", "new", "-c", "256", "-p", String(containerPort),
        ] : ["new", "-s", "-c", "256"];
        const child = spawn(binary, args, {
          env: {
            ...process.env, ...(libraries ? { LD_LIBRARY_PATH: libraries } : {}),
            LANG: "C.UTF-8", LC_ALL: "C.UTF-8", TERM: "xterm-256color",
            SHELL: "/bin/sh", SSH_CONNECTION: `${loopback} 12345 ${loopback} 22`,
            MOSH_SERVER_NETWORK_TMOUT: "8", MOSH_SERVER_SIGNAL_TMOUT: "1",
          },
          stdio: ["ignore", "pipe", "pipe"],
          windowsHide: true,
        });
        launchers.add(child);
        let report = "";
        child.stdout.setEncoding("utf8");
        child.stdout.on("data", text => { report += text; });
        child.stderr.on("data", bytes => { if (!channel.destroyed) channel.stderr.write(bytes); });
        child.on("error", () => { if (!channel.destroyed) channel.end(); });
        child.on("close", status => {
          launchers.delete(child);
          if (!channel.destroyed) {
            expectedKey ||= /MOSH CONNECT \d+ (\S+)/.exec(report)?.[1];
            if (mapped) report = report.replace(/^MOSH CONNECT \d+ /m, "MOSH CONNECT " + mapped[1] + " ");
            channel.write(report);
            channel.exit(status ?? 1);
            channel.end();
          }
        });
      });
    }));
  });
  server.listen(0, loopback);
  await once(server, "listening");
  const options = {
    hostname: loopback, port: server.address().port, username: "mosh-fixture",
    password: "loopback-only", authMethod: "password", verifyHostKeys: true,
    sessionId: "real-mosh-fixture", cols: 80, rows: 24,
  };
  const wait = async (predicate, explanation) => {
    const deadline = Date.now() + 15000;
    while (Date.now() < deadline) {
      const result = await evaluate(predicate);
      if (result) return result;
      await delay(120);
    }
    const details = await evaluate(`(() => {
      const { output, exit } = window.moshFixture;
      return { output: output.slice(-500).replace(/[A-Za-z0-9+/]{22,}={0,2}/g, "[omitted]"), exit };
    })()`);
    throw new Error(explanation + " " + JSON.stringify(details));
  };
  try {
    await evaluate(`(() => {
      const api = window.netcatty;
      const id = ${JSON.stringify(options.sessionId)};
      const state = { output: '', decisions: 0, accept: false };
      window.moshFixture = state;
      state.dispose = [
        api.onHostKeyVerification(request => {
          if (request.sessionId !== id) return;
          state.decisions++;
          void api.respondHostKeyVerification(request.requestId, state.accept);
        }),
      ];
      state.listen = () => state.dispose.push(
        api.onMoshSessionReady(id, event => { state.ready = event; }),
        api.onSessionData(id, data => {
          const lastBytes = state.output.slice(-3) + data;
          state.output += data;
          // A direct bridge fixture has no xterm instance to answer ConPTY's
          // cursor-position request during mosh-client startup.
          if (lastBytes.includes("\x1b[6n")) void api.writeToSession(id, "\x1b[1;1R");
          api.ackSessionFlow(id, data.length);
        }, { replayBacklog: true }),
        api.onSessionExit(id, event => { state.exit = event; }),
      );
    })()`);
    const connect = (epoch) => evaluate(`window.netcatty.startMoshSession(${JSON.stringify({ ...options, bootEpoch: epoch })})
      .then(id => ({ id }), error => ({ error: error?.message || String(error) }))`);
    const denied = await connect(1);
    assert.equal(typeof denied.error, "string");
    assert.equal(await evaluate("window.moshFixture.decisions"), 1, denied.error);
    assert.equal(passwordAttempts, 0);
    assert.equal(handshakes, 0);
    await evaluate("(() => { window.moshFixture.accept = true; window.moshFixture.listen(); })()");
    assert.deepEqual(await connect(2), { id: options.sessionId });
    await wait("window.moshFixture.ready?.bootEpoch === 2", "Mosh did not report readiness for the current launch");
    assert.equal(await evaluate("window.moshFixture.decisions"), 2);
    assert.equal(passwordAttempts, 1);
    assert.equal(handshakes, 1);
    const write = (text) => evaluate(`window.netcatty.writeToSession(${JSON.stringify(options.sessionId)}, ${JSON.stringify(text)})`);
    if (process.platform === "win32") {
      await wait("window.moshFixture.output.includes('#')", "ConPTY did not show the remote shell after its cursor report");
    }
    await write("printf 'MOSH-%s\\n' \"$((31 + 7))\"\r");
    await wait("window.moshFixture.output.includes('MOSH-38')", "The remote Mosh shell did not return command output");
    await evaluate(`window.netcatty.resizeSession(${JSON.stringify(options.sessionId)}, 94, 32)`);
    await delay(400);
    await write("stty size\r");
    await wait("window.moshFixture.output.includes('32 94')", "The remote Mosh PTY did not adopt the new size");
    assert(expectedKey, "The real mosh-server did not produce a connection key");
    const output = await evaluate("window.moshFixture.output");
    assert(!output.includes(expectedKey) && !/MOSH (?:CONNECT|IP)/.test(output), "Mosh handshake bytes reached the terminal");
    if (process.argv.includes("--pty-zmodem") && !fixtureContainer && process.platform !== "win32") {
      const folder = await mkdtemp(join(tmpdir(), "netcatty-mosh-zmodem-"));
      const receiver = join(process.env.NETCATTY_TEST_LRZSZ || "/sandbox/lrzsz/usr/bin", "rz");
      const quote = (path) => `'${path.replaceAll("'", "'\\''")}'`;
      const command = `(cd ${quote(folder)} && timeout 4 ${quote(receiver)} -q); printf '%s%s\\n' 'MOSH-RZ-' 'RETURNED'\r`;
      const id = JSON.stringify(options.sessionId);
      try {
        await evaluate(`(() => {
          const state = window.moshFixture;
          state.zmodem = [];
          state.dispose.push(window.netcatty.onZmodemEvent(${id}, event => state.zmodem.push(event)));
        })()`);
        const started = await evaluate(`window.netcatty.startZmodemDragDropUpload(${id}, [
          {name:'fixture.dat', remoteName:'fixture.dat', data:new Uint8Array([1,2,3]).buffer},
        ], ${JSON.stringify(command)})`);
        assert.deepEqual(started, { success: true });
        await wait("/(?:�\\*|\\*\\*)B01[0-9a-f]{12}/.test(window.moshFixture.output)", "the Mosh screen did not show the real receiver's hex header");
        assert.equal(await evaluate("window.moshFixture.zmodem.some(event => event.type === 'detect')"), false);
        await evaluate(`window.netcatty.cancelZmodem(${id}, { interrupt: false })`);
        await wait("window.moshFixture.output.includes('MOSH-RZ-RETURNED')", "the Mosh shell did not resume after the probe");
        assert.deepEqual(await readdir(folder), []);
        console.log("The stock Mosh server painted lrzsz's header without its control byte. Netcatty released the pending upload for the existing SFTP fallback.");
      } finally {
        await evaluate(`window.netcatty.cancelZmodem(${id}, { interrupt: false })`).catch(() => {});
        await rm(folder, { recursive: true, force: true });
      }
    }
    await write("exit\r");
    const exited = await wait("window.moshFixture.exit", "The local Mosh PTY did not report the remote exit");
    assert.equal(exited.reason, "exited");
    assert.equal(exited.exitCode, 0);
    console.log("A real mosh-server accepted authenticated SSH bootstrap and completed a UDP session with command input, resize and normal exit. Its connection key stayed out of WebView output.");
  } finally {
    await evaluate(`(async () => {
      window.moshFixture?.dispose.forEach(dispose => dispose());
      await window.netcatty.closeSession(${JSON.stringify(options.sessionId)});
    })()`).catch(() => {});
    for (const client of sockets) client.destroy();
    for (const child of launchers) child.kill();
    server.close();
  }
}
