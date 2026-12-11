import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFile, mkdir, writeFile, unlink } from "node:fs/promises";
import { createServer } from "node:net";
import { createSecureContext, createServer as createTlsServer, TLSSocket } from "node:tls";
import { promisify } from "node:util";
import { join } from "node:path";
import { buildPluginPackage } from "@netcatty/plugin-cli";

const run = promisify(execFile);
const plugin = "com.netcatty.byte-streams-check";
const command = `${plugin}.exchange`;

export async function checkWindowsByteStreams(evaluate, eventually, profile, controlPort) {
  const targetDir = join(profile, "stream-plugin");
  await mkdir(targetDir);
  const config = join(targetDir, "openssl.cnf");
  const certPath = join(targetDir, "echo.crt");
  const keyPath = join(targetDir, "echo.key");
  await writeFile(config, "[req]\ndistinguished_name=dn\n[dn]\n");
  await run("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=Netcatty byte stream fixture", "-addext", "subjectAltName=IP:127.0.0.1", "-config", config,
    "-keyout", keyPath, "-out", certPath], { windowsHide: true, timeout: 15000 });
  const cert = await readFile(certPath, "utf8");
  const key = await readFile(keyPath, "utf8");
  const peerSockets = new Set();
  const echo = (socket) => {
    peerSockets.add(socket);
    socket.once("close", () => peerSockets.delete(socket));
    socket.on("error", () => {});
    socket.pipe(socket);
  };
  const plain = createServer(echo);
  const secure = createTlsServer({ cert, key }, echo);
  const secureContext = createSecureContext({ cert, key });
  const startTls = createServer((socket) => {
    peerSockets.add(socket);
    socket.once("close", () => peerSockets.delete(socket));
    socket.on("error", () => {});
    socket.once("data", (data) => {
      if (data.length !== 1 || data[0] !== 42) return socket.destroy();
      socket.pause();
      socket.write(Buffer.of(24), () => echo(new TLSSocket(socket, { isServer: true, secureContext })));
    });
  });
  const listen = (server) => new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve(server.address().port));
  });
  const invoke = (method, ...args) => evaluate(`netcatty.${method}(...${JSON.stringify(args)})`);
  const dialog = (title) => `Array.from(document.querySelectorAll('[role=dialog]')).find(el => el.querySelector('h2')?.textContent === ${JSON.stringify(title)})`;
  async function approve(title, remember = false) {
    const selector = dialog(title);
    await eventually(() => evaluate(`Boolean(${selector})`), Boolean, title, 8000);
    const selected = await evaluate(`(() => {
      const dialog = ${selector};
      if (${remember}) dialog.querySelector('input[type=checkbox]').click();
      const buttons = dialog.querySelectorAll('button:not([data-dialog-close]):not([disabled])');
      buttons[buttons.length - 1].click();
      return true;
    })()`);
    assert.equal(selected, true);
  }

  function exchange(params) {
    const result = invoke("executePluginCommand", command, params);
    void result.catch(() => {});
    return result;
  }

  async function review(result, title, remember = false) {
    try {
      await Promise.race([approve(title, remember), result.then(() => {
        throw new Error(`Connection completed before ${title}`);
      })]);
    } catch (error) {
      const focused = await evaluate("document.hasFocus()").catch(() => null);
      throw new Error(`${title} failed (main WebView focus: ${focused}): ${error.message}`, { cause: error });
    }
  }

  try {
    const [plainPort, tlsPort, upgradePort] = await Promise.all([listen(plain), listen(secure), listen(startTls)]);
    const manifest = {
      manifestVersion: 1, id: plugin, name: "byte-streams-check", displayName: "Byte stream verification",
      description: "Isolated TCP and TLS echo fixture", version: "0.1.0", publisher: "netcatty", license: "GPL-3.0-or-later",
      engines: { netcatty: ">=0.0.0", api: ">=0.1.0-internal.1 <0.2.0" },
      main: { browser: "browser.js" }, features: { required: ["network.byte-streams"] },
      activationEvents: [`onCommand:${command}`],
      permissions: { required: ["commands"], optional: [{ permission: "network.stream",
        resources: [`tcp://127.0.0.1:${plainPort}`, `tls://127.0.0.1:${tlsPort}`, `tcp://127.0.0.1:${upgradePort}`],
      }] },
      contributes: { commands: [{ id: command, title: "Exercise the echo server" }] },
    };
    await writeFile(join(targetDir, "netcatty.plugin.json"), JSON.stringify(manifest));
    await writeFile(join(targetDir, "browser.js"), `export default {
      activate(context) {
        context.subscriptions.add(context.commands.registerCommand(${JSON.stringify(command)}, async ({ upgradeCa, ...params }) => {
          const connection = await context.network.connect(params);
          try {
            let upgraded = false;
            if (upgradeCa) {
              await connection.writable.write(Uint8Array.of(42));
              const ack = await connection.readable.read();
              if (ack?.length !== 1 || ack[0] !== 24) throw new Error("TLS upgrade prelude differed");
              const result = await connection.upgradeTls({ caPem: upgradeCa });
              upgraded = result.upgraded === true && result.authorized === true;
            }
            const expected = 137000;
            const sent = (async () => {
              for (let offset = 0; offset < expected; offset += 16384) {
                const size = Math.min(16384, expected - offset);
                await connection.writable.write(Uint8Array.from({ length: size }, (_, i) => (offset + i) % 251));
              }
            })();
            void sent.catch(() => {});
            let received = 0;
            while (received < expected) {
              const chunk = await connection.readable.read();
              if (!chunk) throw new Error("Echo closed early");
              for (const byte of chunk) {
                if (byte !== received++ % 251) throw new Error("Echo differed");
              }
            }
            await sent;
            return { received, upgraded };
          } finally {
            await connection.close();
          }
        }));
      }
    };`);
    await Promise.all([keyPath, certPath, config].map((file) => unlink(file)));
    const archive = join(profile, "stream-plugin.ncpkg");
    await buildPluginPackage(targetDir, archive);
    assert.equal((await invoke("installPluginPackage", archive, { enable: true })).id, plugin);
    await invoke("openMainWindow");
    await eventually(() => evaluate("document.hasFocus()"), Boolean, "the native plugin approval window to receive focus");

    const tcp = { endpoint: `tcp://127.0.0.1:${plainPort}`, allowLocal: true };
    const first = exchange(tcp);
    await review(first, "Confirm Network Connection", true);
    assert.deepEqual(await first, { received: 137000, upgraded: false });
    assert.deepEqual(await exchange(tcp), { received: 137000, upgraded: false });

    const tls = { endpoint: `tls://127.0.0.1:${tlsPort}`, allowLocal: true };
    const trusted = exchange({ ...tls, caPem: cert });
    await review(trusted, "Confirm Network Connection", true);
    assert.deepEqual(await trusted, { received: 137000, upgraded: false });
    await assert.rejects(exchange(tls), /TLS validation failed|plugin operation failed/i);
    const reviewed = exchange({ ...tls, allowSelfSigned: true });
    await review(reviewed, "Verify TLS Certificate", true);
    assert.deepEqual(await reviewed, { received: 137000, upgraded: false });
    assert.deepEqual(await exchange({ ...tls, allowSelfSigned: true }), { received: 137000, upgraded: false });

    const upgrade = exchange({ endpoint: `tcp://127.0.0.1:${upgradePort}`, allowLocal: true, upgradeCa: cert });
    await review(upgrade, "Confirm Network Connection");
    assert.deepEqual(await upgrade, { received: 137000, upgraded: true });

    const control = exchange({ endpoint: `tcp://127.0.0.1:${controlPort}`, allowLocal: true });
    await review(control, "Confirm Network Connection");
    await assert.rejects(control, /control endpoints|plugin operation failed/i);

    const policy = await invoke("getPluginPermissions", plugin);
    await invoke("setPluginPermissionMode", plugin, "network.stream", "deny", policy.policyRevision);
    await assert.rejects(exchange(tcp), /permission|plugin operation failed/i);
    await eventually(() => peerSockets.size, (size) => size === 0, "closed stream sockets");
    console.log("Native plugin TCP and TLS retained the original endpoint review, TLS trust, binary flow control and revocation.");
  } finally {
    await invoke("uninstallPlugin", plugin).catch(() => {});
    for (const socket of peerSockets) socket.destroy();
    await Promise.all([plain, secure, startTls].map((server) => new Promise((resolve) => server.close(resolve))));
  }
}
