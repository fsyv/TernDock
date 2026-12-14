import { checkDesktopFullscreen } from "./check-desktop-fullscreen.mjs";
import { createHash } from "node:crypto";
import ssh2 from "ssh2";
import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";

const width = 7680, height = 2160, half = width / 2;
const magenta = [224, 32, 224], green = [24, 192, 24], white = [240, 240, 240];
const canvas = 'canvas[data-vnc-viewport]';
const selector = id => '[data-vnc-display="' + id + '"]';
const u16 = (...values) => {
  const data = Buffer.alloc(values.length * 2);
  values.forEach((n, i) => data.writeUInt16BE(n, 2 * i));
  return data;
};
const i32 = n => {
  const data = Buffer.alloc(4);
  data.writeInt32BE(n);
  return data;
};
const update = (...rects) => Buffer.concat([u16(0, rects.length), ...rects]);
const fill = (x, y, w, h, color) => Buffer.concat([u16(x, y, w, h), i32(7), Buffer.from([0x80, ...color])]);

// Valid RFB 3.8, None security and Tight fill rectangles on an ephemeral
// loopback listener. No VNC software, OS display changes or credentials needed.
async function fixture() {
  const sockets = new Set();
  const state = { sessions: 0, regions: [], pointers: [], keys: [], resizes: 0, error: null };
  const server = createServer(socket => {
    sockets.add(socket);
    socket.setNoDelay();
    socket.on("close", () => sockets.delete(socket));
    socket.on("error", e => { if (e.code !== "ECONNRESET") state.error = e; });
    socket.write("RFB 003.008\n");
    let stage = 0, pending = Buffer.alloc(0);
    function consume(length) {
      const msg = pending.subarray(0, length);
      pending = pending.subarray(length);
      return msg;
    }
    function read() {
      if (stage === 0) {
        if (pending.length < 12) return;
        assert.equal(consume(12).toString(), "RFB 003.008\n");
        socket.write(Buffer.from([1, 1]));
        stage++;
      }
      if (stage === 1) {
        if (!pending.length) return;
        assert.equal(consume(1)[0], 1);
        socket.write(i32(0));
        stage++;
      }
      if (stage === 2) {
        if (!pending.length) return;
        consume(1);
        const name = Buffer.from("Mac mini");
        const bgra = Buffer.from([32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
        socket.write(Buffer.concat([u16(width, height), bgra, i32(name.length), name]));
        stage++;
      }
      while (pending.length) {
        const type = pending[0];
        let size = { 0: 20, 3: 10, 4: 8, 5: 6, 150: 10 }[type];
        if (type === 2) {
          if (pending.length < 4) return;
          size = 4 + 4 * pending.readUInt16BE(2);
        } else if (type === 6) {
          if (pending.length < 8) return;
          size = 8 + Math.abs(pending.readInt32BE(4));
        } else if (type === 251) {
          if (pending.length < 8) return;
          size = 8 + pending[6] * 16;
        }
        assert.ok(size, "Unexpected client message " + type);
        if (pending.length < size) return;
        const msg = consume(size);
        if (type === 3 && stage === 3) {
          stage++;
          state.sessions++;
          state.send = (...rects) => socket.write(update(...rects));
          const layout = Buffer.concat([
            u16(0, 0, width, height), i32(-308), Buffer.from([2, 0, 0, 0]),
            i32(41), u16(0, 0, half, height), i32(0),
            i32(42), u16(half, 0, half, height), i32(0),
          ]);
          const tiles = [0, 1920, 3840, 5760].map(x => fill(x, 0, 1920, height, x < half ? magenta : green));
          if (state.sessions <= 2) tiles.unshift(layout);
          state.send(...tiles);
        } else if (type === 3 && msg[1] === 0 && msg.readUInt16BE(8) === height) {
          const x = msg.readUInt16BE(2), end = x + msg.readUInt16BE(6);
          state.regions.push([x, end]);
          const tiles = [];
          for (let at = x; at < end;) {
            const next = Math.min(end, at + 1920, at < half ? half : width);
            tiles.push(fill(at, 0, next - at, height, at < half ? magenta : green));
            at = next;
          }
          if (state.patch) tiles.push(fill(half - 100, 500, 200, 50, white));
          state.send(...tiles);
        } else if (type === 4) {
          state.keys.push([msg[1], msg.readUInt32BE(4)]);
        } else if (type === 5) {
          state.pointers.push([msg[1], msg.readUInt16BE(2), msg.readUInt16BE(4)]);
        } else if (type === 251) {
          state.resizes++;
        }
      }
    }
    socket.on("data", bytes => {
      try {
        pending = Buffer.concat([pending, bytes]);
        read();
      } catch (error) {
        state.error = error;
        socket.destroy();
      }
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  state.port = server.address().port;
  state.close = () => {
    server.close();
    for (const socket of sockets) socket.destroy();
  };
  return state;
}

export async function checkVncMulti({ evaluate, request, serveFixtureFiles }) {
  const peer = await fixture();
  const host = {
    id: "vnc-dual-fixture", label: "macmini", hostname: "127.0.0.1", protocol: "vnc", os: "macos",
    port: peer.port, username: "", tags: [], createdAt: Date.now(),
    vncConfig: { port: peer.port, clipboardSync: false, scalingMode: "fit" },
  };
  const wait = async (check, description) => {
    const deadline = Date.now() + 20000;
    do {
      if (peer.error) throw peer.error;
      const result = await check();
      if (result) return result;
      await delay(90);
    } while (Date.now() < deadline);
    const status = await evaluate(`({
      viewport:document.querySelector('${canvas}')?.dataset.vncViewport,
      controls:[...document.querySelectorAll('[data-vnc-display]')].map(b => [b.dataset.vncDisplay,b.ariaPressed]),
      dialog: document.querySelector('[role=dialog]')?.textContent?.slice(0,100),
      office: [...document.querySelectorAll('[data-vnc-office]')].map(button => button.dataset.vncOffice),
      fixture: document.body.innerText.slice(-540)
    })`);
    assert.fail(description + ' ' + JSON.stringify({ sessions:peer.sessions, lastPointer:peer.pointers.at(-1), status }));
  };
  const open = async () => {
    await evaluate(`document.querySelector('[data-tab-id="vault"]')?.click()`);
    await wait(() => evaluate(`(() => {
      const card = document.querySelector('[data-host-id="${host.id}"]');
      card?.click();
      return !!card;
    })()`), "VNC fixture host");
  };
  const close = async () => {
    await evaluate(`(() => {
      const tab = [...document.querySelectorAll('[data-tab-type="session"]')].find(el => el.textContent.includes('macmini'));
      tab?.querySelector('button[aria-label]')?.click();
    })()`);
    await wait(() => evaluate(`!document.querySelector('${canvas}')`), "VNC tab closed");
  };
  const select = async id => {
    const point = await evaluate(`(() => {
      const b = document.querySelector('${selector(id)}');
      if (!b) return null;
      const r = b.getBoundingClientRect();
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      return b.contains(document.elementFromPoint(x, y)) ? { x, y } : null;
    })()`);
    assert.ok(point, 'VNC display button must be visible and unobstructed: ' + id);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await request("Input.dispatchMouseEvent", { type, ...point, button: "left", clickCount: 1 });
    }
  };
  const expectView = async (id, x, w, samples) => {
    const expected = [x, 0, w, height].join(",");
    await wait(() => evaluate(`(() => {
      const c = document.querySelector('${canvas}');
      const button = document.querySelector('${selector(id)}');
      if (!c || !button || button.getAttribute('aria-pressed') !== 'true' ||
          c.dataset.vncViewport !== '${expected}' || c.width !== ${w} || c.height !== ${height}) return false;
      const rect = c.getBoundingClientRect();
      if (!rect.width || !rect.height || Math.abs(rect.width/rect.height - c.width/c.height) > 0.02) return false;
      const ctx = c.getContext('2d');
      return ${JSON.stringify(samples)}.every(([u,v,r,g,b]) => {
        const color = ctx.getImageData(u,v,1,1).data;
        return color[0] === r && color[1] === g && color[2] === b;
      });
    })()`), "visible screen " + expected);
  };
  const drag = async (origin, w, h = height, shiftCanvas = false) => {
    // A WebView can finish its native resize between pointer samples. Aim at
    // the current canvas on every step, keeping the remote targets fixed.
    const matches = (first, mask, fraction) => peer.pointers.slice(first).some(([b, x, y]) =>
      b === mask && Math.abs(x - origin - fraction * w) <= 12 && Math.abs(y - fraction * h) <= 12);
    for (const [type, fraction, buttons] of [["mousePressed", 0.25, 1], ["mouseMoved", 0.5, 1], ["mouseReleased", 0.75, 0]]) {
      // Reproduce a position-only layout change on the second screen. No
      // ResizeObserver notification is guaranteed when dimensions stay fixed.
      if (shiftCanvas && type === "mouseMoved") {
        await evaluate(`document.querySelector('${canvas}').style.translate = "36px 12px"`);
      }
      const bounds = await evaluate(`document.querySelector('${canvas}').getBoundingClientRect().toJSON()`);
      const first = peer.pointers.length;
      await request("Input.dispatchMouseEvent", { type, button: "left", buttons, clickCount: 1,
        x: bounds.left + bounds.width * fraction, y: bounds.top + bounds.height * fraction });
      await wait(() => matches(first, buttons, fraction), "global VNC coordinates for " + type);
    }
  };
  try {
    await evaluate(`(() => {
      const key = 'netcatty_hosts_v1', oldValue = localStorage.getItem(key);
      const newValue = JSON.stringify([...JSON.parse(oldValue || '[]'), ${JSON.stringify(host)}]);
      localStorage.setItem(key, newValue);
      window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea:localStorage }));
    })()`);
    await open();
    await expectView(0, 0, half, [[200, 100, ...magenta], [3800, 2000, ...magenta]]);
    if (process.argv.includes("--vnc-fullscreen")) {
      await checkDesktopFullscreen({ evaluate, request, until: wait,
        checkFrame: () => expectView(0, 0, half, [[200, 100, ...magenta], [3800, 2000, ...magenta]]) });
      // Verify at the RFB peer, not just in the WebView. A local menu key
      // must not reach the remote host, even as a lone key-up after closing.
      const point = await evaluate(`(() => {
        const box = document.querySelector('${canvas}').getBoundingClientRect();
        return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
      })()`);
      for (const type of ["mousePressed", "mouseReleased"]) {
        await request("Input.dispatchMouseEvent", { type, ...point, button: "left",
          buttons: type === "mousePressed" ? 1 : 0, clickCount: 1 });
      }
      for (const type of ["rawKeyDown", "keyUp"]) {
        await request("Input.dispatchKeyEvent", { type, key: "ArrowRight", code: "ArrowRight",
          windowsVirtualKeyCode: 39, nativeVirtualKeyCode: 39 });
      }
      await wait(() => peer.keys.some(([down, code]) => !down && code === 0xff53), "VNC keyboard after fullscreen");
      assert.deepEqual(peer.keys, [[1, 0xff53], [0, 0xff53]], "only the remote arrow key should reach VNC");
      console.log("VNC fullscreen cycles preserved the selected display, remote pixels and local shortcut ownership.");
    }
    await drag(0, half);
    await select(1);
    await expectView(1, half, half, [[200, 100, ...green], [3800, 2000, ...green]]);
    const translate = await evaluate(`document.querySelector('${canvas}').style.translate`);
    try {
      await drag(half, half, height, true);
    } finally {
      await evaluate(`document.querySelector('${canvas}').style.translate = ${JSON.stringify(translate)}`);
    }
    // The visible canvas is also the source for screenshots. Verify its
    // exported size rather than merely checking the CSS viewport.
    assert.deepEqual(await evaluate(`(async () => {
      const c = document.querySelector('${canvas}');
      const png = await new Promise(resolve => c.toBlob(resolve, 'image/png'));
      const header = new DataView(await png.slice(0,24).arrayBuffer());
      return [header.getUint32(16),header.getUint32(20)];
    })()`), [half, height]);
    // Exercise TD's local snapshot provider with only the fixture tab in
    // scope. Decode the returned image here without contacting any AI model.
    const snapshot = await evaluate(`(async () => {
      const sessionId = [...document.querySelectorAll('[data-tab-type="session"]')]
        .find(tab => tab.textContent.includes('macmini'))?.dataset.tabId;
      if (!sessionId) return { error:'Missing macmini test session' };
      const api = window.netcatty, chat = 'vnc-screen-fixture-' + sessionId;
      try {
        const scope = await api.aiMcpUpdateSessions([{ sessionId, connected:true, protocol:'vnc' }], chat);
        if (!scope.ok) return { error:scope.error };
        const frame = await api.aiCapability('netcatty/readRemoteScreen', { sessionId, quality:'standard' }, chat);
        if (!frame.ok) return { error:frame.error };
        const image = new Image();
        image.src = 'data:' + frame.mediaType + ';base64,' + frame.base64Data;
        await image.decode();
        const ctx = document.createElement('canvas').getContext('2d');
        ctx.drawImage(image, 0, 0, 10, 10);
        return { protocol:frame.protocol, matched:frame.sessionId === sessionId,
          ratio:image.naturalWidth / image.naturalHeight, rgb:[...ctx.getImageData(2, 5, 1, 1).data].slice(0, 3) };
      } finally { await api.aiPrivacyClearSession(chat); }
    })()`);
    assert.equal(snapshot.protocol, "vnc", snapshot.error);
    assert.equal(snapshot.matched, true);
    assert(Math.abs(snapshot.ratio - half / height) < 0.01);
    assert(snapshot.rgb.every((value, i) => Math.abs(value - green[i]) < 8), "snapshot is the selected right screen");
    assert.equal(peer.sessions, 1);
    await close();
    await open();
    await expectView(1, half, half, [[200, 100, ...green], [3800, 2000, ...green]]);
    assert.equal(peer.sessions, 2);
    assert(peer.regions.some(([x, end]) => x === half && end === width), 'second display requested with absolute bounds');
    console.log("VNC detected two 4K displays. Both drag offsets, right-screen PNG, scoped AI snapshot and reopening on the same display passed.");

    // Some peers send tiles beyond the requested bounds. The visible
    // projection must only draw the intersection with this display.
    peer.patch = true;
    peer.send(fill(half - 100, 500, 200, 50, white));
    await expectView(1, half, half, [[50, 510, ...white], [125, 510, ...green]]);
    await select("all");
    await expectView("all", 0, width, [[100, 100, ...magenta], [3800, 510, ...white], [3900, 510, ...white], [7100, 500, ...green]]);
    await drag(0, width);
    await select(0);
    await expectView(0, 0, half, [[3800, 510, ...white], [3800, 610, ...magenta]]);
    await select("all");
    await expectView("all", 0, width, [[3900, 510, ...white]]);

    // ExtendedDesktopSize arrives later with unequal monitor widths. The
    // framebuffer itself hasn't resized, so a size-only listener would miss it.
    const split = 3200;
    peer.send(Buffer.concat([
      u16(0, 0, width, height), i32(-308), Buffer.from([2, 0, 0, 0]),
      i32(41), u16(0, 0, split, height), i32(0),
      i32(42), u16(split, 0, width - split, height), i32(0),
    ]));
    await wait(async () => {
      await select(1);
      return evaluate(`document.querySelector('${canvas}')?.dataset.vncViewport === '${split},0,${width - split},${height}'`);
    }, "server layout replacing equal halves");
    await expectView(1, split, width - split, [[50, 100, ...magenta], [800, 100, ...green]]);
    await drag(split, width - split);
    // Unplugging the second monitor may shrink the desktop before any new
    // screen IDs are available. Reject stale crops, then recheck real input.
    peer.send(Buffer.concat([u16(0, 0, 1920, 1080), i32(-223)]));
    peer.send(fill(0, 0, 1920, 1080, green));
    await wait(() => evaluate(`(() => {
      const c = document.querySelector('${canvas}');
      return c?.dataset.vncViewport === '0,0,1920,1080' && c.width === 1920 && c.height === 1080 &&
        !document.querySelector('[data-vnc-display]') &&
        c.getContext('2d').getImageData(100, 100, 1, 1).data[1] === ${green[1]};
    })()`), "return to one 1080p desktop");
    await drag(0, 1920, 1080);
    assert.equal(peer.sessions, 2);
    assert.equal(peer.resizes, 0, "local display switching must not resize the remote desktop");
    await close();
    // Reopen the standalone desktop and link it to a second saved SSH record.
    const key = generateFixtureIdentity();
    const fingerprint = "SHA256:" + createHash("sha256").update(ssh2.utils.parseKey(key.private).getPublicSSH())
      .digest("base64").replace(/=+$/, "");
    const clients = new Set();
    let terminals = 0;
    const ssh = new ssh2.Server({ hostKeys: [key.private] }, client => {
      clients.add(client);
      client.on("close", () => clients.delete(client));
      client.on("error", () => {});
      client.on("authentication", auth => {
        if (auth.username === "tester" && auth.method === "password" && auth.password === "fixture") auth.accept();
        else auth.reject(["password"]);
      });
      client.on("ready", () => client.on("session", accept => {
        const channel = accept();
        channel.on("pty", accept => accept?.());
        channel.on("shell", accept => {
          const stream = accept();
          terminals++;
          stream.write("TD office terminal ready\\r\\n$ ");
          stream.on("data", () => {});
        });
        channel.on("sftp", accept => serveFixtureFiles(accept(), {
          files: new Map([["/office.txt", Buffer.from("TD")]]), directories: new Set(["/"]), modes: new Map(),
        }));
      }));
    });
    ssh.listen(0, "127.0.0.1");
    await once(ssh, "listening");
    try {
      const port = ssh.address().port;
      const office = { id: "office-ssh", label: "macmini ssh", hostname: host.hostname, os: "macos", tags: [],
        username: "tester", password: "fixture", authMethod: "password", protocol: "ssh", port };
      const known = { id: "office", hostname: host.hostname, port, keyType: "ssh-ed25519", fingerprint, addedAt: Date.now() };
      await evaluate(`(() => {
        for (const [key, value] of Object.entries(${JSON.stringify({netcatty_known_hosts_v1: [known], netcatty_hosts_v1: [host, office]})})) {
          const oldValue = localStorage.getItem(key), newValue = JSON.stringify(value);
          localStorage.setItem(key, newValue);
          window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
        }
      })()`);
      await open();
      const tool = name => `document.querySelector('[data-vnc-office="${name}"]')`;
      await wait(() => evaluate(`!!${tool("terminal")} && !!document.querySelector('${canvas}')`), "office toolbar");
      assert.equal(await evaluate(`${tool("account")}?.textContent`), "macmini ssh");
      // Simulate macOS Screen Sharing returning one 7680-wide framebuffer and no layout.
      await wait(() => evaluate(`document.querySelector('${canvas}')?.dataset.vncViewport === '0,0,7680,2160'
        && !document.querySelector('[data-vnc-display]')`), "no guessed displays on a wide desktop");
      await evaluate(`document.querySelector('button:has(svg.lucide-scaling)')?.click()`);
      await wait(() => evaluate(`!!document.querySelector('[data-vnc-layout="horizontal"]')`), "screen layout menu");
      await evaluate(`document.querySelector('[data-vnc-layout="horizontal"]').click()`);
      await expectView(0, 0, half, [[200, 100, ...magenta]]);
      await request("Input.dispatchKeyEvent", {type:"keyDown", key:"Escape", code:"Escape", windowsVirtualKeyCode:27});
      await request("Input.dispatchKeyEvent", {type:"keyUp", key:"Escape", code:"Escape", windowsVirtualKeyCode:27});
      await wait(() => evaluate(`!document.querySelector('[data-vnc-layout]')`), "layout menu closed");
      const sizeBar = async width => {
        await evaluate(`${tool("terminal")}.parentElement.parentElement.style.width = "${width}px"`);
        await delay(250);
        return evaluate(`(() => {
          const row = ${tool("terminal")}.parentElement;
          const bar = row.parentElement;
          return [bar.clientWidth, bar.scrollWidth, row.clientWidth, row.scrollWidth];
        })()`);
      };
      for (const width of [1400, 1180, 1080, 1000, 800, 650, 1180, 1400]) {
        const [client, content, row, tools] = await sizeBar(width);
        assert(tools <= row + 1, "VNC office tools overflow at width " + width + ": " + tools + " > " + row);
        assert.equal(client, width);
        assert(content <= client + 1, 'VNC controls must fit at width ' + width + ', got ' + content);
      }
      await evaluate(`${tool("terminal")}.parentElement.parentElement.style.width = ""`);
      await evaluate(`${tool("files")}.click()`);
      await wait(() => evaluate(`document.querySelector('[data-section="terminal-sftp-panel"]')?.textContent.includes("office.txt")`), "integrated file list");
      await evaluate(`${tool("terminal")}.click()`);
      await wait(() => terminals === 1, "integrated SSH terminal");
      await delay(600);
      await wait(() => evaluate(`[...document.querySelectorAll('[data-section="terminal-sftp-panel"]')]
        .some(panel => panel.getBoundingClientRect().width > 0 && panel.textContent.includes("office.txt"))`), "file list retained after split");
      await evaluate(`${tool("terminal")}.click()`);
      await delay(400);
      assert.equal(terminals, 1);
      assert.equal(peer.sessions, 3);
      console.log("One live VNC, one SSH terminal and the SFTP file list in the same workspace passed.");
    } finally {
      for (const client of clients) client.end();
      ssh.close();
    }
    console.log("VNC preserved cross-boundary changes, the overview, live server layout and return to 1080p without reconnecting or sending SetDesktopSize.");
  } finally {
    peer.close();
  }
}
