import { checkDesktopFullscreen } from "./check-desktop-fullscreen.mjs";
import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdir, readFile, readdir, stat, writeFile } from "node:fs/promises";
import { createConnection, createServer } from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import WebSocket from "ws";
import ssh2 from "ssh2";
import cleanPath from "../test-support/bridges/rdpCleanPathProxy.cjs";
import originalProbe from "../test-support/bridges/remoteDesktopProbe.cjs";
import originalCredentials from "../test-support/bridges/windowsCredentialManager.cjs";
import { checkLiveRecording, checkRecordingLogView } from "./check-recordings.mjs";
import { checkPresentedRdpChain } from "./check-rdp-certificate-chain.mjs";

const run = promisify(execFile);
const loopback = "127.0.0.1";
const json = JSON.stringify;

async function until(read, label, limit = 12000) {
  const deadline = Date.now() + limit;
  while (Date.now() < deadline) {
    const value = await read();
    if (value) return value;
    await delay(85);
  }
  assert.fail("Timed out waiting for " + label);
}

async function listener(connect) {
  const server = createServer(connect);
  server.listen(0, loopback);
  await once(server, "listening");
  return server;
}

async function relayFixture(container, port) {
  assert.match(container, /^netcatty-rust-linux-[a-f0-9]{8}$/);
  const clients = new Set();
  const server = await listener((socket) => {
    const process = spawn("docker", ["exec", "-i", container, "socat", "STDIO", "TCP4:127.0.0.1:" + port], {
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    });
    clients.add(socket);
    socket.on("error", () => {});
    process.stdin.on("error", () => {});
    process.on("error", () => socket.destroy());
    socket.once("close", () => { clients.delete(socket); process.kill(); });
    process.stdout.pipe(socket);
    socket.pipe(process.stdin);
  });
  return {
    port: server.address().port,
    dropClients() {
      for (const socket of clients) socket.destroy();
    },
    close() {
      for (const socket of clients) socket.destroy();
      server.close();
    },
  };
}

async function checkCompanionSsh(evaluate, invoke, config, fingerprint) {
  const clients = new Set();
  const routes = [];
  let authentications = 0;
  const identity = { hostname: loopback, username: "rdp-ssh-fixture",
    password: "rdp-ssh-fixture-password", authMethod: "password", verifyHostKeys: false };
  const hostKey = generateFixtureIdentity().private;
  const server = new ssh2.Server({ hostKeys: [hostKey] }, (client) => {
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    client.on("authentication", (event) => {
      if (event.method === "password" && event.username === identity.username && event.password === identity.password) {
        authentications++;
        event.accept();
      } else event.reject(["password"]);
    });
    client.on("session", (accept) => {
      const session = accept();
      session.on("pty", (allow) => allow?.());
      session.on("shell", (allow) => allow().resume());
    });
    client.on("tcpip", (accept, reject, request) => {
      if (request.destIP !== loopback || request.destPort !== config.port) return reject();
      routes.push([request.destIP, request.destPort]);
      const remote = createConnection({ host: loopback, port: config.port });
      remote.once("error", reject);
      remote.once("connect", () => {
        remote.removeListener("error", reject);
        const channel = accept();
        remote.on("error", () => channel.destroy());
        channel.on("error", () => remote.destroy());
        channel.on("close", () => remote.destroy());
        remote.pipe(channel);
        channel.pipe(remote);
      });
    });
  });
  server.listen(0, loopback);
  await once(server, "listening");
  identity.port = server.address().port;
  const id = "rdp-test-companion-terminal";
  try {
    await evaluate("window.netcatty.startSSHSession(" + json({ ...identity, sessionId: id }) + ")");
    const result = await invoke("testConnection", { ...config,
      hostname: "rdp-through-companion.invalid",
      tunnelViaHostSsh: true, sshTunnelConfig: identity, tunnelTargetHost: loopback,
      knownCertFingerprints: ["SHA-256:" + fingerprint.replaceAll(":", "").toLowerCase()],
    });
    assert.equal(result.ok, true, result.error);
    assert.equal(result.cert.trustStatus, "trusted");
    assert.equal(authentications, 1);
    assert.deepEqual(routes, [[loopback, config.port]]);
  } finally {
    await evaluate("window.netcatty.closeSession(" + json(id) + ")").catch(() => {});
    for (const client of clients) client.end();
    server.close();
  }
}

async function type(view, text, protocol = "RDP") {
  await view.evaluate("document.querySelector(" + json('textarea[aria-label="' + protocol + ' keyboard input"]') + ")?.focus()");
  for (const key of text + "\r") {
    const [code, virtual] = key === "/" ? ["Slash", 191]
      : key === " " ? ["Space", 32]
        : key === "\r" ? ["Enter", 13]
          : /^\d$/.test(key) ? ["Digit" + key, key.charCodeAt(0)]
            : ["Key" + key.toUpperCase(), key.toUpperCase().charCodeAt(0)];
    const input = { key: key === "\r" ? "Enter" : key, code, windowsVirtualKeyCode: virtual };
    await view.request("Input.dispatchKeyEvent", { ...input, type: "keyDown", text: key });
    await view.request("Input.dispatchKeyEvent", { ...input, type: "keyUp" });
  }
}

// Select text through the WebView's normal mouse path. The isolated xrdp
// desktop starts a 100x34 navy xterm. Read X11 PRIMARY in the container to
// prove the drag reached the remote application without using the host clipboard.
// Compare actual WebView2 output to the IronRDP bitmap, including text
// edges. Bounding boxes alone miss subpixel interpolation at fractional DPI.
async function checkRdpCompositor(view) {
  const { data } = await view.request("Page.captureScreenshot", { format: "png", fromSurface: true });
  const stats = await view.evaluate(`(async () => {
    const canvas = document.querySelector('textarea[aria-label="RDP keyboard input"]').parentElement.querySelector("canvas");
    const rect = canvas.getBoundingClientRect();
    const image = new Image();
    image.src = "data:image/png;base64," + ${json(data)};
    await image.decode();
    const dpr = devicePixelRatio;
    const x = Math.round(rect.left * dpr), y = Math.round(rect.top * dpr);
    const sample = document.createElement('canvas');
    sample.width = canvas.width;
    sample.height = canvas.height;
    const ctx = sample.getContext('2d', { willReadFrequently: true });
    const read = source => {
      ctx.drawImage(source, source === image ? -x : 0, source === image ? -y : 0);
      return ctx.getImageData(0, 0, canvas.width, canvas.height).data;
    };
    const raw = read(canvas);
    const screen = read(image);
    let edges = 0, matched = 0;
    for (let row = 4; row < canvas.height - 4; row++) {
      for (let col = 4; col < canvas.width - 4; col++) {
        const i = 4 * (row * canvas.width + col) + 1;
        if (Math.max(Math.abs(raw[i] - raw[i + 4]), Math.abs(raw[i] - raw[i + 4 * canvas.width])) < 65) continue;
        edges++;
        if (Math.abs(raw[i] - screen[i]) <= 3) matched++;
      }
    }
    return { edges, matched, origin: [x,y], frame: [canvas.width,canvas.height], capture: [image.width,image.height],
      dpr, rendering: getComputedStyle(canvas).imageRendering };
  })()`);
  console.log("RDP compositor", stats);
  assert(stats.edges > 150 && stats.matched / stats.edges > 0.97,
    "RDP edge pixels changed between the decoded frame and the WebView compositor");
}

