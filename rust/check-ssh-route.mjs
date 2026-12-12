import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { once } from "node:events";
import { writeFile } from "node:fs/promises";
import { createConnection, createServer } from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";

const localhost = "127.0.0.1";

export async function listen(server) {
  server.listen(0, localhost);
  await once(server, "listening");
  return server.address().port;
}

export async function bytes(socket, size) {
  while (!socket.destroyed) {
    const data = socket.read(size);
    if (data) return data;
    await new Promise((resolve, reject) => {
      const finish = () => {
        socket.removeListener("readable", finish);
        socket.removeListener("end", finish);
        socket.removeListener("close", finish);
        if (socket.destroyed || socket.readableEnded) reject(new Error("Proxy peer closed"));
        else resolve();
      };
      socket.once("readable", finish);
      socket.once("end", finish);
      socket.once("close", finish);
    });
  }
  throw new Error("Proxy peer closed");
}

export function relay(left, right) {
  left.on("error", () => right.destroy());
  right.on("error", () => left.destroy());
  left.on("close", () => right.destroy());
  right.on("close", () => left.destroy());
  left.pipe(right).pipe(left);
}

async function proxyFixture(errors, cleanup, handler) {
  const sockets = new Set();
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.on("error", () => {});
    socket.on("close", () => sockets.delete(socket));
    handler(socket).catch((error) => {
      errors.push(error);
      socket.destroy();
    });
  });
  cleanup.push(() => {
    for (const socket of sockets) socket.destroy();
    server.close();
  });
  return listen(server);
}

async function jumpFixture(cleanup, credentials, destination, config = {}) {
  const clients = new Set();
  const stats = { auth: 0, forwarded: 0, clients };
  const server = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private], ...config }, (client) => {
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    client.on("authentication", (context) => {
      stats.auth++;
      if (context.method === "password" && context.username === credentials.username && context.password === credentials.password) {
        context.accept();
      } else {
        context.reject(["password"]);
      }
    });
    client.on("tcpip", (accept, reject, address) => {
      const next = destination();
      if (address.destIP !== next.name || address.destPort !== next.port) return reject();
      stats.forwarded++;
      const target = createConnection({ host: localhost, port: next.port });
      target.once("error", reject);
      target.once("connect", () => {
        target.removeListener("error", reject);
        const channel = accept();
        relay(channel, target);
      });
    });
  });
  cleanup.push(() => {
    for (const client of clients) client.end();
    server.close();
  });
  return { port: await listen(server), ...credentials, stats };
}

