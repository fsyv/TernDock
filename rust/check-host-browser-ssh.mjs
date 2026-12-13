import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { once } from "node:events";
import { readdir } from "node:fs/promises";
import { createServer as httpServer } from "node:http";
import { createRequire } from "node:module";
import { connect } from "node:net";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(import.meta.url);
const { Server } = require("ssh2");

async function listening(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

function pipeFixture(accept, port) {
  const channel = accept();
  channel.on("error", () => {});
  const upstream = connect(port, "127.0.0.1");
  upstream.on("error", () => channel.close());
  channel.on("close", () => upstream.destroy());
  channel.pipe(upstream).pipe(channel);
}

export async function checkHostBrowserSsh(evaluate, profile) {
  const requests = [];
  const destinations = [];
  const direct = [];
  const clients = new Set();
  const jumpClients = new Set();
  const jumpTargets = [];
  let passwordAttempts = 0;
  let authenticated = 0;
  const remote = httpServer((request, response) => {
    requests.push({ path: request.url, cookie: request.headers.cookie });
    if (request.url.startsWith("/tick")) {
      response.writeHead(204).end();
      return;
    }
    if (request.url === "/private") response.setHeader("Set-Cookie", "browser-private=fixture; Path=/");
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(`<title>Via SSH only</title><p>The browser used the authenticated fixture.</p>
      <script>setInterval(() => fetch('/tick?' + Date.now()).catch(() => {}), 180);</script>`);
  });
  const decoy = httpServer((request, response) => {
    direct.push(request.url);
    response.end("<title>Incorrect direct connection</title>");
  });
  const remotePort = await listening(remote);
  const decoyPort = await listening(decoy);
  const ssh = new Server({ hostKeys: [generateFixtureIdentity().private] }, (client) => {
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    client.on("authentication", (request) => {
      if (request.method === "password") passwordAttempts++;
      if (request.method !== "password" || request.username !== "browser" || request.password !== "fixture-password") {
        request.reject(["password"]);
        return;
      }
      authenticated++;
      request.accept();
    });
    client.on("tcpip", (accept, reject, request) => {
      if (request.destPort !== decoyPort || !["127.0.0.1", "browser.fixture.invalid"].includes(request.destIP)) {
        reject();
        return;
      }
      destinations.push(request.destIP);
      pipeFixture(accept, remotePort);
    });
  });
  const sshPort = await listening(ssh);
  const jump = new Server({ hostKeys: [generateFixtureIdentity().private] }, (client) => {
    jumpClients.add(client);
    client.on("error", () => {});
    client.on("close", () => jumpClients.delete(client));
    client.on("authentication", (request) => {
      if (request.method === "password" && request.username === "jump" && request.password === "jump-fixture") {
        request.accept();
      } else {
        request.reject(["password"]);
      }
    });
    client.on("tcpip", (accept, reject, request) => {
      if (request.destIP !== "jump-only.fixture.invalid" || request.destPort !== sshPort) {
        reject();
        return;
      }
      jumpTargets.push(request.destIP);
      pipeFixture(accept, sshPort);
    });
  });
  const jumpPort = await listening(jump);
  const id = "host-browser-ssh-fixture";
  const waiting = "host-browser-ssh-pending";
  const second = "host-browser-ssh-second";
  const jumped = "host-browser-ssh-jump";
  const call = async (method, ...args) => {
    const result = await evaluate(`(async () => {
      try { return { value: await window.netcatty[${JSON.stringify(method)}](...${JSON.stringify(args)}) }; }
      catch (error) { return { error: error?.message ?? String(error) }; }
    })()`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const state = (browserId = id) => call("getHostBrowserPanelState", browserId);
  const command = (input, browserId = id) => call("commandHostBrowserPanel", browserId, input);
  const wait = async (check, message) => {
    const end = Date.now() + 14000;
    while (Date.now() < end) {
      const result = await check();
      if (result) return result;
      await delay(80);
    }
    const last = await state().catch(() => null);
    throw new Error(message + ": " + JSON.stringify({
      state: last, destinations, jumpTargets, direct, requests: requests.slice(-8), passwordAttempts, authenticated,
    }));
  };
  const options = {
    browserId: id, embedded: true, hostId: "private-browser-host", label: "SSH browser fixture", local: false,
    connectionOptions: {
      type: "dynamic", tunnelId: "frontend-prepared-id", localPort: 0,
      hostname: "127.0.0.1", port: sshPort, username: "browser", hostId: "private-browser-host",
      authMethod: "password", password: "fixture-password", verifyHostKeys: true,
    },
  };
  const localUrl = "http://127.0.0.1:" + decoyPort;
  const privateUrl = "http://browser.fixture.invalid:" + decoyPort;
  const loaded = (url, browserId = id) => wait(async () => {
    const record = await state(browserId);
    return record.tabs.find((tab) => tab.id === record.activeTabId
      && tab.url === url && tab.title === "Via SSH only" && !tab.loading);
  }, "The page was not loaded through SSH");
  try {
    await evaluate(`(() => {
      const api = window.netcatty;
      const log = window.browserSshFixture = { decision: false, requests: [], cancelled: [] };
      log.off = [api.onHostKeyVerification((request) => {
        if (!request.sessionId?.startsWith("host-browser-")) return;
        log.requests.push(request.requestId);
        if (log.decision !== null) void api.respondHostKeyVerification(request.requestId, log.decision);
      }), api.onHostKeyVerificationCancelled(request => log.cancelled.push(request.requestId))];
    })()`);
    await assert.rejects(call("openHostBrowser", {
      ...options, connectionOptions: { ...options.connectionOptions, hostId: "foreign-host" },
    }), /Invalid host browser request/);
    assert.equal(await call("openHostBrowserUrl", { browserId: id, url: localUrl + "/private" }), true);
    assert.deepEqual(await call("openHostBrowser", options), { reused: false });
    await wait(async () => (await state()).route === "disconnected", "A refused SSH host key did not disconnect the browser");
    assert.equal(await evaluate("window.browserSshFixture.requests.length"), 1);
    assert.equal(passwordAttempts, 0);
    assert.deepEqual(direct, []);
    assert.deepEqual(requests, []);
    await evaluate("window.browserSshFixture.decision = true");
    await command({ type: "retry" });
    const first = await loaded(localUrl + "/private");
    assert.equal(authenticated, 1);
    assert(destinations.includes("127.0.0.1"));
    assert.deepEqual(direct, []);
    assert((await readdir(profile)).some((path) => path.startsWith("netcatty-ssh-browser-")),
      "The temporary browser profile was not isolated inside the fixture directory");

    await command({ type: "navigate", url: privateUrl + "/dns" });
    assert.equal((await loaded(privateUrl + "/dns")).id, first.id);
    assert(destinations.includes("browser.fixture.invalid"));
    assert(requests.some(({ path }) => path === "/dns"));
    await wait(() => requests.some(({ path }) => path.startsWith("/tick")), "The remote page did not perform a subresource request");
    for (const client of [...clients]) client.end();
    await wait(async () => (await state()).route === "disconnected", "SSH loss was not reflected in the browser");
    await assert.rejects(command({ type: "navigate", url: localUrl + "/after-drop" }), /Reconnect to the host/);
    await call("openHostBrowserUrl", { browserId: id, url: privateUrl + "/reconnected" });
    await delay(1300);
    assert.deepEqual(direct, []);
    assert(!requests.some(({ path }) => path === "/reconnected"));
    await command({ type: "retry" });
    await loaded(privateUrl + "/reconnected");
    assert.equal(authenticated, 2);
    assert.deepEqual(direct, []);
    await command({ type: "navigate", url: localUrl + "/cookies" });
    await loaded(localUrl + "/cookies");
    assert(requests.some(({ path, cookie }) => path === "/cookies" && cookie === "browser-private=fixture"));

    await call("openHostBrowserUrl", { browserId: second, url: localUrl + "/separate-pane" });
    assert.deepEqual(await call("openHostBrowser", { ...options, browserId: second }), { reused: false });
    await loaded(localUrl + "/separate-pane", second);
    assert(requests.some(({ path, cookie }) => path === "/separate-pane" && cookie === undefined));
    assert.equal(authenticated, 3);
    await call("closeHostBrowserPanel", second);

    await call("openHostBrowserUrl", { browserId: jumped, url: privateUrl + "/via-jump" });
    assert.deepEqual(await call("openHostBrowser", {
      ...options, browserId: jumped, connectionOptions: {
        ...options.connectionOptions,
        hostname: "jump-only.fixture.invalid",
        jumpHosts: [{
          hostname: "127.0.0.1", port: jumpPort, username: "jump", authMethod: "password", password: "jump-fixture",
        }],
      },
    }), { reused: false });
    await loaded(privateUrl + "/via-jump", jumped);
    assert.deepEqual(jumpTargets, ["jump-only.fixture.invalid"]);
    assert.equal(authenticated, 4);
    await call("closeHostBrowserPanel", jumped);

    await evaluate("window.browserSshFixture.decision = null");
    const seen = await evaluate("window.browserSshFixture.requests.length");
    await call("openHostBrowser", { ...options, browserId: waiting });
    const requestId = await wait(() => evaluate(`window.browserSshFixture.requests[${seen}]`), "The SSH host-key prompt did not open");
    await call("closeHostBrowserPanel", waiting);
    await wait(() => evaluate(`window.browserSshFixture.cancelled.includes(${JSON.stringify(requestId)})`), "Closing a browser with a pending SSH prompt did not cancel it");
    await call("closeHostBrowserPanel", id);
    await wait(() => clients.size === 0 && jumpClients.size === 0, "Closing the browser left its SSH transports connected");
    await wait(async () => !(await readdir(profile)).some((path) => path.startsWith("netcatty-ssh-browser-")),
      "Closing the browser left a temporary browser profile behind");
    assert.deepEqual(direct, []);
    console.log("The native browser used a dedicated SSH connection for loopback and remote DNS, isolated two panes, and recovered from refusal and connection loss without contacting the local decoy.");
  } finally {
    await evaluate("window.browserSshFixture?.off.forEach(dispose => dispose())").catch(() => {});
    for (const browserId of [id, second, jumped, waiting]) await call("closeHostBrowserPanel", browserId).catch(() => {});
    for (const client of [...clients, ...jumpClients]) client.end();
    remote.closeAllConnections();
    decoy.closeAllConnections();
    await Promise.all([ssh, jump, remote, decoy].map((server) => new Promise((resolve) => server.close(resolve))));
  }
}
