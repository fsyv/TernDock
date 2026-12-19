import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";
import { checkWindowsClipboardFiles } from "./check-windows-clipboard-files.mjs";

const label = "全新安装验收主机";
const user = "netcatty-clean-install";
const password = "loopback-only";
const encode = JSON.stringify;

function click(evaluate, selector, labelPattern) {
  return evaluate(`(() => {
    const button = [...document.querySelectorAll(${encode(selector)})].find(node =>
      new RegExp(${encode(labelPattern)}).test((node.getAttribute("aria-label") || node.textContent).trim()));
    if (!button || button.disabled) return false;
    button.click();
    return true;
  })()`);
}

export async function checkCleanInstall({ evaluate, connectWebView, eventually, restart, profile }) {
  const clients = new Set();
  let opened = 0;
  const fixture = new ssh2.Server({ hostKeys: [generateFixtureIdentity().private] }, client => {
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    client.on("authentication", request => {
      if (request.method === "password" && request.username === user && request.password === password) request.accept();
      else request.reject(["password"]);
    });
    client.on("ready", () => client.on("session", accept => {
      const session = accept();
      session.on("pty", grant => grant?.());
      session.on("shell", grant => {
        const channel = grant();
        opened++;
        channel.write("\r\nInstalled Netcatty SSH fixture\r\n$ ");
        channel.on("data", bytes => channel.write(bytes));
      });
    }));
  });
  fixture.listen(0, "127.0.0.1");
  await once(fixture, "listening");
  try {
    assert.equal((await evaluate("netcatty.getAppInfo()")).name, process.env.NETCATTY_TEST_PRODUCT_NAME || "TernDock");
    await eventually(() => evaluate(`[...document.images].some(img =>
      img.getAttribute("src") === "/icon.svg" && img.complete && img.naturalWidth && img.getClientRects().length)`),
      Boolean, "the TernDock bird on the empty Vault");
    const hosts = "JSON.parse(localStorage.getItem('netcatty_hosts_v1')) ?? []";
    assert.deepEqual(await evaluate(hosts), [], "first launch starts with an empty Vault");
    const hello = await evaluate("netcatty.getAppLockSystemUnlockStatus()");
    assert.equal(hello.platform, "win32");
    assert.equal(hello.supported, true);
    assert(Array.isArray(await evaluate("netcatty.listSerialPorts()")));
    console.log("Windows Hello and serial discovery answered through the native bridge.", { hello: hello.reason });
    await eventually(() => click(evaluate, "button", "^(New Host|新建主机)$"), Boolean, "the original New Host button");
    const protocols = await eventually(() => evaluate(`Array.from(document.querySelectorAll("button[data-primary-protocol]"))
      .filter(node => node.getClientRects().length && !node.disabled).map(node => node.dataset.primaryProtocol)`),
      rows => rows.length > 0, "protocols visible in the New Host form");
    assert.deepEqual(protocols.sort(), ["rdp", "ssh", "sunshine", "telnet", "vnc"]);
    for (const protocol of ["sunshine", "rdp", "vnc", "telnet", "ssh"]) {
      const selector = 'button[data-primary-protocol="' + protocol + '"]';
      await evaluate(`document.querySelector(${encode(selector)}).click()`);
      await eventually(() => evaluate(`document.querySelector(${encode(selector)})?.getAttribute("aria-checked")`),
        checked => checked === "true", "active " + protocol + " tab");
      if (protocol === "sunshine") {
        await eventually(() => evaluate(`[...document.querySelectorAll("button")].some(node =>
          node.getClientRects().length && /查找局域网主机|Find hosts on this network/.test(node.textContent))`),
        Boolean, "Sunshine connection controls without a secondary protocol prompt");
      }
    }
    const fields = [
      ["Name [(]optional, defaults to address[)]|名称（可选，默认使用地址）", label],
      ["IP or Hostname|IP 或 主机名", "127.0.0.1"],
      ["22", String(fixture.address().port)],
      ["Username|用户名", user],
      ["Password|密码", password],
    ];
    for (const [placeholder, value] of fields) {
      await eventually(() => evaluate(`(() => {
        const input = [...document.querySelectorAll("input")].find(node =>
          node.getClientRects().length && new RegExp(${encode("^(" + placeholder + ")$")}).test(node.placeholder));
        if (!input || !input.getClientRects().length) return false;
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, ${encode(value)});
        input.dispatchEvent(new Event("input", { bubbles: true }));
        return true;
      })()`), Boolean, "the original host field " + placeholder);
    }
    await eventually(() => click(evaluate, "button[aria-label]", "^(Save|保存)$"), Boolean, "Save Host");
    const saved = await eventually(() => evaluate(hosts), rows => rows.some(row => row.label === label), "saved SSH host");
    assert.equal(saved[0].hostname, "127.0.0.1");
    assert.equal(saved[0].port, fixture.address().port);
    assert.equal(saved[0].username, user);

    await eventually(() => evaluate(`(() => {
      const button = document.querySelector("button.top-tab-utility-btn .lucide-settings")?.closest("button");
      if (!button || !button.getClientRects().length || button.disabled) return false;
      window.tdSettingsError = false;
      const observer = window.tdSettingsObserver = new MutationObserver(changes => {
        for (const change of changes) {
          for (const node of change.addedNodes) {
            if (/无法打开设置窗口|当前平台无法|Could not open the settings window|settings.*not supported/i.test(node.textContent)) {
              window.tdSettingsError = true;
            }
          }
        }
      });
      observer.observe(document.body, { childList: true, subtree: true });
      button.click();
      return true;
    })()`), Boolean, "open settings via the title bar");
    const settings = await connectWebView("#/settings");
    try {
      assert.equal(await evaluate("netcatty.openSettingsWindow()"), true, "activating settings reports success");
      for (const page of [evaluate, settings.evaluate]) {
        assert.equal(await page(`netcatty.listSystemFonts().then(names => names.length > 0 &&
          names.every(name => typeof name === "string" && name.trim()))`), true, "native font families available");
      }
      assert.equal(await evaluate("(tdSettingsObserver.disconnect(), tdSettingsError)"), false,
        "opening settings did not also show a failure toast");
      await eventually(() => settings.evaluate(`(() => {
        const tab = document.querySelector('[role="tab"][id$="-trigger-application"]');
        tab?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
        return Boolean(document.querySelector('svg[aria-label="TernDock"]')?.getClientRects().length);
      })()`), Boolean, "the TernDock wordmark in application settings");
      await eventually(() => settings.evaluate(`(() => {
        const tab = document.querySelector('[role="tab"][id$="-trigger-appearance"]');
        tab?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
        return Boolean(tab);
      })()`), Boolean, "the original Appearance tab");
      const icons = await eventually(() => settings.evaluate(`(() => {
        const imgs = [...document.querySelectorAll('[data-settings-anchor="appearance-app-icon"] img')];
        return imgs.length === 12 && imgs.every(img => img.complete && img.naturalWidth)
          ? imgs.map(img => new URL(img.src).pathname) : [];
      })()`), values => values.length === 12, "all twelve installed icon previews");
      assert.equal(new Set(icons).size, 12);
      for (const icon of icons) {
        assert.match(icon, /^\/icons\/variants\/[a-z-]+\.png$/);
        const expected = createHash("sha256").update(await readFile(new URL("../public" + icon, import.meta.url))).digest("hex");
        const variant = icon.split("/").at(-1).slice(0, -4);
        const actual = await settings.evaluate(`(async () => {
          const data = await (await fetch(${encode(icon)})).arrayBuffer();
          const digest = await crypto.subtle.digest("SHA-256", data);
          return {
            hash: Array.from(new Uint8Array(digest), n => n.toString(16).padStart(2, "0")).join(""),
            applied: await netcatty.setAppIconVariant(${encode(variant)}),
          };
        })()`);
        assert.deepEqual(actual, { hash: expected, applied: true }, "installed icon " + variant);
      }
      assert.equal(await settings.evaluate("netcatty.setAppIconVariant('original')"), true);
      await eventually(() => click(settings.evaluate, '[data-settings-anchor="appearance-theme"] button', "^(Dark|深色)$"),
        Boolean, "the original dark theme choice");
      await eventually(() => evaluate("document.documentElement.classList.contains('dark')"), Boolean, "theme propagated to Vault");
    } finally {
      await evaluate("netcatty.closeSettingsWindow()");
      settings.socket.close();
    }

    const next = await restart();
    const persisted = await next.evaluate(hosts);
    assert.equal(persisted[0].id, saved[0].id);
    assert.equal(persisted[0].label, label);
    await eventually(() => next.evaluate("document.documentElement.classList.contains('dark')"), Boolean, "saved theme after restart");
    await eventually(() => click(next.evaluate, "[data-host-id]", label), Boolean, "the saved host card");
    await eventually(() => click(next.evaluate, "button", "^(Add and continue|记住并继续)$"),
      Boolean, "original SSH new host key confirmation");
    await eventually(() => opened, count => count === 1, "SSH shell through the restarted host card");
    await eventually(() => next.evaluate('Boolean(document.querySelector(".xterm-helper-textarea"))'), Boolean, "xterm for the saved host");
    await checkWindowsClipboardFiles(next.evaluate, profile);
    void next.evaluate("netcatty.setCloseToTray(false).then(() => netcatty.windowClose())").catch(() => {});
    assert.deepEqual(await Promise.race([next.stopped, delay(8000).then(() => null)]), { code: 0, signal: null });
    console.log("Clean installation loaded the empty Vault, saved an SSH host and appearance using the original controls, and reconnected after restart.");
  } finally {
    for (const client of clients) client.end();
    fixture.close();
  }
}