async function checkRdpDrag(view, container) {
  const marker = "tddrag" + randomBytes(8).toString("hex");
  await until(() => view.evaluate(`(() => {
    const canvas = document.querySelector('textarea[aria-label="RDP keyboard input"]')?.parentElement.querySelector("canvas");
    if (!canvas) return false;
    const rect = canvas.getBoundingClientRect();
    return rect.width > 300 && rect.height > 150 && rect.left >= 0 && rect.right <= innerWidth + 1;
  })()`), "RDP tab back inside the viewport");
  const measure = () => view.evaluate(`(() => {
    const canvas = document.querySelector('textarea[aria-label="RDP keyboard input"]').parentElement.querySelector("canvas");
    const {width, height} = canvas;
    const test = document.createElement("canvas");
    test.width = width; test.height = height;
    const ctx = test.getContext("2d");
    ctx.drawImage(canvas, 0, 0);
    const pixels = ctx.getImageData(0, 0, width, height).data;
    let x1 = width, x2 = 0, y1 = height, y2 = 0;
    for (let y = 0; y < height; ++y) {
      for (let x = 0; x < width; ++x) {
        const offset = (y * width + x) * 4;
        if (pixels[offset] > 30 || pixels[offset+1] > 30 || pixels[offset+2] < 90) continue;
        x1 = Math.min(x1, x); x2 = Math.max(x2, x);
        y1 = Math.min(y1, y); y2 = Math.max(y2, y);
      }
    }
    const rect = canvas.getBoundingClientRect();
    return { x: rect.left + x1 * rect.width / width, y: rect.top + y1 * rect.height / height,
      w: (x2 + 1 - x1) * rect.width / width, h: (y2 + 1 - y1) * rect.height / height };
  })()`);
  const box = await measure();
  assert.ok(box.w > 100 && box.h > 100, "expected the visible xterm");
  // Xterm uses 6x13 cells and a two-pixel border. Measure from the bottom
  // to avoid matching navy pixels from the icon in the window title.
  const point = col => ({ x: box.x + col * box.w / 100, y: box.y + box.h - (32.5 * box.w * 13 / 604) });
  const mouse = (type, col, buttons) => view.request("Input.dispatchMouseEvent",
    { type, ...point(col), button: "left", buttons, clickCount: 1 });
  await mouse("mousePressed", 5, 1);
  await mouse("mouseReleased", 5, 0);
  await delay(200);
  await type(view, "clear");
  await type(view, "echo " + marker);
  await delay(400);
  const currentBox = await measure();
  assert.deepEqual(currentBox, box, "xterm position changed before drag");
  await mouse("mousePressed", 0.4, 1);
  try {
    for (let col = 2; col < 30; col += 3) await mouse("mouseMoved", col, 1);
  } finally {
    await mouse("mouseReleased", 30, 0);
  }
  const command = 'pid=$(pgrep -u netcatty-rdp-fixture -x xterm | tail -1); '
    + 'export DISPLAY=$(tr "\\0" "\\n" </proc/$pid/environ | sed -n "s/^DISPLAY=//p"); '
    + 'timeout 2 xclip -o -selection primary';
  await until(() => run("docker", ["exec", "-u", "netcatty-rdp-fixture", container, "sh", "-c", command],
    { windowsHide: true, timeout: 4000 }).then(result => result.stdout.trim() === marker, () => false),
  "the entire xterm marker selected by RDP mouse drag");
  console.log("WebView RDP mouse drag selected the full marker in the remote xterm.");
}