export async function checkSshAlgorithms(evaluate) {
  const cleanup = [];
  const options = { hostname: localhost, username: "algorithm-fixture", password: "test-password", authMethod: "password" };
  const ignored = () => ({ name: "unused.invalid", port: 9 });
  try {
    const legacy = await jumpFixture(cleanup, options, ignored, {
      algorithms: { kex: ["diffie-hellman-group14-sha1"], cipher: ["aes128-cbc"], hmac: ["hmac-sha1"] },
    });
    const ecdsa = await jumpFixture(cleanup, options, ignored, {
      hostKeys: [ssh2.utils.generateKeyPairSync("ecdsa", { bits: 256 }).private],
      algorithms: { compress: ["zlib@openssh.com"], serverHostKey: ["ecdsa-sha2-nistp256"] },
    });
    const test = (port, settings = {}) => evaluate(`(async () => {
      try {
        const sessionId = await window.netcatty.testConnection(${JSON.stringify({ ...options, port, verifyHostKeys: false, ...settings })});
        return { sessionId };
      } catch (error) { return { error: String(error) }; }
    })()`);
    assert((await test(legacy.port)).error);
    assert.equal(legacy.stats.auth, 0);
    assert((await test(legacy.port, { legacyAlgorithms: true })).sessionId);
    const legacyAuth = legacy.stats.auth;
    assert((await test(legacy.port, { legacyAlgorithms: true, algorithmOverrides: { cipher: ["aes256-gcm@openssh.com"] } })).error);
    assert.equal(legacy.stats.auth, legacyAuth);
    assert((await test(legacy.port, { algorithmOverrides: {
      kex: ["diffie-hellman-group14-sha1"], cipher: ["aes128-cbc"], hmac: ["hmac-sha1"], serverHostKey: ["ssh-ed25519"],
    } })).sessionId);

    const legacyMacs = ["hmac-md5", "hmac-md5-96", "hmac-ripemd160", "hmac-sha1-96", "hmac-sha2-256-96", "hmac-sha2-512-96"];
    for (const hmac of legacyMacs) {
      const macPeer = await jumpFixture(cleanup, options, ignored, {
        algorithms: { cipher: ["aes128-ctr"], hmac: [hmac] },
      });
      const rejected = await test(macPeer.port);
      assert(rejected.error, hmac + " must require explicit selection");
      assert.equal(macPeer.stats.auth, 0);
      const negotiated = await test(macPeer.port, { algorithmOverrides: { hmac: [hmac] } });
      assert(negotiated.sessionId, hmac + ": " + negotiated.error);
      if (hmac === "hmac-md5") {
        const fallback = await test(macPeer.port, { legacyAlgorithms: true });
        assert(fallback.sessionId, fallback.error);
      }
    }
    for (const cipher of ["aes128-gcm", "aes256-gcm"]) {
      const gcmPeer = await jumpFixture(cleanup, options, ignored, { algorithms: { cipher: [cipher] } });
      const negotiated = await test(gcmPeer.port, { algorithmOverrides: { cipher: [cipher] } });
      assert(negotiated.sessionId, cipher + ": " + negotiated.error);
    }

    assert((await test(ecdsa.port, { algorithmOverrides: { serverHostKey: ["ecdsa-sha2-nistp256"], compress: ["zlib@openssh.com"] } })).sessionId);
    const ecdsaAuth = ecdsa.stats.auth;
    assert((await test(ecdsa.port, { skipEcdsaHostKey: true, algorithmOverrides: { compress: ["zlib@openssh.com"] } })).error);
    assert.match((await test(ecdsa.port, { skipEcdsaHostKey: true, algorithmOverrides: { serverHostKey: ["ecdsa-sha2-nistp256"] } })).error, /no SSH host-key algorithm/);
    assert.equal(ecdsa.stats.auth, ecdsaAuth);
    console.log("SSH negotiated opt-in legacy KEX/CBC and MACs, exact category overrides, delayed zlib and per-host ECDSA exclusion.");
  } finally {
    for (const dispose of cleanup.reverse()) dispose();
  }
}

