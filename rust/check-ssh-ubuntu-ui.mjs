import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import path from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

// Only use the temporary profile and the loopback relay to the Docker fixture.
// No real SSH host, stored credentials or existing MCP discovery file is used.
export async function checkUbuntuUi({ profile, nativeRoot = path.join(profile, "native-data"), eventually, evaluate, request, container, options }) {
  assert.match(container, /^netcatty-rust-linux-[a-f0-9]{8}$/);
  assert.equal(options.hostname, "127.0.0.1");
  const invoke = (name, ...args) => evaluate(`netcatty.${name}(...${JSON.stringify(args)})`);
  const before = await invoke("externalMcpGetStatus");
  assert.equal(before.discoveryPath, path.join(nativeRoot, "external-mcp", "discovery.json"));
  assert.equal(before.enabled, false);
  const publicKey = execFileSync("docker", ["exec", container, "cat", "/etc/ssh/ssh_host_ed25519_key.pub"],
    { windowsHide: true, encoding: "utf8" }).trim().split(" ");
  const fingerprint = createHash("sha256").update(Buffer.from(publicKey[1], "base64")).digest("base64").replace(/=+$/, "");
  const host = { ...options, verifyHostKeys: true, protocol: "ssh", id: "ubuntu-td-demo", label: "Ubuntu TD",
    os: "linux", createdAt: Date.now() };
  const known = { hostname: host.hostname, port: host.port, keyType: publicKey[0], fingerprint: "SHA256:" + fingerprint,
    id: "ubuntu-pinned", publicKey: publicKey.slice(0, 2).join(" "), addedAt: Date.now() };
  await evaluate(`(() => {
    for (const [key,item] of Object.entries(${JSON.stringify({netcatty_hosts_v1:host,netcatty_known_hosts_v1:known})})) {
      const oldValue = localStorage.getItem(key), newValue = JSON.stringify([item]);
      localStorage.setItem(key,newValue);
      window.dispatchEvent(new StorageEvent("storage",{key,oldValue,newValue,storageArea:localStorage}));
    }
    document.querySelector('[data-tab-id="vault"]')?.click();
  })()`);
  await eventually(() => evaluate(`(() => {
    const card = document.querySelector('[data-host-id="ubuntu-td-demo"]');
    card?.click();
    return !!card;
  })()`), Boolean, "Ubuntu host card");
  // A background VNC workspace may still own the first xterm and a '$'
  // prompt. Bind both MCP and keyboard input to the foreground host.
  const activeTerminal = `(() => {
    const tab = document.querySelector('[data-tab-type="session"][data-state="active"]');
    if (!tab?.textContent.includes(${JSON.stringify(host.label)})) return null;
    return [...document.querySelectorAll('[data-section="terminal-split-pane"]:not([inert])')]
      .find(pane => pane.dataset.sessionId === tab.dataset.tabId && pane.getBoundingClientRect().width > 0)
      ?.querySelector('.xterm-helper-textarea');
  })()`;
  const sessionId = await eventually(() => evaluate(`${activeTerminal}?.closest('[data-session-id]')?.dataset.sessionId`),
    Boolean, "active Ubuntu terminal matching its tab");
  const client = new Client({ name: "td-ssh-test", version: "1.0" }, { capabilities: {} });
  try {
    await invoke("externalMcpSetConfig", { httpEnabled: false, redaction: { enabled: true, redactPrivateIps: true, cidrs: [], patterns: [] } });
    await invoke("aiMcpSetPermissionMode", "observer");
    const status = await invoke("externalMcpSetEnabled", true);
    assert.equal(status.ok, true, status.error);
    assert.equal(status.discoveryPath, before.discoveryPath);
    assert.equal(status.http.listening, false);
    const sync = await invoke("aiMcpUpdateSessions", [{ sessionId, protocol: "ssh", os: "linux", connected: true,
      shellType: "bash", label: host.label, hostname: host.hostname }], "__external_mcp__");
    assert.equal(sync.ok, true, sync.error);
    await client.connect(new StdioClientTransport({ command: status.launcherPath, args: [],
      env: { ...process.env, ...status.launcherEnv }, stderr: "inherit" }));
    const call = async (name, args = {}) => {
      const result = await client.callTool({ name, arguments: args }, undefined, {timeout: 18000});
      const text = result.content[0].text;
      if (result.isError) throw new Error(text);
      return name === "terminal_execute" ? text : JSON.parse(text);
    };
    const env = await call("get_environment");
    assert.ok(env.hosts.some(s => s.connected && s.protocol === "ssh" && s.sessionId === sessionId));
    const context = () => call("terminal_read_context", { sessionId, range: "viewport", maxLines: 50 });
    await eventually(context, state => state.content?.includes("$"), "interactive Ubuntu prompt");
    assert.equal(await evaluate(`(() => {
      const input = ${activeTerminal};
      if (!input || input.closest('[data-session-id]').dataset.sessionId !== ${JSON.stringify(sessionId)}) return false;
      input.focus();
      return document.activeElement === input;
    })()`), true, "keyboard and MCP must target the same Ubuntu session");
    await request("Input.insertText", { text: "printf 'TD_UI_%s\\n' '中文回显'" });
    for (const type of ["keyDown", "keyUp"]) {
      await request("Input.dispatchKeyEvent", { type, key: "Enter", code: "Enter",
        text: type === "keyDown" ? "\r" : "", windowsVirtualKeyCode: 13 });
    }
    await eventually(context, state => state.content?.includes("TD_UI_中文回显"), "Chinese xterm echo via external MCP");
    assert.equal((await call("sftp_home", {sessionId})).homeDir, "/home/nc-sftp-fixture");
    console.log("TD host card, pinned Ubuntu host key, xterm input, external MCP stdio context and SFTP home passed.");
    await invoke("aiMcpSetPermissionMode", "confirm");
    // Exercise both the direct path and the 350-byte POSIX input splitter.
    for (const value of ["命令成功", "中🎧".repeat(60)]) {
      const command = "printf 'TD_MCP_%s\\n' '" + value + "'";
      const pending = call("terminal_execute", { sessionId, command });
      const early = pending.then(v => { throw Error("Missing review: " + v); });
      await Promise.race([early, eventually(() => evaluate(`(() => {
        const card = document.querySelector('[data-testid="external-mcp-approvals-host"]');
        if (!card?.textContent.includes(${JSON.stringify(command)})) return false;
        const allow = [...card.querySelectorAll("button")].find(b => ["Once","允许","允許"].includes(b.textContent.trim()));
        allow?.click();
        return !!allow;
      })()`), Boolean, "only the test profile's Ubuntu command approval")]);
      assert.equal(await pending, "TD_MCP_" + value + "\n[exit code: 0]");
      await eventually(context, state => state.content?.includes("TD_MCP_" + value.slice(0, 3)), "SSH command output after review");
    }
    console.log("TD external MCP ran reviewed short and long UTF-8 commands on Ubuntu and verified exact stdout and exit status.");
  } finally {
    await client.close().catch(() => {});
    await invoke("externalMcpSetEnabled", false);
    await invoke("closeSession", sessionId);
  }
}