export async function checkRemoteDesktop(view, container, { saveFixture, driveProfile, recording, openPeer, inspectScope, drag = false, drop = false } = {}) {
  const { evaluate } = view;
  const invoke = (method, ...args) => evaluate("window.netcatty.remoteDesktop." + method + "(..." + json(args) + ")");
  const real = await relayFixture(container, 3391);
  const sockets = new Set();
  const sessions = new Set();
  const marker = "/tmp/rdpcheck" + randomBytes(5).toString("hex");
  const sharedFoldersKey = "netcatty_remote_desktop_shared_folders_v1";
  let driveFixture;
  let previousFolders;
  let recordingId;
  const blocked = new Set();
  const hung = await listener((socket) => {
    blocked.add(socket);
    socket.on("error", () => {});
    socket.on("close", () => blocked.delete(socket));
    socket.resume();
  });
  const vnc = await listener((socket) => {
    socket.on("error", () => {});
    socket.write("RFB 003.008\n");
    let version = "";
    socket.on("data", (data) => {
      version += data.toString("ascii");
      if (version === "RFB 003.008\n") socket.end(Buffer.from([2, 2, 1]));
    });
  });
  try {
    assert((await invoke("getLocalDisplays")).some((display) => display.width > 0 && display.height > 0));
    const config = { hostname: loopback, protocol: "rdp", port: real.port, securityMode: "tls" };
    const checked = await invoke("testConnection", config);
    assert.equal(checked.ok, true, checked.error);
    assert.equal(checked.rdpSecurity, "tls");
    assert.equal(checked.cert.trustStatus, "first-seen");
    assert.match(checked.cert.subject, /netcatty-rdp-fixture/);
    const fingerprint = checked.cert.fingerprintSha256;
    assert.match(fingerprint, /^[0-9A-F]{2}(?::[0-9A-F]{2}){31}$/);
    await checkCompanionSsh(evaluate, invoke, config, fingerprint);
    assert.equal((await invoke("testConnection", { ...config, knownCertFingerprints: [fingerprint] })).cert.trustStatus, "trusted");
    const changed = (fingerprint.startsWith("00:") ? "01:" : "00:") + fingerprint.slice(3);
    assert.equal((await invoke("testConnection", { ...config, knownCertFingerprints: [changed] })).cert.trustStatus, "changed");
    const vncProbe = await invoke("testConnection", { hostname: loopback, protocol: "vnc", port: vnc.address().port });
    assert.equal(vncProbe.ok, true, vncProbe.error);
    assert.deepEqual(vncProbe.vncSecurityTypes, [{ id: 2, name: "VNCAuth" }, { id: 1, name: "None" }]);
    const sid = "fixture-cancel-probe";
    const probe = invoke("testConnection", { ...config, sessionId: sid, port: hung.address().port });
    await until(() => blocked.size > 0, "loopback probe connection");
    assert.deepEqual(await invoke("cancelTestConnection", sid), { ok: true });
    assert.match((await probe).error, /cancelled/i);
    await until(() => blocked.size === 0, "cancelled probe socket closed");

    await evaluate("window.rdpFixtureEvents = []; window.rdpFixtureOff = ['onCertVerify', 'onStatus', 'onStats'].map(name => window.netcatty.remoteDesktop[name](event => window.rdpFixtureEvents.push(event)))");
    const origin = await evaluate("location.origin");
    const start = async (sessionId, options = {}) => {
      const result = await invoke("start", { ...config, ...options, sessionId });
      sessions.add(sessionId);
      assert.equal(new URL(result.wsUrl).hostname, loopback);
      return result.wsUrl;
    };
    const open = (url, source = origin) => {
      const ws = new WebSocket(url, { origin: source, handshakeTimeout: 5000 });
      sockets.add(ws);
      ws.on("error", () => {});
      return ws;
    };
    const forgedDestination = "127.0.0.1:" + hung.address().port;
    const request = cleanPath.encodeRDCleanPathRequest({
      destination: forgedDestination, proxyAuth: "fixture",
      x224ConnectionPdu: Buffer.from([3,0,0,19,14,0xe0,0,0,0,0,0,1,0,8,0,1,0,0,0]),
    });
    for (const decision of ["reject", "accept-once"]) {
      const sessionId = "fixture-cert-" + decision;
      const url = await start(sessionId);
      await assert.rejects(once(open(url, "https://example.invalid"), "open"), /403/);
      const socket = open(url);
      await once(socket, "open");
      const response = once(socket, "message");
      socket.send(request);
      const event = await until(() => evaluate("window.rdpFixtureEvents.find(event => event.requestId && event.sessionId === " + json(sessionId) + ")"), "RDP certificate prompt");
      assert.equal(event.fingerprintSha256, fingerprint);
      assert.equal(event.host, loopback);
      assert.equal(event.port, real.port);
      assert.equal(blocked.size, 0, "the target in a renderer PDU never overrides the authorized endpoint");
      assert.equal(await Promise.race([response.then(() => true), delay(250).then(() => false)]), false);
      assert.equal((await invoke("respondCertDecision", event.requestId, decision)).success, true);
      assert.equal((await invoke("respondCertDecision", event.requestId, decision)).success, false);
      const [data] = await response;
      const pdu = cleanPath.decodeRDCleanPathPdu(data);
      if (decision === "reject") {
        assert.equal(pdu.error?.tlsAlertCode, 42);
      } else {
        assert.equal(pdu.serverCertChain.length, 1);
        await until(() => evaluate("window.rdpFixtureEvents.some(event => event.sessionId === " + json(sessionId) + " && event.rttMs !== undefined)"), "native relay telemetry");
        await assert.rejects(once(open(url), "open"), /ECONNREFUSED/);
      }
      socket.close();
    }
    console.log("The Rust RDP proxy negotiated TLS with xrdp and verified probe cancellation, reuse of the companion SSH transport, one-time WebSocket access, scope-bound targets, certificate decisions, and telemetry.");
    if (process.platform === "win32") await checkPresentedRdpChain({ start, open });

    const password = "netcattyfixture426";
    const host = { id: "rdp-ui-fixture", label: "Netcatty RDP Fixture", hostname: loopback,
      port: real.port, protocol: "rdp", username: "netcatty-rdp-fixture", password,
      rdpConfig: { securityMode: "tls", clipboardFilesEnabled: Boolean(saveFixture?.transferFiles),
        clipboardSync: !drag && !saveFixture?.transferFiles }, createdAt: Date.now() };
    if (driveProfile) {
      const shared = path.join(driveProfile, "live-redirected-drive");
      await mkdir(shared);
      const outgoing = randomBytes(176551);
      await writeFile(path.join(shared, "to-remote.bin"), outgoing);
      driveFixture = { shared, outgoing };
      const value = { [host.id]: [{ id: "drive-fixture", deviceId: 10, name: "Fixture", path: shared, readOnly: false }] };
      previousFolders = await evaluate(`localStorage.getItem(${json(sharedFoldersKey)})`);
      await evaluate(`localStorage.setItem(${json(sharedFoldersKey)}, ${json(json(value))})`);
    }
    await evaluate("(() => { const key = 'netcatty_hosts_v1'; const previous = localStorage.getItem(key); window.rdpFixtureHostStorage = previous;"
      + " const value = JSON.stringify([...(JSON.parse(previous || '[]')), " + json(host) + "]); localStorage.setItem(key, value);"
      + " window.dispatchEvent(new StorageEvent('storage', { key, oldValue: previous, newValue: value, storageArea: localStorage })); })()");
    // With xrdp Policy=UBD a second connection at the same initial size
    // reconnects to the first desktop, kicking its client out. Give the
    // source a different viewport before it negotiates the initial size.
    if (openPeer) await view.request("Emulation.setDeviceMetricsOverride", {
      width: 1060, height: 680, deviceScaleFactor: 1, mobile: false,
    });
    await until(() => evaluate("(() => { const card = document.querySelector('[data-host-id=rdp-ui-fixture]'); card?.click(); return Boolean(card); })()"), "original saved RDP host");
    const pixels = (color, inspect = evaluate) => inspect("(() => { const input = document.querySelector('textarea[aria-label=\"RDP keyboard input\"]');"
      + " const canvas = input?.parentElement?.querySelector('canvas'); if (!canvas || canvas.width < 600) return null;"
      + " const test = document.createElement('canvas'); test.width = 24; test.height = 18; const ctx = test.getContext('2d');"
      + " ctx.drawImage(canvas, 0, 0, 24, 18); const frame = ctx.getImageData(0, 0, 24, 18).data;"
      + " const match = [...frame].filter((_, i) => i % 4 === 0 && (" + color + ")).length;"
      + " return match > 8 ? [canvas.width, canvas.height] : null; })()");
    async function login() {
      await until(() => evaluate("(() => { const button = [...document.querySelectorAll('[role=dialog] button')].find(el => /^(Trust Once|Accept Once|信任一次|仅信任本次)$/.test(el.textContent.trim())); button?.click(); return Boolean(button); })()"), "original RDP certificate dialog");
      await until(() => pixels("frame[i] < 25 && frame[i+1] > 125 && frame[i+2] > 160 && frame[i+2] - frame[i+1] < 45"), "xrdp login screen in the original IronRDP WebView canvas", 25000);
      await type(view, password);
      const dimensions = await until(() => pixels("frame[i+2] > frame[i] + 50 && frame[i+2] > frame[i+1] + 50"),
        "xrdp desktop pixels after remote login", 25000);
      assert(dimensions[1] >= 480);
      return dimensions;
    }
    const dimensions = await login();
    let checkRestoredFrame;
    if (process.argv.includes("--rdp-fullscreen")) {
      const readFrame = () => evaluate(`(() => {
        const canvas = document.querySelector('textarea[aria-label="RDP keyboard input"]')?.parentElement?.querySelector("canvas");
        if (!canvas) return { unavailable: document.querySelector('[data-section="remote-desktop-pane"]')?.innerText?.slice(-360) || "pane missing" };
        const rect = canvas.parentElement.getBoundingClientRect();
        const scale = Math.min(devicePixelRatio, 3840 / rect.width, 2160 / rect.height);
        const even = n => Math.round(n * scale) & ~1;
        const rendered = canvas.getBoundingClientRect();
        const displayed = [rendered.width, rendered.height].map(n => Math.round(n * devicePixelRatio));
        return { size: [canvas.width, canvas.height], target: [even(rect.width), even(rect.height)],
          displayed, nativeScale: scale === devicePixelRatio, dpr: devicePixelRatio };
      })()`);
      const readDesktop = async () => {
        const desktop = await run("docker", ["exec", "-u", "netcatty-rdp-fixture", container, "sh", "-c",
          'pid=$(pgrep -u netcatty-rdp-fixture -x xterm | tail -1); '
          + 'export DISPLAY=$(tr "\\0" "\\n" </proc/$pid/environ | sed -n "s/^DISPLAY=//p"); '
          + 'python3 -c "$1"', "sh", [
            "import ctypes as c",
            "x = c.CDLL('libX11.so.6')",
            "x.XOpenDisplay.restype = c.c_void_p",
            "d = c.c_void_p(x.XOpenDisplay(None))",
            "assert d.value",
            "print(x.XDisplayWidth(d,0), x.XDisplayHeight(d,0))",
            "x.XCloseDisplay(d)",
          ].join("\n")], { windowsHide: true, timeout: 5000 });
        return desktop.stdout.trim().split(/\s+/).map(Number);
      };
      const checkFrame = async enter => {
        // Both sides can agree on a stale fullscreen size. Require the new
        // viewport target as well, after the display-control debounce.
        const mode = enter ? "Fullscreen" : "Windowed";
        const deadline = Date.now() + 8000;
        let frame, remote;
        do {
          await delay(350);
          remote = await readDesktop();
          frame = await readFrame();
          if (remote.length === 2 && frame.target?.every((n, i) =>
            n > 0 && Math.abs(n - frame.size[i]) <= 2 && frame.size[i] === remote[i]
            // At the 4K cap fitting is expected. Below it, do not stretch the bitmap.
            && (!frame.nativeScale || frame.displayed[i] === remote[i]))) {
            console.log(mode, { ...frame, remote });
            return;
          }
        } while (Date.now() < deadline);
        assert.fail(mode + " RDP dynamic resolution mismatch: " + JSON.stringify({ ...frame, remote }));
      };
      checkRestoredFrame = () => checkFrame(false);
      await checkRestoredFrame();
      if (process.argv.includes("--rdp-pixel-check")) {
        await checkRdpCompositor(view);
        // An odd physical pixel left over on each axis is common at 150%.
        const pane = 'document.querySelector(\'[data-section="remote-desktop-pane"]\')';
        const previous = await evaluate(pane + ".style.cssText");
        try {
          await evaluate(`(() => {
            const pane = ${pane};
            const rect = pane.getBoundingClientRect();
            const odd = n => ((Math.round(n * devicePixelRatio) & ~1) - 1) / devicePixelRatio + "px";
            pane.style.maxWidth = odd(rect.width);
            pane.style.maxHeight = odd(rect.height);
          })()`);
          await checkRestoredFrame();
          await checkRdpCompositor(view);
        } finally {
          await evaluate(pane + ".style.cssText = " + json(previous));
        }
        await checkRestoredFrame();
      }
      await checkDesktopFullscreen({ evaluate, request: (...args) => view.request(...args), until, checkFrame });
      await until(() => pixels("frame[i+2] > frame[i] + 50 && frame[i+2] > frame[i+1] + 50"), "desktop after fullscreen");
      console.log("Two RDP fullscreen cycles restored both WebView and native window, with live desktop pixels.");
    }
    await type(view, "touch " + marker);
    await until(async () => run("docker", ["exec", container, "test", "-f", marker], { timeout: 5000, windowsHide: true })
      .then(() => true, () => false), "remote marker written through the original RDP keyboard input");
    if (drag) await checkRdpDrag(view, container);
    const reconnect = async whileDisconnected => {
      const tab = () => evaluate(`Array.from(document.querySelectorAll('[data-tab-type="session"]'))
        .find(item => item.textContent.includes('Netcatty RDP Fixture'))?.dataset.tabId`);
      const original = await tab();
      assert(original);
      real.dropClients();
      if (whileDisconnected) {
        await until(() => evaluate("!document.querySelector('textarea[aria-label=\"RDP keyboard input\"]')"),
          "RDP transport disconnected", 15000);
        await whileDisconnected();
      }
      await until(() => evaluate(`(() => {
        if (document.querySelector('textarea[aria-label="RDP keyboard input"]')) return false;
        const button = Array.from(document.querySelectorAll('button')).find(el =>
          /^(Reconnect|重新连接)$/.test(el.textContent.trim()) && el.offsetWidth > 0 && !el.disabled);
        button?.click();
        return Boolean(button);
      })()`), "disconnected RDP canvas removed and reconnect offered", 15000);
      await login();
      assert.equal(await tab(), original, "network drop should preserve the original tab");
      await checkRestoredFrame?.();
      await checkRdpDrag(view, container);
      console.log("Dropped RDP transport, reconnected in the original tab and rechecked input.");
    };
    if (drop) await reconnect();
    if (inspectScope) {
      const sessionId = await evaluate(`Array.from(document.querySelectorAll('[data-tab-type="session"]'))
        .find(tab => tab.textContent.includes('Netcatty RDP Fixture'))?.dataset.tabId`);
      assert(sessionId, "the original RDP session tab");
      await inspectScope(evaluate, sessionId, undefined, reconnect);
      await checkRestoredFrame?.();
      if (drag) await checkRdpDrag(view, container);
    }
    if (driveFixture) await checkRemoteDrive(view, container, driveFixture);
    if (recording) recordingId = await checkLiveRecording(view, host.id);
    if (saveFixture) await checkRdpScreenshot(view, saveFixture, dimensions);
    if (saveFixture?.transferFiles) await checkRemoteClipboard(view, container, saveFixture);
    if (openPeer) await checkRdpPeer(view, openPeer, container, marker, password, pixels, inspectScope);
    await evaluate("(() => { const tab = [...document.querySelectorAll('[data-tab-id]')].find(el => el.textContent.includes('Netcatty RDP Fixture')); tab?.querySelector('button[aria-label]')?.click(); })()");
    await until(() => evaluate("!document.querySelector('textarea[aria-label=\"RDP keyboard input\"]')"), "original RDP tab closed");
    if (recordingId) await checkRecordingLogView(view, recordingId, recording);
    console.log("The original saved-host flow rendered a real xrdp desktop, accepted keystrokes that created a marker inside the fixture, and closed the RDP tab.");
  } finally {
    if (openPeer) await view.request("Emulation.clearDeviceMetricsOverride", {}).catch(() => {});
    if (recordingId) {
      await evaluate(`window.netcatty.remoteDesktopRecordings.delete({recordingId: ${json(recordingId)}})`).catch(() => {});
    }
    if (previousFolders !== undefined) {
      const restore = previousFolders === null ? `localStorage.removeItem(${json(sharedFoldersKey)})`
        : `localStorage.setItem(${json(sharedFoldersKey)}, ${json(previousFolders)})`;
      await evaluate(restore).catch(() => {});
    }
    await evaluate("(() => { const key = 'netcatty_hosts_v1'; const previous = window.rdpFixtureHostStorage; if (previous !== undefined) {"
      + " const oldValue = localStorage.getItem(key); if (previous === null) localStorage.removeItem(key); else localStorage.setItem(key, previous);"
      + " window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue: previous, storageArea: localStorage })); }"
      + " window.rdpFixtureOff?.forEach(off => off()); })()").catch(() => {});
    for (const socket of sockets) socket.terminate();
    await Promise.allSettled([...sessions].map((id) => invoke("stop", id)));
    for (const socket of blocked) socket.destroy();
    hung.close();
    vnc.close();
    real.close();
    await run("docker", ["exec", container, "rm", "-f", "--", marker], { timeout: 5000, windowsHide: true }).catch(() => {});
  }
}

