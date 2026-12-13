import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { once } from "node:events";
import { createConnection, createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";
import { bytes, listen, relay } from "./check-ssh-route.mjs";

const localhost = "127.0.0.1";

async function within(promise, label, timeout = 6500) {
  const controller = new AbortController();
  try {
    return await Promise.race([promise, delay(timeout, undefined, { signal: controller.signal }).then(() => {
      throw new Error(`Timed out waiting for ${label}`);
    })]);
  } finally {
    controller.abort();
  }
}

async function eventually(read, label) {
  const deadline = Date.now() + 6000;
  while (Date.now() < deadline) {
    const value = await read();
    if (value) return value;
    await delay(60);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

export async function checkPortForwards(evaluate, inspectActive, verifyExternalChanges) {
  const peers = new Set();
  const clients = new Set();
  const remoteListeners = new Map();
  const stats = { ssh: 0, direct: [], remoteRequests: [], remoteStops: [], auth: 0 };
  let holdRemoteReply = false;
  let releaseRemoteReply;
  function remember(socket) {
    peers.add(socket);
    socket.on("error", () => {});
    socket.on("close", () => peers.delete(socket));
    return socket;
  }
  async function connect(port) {
    const socket = remember(createConnection({ host: localhost, port }));
    await within(once(socket, "connect"), `TCP listener ${port}`);
    return socket;
  }
  async function exchange(socket, data) {
    socket.write(data);
    assert.deepEqual(await within(bytes(socket, data.length), "forwarded echo"), data);
  }
  const echo = createServer((socket) => remember(socket).pipe(socket));
  const echoPort = await listen(echo);
  const server = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, (client) => {
    stats.ssh++;
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => {
      clients.delete(client);
      for (const [port, entry] of remoteListeners) {
        if (entry.client === client) {
          entry.listener.close();
          remoteListeners.delete(port);
        }
      }
    });
    client.on("authentication", (context) => {
      stats.auth++;
      if (context.username === "fixture-forward" && context.method === "password" && context.password === "fixture-password") context.accept();
      else context.reject(["password"]);
    });
    client.on("session", (accept) => {
      const session = accept();
      session.on("pty", (acceptPty) => acceptPty?.());
      session.on("shell", (acceptShell) => {
        const stream = acceptShell();
        stream.on("data", () => stream.write("TUNNEL_TERMINAL_ALIVE\r\n"));
      });
    });
    client.on("tcpip", (accept, reject, request) => {
      if (![localhost, "fixture-forward.invalid", "::1"].includes(request.destIP) || request.destPort !== echoPort) return reject();
      stats.direct.push(request.destIP);
      const socket = remember(createConnection({ host: localhost, port: echoPort }));
      socket.once("error", reject);
      socket.once("connect", () => {
        socket.removeListener("error", reject);
        relay(accept(), socket);
      });
    });
    client.on("request", (accept, reject, kind, { bindAddr, bindPort }) => {
      if (bindAddr !== localhost) return reject();
      if (kind === "tcpip-forward" && bindPort === 0) {
        stats.remoteRequests.push({ bindAddr, bindPort });
        const listener = createServer((socket) => {
          remember(socket);
          client.forwardOut(bindAddr, listener.address().port, localhost, socket.remotePort, (error, channel) => {
            if (error) socket.destroy();
            else relay(channel, socket);
          });
        });
        listener.once("error", reject);
        listener.listen(0, localhost, () => {
          const port = listener.address().port;
          remoteListeners.set(port, { listener, client });
          if (holdRemoteReply) releaseRemoteReply = () => accept(port);
          else accept(port);
        });
        return;
      }
      const remote = remoteListeners.get(bindPort);
      if (kind === "cancel-tcpip-forward" && remote?.client === client) {
        stats.remoteStops.push(bindPort);
        remote.listener.close();
        remoteListeners.delete(bindPort);
        accept();
        return;
      }
      reject();
    });
  });
  const sshPort = await listen(server);
  const endpoint = { hostname: localhost, port: sshPort, username: "fixture-forward", password: "fixture-password", authMethod: "password", verifyHostKeys: false };
  const invoke = (method, ...args) => evaluate(`window.netcatty.${method}(...${JSON.stringify(args)})`);
  const portSettings = { ...endpoint, localPort: 0, bindAddress: localhost, remoteHost: localhost, remotePort: echoPort };
  const localOptions = { ...portSettings, type: "local", tunnelId: "pf-local-fixture", ruleId: "local-fixture" };
  const dynamicOptions = { ...portSettings, type: "dynamic", tunnelId: "pf-dynamic-fixture", ruleId: "dynamic-fixture" };
  const remoteOptions = { ...portSettings, type: "remote", tunnelId: "pf-remote-fixture", ruleId: "remote-fixture" };
  const terminal = "port-forward-shared-terminal";

  try {
    await evaluate(`(async () => {
      const api = window.netcatty;
      const observed = window.portForwardFixture = { events: [], status: [], output: "" };
      observed.stopEvents = api.onPortForwardRuntime((event) => observed.events.push(event));
      observed.stopStatus = api.onPortForwardStatus(${JSON.stringify(localOptions.tunnelId)}, (phase) => observed.status.push(phase));
      observed.snapshot = await api.subscribePortForwardRuntime();
      const id = await api.startSSHSession(${JSON.stringify({ ...endpoint, sessionId: terminal })});
      observed.stopOutput = api.onSessionData(id, (data) => {
        observed.output += data;
        api.ackSessionFlow(id, data.length);
      }, { replayBacklog: true });
    })()`);
    const local = await invoke("startPortForward", localOptions);
    assert.equal(local.success, true, local.error);
    assert(local.localPort > 0);
    assert.deepEqual(await invoke("startPortForward", { ...localOptions, tunnelId: "pf-duplicate" }), {
      tunnelId: local.tunnelId, success: true, reused: true, status: "active", localPort: local.localPort,
    });
    const exact = Buffer.from([0x01, 0x00, 0x02, 0xff, 0x80]);
    const localSocket = await connect(local.localPort);
    await exchange(localSocket, exact);
    const collision = await invoke("startPortForward", { ...localOptions, ruleId: "conflicting-fixture", tunnelId: "pf-conflicting-fixture", localPort: local.localPort });
    assert.equal(collision.success, false);

    const dynamic = await invoke("startPortForward", dynamicOptions);
    assert.equal(dynamic.success, true, dynamic.error);
    const socks = await connect(dynamic.localPort);
    socks.write(Buffer.from([0x05]));
    await delay(25);
    socks.write(Buffer.from([0x01, 0x00]));
    assert.deepEqual(await within(bytes(socks, 2), "SOCKS5 greeting"), Buffer.from([5, 0]));
    const name = Buffer.from("fixture-forward.invalid");
    const dest = Buffer.alloc(2);
    dest.writeUInt16BE(echoPort);
    socks.write(Buffer.concat([Buffer.from([5, 1, 0, 3, name.length]), name, dest, exact]));
    const handshake = await within(bytes(socks, 10), "SOCKS5 CONNECT reply");
    assert.equal(handshake[1], 0);
    assert.deepEqual(await within(bytes(socks, exact.length), "coalesced SOCKS5 payload"), exact);
    const noAuth = await connect(dynamic.localPort);
    noAuth.write(Buffer.from([5, 1, 2]));
    assert.deepEqual(await within(bytes(noAuth, 2), "SOCKS5 unsupported method"), Buffer.from([5, 255]));

    const remote = await invoke("startPortForward", remoteOptions);
    assert.equal(remote.success, true, remote.error);
    const remoteSocket = await connect(remote.localPort);
    await exchange(remoteSocket, exact);
    assert.equal(stats.ssh, 1, "all three forwards reuse the terminal's existing transport");
    assert.deepEqual(stats.direct, [localhost, "fixture-forward.invalid"]);
    assert.deepEqual(stats.remoteRequests, [{ bindAddr: localhost, bindPort: 0 }]);
    assert.equal((await invoke("subscribePortForward", remote.tunnelId)).status, "active");

    const remoteClosed = within(once(remoteSocket, "close"), "remote forwarded socket closure");
    const localClosed = within(once(localSocket, "close"), "local forwarded socket closure");
    const socksClosed = within(once(socks, "close"), "dynamic forwarded socket closure");
    assert.deepEqual(await invoke("stopPortForwardByRuleId", remoteOptions.ruleId), { stopped: 1, failed: 0, errors: [] });
    assert.deepEqual(stats.remoteStops, [remote.localPort]);
    assert.equal(await invoke("stopPortForward", local.tunnelId).then((result) => result.success), true);
    assert.equal((await invoke("stopAllPortForwards")).stopped, 1);
    await Promise.all([remoteClosed, localClosed, socksClosed]);
    assert.deepEqual(await invoke("listPortForwards"), []);
    await invoke("writeToSession", terminal, "still-alive\r");
    for (let attempt = 0; attempt < 40; attempt++) {
      if (await evaluate("window.portForwardFixture.output.includes('TUNNEL_TERMINAL_ALIVE')")) break;
      await delay(50);
    }
    assert.equal(await evaluate("window.portForwardFixture.output.includes('TUNNEL_TERMINAL_ALIVE')"), true);

    const authCount = stats.auth;
    const pending = { ...localOptions, verifyHostKeys: true, ruleId: "pending-fixture", tunnelId: "pf-pending-fixture" };
    const cancellation = await evaluate(`(async () => {
      const api = window.netcatty;
      const options = ${JSON.stringify(pending)};
      let gotPrompt;
      const request = new Promise((resolve) => { gotPrompt = resolve; });
      const remove = api.onHostKeyVerification((event) => {
        if (event.sessionId === options.tunnelId) gotPrompt(event);
      });
      try {
        const start = api.startPortForward(options);
        const hostKey = await Promise.race([request, start.then(() => null), new Promise((resolve) => setTimeout(() => resolve(null), 4000))]);
        if (!hostKey) return { result: await start };
        const duplicate = await api.startPortForward({ ...options, tunnelId: "pf-duplicate-pending" });
        const stopped = await api.stopPortForwardByRuleId(options.ruleId);
        const result = await start;
        const stale = await api.respondHostKeyVerification(hostKey.requestId, true);
        return { hostKey, stopped, result, duplicate, stale };
      } finally { remove(); }
    })()`);
    assert.equal(cancellation.hostKey.hostname, localhost);
    assert.equal(cancellation.duplicate.reused, true);
    assert.equal(cancellation.duplicate.status, "connecting");
    assert.equal(cancellation.stopped.stopped, 1);
    assert.equal(cancellation.result.cancelled, true);
    assert.equal(cancellation.stale.success, false);
    assert.equal(stats.auth, authCount);
    await eventually(() => evaluate("!document.querySelector('[data-port-forward-host-key-dialog]')"), "closed port forwarding host-key prompt");

    holdRemoteReply = true;
    const pendingRemote = { ...remoteOptions, ruleId: "pending-remote-fixture", tunnelId: "pf-pending-remote-fixture" };
    await evaluate(`window.portForwardFixture.remoteStart = window.netcatty.startPortForward(${JSON.stringify(pendingRemote)}); void 0`);
    await eventually(() => releaseRemoteReply, "pending remote bind request");
    const stoppingRemote = invoke("stopPortForwardByRuleId", pendingRemote.ruleId);
    await delay(100);
    releaseRemoteReply();
    assert.equal((await stoppingRemote).stopped, 1);
    assert.equal((await evaluate("window.portForwardFixture.remoteStart")).cancelled, true);
    assert.equal(remoteListeners.size, 0);
    await eventually(() => clients.size === 1, "closed cancelled SSH connection");

    const dedicated = await invoke("startPortForward", {
      ...localOptions, ruleId: "dedicated-fixture", tunnelId: "pf-dedicated-fixture", reuseTransport: false,
    });
    assert.equal(dedicated.success, true, dedicated.error);
    const dedicatedSocket = await connect(dedicated.localPort);
    await exchange(dedicatedSocket, exact);
    assert.equal(clients.size, 2);
    const dedicatedClosed = within(once(dedicatedSocket, "close"), "socket after SSH transport disconnect");
    [...clients].at(-1).end();
    await dedicatedClosed;
    await eventually(async () => (await invoke("getPortForwardStatus", dedicated.tunnelId)).status === "inactive", "released listener after SSH transport disconnect");

    const runtime = await evaluate(`(() => {
      const { events, snapshot, status } = window.portForwardFixture;
      return { events, snapshot, status };
    })()`);
    assert(runtime.events.length >= 12);
    assert(runtime.events.every(({ epoch }) => epoch === runtime.snapshot.epoch));
    assert(runtime.events.every(({ revision }, index) => revision > (runtime.events[index - 1]?.revision ?? runtime.snapshot.revision)));
    assert.deepEqual(runtime.status, ["connecting", "active", "inactive"]);
    assert(runtime.events.some((event) => event.kind === "remove" && event.ruleId === localOptions.ruleId));
    assert(runtime.events.some((event) => event.kind === "upsert" && event.record.tunnelId === dedicated.tunnelId && event.record.phase === "error"));

    const dormant = createServer();
    const uiPort = await listen(dormant);
    await new Promise((resolve) => dormant.close(resolve));
    const uiHost = { ...endpoint, id: "pf-ui-host", label: "Port Forward SSH Fixture", protocol: "ssh", createdAt: Date.now() };
    const uiRule = {
      ...localOptions, id: "pf-ui-rule", hostId: uiHost.id, label: "Port Forward UI Fixture",
      localPort: uiPort, status: "inactive", createdAt: Date.now(),
    };
    await evaluate(`(() => {
      const before = window.portForwardFixture.saved = {};
      for (const [key, record] of Object.entries(${JSON.stringify({ netcatty_hosts_v1: uiHost, netcatty_port_forwarding_v1: uiRule })})) {
        before[key] = localStorage.getItem(key);
        const newValue = JSON.stringify([...(JSON.parse(before[key] || "[]")), record]);
        localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key, oldValue: before[key], newValue, storageArea: localStorage }));
      }
      [...document.querySelectorAll("button")].find((button) =>
        /^(Port Forwarding|端口转发|連接埠轉送)$/i.test(button.getAttribute("aria-label") || button.title || button.textContent.trim())
      )?.click();
    })()`);
    const clickControl = (icon) => evaluate(`(() => {
      const label = [...document.querySelectorAll("span")].find((span) => span.textContent === "Port Forward UI Fixture");
      const button = label?.closest(".group.cursor-pointer")?.querySelector(${JSON.stringify(`.lucide-${icon}`)})?.closest("button");
      if (!button || button.disabled) return false;
      button.click();
      return true;
    })()`);
    await eventually(() => clickControl("play"), "original forwarding rule Start control");
    const approveHostKey = () => evaluate(`(() => {
      const dialog = document.querySelector("[data-port-forward-host-key-dialog]");
      const consent = [...(dialog?.querySelectorAll("button") || [])].find((button) =>
        /^(Continue|继续|繼續|Continuar|Продолжить)$/i.test(button.textContent.trim())
      );
      consent?.click();
      return !!consent;
    })()`);
    await eventually(approveHostKey, "original forwarding host-key dialog");
    await eventually(async () => (await invoke("listPortForwards")).some((item) => item.ruleId === uiRule.id && item.status === "active"), "active forwarding rule from original UI");
    await inspectActive?.(uiRule);
    const uiSocket = await connect(uiPort);
    await exchange(uiSocket, exact);
    const uiClosed = within(once(uiSocket, "close"), "UI-stopped forwarding connection");
    await eventually(() => clickControl("square"), "original forwarding rule Stop control");
    await uiClosed;
    await eventually(async () => !(await invoke("listPortForwards")).some((item) => item.ruleId === uiRule.id), "original forwarding rule stopped");
    await verifyExternalChanges?.(uiRule, {
      eventually, approveHostKey,
      async checkRelay(port) {
        const socket = await connect(port);
        await exchange(socket, exact);
        socket.destroy();
      },
    });
    console.log("Port forwarding passed local, dynamic SOCKS5 and remote byte relay, durable rule adoption, cancellation, pipe teardown and shared terminal reuse.");
    console.log("The original port forwarding view started a saved rule, presented its host-key dialog, relayed bytes and stopped the live listener.");
  } finally {
    await evaluate(`(async () => {
      const api = window.netcatty;
      const observed = window.portForwardFixture;
      observed?.stopOutput?.();
      observed?.stopStatus?.();
      observed?.stopEvents?.();
      await api.stopAllPortForwards();
      await api.closeSession(${JSON.stringify(terminal)});
      for (const [key, newValue] of Object.entries(observed?.saved ?? {})) {
        const oldValue = localStorage.getItem(key);
        if (newValue === null) localStorage.removeItem(key);
        else localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
      }
    })()`).catch(() => {});
    for (const socket of peers) socket.destroy();
    for (const { listener } of remoteListeners.values()) listener.close();
    for (const client of clients) client.end();
    server.close();
    echo.close();
  }
}
