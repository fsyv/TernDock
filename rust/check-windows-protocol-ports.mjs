import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";

// A correct title and session snapshot don't prove that the transport used the
// selected port. Keep the saved endpoint listening as a negative control.
export async function checkProtocolPorts(evaluate, eventually, request) {
  assert.match(process.env.TERNDOCK_TEST_INSTALL_ID, /^[a-f0-9]{8}$/);
  const peers = new Set();
  const servers = [];
  const listen = async () => {
    const endpoint = { connections: 0 };
    const server = createServer(socket => {
      endpoint.connections++;
      peers.add(socket);
      socket.on("close", () => peers.delete(socket));
      socket.on("error", () => socket.destroy());
    });
    servers.push(server);
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    return { endpoint, port: server.address().port };
  };
  const press = async (key, windowsVirtualKeyCode) => {
    for (const type of ["keyDown", "keyUp"]) {
      await request("Input.dispatchKeyEvent", { type, key, code: key, windowsVirtualKeyCode });
    }
  };
  const id = "qa-ports-" + randomUUID();
  const update = host => evaluate(`(() => {
    const key = "netcatty_hosts_v1", oldValue = localStorage.getItem(key);
    const hosts = JSON.parse(oldValue || "[]").filter(h => h.id !== "${id}");
    ${host ? "hosts.push(" + JSON.stringify(host) + ");" : ""}
    const newValue = JSON.stringify(hosts);
    localStorage.setItem(key, newValue);
    window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
  })()`);
  try {
    const saved = await listen();
    const desktop = { enabled: true, port: saved.port, tunnelViaHostSsh: false };
    await update({
      id, label: "QA ports", hostname: "127.0.0.1", username: "qa", password: "loopback-only",
      protocol: "ssh", port: saved.port, tags: [], os: "linux", connectProtocolBehavior: "ask",
      telnetEnabled: true, telnetPort: saved.port, moshEnabled: true,
      rdpConfig: { ...desktop, useHostCredentials: true }, vncConfig: desktop,
      sunshineConfig: { enabled: true, port: saved.port },
    });
    for (const name of ["Telnet", "SSH", "VNC", "RDP", "Sunshine"]) {
      const selected = await listen();
      await evaluate(`document.querySelector('[data-tab-id="vault"]').click()`);
      await eventually(() => evaluate(`(() => {
        const card = document.querySelector('[data-host-id="${id}"]');
        if (!card?.getClientRects().length || card.closest("[inert]")) return false;
        const rect = card.getBoundingClientRect();
        if (!card.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2))) return false;
        card.click();
        return true;
      })()`), Boolean, "QA card");
      const dialog = '[role=dialog][aria-labelledby="protocol-select-title"]';
      const input = `document.querySelector('${dialog} input[aria-label^=${name}]')`;
      await eventually(() => evaluate(`${input}?.value`), value => value === String(saved.port), name + " saved port");
      await eventually(() => evaluate(`(() => {
        const el = ${input};
        if (!el) return false;
        const rect = el.getBoundingClientRect();
        return el === document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
      })()`), Boolean, name + " input available");
      const select = async () => {
        await evaluate(`${input}.focus(); ${input}.select()`);
        await delay(100);
        assert.equal(await evaluate(`document.activeElement === ${input} ? true : document.activeElement?.outerHTML.slice(0,160)`), true, name + " input lost focus");
      };
      await select();
      await press("Backspace", 8);
      await eventually(() => evaluate(`${input}.value`), value => value === "", name + " cleared port");
      await request("Input.insertText", { text: "72000" });
      await press("Enter", 13);
      await delay(100);
      assert.equal(await evaluate(`${input}?.getAttribute("aria-invalid")`), "true");
      assert.equal(selected.endpoint.connections + saved.endpoint.connections, 0);
      await select();
      await request("Input.insertText", { text: String(selected.port) });
      await eventually(() => evaluate(`${input}.getAttribute("aria-invalid")`), value => value === "false", "valid port");
      await press("Enter", 13);
      await eventually(() => selected.endpoint.connections, n => n > 0, name + " transport");
      assert.equal(saved.endpoint.connections, 0, name + " contacted saved port");
      console.log(name, "contacted only the selected endpoint.");
    }
  } finally {
    for (const server of servers) server.close();
    for (const socket of peers) socket.destroy();
    await update(null);
  }
}