async function checkRdpPeer(view, openPeer, container, marker, password, pixels, inspectScope) {
  const originalTab = await view.evaluate(`(() => {
    const tab = [...document.querySelectorAll('[data-tab-id]')].find(node => node.textContent.includes('Netcatty RDP Fixture'));
    if (!tab) return null;
    const { x, y } = tab.getBoundingClientRect();
    tab.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: x + 15, clientY: y + 10 }));
    return tab.dataset.tabId;
  })()`);
  assert(originalTab);
  await until(() => view.evaluate(`(() => {
    const item = [...document.querySelectorAll('[role=menuitem]')].find(node =>
      ['Copy Tab to New Window', '复制标签页到新窗口', '複製分頁到新視窗'].includes(node.textContent.trim()));
    item?.click();
    return Boolean(item);
  })()`), "the original Copy Tab to New Window command");
  const peer = await openPeer();
  const peerMarker = marker + "peer";
  let closing;
  const close = () => closing ??= (async () => {
    const closed = new Promise(resolve => peer.socket.addEventListener("close", resolve, { once: true }));
    void peer.evaluate("window.netcatty.windowClose()").catch(() => {});
    assert.equal(await Promise.race([closed.then(() => true), delay(7000).then(() => false)]), true);
  })();
  try {
    await until(() => peer.evaluate(`(() => {
      const button = [...document.querySelectorAll('[role=dialog] button')].find(el => /^(Trust Once|Accept Once|信任一次|仅信任本次)$/.test(el.textContent.trim()));
      button?.click();
      return Boolean(button);
    })()`), "the certificate confirmation in the copied RDP window");
    await until(() => pixels("frame[i] < 25 && frame[i+1] > 125 && frame[i+2] > 160 && frame[i+2] - frame[i+1] < 45", peer.evaluate),
      "xrdp login in the copied window", 25000);
    await type(peer, password);
    await until(() => pixels("frame[i+2] > frame[i] + 50 && frame[i+2] > frame[i+1] + 50", peer.evaluate),
      "live xrdp canvas in the copied window", 25000);
    assert.equal(await peer.evaluate(`document.querySelectorAll('[data-tab-id][data-tab-type=session]').length`), 1);
    assert.equal(await peer.evaluate(`Boolean(document.querySelector('[data-tab-id=${json(originalTab)}]'))`), false);
    await type(peer, "touch " + peerMarker);
    await until(() => run("docker", ["exec", container, "test", "-f", peerMarker], { timeout: 5000, windowsHide: true })
      .then(() => true, () => false), "RDP keyboard input in the copied window");
    assert(await pixels("frame[i+2] > frame[i] + 50 && frame[i+2] > frame[i+1] + 50"),
      "original desktop lost its xterm during login to the copy. Check xrdp Policy=UBD");
    if (inspectScope) {
      const peerId = await peer.evaluate(`document.querySelector('[data-tab-type="session"]')?.dataset.tabId`);
      assert(peerId && peerId !== originalTab);
      await inspectScope(view.evaluate, peerId, { originalTab, close, checkColor: async red => {
        const navy = "frame[i+2] > frame[i] + 50 && frame[i+2] > frame[i+1] + 50";
        const color = red ? "frame[i] > frame[i+1] + 50 && frame[i] > frame[i+2] + 50" : navy;
        await until(() => pixels(color, peer.evaluate), "MCP keyboard action reached the copied xterm");
        assert(await pixels(navy), "MCP targeting the copy also changed the original xterm");
      } });
    }
    assert.equal(await view.evaluate(`Boolean(document.querySelector('[data-tab-id=${json(originalTab)}]'))`), true);
  } finally {
    try {
      await close();
    } finally {
      peer.socket.close();
      await run("docker", ["exec", container, "rm", "-f", "--", peerMarker], { timeout: 5000, windowsHide: true }).catch(() => {});
    }
  }
  console.log("Copy Tab to New Window opened a second native WebView, ran a command through its own RDP canvas, and left the original tab in place.");
}

