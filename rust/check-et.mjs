import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import net from "node:net";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";
import { checkPtyZmodem } from "./check-posix-zmodem.mjs";

export async function checkEt(evaluate) {
  const hostname = "127.0.0.1";
  const sessionId = "et-fixture";
  const container = process.env.NETCATTY_TEST_ET_CONTAINER;
  const serverPort = Number(process.env.NETCATTY_TEST_ET_SERVER_PORT || 60222);
  const destinationPort = Number(process.env.NETCATTY_TEST_ET_JUMP_TARGET_PORT || 0);
  if (process.platform === "win32") {
    assert.match(container || "", /^netcatty-rust-et-[a-f0-9]{8}$/);
  }
  const mapped = container && execFileSync("docker", ["port", container, `${serverPort}/tcp`], {
    encoding: "utf8", timeout: 8000, windowsHide: true,
  }).trim().match(/^127\.0\.0\.1:(\d+)$/);
  assert(!container || mapped, "The ET test container must publish TCP on loopback");
  const upstreamPort = Number(mapped?.[1] || serverPort);
  const etterminal = process.env.NETCATTY_TEST_ET_TERMINAL;
  assert(etterminal, "The fixture requires the path to etterminal");
  const environment = {
    ...(process.env.NETCATTY_TEST_ET_LIBRARY_PATH ? { LD_LIBRARY_PATH: process.env.NETCATTY_TEST_ET_LIBRARY_PATH } : {}),
    ET_NO_TELEMETRY: "1", SHELL: "/bin/sh", TERM: "xterm-256color",
  };
  const launchers = new Set();
  const connections = new Set();
  const tunnelSockets = new Set();
  let tunnelConnections = 0;
  const interrupter = net.createServer(client => {
    tunnelConnections++;
    const upstream = net.connect(upstreamPort, hostname);
    for (const socket of [client, upstream]) {
      tunnelSockets.add(socket);
      socket.on("error", () => socket.destroy());
      socket.on("close", () => tunnelSockets.delete(socket));
    }
    client.on("close", () => upstream.destroy());
    upstream.on("close", () => client.destroy());
    client.pipe(upstream).pipe(client);
  });
  let authAttempts = 0;
  let bootstraps = 0;
  let jumpBootstraps = 0;
  let negotiatedKey;
  const passwords = new Map([["et-fixture", "loopback-only"], ["et-jump", "fixture-jump"], ["et-destination", "fixture-destination"]]);
  const server = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, connection => {
    let username;
    connections.add(connection);
    connection.on("error", () => {});
    connection.on("close", () => connections.delete(connection));
    connection.on("authentication", auth => {
      if (auth.method === "password") authAttempts++;
      if (auth.method === "password" && passwords.get(auth.username) === auth.password) {
        username = auth.username;
        auth.accept();
      } else auth.reject(["password"]);
    });
    connection.on("tcpip", (accept, reject, info) => {
      if (username !== "et-jump" || info.destIP !== hostname || info.destPort !== server.address().port) {
        reject();
        return;
      }
      const socket = net.connect(info.destPort, hostname);
      socket.once("error", () => reject());
      socket.once("connect", () => {
        const channel = accept();
        socket.removeAllListeners("error");
        socket.on("error", () => channel.destroy());
        channel.on("close", () => socket.destroy());
        socket.pipe(channel).pipe(socket);
      });
    });
    connection.on("ready", () => connection.on("session", accept => {
      accept().on("exec", (acceptExec, reject, info) => {
        const bootstrap = /^printf '%s\\n' '([a-z\d]{16}\/[a-z\d]{32}_xterm-256color)' \| etterminal --verbose=0(?: (--jump --dsthost='127\.0\.0\.1' --dstport=(\d+)))?$/i.exec(info.command);
        const isJump = Boolean(bootstrap?.[2]);
        if (!bootstrap || isJump !== (username === "et-jump") || (isJump && Number(bootstrap[3]) !== destinationPort)) {
          reject();
          return;
        }
        if (isJump) jumpBootstraps++;
        else bootstraps++;
        const channel = acceptExec();
        const args = [etterminal, "--verbose=0"];
        if (isJump) args.push("--jump", `--dsthost=${hostname}`, `--dstport=${destinationPort}`);
        if (username === "et-destination") args.push("--serverfifo=/tmp/netcatty-et-jump-target");
        const child = spawn(container ? "docker" : etterminal, container ? [
          "exec", "-i", ...Object.entries(environment).flatMap(([key, value]) => ["-e", `${key}=${value}`]), container, ...args,
        ] : args.slice(1), {
          env: { ...process.env, ...environment },
          stdio: ["pipe", "pipe", "pipe"], windowsHide: true,
        });
        launchers.add(child);
        child.stdin.on("error", () => {});
        child.stdin.end(`${bootstrap[1]}\n`);
        let output = "";
        child.stdout.setEncoding("utf8");
        child.stdout.on("data", text => { output += text; });
        child.stderr.resume();
        child.on("error", () => { if (!channel.destroyed) channel.end(); });
        child.on("close", status => {
          launchers.delete(child);
          if (!channel.destroyed) {
            negotiatedKey = /^IDPASSKEY:[A-Za-z\d]{16}\/([A-Za-z\d]{32})\s*$/m.exec(output)?.[1];
            channel.write(output);
            channel.exit(status ?? 1);
            channel.end();
          }
        });
      });
    }));
  });
  server.listen(0, hostname);
  interrupter.listen(0, hostname);
  await Promise.all([once(server, "listening"), once(interrupter, "listening")]);
  const etPort = interrupter.address().port;
  const options = {
    hostname, sessionId, etPort, username: "et-fixture", authMethod: "password",
    password: "loopback-only", port: server.address().port, cols: 80, rows: 24,
  };
  const id = JSON.stringify(sessionId);
  const wait = async (predicate, explanation) => {
    const deadline = Date.now() + 15000;
    while (Date.now() < deadline) {
      const result = await evaluate(predicate);
      if (result) return result;
      await delay(120);
    }
    const state = await evaluate(`({ exit: window.etFixture.exit, output: window.etFixture.output
      .slice(-400).replace(/[A-Za-z0-9+/]{16,}/g, '[omitted]') })`);
    throw new Error(`${explanation} ${JSON.stringify(state)}`);
  };
  try {
    await evaluate(`(() => {
      const api = window.netcatty;
      const id = ${id};
      const state = { allow: false, decisions: 0, output: '', exit: null };
      window.etFixture = state;
      state.listeners = [api.onHostKeyVerification(request => {
        if (request.sessionId !== id) return;
        state.decisions++;
        void api.respondHostKeyVerification(request.requestId, state.allow);
      })];
      state.listen = () => state.listeners.push(api.onSessionData(id, data => {
        const incoming = state.output.slice(-3) + data;
        state.output += data;
        if (incoming.includes('\x1b[6n')) void api.writeToSession(id, '\x1b[1;1R');
        api.ackSessionFlow(id, data.length);
      }, { replayBacklog: true }), api.onSessionExit(id, event => { state.exit = event; }));
    })()`);
    const start = (bootEpoch, override = {}) => evaluate(`window.netcatty.startEtSession(${JSON.stringify({ ...options, ...override, bootEpoch })})
      .then(id => ({ id }), error => ({ error: error?.message || String(error) }))`);
    assert.match((await start(1)).error, /(?:host|server) key/i);
    assert.equal(authAttempts, 0);
    assert.equal(bootstraps, 0);
    await evaluate("(() => { window.etFixture.allow = true; window.etFixture.listen(); })()");
    assert.deepEqual(await start(2), { id: sessionId });
    assert.equal(await evaluate("window.etFixture.decisions"), 2);
    assert.equal(authAttempts, 1);
    assert.equal(bootstraps, 1);
    const write = text => evaluate(`window.netcatty.writeToSession(${id}, ${JSON.stringify(text)})`);
    await wait("window.etFixture.output.includes('# ')", "The ET shell prompt did not arrive");
    if (process.argv.includes("--pty-zmodem") && !container && process.platform !== "win32") {
      await checkPtyZmodem(evaluate, sessionId, "Eternal Terminal");
    }
    await write("printf 'ET-%s\\n' \"$((35 + 8))\"\r");
    await wait("window.etFixture.output.includes('ET-43')", "The ET shell did not return command output");
    await evaluate(`window.netcatty.resizeSession(${id}, 97, 31)`);
    await delay(650);
    await write("stty size\r");
    await wait("window.etFixture.output.includes('31 97')", "The ET remote PTY did not adopt the new size");
    await write("et_fixture_loc=original\r");
    await wait("window.etFixture.output.includes('et_fixture_loc=original')", "The ET shell did not accept state before reconnecting");
    const before = tunnelConnections;
    for (const socket of tunnelSockets) socket.destroy();
    const reconnectDeadline = Date.now() + 13000;
    while (tunnelConnections === before && Date.now() < reconnectDeadline) await delay(100);
    assert(tunnelConnections > before, "ET did not reconnect after its TCP connection was interrupted");
    await write("printf 'ET-RECONNECTED-%s\\n' \"$et_fixture_loc\"\r");
    await wait("window.etFixture.output.includes('ET-RECONNECTED-original')", "ET did not resume the original remote shell");
    assert.equal(bootstraps, 1);
    assert(negotiatedKey, "The real ET server did not produce a connection key");
    const output = await evaluate("window.etFixture.output");
    assert(!output.includes(negotiatedKey) && !output.includes("IDPASSKEY:"), "ET handshake bytes reached the terminal");
    await write("exit\r");
    const exit = await wait("window.etFixture.exit", "The ET terminal did not exit");
    assert.equal(exit.exitCode, 0);
    console.log("Eternal Terminal completed native SSH authentication, an encrypted remote shell, input, resize, reconnection to the same shell and exit. The ET session key stayed out of WebView output.");
    if (destinationPort) {
      await evaluate("(() => { Object.assign(window.etFixture, { exit: null, output: '' }); })()");
      const jumping = await start(3, {
        etPort: destinationPort, username: "et-destination", password: "fixture-destination",
        jumpHosts: [{ hostname, port: server.address().port, etPort, username: "et-jump", password: "fixture-jump", authMethod: "password" }],
      });
      assert.deepEqual(jumping, { id: sessionId });
      assert.equal(bootstraps, 2);
      assert.equal(jumpBootstraps, 1);
      assert.equal(authAttempts, 3);
      await wait("window.etFixture.output.includes('# ')", "The ET jump did not connect to the remote shell");
      await write("printf 'VIA-ET-%s\\n' \"$((17 + 45))\"\r");
      await wait("window.etFixture.output.includes('VIA-ET-62')", "The ET jump did not deliver the remote shell output");
      await write("exit\r");
      const forwardedExit = await wait("window.etFixture.exit", "The jump session did not report exit");
      assert.equal(forwardedExit.exitCode, 0);
      console.log("ET used independent SSH credentials and explicit ET ports for both the bastion and destination.");
    }
  } finally {
    await evaluate(`(async () => {
      window.etFixture?.listeners.forEach(dispose => dispose());
      await window.netcatty.closeSession(${id});
    })()`).catch(() => {});
    for (const child of launchers) child.kill();
    for (const connection of connections) connection.destroy();
    for (const socket of tunnelSockets) socket.destroy();
    interrupter.close();
    server.close();
  }
}
