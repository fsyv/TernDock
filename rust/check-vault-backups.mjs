import assert from "node:assert/strict";
import { readdir, readFile, unlink, writeFile } from "node:fs/promises";
import { join, basename } from "node:path";
import { gzipSync } from "node:zlib";
import reference from "../test-support/bridges/vaultBackupBridge.cjs";
import ssh2 from "ssh2";

const encode = JSON.stringify;

export async function checkVaultBackups(evaluate, directory, eventually) {
  assert.equal(basename(directory), "vault-backups");
  assert.match(directory, /[\\/](?:app\.netcatty\.rust\.acceptance\.[^\\/]+|app\.netcatty\.rust\.desktop)[\\/]vault-backups$/i);
  assert.deepEqual(await readdir(directory).catch((error) => {
    if (error.code === "ENOENT") return [];
    throw error;
  }), [], "The installer acceptance test requires an empty backup directory");
  const call = (name, input) => evaluate(`window.netcatty[${encode(name)}](${encode(input) ?? ""})`);
  assert.equal((await call("getVaultBackupCapabilities")).encryptionAvailable, true);
  assert.deepEqual(await call("listVaultBackups"), []);
  const payload = {
    version: 2, syncedAt: Date.now(), hosts: [{ id: "local-fixture", label: "验收主机", password: "vault-fixture-private-value" }],
    keys: [], notes: [{ id: "note", text: "中文备份" }], aiSessions: [],
    settings: { theme: "dark", optional: null, opaque: false, opacity: 0.95, "99": "b", "2": "a" },
  };
  await evaluate(`(() => { window.backupChanges = 0; window.releaseBackupListener = window.netcatty.onVaultBackupsChanged(() => window.backupChanges++); return true; })()`);
  try {
    const setup = { payload, reason: "app_version_change", sourceAppVersion: "1.0.1", targetAppVersion: "1.0.2", maxCount: 5, syncDataVersion: 27 };
    const [one, two] = await Promise.all([call("createVaultBackup", setup), call("createVaultBackup", setup)]);
    assert.equal(Number(one.created) + Number(two.created), 1);
    assert.deepEqual(one.backup, two.backup);
    assert.deepEqual(one.backup.preview, reference.buildPreview(payload));
    assert.equal(one.backup.fingerprint, reference.computePayloadFingerprint(payload));
    assert.equal(one.backup.syncDataVersion, 27);
    await eventually(() => evaluate("window.backupChanges"), (count) => count >= 1, "vault backup notification");
    const backupFiles = await readdir(directory);
    assert.equal(backupFiles.length, 1);
    const onDisk = await readFile(join(directory, backupFiles[0]), "utf8");
    assert(!onDisk.includes(payload.hosts[0].password));
    assert(!onDisk.includes(payload.notes[0].text));
    assert.equal(JSON.parse(onDisk).payloadEncoding, "safeStorage-gzip-v1");
    assert.deepEqual(await call("readVaultBackup", { id: one.backup.id }), { backup: one.backup, payload });
    const deduped = await call("createVaultBackup", { ...setup, payload: { ...payload, syncedAt: 100 } });
    assert.equal(deduped.created, false);

    const legacy = { hosts: [{ id: "legacy", label: "旧版主机" }] };
    for (const [suffix, encoding, cleartext] of [
      [1, "plain-json-v1", encode(legacy)],
      [2, "safeStorage-v1", encode(legacy)],
      [3, "safeStorage-gzip-v1", gzipSync(encode(legacy)).toString("base64")],
    ]) {
      const id = "legacy-fixture-" + suffix;
      const payloadData = suffix === 1 ? cleartext : (await call("credentialsEncrypt", cleartext)).slice("enc:v1:".length);
      await writeFile(join(directory, `vault-backup-0-${id}.json`), encode({ id, createdAt: suffix, payloadData, payloadEncoding: encoding }), { flag: "wx" });
      assert.deepEqual((await call("readVaultBackup", { id })).payload, legacy);
    }
    await writeFile(join(directory, "vault-backup-malformed.json"), "{invalid", { flag: "wx" });
    await writeFile(join(directory, "vault-backup-test.json.tmp-incomplete"), "incomplete", { flag: "wx" });
    await writeFile(join(directory, "unrelated.txt"), "fixture retained", { flag: "wx" });
    assert.equal((await call("listVaultBackups")).length, 4);
    assert.deepEqual(await call("trimVaultBackups", { maxCount: 2 }), { deletedCount: 2, keptCount: 2 });
    assert.deepEqual(await call("clearVaultBackups"), { deletedCount: 4 });
    assert.deepEqual(await readdir(directory), ["unrelated.txt"]);
    await unlink(join(directory, "unrelated.txt"));
    await assert.rejects(call("readVaultBackup", { id: one.backup.id }), /Vault backup not found/);
    console.log("Windows vault backup matched the original metadata and restored three stored formats, with encryption, deduplication, retention and cleanup.");
  } finally {
    await evaluate("Boolean(window.releaseBackupListener?.())").catch(() => {});
  }
}

export async function checkGeneratedKeys(evaluate) {
  for (const [type, bits, sshType] of [
    ["ED25519", undefined, "ssh-ed25519"], ["ECDSA", 256, "ecdsa-sha2-nistp256"],
    ["ECDSA", 384, "ecdsa-sha2-nistp384"], ["ECDSA", 521, "ecdsa-sha2-nistp521"], ["RSA", 2048, "ssh-rsa"],
  ]) {
    const comment = "Windows 验收钥匙";
    const generated = await evaluate(`window.netcatty.generateKeyPair(${encode({ type, bits, comment })})`);
    assert.equal(generated.success, true, generated.error);
    assert(generated.privateKey.startsWith("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
    const privateKey = ssh2.utils.parseKey(generated.privateKey);
    const publicKey = ssh2.utils.parseKey(generated.publicKey);
    assert.equal(privateKey.type, sshType);
    assert.equal(privateKey.comment, comment);
    assert.equal(publicKey.comment, comment);
    assert.deepEqual(privateKey.getPublicSSH(), publicKey.getPublicSSH());
  }
  assert.deepEqual(await evaluate("window.netcatty.generateKeyPair({type: 'ECDSA', bits: 255})"), {
    success: false, error: "ECDSA bits must be 256, 384, or 521",
  });
  console.log("Windows generated matching OpenSSH public/private pairs for RSA, Ed25519 and all three ECDSA curves.");
}