async function checkRemoteDrive({ evaluate }, container, { shared, outgoing }) {
  await until(() => evaluate(`(() => {
    const toolbar = document.querySelector('[data-testid=rdp-shared-folders-btn]');
    if (!toolbar) return false;
    if (toolbar.getAttribute('data-state') !== 'open') toolbar.click();
    return true;
  })()`), "the original RDP Shared Folders menu");
  await until(() => evaluate(`Boolean([...document.querySelectorAll('[role=dialog] [title=Fixture]')].find(node =>
    node.textContent.trim() === 'Fixture' && node.getBoundingClientRect().width > 0
  ))`), "the fixture folder in the shared drive menu");

  const user = "netcatty-rdp-fixture";
  const docker = (command, encoding = "utf8") => run("docker", ["exec", "-u", user, container, ...command],
    { encoding, timeout: 5500, windowsHide: true });
  const remoteFile = await until(() => docker(["find", `/home/${user}/thinclient_drives`, "-name", "to-remote.bin", "-print", "-quit"])
    .then(({ stdout }) => stdout.trim(), () => false), "the redirected fixture folder mounted by xrdp", 20000);
  const received = await docker(["cat", remoteFile], "buffer");
  assert.deepEqual(received.stdout, outgoing);
  const remoteReply = path.posix.join(path.posix.dirname(remoteFile), "to-local.bin");
  await docker(["cp", "--", remoteFile, remoteReply]);
  assert.deepEqual(await readFile(path.join(shared, "to-local.bin")), outgoing);
  console.log("The original RDP menu displayed the shared drive. A real xrdp session read and wrote 176551 bytes through the Rust host.");
}

const clipboardMenu = `[...document.querySelectorAll("button[title]")].find(
  button => /^(Clipboard Sync|剪贴板同步|剪貼簿同步)$/.test(button.title) && button.getBoundingClientRect().width > 0
)`;

async function checkRdpScreenshot(view, { acceptSaveDialog, profile }, dimensions) {
  const screenshot = path.join(profile, "rdp-fixture-screenshot.png");
  await until(() => view.evaluate(`(() => {
    const button = [...document.querySelectorAll("button[title]")].find(
      button => /^(Screenshot|截屏|擷取畫面)$/.test(button.title) && button.getBoundingClientRect().width > 0
    );
    if (!button) return false;
    button.click();
    return true;
  })()`), "original RDP Screenshot menu");
  await until(() => view.evaluate(`(() => {
    const item = [...document.querySelectorAll("button")].find(button =>
      /^(Save PNG Screenshot|保存 PNG 截图|儲存 PNG 截圖)$/.test(button.textContent.trim())
    );
    item?.click();
    return Boolean(item);
  })()`), "original RDP Save PNG Screenshot action");
  await acceptSaveDialog(screenshot, profile);
  const png = await until(() => readFile(screenshot).catch(() => null), "the RDP screenshot saved by the native dialog");
  assert.deepEqual(png.subarray(0, 8), Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]));
  assert.equal(png.subarray(12, 16).toString("ascii"), "IHDR");
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], dimensions);
  console.log("The original RDP Screenshot menu saved a PNG with the dimensions of the live remote canvas.");
}

async function openClipboardMenu(evaluate) {
  await until(() => evaluate(`(() => {
    const button = ${clipboardMenu};
    if (!button) return false;
    if (button.getAttribute("data-state") !== "open") button.click();
    return true;
  })()`), "original RDP Clipboard Sync menu");
}

async function checkRemoteClipboard(view, container, { acceptSaveDialog, profile }) {
  const { evaluate, request } = view;
  const id = randomBytes(5).toString("hex");
  const downloadName = "rdp-receive-" + id + ".bin";
  const remoteFile = "/tmp/" + downloadName;
  const uploadName = "rdp-send-" + id + ".bin";
  const localFile = path.join(profile, uploadName);
  const clipboardDisk = "/home/netcatty-rdp-fixture/";
  const upload = randomBytes(149230);
  const download = randomBytes(173711);
  const remoteUser = "netcatty-rdp-fixture";
  const docker = (args, options = {}) => run("docker", ["exec", ...args, container, ...options.command],
    { timeout: 6000, windowsHide: true, ...options.exec });
  const display = await until(() => docker(["-u", remoteUser], { command: ["sh", "-c",
    "pid=$(pgrep -u netcatty-rdp-fixture -x xterm | tail -1); test -n \"$pid\" && tr '\\0' '\\n' </proc/$pid/environ | sed -n 's/^DISPLAY=//p'",
  ] }).then(result => /^:\d+(\.\d+)?$/.test(result.stdout.trim()) && result.stdout.trim(), () => false),
  "the fixture's remote X display");
  const clipboardCommand = ["env", "DISPLAY=" + display, "xclip", "-selection", "clipboard", "-target", "text/uri-list"];
  const sendInput = async (command, input) => {
    const process = spawn("docker", ["exec", "-u", remoteUser, "-i", container, ...command],
      { stdio: ["pipe", "ignore", "ignore"], windowsHide: true });
    process.stdin.on("error", () => {});
    process.stdin.end(input);
    assert.deepEqual(await once(process, "exit"), [0, null]);
  };
  try {
    await sendInput(["sh", "-c", 'umask 077; cat > "$1"', "clipboard-fixture", remoteFile], download);
    await sendInput([...clipboardCommand, "-i"], "file://" + remoteFile + "\r\n");
    const offered = await docker(["-u", remoteUser], { command: ["timeout", "3", ...clipboardCommand, "-o"] });
    assert.equal(offered.stdout.trim(), "file://" + remoteFile);
    await openClipboardMenu(evaluate);
    await until(() => evaluate(`(() => {
      const label = [...document.querySelectorAll("[title]")].find(node => node.title === ${json(downloadName)});
      const action = label?.parentElement?.parentElement?.querySelector("button");
      if (!action) return false;
      action.click();
      return true;
    })()`), "the original Save File action for the remote clipboard").catch(async error => {
      const panel = await evaluate('Array.from(document.querySelectorAll("[data-radix-popper-content-wrapper]"), node => node.innerText).join("\\n")');
      throw new Error(error.message + "\nClipboard menu: " + panel, { cause: error });
    });
    const target = path.join(profile, downloadName);
    await acceptSaveDialog(target, profile);
    const saved = await until(() => readFile(target).catch(() => null),
      "the remote clipboard file written through the real Save File dialog").catch(async error => {
      const status = await evaluate(`document.body.innerText.split("\\n").filter(line => line.includes(${json(downloadName)})).join("\\n")`);
      throw new Error(error.message + (status ? "\nClipboard status: " + status : ""), { cause: error });
    });
    assert.deepEqual(saved, download);

    await docker(["-u", remoteUser], { command: ["mountpoint", "-q", clipboardDisk + "thinclient_drives"] }).catch(error => {
      throw new Error("The xrdp fixture requires a mounted FUSE clipboard drive to receive files", { cause: error });
    });
    await writeFile(localFile, upload);
    await openClipboardMenu(evaluate);
    const dom = await request("DOM.getDocument", { depth: 1 });
    let nodeId;
    await until(async () => {
      const popover = await request("DOM.querySelector", {
        nodeId: dom.root.nodeId, selector: '[data-radix-popper-content-wrapper] input[type="file"][multiple]',
      });
      nodeId = popover.nodeId;
      return nodeId > 0;
    }, "the original Send Local Files input");
    await request("DOM.setFileInputFiles", { nodeId, files: [localFile] });
    await until(() => evaluate('document.body.innerText.includes("Ready to paste 1 file")'),
      "the original clipboard menu reports the local file is staged");
    let remoteClipboard;
    const location = await until(async () => {
      const result = await docker(["-u", remoteUser], { command: ["timeout", "3", ...clipboardCommand, "-o"] }).catch(() => null);
      if (!result) return false;
      remoteClipboard = result.stdout;
      const uri = remoteClipboard.trim().split(/\r?\n/).find(uri => uri.startsWith("file:") && uri.endsWith(uploadName));
      return uri && decodeURIComponent(new URL(uri).pathname);
    }, "xrdp published the local file on the remote Linux clipboard").catch(error => {
      throw new Error(error.message + "\nRemote clipboard: " + json(remoteClipboard), { cause: error });
    });
    assert(location.startsWith(clipboardDisk) && location.endsWith("/" + uploadName));
    const received = await docker(["-u", remoteUser], { command: ["timeout", "12", "sha256sum", "--", location], exec: { timeout: 15000 } });
    assert.equal(received.stdout.split(/\s/)[0], createHash("sha256").update(upload).digest("hex"));

    console.log(`The original RDP clipboard menu received ${download.length} bytes and sent ${upload.length} bytes against xrdp. The saved file and remote SHA-256 matched the source files.`);
  } finally {
    await docker(["-u", remoteUser], { command: ["rm", "-f", "--", remoteFile] }).catch(() => {});
  }
}

