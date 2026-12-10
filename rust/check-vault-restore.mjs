import assert from "node:assert/strict";
import { readdir } from "node:fs/promises";
import path from "node:path";

export async function checkVaultRestore(main, settings, eventually, nativeData) {
  const call = (name, input) => main(`netcatty[${JSON.stringify(name)}](${JSON.stringify(input) ?? ""})`);
  assert.deepEqual(await call("listVaultBackups"), []);
  const before = { id: "pre-restore", label: "恢复前验收主机" };
  const after = { id: "restored", label: "备份中的验收主机" };
  for (const [host, syncDataVersion] of [[before, 47], [after, 48]]) {
    const result = await call("createVaultBackup", {
      reason: "app_version_change", sourceAppVersion: "1.0.1", targetAppVersion: "1.0.2", syncDataVersion,
      payload: {
        hosts: [{ ...host, hostname: "127.0.0.1", username: "fixture", tags: [], os: "linux" }],
        keys: [], snippets: [], customGroups: [], syncedAt: Date.now(), version: 2,
      },
    });
    assert.equal(result.created, true);
  }
  assert.equal((await readdir(path.join(nativeData, "vault-backups"))).length, 2);
  await eventually(() => settings(`(() => {
    const tab = document.querySelector('[role="tab"][id$="-trigger-sync"]');
    tab?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }));
    return Boolean(tab);
  })()`), Boolean, "original Sync & Cloud tab");
  await eventually(() => settings(`(() => {
    const first = [...document.querySelectorAll('div.font-medium')].find(node => node.textContent.trim() === 'v47');
    return Boolean(first && !first.parentElement.parentElement.querySelector('button') && document.querySelector('form input[type=password]'));
  })()`), Boolean, "restore disabled before Vault master key setup");
  await settings(`(() => {
    const inputs = [...document.querySelectorAll('form input[type=password]')];
    const form = inputs[0].form;
    const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
    for (const input of inputs) {
      setValue.call(input, 'Netcatty-Vault-fixture-2026!');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    }
    form.querySelector('input[type=checkbox]').click();
  })()`);
  await eventually(() => settings(`(() => {
    const submit = document.querySelector('form input[type=password]')?.form.querySelector('button[type=submit]');
    if (!submit || submit.disabled) return false;
    submit.click();
    return true;
  })()`), Boolean, "submit the original Vault master key setup");
  await eventually(() => settings(`(() => {
    const status = document.querySelector('[role="tab"][id$="-trigger-status"]');
    status?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }));
    return Boolean(status);
  })()`), Boolean, "open status and backups after Vault key setup");

  const openRestore = version => eventually(() => settings(`(() => {
    const row = [...document.querySelectorAll('div.font-medium')].find(node => node.textContent.trim() === 'v${version}');
    const button = row?.parentElement.parentElement.querySelector('button');
    if (!button || button.disabled) return false;
    button.click();
    return true;
  })()`), Boolean, `Restore button for Vault backup v${version}`);
  const confirm = restore => eventually(() => settings(`(() => {
    const dialog = document.querySelector('[role=dialog]');
    const button = dialog && [...dialog.querySelectorAll('button')].find(node =>
      /${restore ? "^(Restore|恢复|恢復)$" : "^(Cancel|取消)$"}/.test(node.textContent.trim()));
    if (!button || button.disabled) return false;
    button.click();
    return true;
  })()`), Boolean, restore ? "confirm Vault restore" : "cancel Vault restore");
  const hosts = evaluate => evaluate("(JSON.parse(localStorage.getItem('netcatty_hosts_v1')) ?? []).map(host => host.id)");
  await openRestore(47);
  await confirm(true);
  await eventually(() => hosts(main), ids => ids.includes(before.id), "baseline host applied from backup");

  await openRestore(48);
  await confirm(false);
  assert.deepEqual(await hosts(main), [before.id]);
  await openRestore(48);
  await confirm(true);
  await eventually(() => hosts(main), ids => ids.length === 1 && ids[0] === after.id, "restored host replaced the baseline host");
  assert.deepEqual(await hosts(settings), [after.id]);
  const backups = await call("listVaultBackups");
  assert.equal(backups.filter(entry => entry.reason === "before_restore" && entry.preview.hostCount === 1).length, 1);
  const protectedBackup = backups.find(entry => entry.reason === "before_restore" && entry.preview.hostCount === 1);
  assert.equal((await call("readVaultBackup", { id: protectedBackup.id })).payload.hosts[0].id, before.id);
  console.log("Windows Vault restore verified the master key gate, cancellation, live replacement and the protective backup.");
}