export async function checkSshRoutes(evaluate, profile, base, fingerprint) {
  const cleanup = [];
  const errors = [];
  const checks = { http: [], socks: [] };
  const leaf = { ...base, hostname: "leaf.route-fixture.invalid", hostLabel: "Target fixture" };
  const second = await jumpFixture(cleanup, {
    hostname: "second.route-fixture.invalid", label: "Second fixture", username: "jump-two", password: "two",
  }, () => ({ name: leaf.hostname, port: leaf.port }));
  const first = await jumpFixture(cleanup, {
    hostname: "first.route-fixture.invalid", label: "First fixture", username: "jump-one", password: "one",
  }, () => ({ name: second.hostname, port: second.port }), {
    hostKeys: [ssh2.utils.generateKeyPairSync("ecdsa", { bits: 256 }).private],
    algorithms: { serverHostKey: ["ecdsa-sha2-nistp256"] },
  });
  const proxy = { host: localhost, username: "proxy-fixture", password: "proxy-pass" };

  try {
    const httpPort = await proxyFixture(errors, cleanup, async (client) => {
      let header = "";
      while (!header.endsWith("\r\n\r\n") && header.length < 4096) header += (await bytes(client, 1)).toString();
      const destination = header.split("\r\n")[0].split(" ")[1];
      checks.http.push(destination);
      const expected = Buffer.from(`${proxy.username}:${proxy.password}`).toString("base64");
      if (!header.includes(`Proxy-Authorization: Basic ${expected}\r\n`)) {
        client.end("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
        return;
      }
      const next = [first, leaf].find((server) => destination === `${server.hostname}:${server.port}`);
      assert(next, "HTTP fixture only accepts its two configured destinations");
      const target = createConnection({ host: localhost, port: next.port });
      target.on("error", () => client.destroy());
      client.on("close", () => target.destroy());
      client.write("HTTP/1.1 200 Connection established\r\nProxy-Agent: loopback\r\n");
      target.once("data", (banner) => {
        client.write(Buffer.concat([Buffer.from("\r\n"), banner]));
        relay(client, target);
      });
    });
    const socksPort = await proxyFixture(errors, cleanup, async (client) => {
      assert.deepEqual(await bytes(client, 4), Buffer.from([5, 2, 0, 2]));
      client.write(Buffer.from([5]));
      await new Promise(setImmediate);
      client.write(Buffer.from([2]));
      const auth = await bytes(client, 2);
      assert.equal(auth[0], 1);
      const username = (await bytes(client, auth[1])).toString();
      const passwordLength = (await bytes(client, 1))[0];
      assert.equal(username, proxy.username);
      assert.equal((await bytes(client, passwordLength)).toString(), proxy.password);
      client.write(Buffer.from([1, 0]));
      const request = await bytes(client, 5);
      assert.deepEqual(request.subarray(0, 4), Buffer.from([5, 1, 0, 3]));
      const destination = (await bytes(client, request[4])).toString();
      const port = (await bytes(client, 2)).readUInt16BE();
      checks.socks.push([destination, port]);
      assert.equal(destination, leaf.hostname);
      assert.equal(port, leaf.port);
      const target = createConnection({ host: localhost, port: leaf.port });
      target.on("error", () => client.destroy());
      client.on("close", () => target.destroy());
      client.write(Buffer.from([5, 0, 0, 1]));
      target.once("data", (banner) => {
        client.write(Buffer.concat([Buffer.from([127, 0, 0, 1, 0, 0]), banner]));
        relay(client, target);
      });
    });
    const knownHosts = [{ hostname: leaf.hostname, port: leaf.port, keyType: "ssh-ed25519", fingerprint }];
    const direct = { ...leaf, knownHosts, hostKeyUnattended: true, sshTcpConnectTimeoutMs: 4000 };
    const check = (options) => evaluate(`window.netcatty.testConnection(${JSON.stringify(options)})`);
    const http = { ...proxy, type: "http", port: httpPort };
    const socks = { ...proxy, type: "socks5", port: socksPort };
    assert.equal(await check({ ...direct, sessionId: "http-fixture", proxy: http }), "http-fixture");
    assert.equal(await check({ ...direct, sessionId: "socks-fixture", proxy: socks }), "socks-fixture");

    const proxyCommand = path.join(profile, "SSH fixture transport.cjs");
    await writeFile(proxyCommand, `const { createConnection } = require("node:net");
      if (process.argv[2] !== ${JSON.stringify(leaf.hostname)} || +process.argv[3] !== ${leaf.port}) process.exit(2);
      const socket = createConnection({ host: "127.0.0.1", port: ${leaf.port} });
      socket.on("error", () => process.exit(3));
      socket.on("close", () => process.exit(0));
      process.stdin.pipe(socket).pipe(process.stdout);`);
    assert.equal(await check({ ...direct, sessionId: "command-fixture", proxy: {
      type: "command", command: `"${process.execPath}" "${proxyCommand}" %h %p`,
    } }), "command-fixture");
    const rejectedProxy = await evaluate(`window.netcatty.testConnection(${JSON.stringify({
      ...direct, proxy: { ...http, password: "" }, sshTcpConnectTimeoutMs: 1000,
    })}).then(() => "", String)`);
    assert.match(rejectedProxy, /407/);

    const { stats: firstStats, ...firstHop } = first;
    const { stats: secondStats, ...secondHop } = second;
    const chain = {
      ...direct, hostKeyUnattended: false,
      skipEcdsaHostKey: true,
      proxy: { ...socks, port: httpPort },
      jumpHosts: [
        { ...firstHop, authMethod: "password", proxy: http },
        { ...secondHop, authMethod: "password", proxy: { ...socks, port: httpPort } },
      ],
    };
    const cancelled = await evaluate(`(async () => {
      const api = window.netcatty;
      const options = ${JSON.stringify({ ...chain, sessionId: "cancel-jump-fixture" })};
      let prompt;
      const remove = api.onHostKeyVerification((request) => {
        if (request.sessionId !== options.sessionId) return;
        prompt = request;
        void api.cancelTestConnection(options.sessionId);
      });
      try { await api.testConnection(options); throw new Error("unexpected connection"); }
      catch (error) { return { message: String(error), prompt }; }
      finally { remove(); }
    })()`);
    assert.match(cancelled.message, /cancelled/);
    assert.equal(cancelled.prompt.hostname, first.hostname);
    assert.equal(firstStats.auth, 0);
    assert.equal(secondStats.auth, 0);
    const closedBy = Date.now() + 2000;
    while (firstStats.clients.size > 0 && Date.now() < closedBy) await delay(10);
    assert.equal(firstStats.clients.size, 0);

    const routeResult = await evaluate(`(async () => {
      const api = window.netcatty;
      const options = ${JSON.stringify({ ...chain, sessionId: "fixture-chain" })};
      const progress = [];
      const prompts = [];
      const removeProgress = api.onChainProgress((id, hop, total, label, state, error, address) => {
        if (id === options.sessionId) progress.push({ hop, total, label, state, address });
      });
      const removeKey = api.onHostKeyVerification((request) => {
        if (request.sessionId === options.sessionId || request.sessionId === "fixture-chain-sftp") {
          prompts.push(request.hostname);
          void api.respondHostKeyVerification(request.requestId, true);
        }
      });
      let terminal, sftp;
      try {
        terminal = await api.startSSHSession(options);
        let mismatch;
        try { await api.openSftpForSession(terminal, { ...options, jumpHosts: [] }); }
        catch (error) { mismatch = String(error); }
        sftp = await api.openSftpForSession(terminal, options);
        await api.closeSession(terminal);
        terminal = undefined;
        const home = await api.getSftpHomeDir(sftp);
        await api.closeSftp(sftp);
        sftp = await api.openSftp({ ...options, sessionId: "fixture-chain-sftp" });
        return { home, fresh: await api.getSftpHomeDir(sftp), mismatch, progress, prompts };
      } finally {
        removeKey();
        removeProgress();
        if (terminal) await api.closeSession(terminal);
        if (sftp) await api.closeSftp(sftp);
      }
    })()`);
    assert.deepEqual(routeResult.home, { success: true, homeDir: "/" });
    assert.deepEqual(routeResult.home, routeResult.fresh);
    assert.match(routeResult.mismatch, /does not match the SFTP endpoint/);
    assert.deepEqual(routeResult.prompts, [first.hostname, second.hostname, first.hostname, second.hostname]);
    assert.deepEqual(routeResult.progress.filter((event) => event.state === "connecting"), [first, second, leaf].map((hop, index) => ({
      hop: index + 1, total: 3, label: hop.label ?? hop.hostLabel, state: "connecting", address: `${hop.hostname}:${hop.port}`,
    })));
    assert.equal(firstStats.forwarded, 2);
    assert.equal(secondStats.forwarded, 2);
    assert.deepEqual(checks.socks, [[leaf.hostname, leaf.port]]);
    assert.deepEqual(checks.http, [leaf, leaf, first, first, first].map((hop) => `${hop.hostname}:${hop.port}`));
    assert.deepEqual(errors, []);
    console.log("SSH routing passed HTTP CONNECT, SOCKS5, ProxyCommand and two jump hops with cancellation, progress, endpoint matching and shared SFTP.");
  } finally {
    for (const dispose of cleanup.reverse()) dispose();
  }
}