export async function checkNativeClipboardSaves(view, { acceptSaveDialog, profile }) {
  const evaluate = view.evaluate;
  const ask = async (call) => {
    const result = evaluate(call);
    try {
      const [saved] = await Promise.all([result, acceptSaveDialog()]);
      return saved;
    } finally {
      result.catch(() => {});
    }
  };
  const call = (options) => evaluate("window.netcatty.remoteDesktop.saveClipboardFile(" + json(options) + ")");
  const id = randomBytes(4).toString("hex");
  const name = "clipboard-截图-" + id + ".bin";
  const oneShot = await ask("window.netcatty.saveRemoteDesktopClipboardFile({... " + json({
    fileName: "remote\\folder/" + name, defaultDir: profile,
  }) + ", data: Uint8Array.from({length: 170049}, (_, index) => index % 251)})");
  assert.equal(oneShot.ok, true, oneShot.error);
  assert.equal(oneShot.filePath, path.join(profile, name));
  assert.deepEqual(await readFile(oneShot.filePath),
    Buffer.from(Uint8Array.from({ length: 170049 }, (_, index) => index % 251)));

  const begin = (suffix) => ask("window.netcatty.remoteDesktop.saveClipboardFile(" + json({
    action: "begin", fileName: "clipboard-" + id + "-" + suffix + ".bin", defaultDir: profile,
  }) + ")");
  const stream = await begin("stream");
  assert.equal(stream.ok, true, stream.error);
  const small = await evaluate("window.netcatty.remoteDesktop.saveClipboardFile({action: 'chunk', streamId: "
    + json(stream.streamId) + ", data: new Uint8Array(Uint8Array.of(1,0,255,7).buffer, 1, 2)})");
  assert.deepEqual(small, { ok: true, bytesWritten: 2 });
  const second = await call({ action: "chunk", streamId: stream.streamId, data: "Y2xpcGJvYXJk" });
  assert.equal(second.bytesWritten, 11);
  await assert.rejects(stat(stream.filePath), { code: "ENOENT" });
  const finished = await call({ action: "finish", streamId: stream.streamId, expectedBytes: 11 });
  assert.equal(finished.ok, true, finished.error);
  assert.deepEqual(await readFile(stream.filePath), Buffer.concat([Buffer.from([0, 255]), Buffer.from("clipboard")]));

  const aborted = await begin("abort");
  assert.equal(aborted.ok, true, aborted.error);
  assert.equal((await call({ action: "chunk", streamId: aborted.streamId, data: "YWJj" })).ok, true);
  assert.equal((await call({ action: "abort", streamId: aborted.streamId })).ok, true);
  await assert.rejects(stat(aborted.filePath), { code: "ENOENT" });
  const incomplete = await begin("incomplete");
  assert.equal(incomplete.ok, true, incomplete.error);
  assert.equal((await call({ action: "chunk", streamId: incomplete.streamId, data: "YWJj" })).ok, true);
  assert.equal((await call({ action: "finish", streamId: incomplete.streamId, expectedBytes: 8 })).ok, false);
  await assert.rejects(stat(incomplete.filePath), { code: "ENOENT" });
  assert(!(await readdir(profile)).some(file => file.startsWith(".netcatty-clipboard-")));
  console.log("The WebView clipboard-save contract used the native Windows dialog for one-shot, streaming, abort and truncated-transfer checks.");
}

