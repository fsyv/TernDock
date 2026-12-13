import assert from "node:assert/strict";
import test from "node:test";
import type { Host } from "./models.ts";
import { isSameSftpHostSelection, resolveTerminalSftpHost } from "./sftpTerminalIdentity.ts";

const host = (id: string, username: string): Host => ({
  id, label: id, hostname: `${id}.example.test`, port: 22, username,
  tags: [], os: "linux",
});

test("VNC resolves only an explicitly chosen SSH endpoint for the same address", () => {
  const vnc = { ...host("macmini", "screen"), protocol: "vnc", port: 5900 } as const;
  const ssh = { ...host("office", "work"), protocol: "ssh", hostname: vnc.hostname, port: 2222 } as const;
  const pick = (storedHost: Host) => resolveTerminalSftpHost({ sessionHost: vnc, storedHost, followsTerminal: true });
  assert.equal(pick(ssh), ssh);
  assert.equal(pick({ ...ssh, ephemeral: true }), vnc);
  assert.equal(pick({ ...ssh, hostname: "other.test" }), vnc);
  assert.equal(pick({ ...ssh, protocol: "rdp" }), vnc);
});

test("SFTP target changes when a focused session uses another saved identity", () => {
  const root = host("shared", "root");
  const deploy = { ...root, username: "deploy", identityId: "deploy-id" };
  const alternateDeploy = { ...deploy, identityId: "alternate-deploy-id" };

  assert.equal(isSameSftpHostSelection(root, deploy), false);
  assert.equal(isSameSftpHostSelection(deploy, alternateDeploy), false);
  assert.equal(isSameSftpHostSelection(deploy, { ...deploy }), true);
  assert.equal(isSameSftpHostSelection(deploy, { ...deploy, port: 2222 }), false);
});

test("SFTP follows each focused terminal's authenticated identity across focus changes", () => {
  const root = host("shared", "root");
  const deploy = { ...root, username: "deploy", identityId: "deploy-id" };
  const other = host("other", "alice");

  assert.equal(resolveTerminalSftpHost({
    sessionHost: root, storedHost: other, authenticatedHost: deploy, followsTerminal: true,
  }), deploy);
  assert.equal(resolveTerminalSftpHost({
    sessionHost: root, storedHost: root, authenticatedHost: deploy, followsTerminal: true,
  }), deploy);
  assert.equal(resolveTerminalSftpHost({
    sessionHost: other, storedHost: deploy, authenticatedHost: undefined, followsTerminal: true,
  }), other);
  assert.equal(resolveTerminalSftpHost({
    sessionHost: root, storedHost: other, authenticatedHost: deploy, followsTerminal: true,
  }), deploy);
  assert.equal(resolveTerminalSftpHost({
    sessionHost: root, storedHost: other, authenticatedHost: deploy, followsTerminal: false,
  }), root);
  assert.equal(resolveTerminalSftpHost({
    sessionHost: root, authenticatedHost: { ...deploy, port: 2222 }, followsTerminal: true,
  }), root);
});