export async function checkVncDesktop(view, container, { recording } = {}) {
  const { evaluate } = view;
  const call = (method, ...args) => evaluate("window.netcatty.remoteDesktop." + method + "(..." + json(args) + ")");
  const real = await relayFixture(container, 5997);
  const marker = "/tmp/vnccheck" + randomBytes(5).toString("hex");
  const docker = (args) => run("docker", ["exec", container, ...args], { timeout: 5000, windowsHide: true });
  const slug = "vnc-ui-fixture";
  const label = "Netcatty VNC Fixture";
  const config = { protocol: "vnc", hostname: loopback, port: real.port, password: "vfixture" };
  const origin = await evaluate("location.origin");
  let socket;
  let sessionId;
  let previousAutoRecord;
  const autoRecordKey = "netcatty_remote_desktop_auto_record_v1";
  const recordingIds = [];
  try {
    const probe = await call("testConnection", config);
    assert.equal(probe.ok, true, probe.error);
    assert.match(probe.cert.subject, /netcatty-vnc-fixture/);
    const fingerprint = probe.cert.fingerprintSha256;
    await evaluate("window.vncFixtureStats = []; window.vncFixtureOff = window.netcatty.remoteDesktop.onStats(event => window.vncFixtureStats.push(event));");
    const host = { ...config, id: slug, label, createdAt: Date.now(),
      vncConfig: { clipboardSync: false, scalingMode: "fit" } };
    if (recording) {
      previousAutoRecord = await evaluate(`localStorage.getItem(${json(autoRecordKey)})`);
      await evaluate(`localStorage.setItem(${json(autoRecordKey)}, 'true')`);
    }
    await evaluate("(() => { const key = 'netcatty_hosts_v1'; const previous = localStorage.getItem(key); window.vncFixtureHostStorage = previous;"
      + " const value = JSON.stringify([...(JSON.parse(previous || '[]')), " + json(host) + "]); localStorage.setItem(key, value);"
      + " window.dispatchEvent(new StorageEvent('storage', { key, oldValue: previous, newValue: value, storageArea: localStorage })); })()");
    await until(() => evaluate("(() => { const card = document.querySelector('[data-host-id=" + slug + "]'); card?.click(); return Boolean(card); })()"), "original saved VNC host");
    await until(() => evaluate("(() => { const button = [...document.querySelectorAll('[role=dialog] button')].find(el => /^(Trust Once|Accept Once|信任一次|仅信任本次)$/.test(el.textContent.trim())); button?.click(); return Boolean(button); })()"), "original VNC certificate dialog");
    const selector = 'textarea[aria-label="VNC keyboard input"]';
    await until(() => evaluate("(() => { const input = document.querySelector(" + json(selector) + ");"
      + " const canvas = input?.parentElement?.querySelector('canvas'); if (!canvas || canvas.width !== 1024 || canvas.height !== 768) return false;"
      + " const test = document.createElement('canvas'); test.width = 24; test.height = 18; const ctx = test.getContext('2d');"
      + " ctx.drawImage(canvas, 0, 0, 24, 18); const frame = ctx.getImageData(0, 0, 24, 18).data;"
      + " return [...frame].filter((_, i) => i % 4 === 0 && frame[i+2] > 75 && frame[i] < 28 && frame[i+1] < 28).length > 8; })()"),
      "TigerVNC framebuffer drawn in the original WebView canvas", 25000);
    const point = await evaluate("(() => { const canvas = document.querySelector(" + json(selector) + ")?.parentElement?.querySelector('canvas');"
      + " const bounds = canvas.getBoundingClientRect(); return { x: bounds.x + bounds.width / 4, y: bounds.y + bounds.height / 4 }; })()");
    await view.request("Input.dispatchMouseEvent", { ...point, type: "mousePressed", button: "left", clickCount: 1 });
    await view.request("Input.dispatchMouseEvent", { ...point, type: "mouseReleased", button: "left", clickCount: 1 });
    await type(view, "touch " + marker, "VNC");
    await until(() => docker(["test", "-f", marker]).then(() => true, () => false),
      "remote marker written through the original VNC keyboard input");
    const stats = await until(() => evaluate("window.vncFixtureStats.find(event => event.protocol === 'vnc' && event.totalRxBytes > 0)"), "VNC network statistics");
    assert(stats.rttMs >= 0 && stats.totalTxBytes > 0);
    const closeTab = async () => {
      await evaluate("(() => { const tab = [...document.querySelectorAll('[data-tab-id]')].find(el => el.textContent.includes(" + json(label) + ")); tab?.querySelector('button[aria-label]')?.click(); })()");
      await until(() => evaluate("!document.querySelector(" + json(selector) + ")"), "original VNC tab closed");
    };
    if (recording) {
      recordingIds.push(await checkLiveRecording(view, slug, {
        automatic: true, during: () => type(view, "echo automaticclip", "VNC"),
      }));
      recordingIds.push(await checkLiveRecording(view, slug, {
        during: () => type(view, "echo manualclip", "VNC"), closeTab,
      }));
      const clips = await evaluate(`JSON.parse(localStorage.getItem('netcatty_connection_logs_v1') || '[]')
        .find(log => log.hostId === ${json(slug)} && log.recordingId)?.recordings`);
      assert.deepEqual(clips.map(clip => clip.id), recordingIds);
      await checkRecordingLogView(view, recordingIds[1], {
        ...recording, filenamePrefix: "Netcatty_VNC_Fixture_vnc_", earlierClip: recordingIds[0],
      });
      console.log("Automatic and manual TigerVNC recording saved two playable clips to the same log, including the clip finalized on tab close.");
    } else {
      await closeTab();
    }

    const connection = await call("start", { ...config, knownCertFingerprints: [fingerprint], readOnly: true });
    sessionId = connection.sessionId;
    const frames = [];
    socket = new WebSocket(connection.wsUrl, { origin });
    socket.on("message", (packet) => { if ([1, 6, 7, 10, 12].includes(packet[0])) frames.push(packet); });
    await once(socket, "open");
    const metadata = await until(() => frames.find(packet => packet[0] === 1 || packet[0] === 10), "TigerVNC handshake metadata");
    const ready = JSON.parse(metadata.subarray(1));
    assert.equal(metadata[0], 1, ready.message);
    assert.match(ready.securityName, /x509/i);
    await until(() => frames.filter(packet => packet[0] === 12).map(packet => JSON.parse(packet.subarray(1)).supports)
      .find(state => state.extendedDesktopSize && state.extendedClipboard && state.unicodeClipboard
        && state.continuousUpdates), "TigerVNC resize, Unicode clipboard and continuous-update capabilities");
    const resize = Buffer.from([0x13, 3, 32, 2, 88]);
    socket.send(resize);
    await delay(750);
    assert.equal(frames.some(packet => packet[0] === 6), false, "view-only filters remote resize");
    socket.send(Buffer.from([0x18, 0]));
    socket.send(resize);
    const resized = await until(() => frames.find(packet => packet[0] === 6), "TigerVNC resized the desktop");
    assert.deepEqual([resized.readUInt16BE(1), resized.readUInt16BE(3)], [800, 600]);
    socket.send(Buffer.from([0x13, 4, 0, 3, 0]));
    await until(() => frames.some(packet => packet[0] === 6
      && packet.readUInt16BE(1) === 1024 && packet.readUInt16BE(3) === 768), "TigerVNC restored the fixture desktop size");
    const text = "Netcatty 剪贴板 " + randomBytes(4).toString("hex");
    socket.send(Buffer.concat([Buffer.from([0x14]), Buffer.from(text)]));
    await until(() => docker(["env", "DISPLAY=:97", "xclip", "-o", "-selection", "clipboard"])
      .then(result => result.stdout === text, () => false), "Unicode clipboard sent to TigerVNC");
    const returnText = "From TigerVNC 回传";
    const clipboard = spawn("docker", ["exec", "-i", container,
      "env", "DISPLAY=:97", "xclip", "-i", "-selection", "clipboard"], {
      stdio: ["pipe", "ignore", "ignore"], windowsHide: true,
    });
    clipboard.stdin.end(returnText);
    assert.deepEqual(await once(clipboard, "exit"), [0, null]);
    await until(() => frames.some(packet => packet[0] === 7 && packet.subarray(1).toString() === returnText),
      "Unicode clipboard returned to the renderer");
    console.log("The original VNC canvas rendered an X509Vnc TigerVNC session and sent remote keystrokes. The Rust bridge negotiated view-only, resize, continuous updates and bidirectional Unicode clipboard.");
  } finally {
    for (const recordingId of recordingIds) {
      await evaluate(`window.netcatty.remoteDesktopRecordings.delete({recordingId: ${json(recordingId)}})`).catch(() => {});
    }
    if (previousAutoRecord !== undefined) {
      await evaluate(previousAutoRecord === null ? `localStorage.removeItem(${json(autoRecordKey)})`
        : `localStorage.setItem(${json(autoRecordKey)}, ${json(previousAutoRecord)})`).catch(() => {});
    }
    socket?.terminate();
    if (sessionId) await call("stop", sessionId).catch(() => {});
    await evaluate("(() => { const key = 'netcatty_hosts_v1'; const previous = window.vncFixtureHostStorage; if (previous !== undefined) {"
      + " const oldValue = localStorage.getItem(key); if (previous === null) localStorage.removeItem(key); else localStorage.setItem(key, previous);"
      + " window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue: previous, storageArea: localStorage })); } window.vncFixtureOff?.(); })()").catch(() => {});
    await docker(["rm", "-f", "--", marker]).catch(() => {});
    real.close();
  }
}

export async function checkRdpSystemClient(view, container) {
  const { evaluate } = view;
  const invoke = (method, ...args) => evaluate("window.netcatty.remoteDesktop." + method + "(..." + json(args) + ")");
  const real = await relayFixture(container, 3391);
  const requests = [];
  const clients = new Set();
  const upstream = new Set();
  const sshUsername = "netcatty-rdp-route-fixture";
  const sshPassword = "route-fixture-password";
  const ssh = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, (client) => {
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    client.on("authentication", (event) => {
      if (event.method === "password" && event.username === sshUsername && event.password === sshPassword) event.accept();
      else event.reject(["password"]);
    });
    client.on("tcpip", (accept, reject, target) => {
      requests.push([target.destIP, target.destPort]);
      if (target.destIP !== loopback || target.destPort !== real.port) return reject();
      const socket = createConnection({ host: loopback, port: real.port });
      upstream.add(socket);
      socket.on("close", () => upstream.delete(socket));
      socket.once("error", reject);
      socket.on("connect", () => {
        socket.removeListener("error", reject);
        const channel = accept();
        socket.on("error", () => channel.destroy());
        channel.on("error", () => socket.destroy());
        channel.on("close", () => socket.destroy());
        socket.pipe(channel).pipe(socket);
      });
    });
  });
  ssh.listen(0, loopback);
  await once(ssh, "listening");
  let tunnel;
  let file;
  const username = "netcatty-rdp-fixture";
  const password = "netcattyfixture426";
  const findMstsc = async (action = "find") => {
    const script = "$ErrorActionPreference='Stop'; $file=$env:NETCATTY_TEST_RDP_FILE;"
      + "if (-not $file) { exit 3 };"
      + "$process=Get-CimInstance -ClassName Win32_Process -Filter \"Name = 'mstsc.exe'\" | Where-Object {"
      + " $_.CommandLine -and $_.CommandLine.IndexOf($file, [StringComparison]::OrdinalIgnoreCase) -ge 0"
      + " } | Select-Object -First 1; if (-not $process) { exit 0 };"
      + (action === "stop" ? " Stop-Process -Id $process.ProcessId -ErrorAction SilentlyContinue;" : "")
      + (action === "inspect" || action === "confirm" ? `
        Add-Type -AssemblyName UIAutomationClient
        Add-Type -AssemblyName UIAutomationTypes
        $scope = [System.Windows.Automation.TreeScope]
        $item = [System.Windows.Automation.AutomationElement]
        $matchPid = [System.Windows.Automation.PropertyCondition]::new($item::ProcessIdProperty, [int]$process.ProcessId)
        $windows = $item::RootElement.FindAll($scope::Children, $matchPid)
        foreach ($window in $windows) {
          $controls = $window.FindAll($scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
          if ('${action}' -eq 'confirm') {
            $visible=@($controls | Where-Object { -not $_.Current.IsOffscreen })
            $warning=$visible | Where-Object { $_.Current.AutomationId -eq '13471' }
            $destination=$visible | Where-Object { $_.Current.AutomationId -eq '16307' -and $_.Current.Name -eq '127.0.0.1' }
            $connect=$visible | Where-Object { $_.Current.AutomationId -eq '1' -and $_.Current.ClassName -eq 'Button' } | Select-Object -First 1
            if ($warning -and $destination -and $connect -and $window.Current.ClassName -eq '#32770') {
              $pattern=$null
              if ($connect.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) {
                $pattern.Invoke()
              } else {
                Add-Type -Namespace Netcatty -Name RdpFixtureClick -MemberDefinition '[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);'
                $button=[IntPtr]$connect.Current.NativeWindowHandle
                if ($button -eq [IntPtr]::Zero -or -not [Netcatty.RdpFixtureClick]::PostMessageW($button,0x00f5,[IntPtr]::Zero,[IntPtr]::Zero)) {
                  exit 4
                }
              }
              [Console]::WriteLine('FIXTURE_CONNECTED')
              exit 0
            }
          }
          foreach ($control in $controls) {
            $current = $control.Current
            if ($current.AutomationId -and -not $current.IsOffscreen) {
              [Console]::WriteLine($current.AutomationId)
            }
          }
        }
      ` : "")
      + "; [Console]::WriteLine($process.ProcessId)";
    const result = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
      env: { ...process.env, NETCATTY_TEST_RDP_FILE: file }, timeout: 8000, windowsHide: true,
    });
    if (action === "confirm") return result.stdout.trim() === "FIXTURE_CONNECTED";
    return action === "inspect" ? result.stdout.split(/\r?\n/) : /^\d+$/.test(result.stdout.trim());
  };
  try {
    const result = await invoke("openSystemClient", {
      protocol: "rdp", hostname: "system-rdp-fixture.invalid", port: real.port, label: "Fixture system RDP",
      username, password, tunnelViaHostSsh: true, tunnelTargetHost: loopback,
      sshTunnelConfig: { hostname: loopback, port: ssh.address().port,
        username: sshUsername, password: sshPassword, authMethod: "password", verifyHostKeys: false },
      rdpContent: [
        "Full address:s:system-rdp-fixture.invalid:3389", "prompt for credentials:i:1",
        "authentication level:i:0", "negotiate security layer:i:1", "username:s:" + username,
        "screen mode id:i:1", "desktopwidth:i:1024", "desktopheight:i:768", "",
      ].join("\r\n"),
    });
    file = result.filePath;
    tunnel = result.tunnelId;
    assert.equal(result.ok, true, result.error);
    assert.match(tunnel, /^rd-sys-[a-f0-9-]+$/);
    assert.match(file, /netcatty-rdp-[^\\]+\\Fixture_system_RDP\.rdp$/i);
    const content = await readFile(file, "utf8");
    assert(!content.includes(password));
    assert.match(content, /^prompt for credentials:i:0\r?$/m);
    assert.match(content, /^desktopwidth:i:1024\r?$/m);
    const address = /^full address:s:(127\.0\.0\.1):(\d+)\r?$/im.exec(content);
    assert(address);
    const credentialTarget = originalCredentials.buildTermsRVTarget(address[1], Number(address[2]));
    const readCredential = async () => {
      const result = await originalCredentials.defaultWindowsCredentialManager.read(credentialTarget);
      assert.equal(result.ok, true, result.error);
      assert.equal(result.existsGeneric, false);
      return result.existsDomain;
    };
    await until(() => findMstsc(), "the Windows system client with the generated file");
    await until(() => readCredential(), "the Windows domain-password session credential");
    let nativeControls = [];
    const observed = await until(async () => {
      if (requests.length) return "connection";
      nativeControls = await findMstsc("inspect");
      if (nativeControls.includes("13471") && nativeControls.includes("16307") && nativeControls.includes("1")) {
        assert(await findMstsc("confirm"), "the fixture's loopback publisher prompt");
        await until(() => requests.length > 0, "native RDP connected through the dedicated SSH route", 12000);
        return "connection after confirmation";
      }
      return (nativeControls.includes("VerificationCheckBox") || (nativeControls.includes("MainInstruction")
        && nativeControls.includes("CommandButton_1"))) ? "Windows confirmation" : null;
    }, "the native Windows RDP connection or confirmation dialog", 16000).catch(error => {
      throw new Error("The native RDP window did not connect. Controls: " + nativeControls.filter(Boolean).join(", "), { cause: error });
    });
    if (observed === "Windows confirmation") {
      const socket = createConnection({ host: loopback, port: Number(address[2]) });
      let reply = Buffer.alloc(0);
      socket.on("data", packet => { reply = Buffer.concat([reply, packet]); });
      socket.on("error", () => {});
      try {
        await once(socket, "connect");
        socket.write(originalProbe.buildX224ConnectionRequest({ securityMode: "tls" }));
        await until(() => reply.length >= 7, "xrdp negotiation through the system client's forwarded port");
        assert.deepEqual([reply[0], reply[1], reply[5]], [3, 0, 0xd0]);
      } finally {
        socket.destroy();
      }
    }
    assert(requests.every(([host, port]) => host === loopback && port === real.port));
    assert(await findMstsc("stop"));
    await until(async () => !(await readCredential()), "the system client's credential cleanup after exit");
    assert.equal((await invoke("stopSystemTunnel", tunnel)).success, true);
    await assert.rejects(once(createConnection({ host: loopback, port: Number(address[2]) }), "connect"), /ECONNREFUSED/);
    tunnel = null;
    console.log("Windows Remote Desktop opened the generated file (" + observed + "). The scoped SSH route reached xrdp, process exit cleared the temporary Credential Manager entry, and stopping the tunnel released its listener.");
  } finally {
    if (file) await findMstsc("stop").catch(() => {});
    if (tunnel) await invoke("stopSystemTunnel", tunnel).catch(() => {});
    for (const socket of upstream) socket.destroy();
    for (const client of clients) client.end();
    ssh.close();
    real.close();
  }
}
