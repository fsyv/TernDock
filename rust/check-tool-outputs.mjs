import assert from "node:assert/strict";
import { link, mkdir, readFile, stat, utimes, writeFile } from "node:fs/promises";
import path from "node:path";
import reference from "../test-support/bridges/tempDirBridge.cjs";

export async function checkToolOutputs(evaluate, profile) {
  const call = (name, ...args) => evaluate(`netcatty[${JSON.stringify(name)}](${args.map(arg => JSON.stringify(arg)).join(",")})`);
  const previous = await call("getTempDirInfo");
  const root = path.join(profile, "Tool Output 临时");
  await mkdir(root);
  const selected = await call("setCustomTempDir", root);
  assert.deepEqual(selected, { ok: true, path: path.join(root, "Netcatty") });
  const directory = selected.path;
  const keyFile = path.join(directory, ".tool-output-signing-key");
  const content = "一🌏MATCH middle Match tail 二🧪";
  const makeRecord = (handleId, chatSessionId, text = content, terminalSessionId = null, accessedAt = Date.now()) => ({
    schemaVersion: 1,
    handleId,
    chatSessionId,
    capabilityId: "fixture.output.history",
    ...(terminalSessionId ? { terminalSessionId } : {}),
    totalChars: text.length,
    storedChars: text.length,
    sourceTruncated: false,
    preview: text.slice(0, 18),
    storedAt: accessedAt,
    accessedAt,
  });
  const save = async record => {
    const result = await call("writeToolOutputTemp", record, content);
    assert.equal(result.ok, true, result.error);
    assert.equal(path.dirname(result.path), directory);
    return result;
  };
  const isMissing = async target => assert.rejects(stat(target), { code: "ENOENT" });

  try {
    assert.deepEqual(await call("getToolOutputPersistenceStatus"), { durable: true });
    const keyBlob = await readFile(keyFile);
    const key = await call("credentialsDecrypt", `enc:v1:${keyBlob.toString("base64")}`);
    assert.equal(Buffer.from(key, "base64").length, 32);
    assert(!keyBlob.includes(key));
    assert.deepEqual(await readFile(keyFile), keyBlob);
    reference.applyCustomTempDir(root);
    const handlers = new Map();
    reference.registerHandlers({ handle(channel, handler) { handlers.set(channel, handler); } }, undefined, {
      safeStorage: {
        isEncryptionAvailable: () => true,
        encryptString: () => { throw new Error("The fixture already has its DPAPI signing key"); },
        decryptString(blob) {
          assert.deepEqual(blob, keyBlob);
          return key;
        },
      },
    });
    const original = (operation, payload) => handlers.get(`netcatty:tempdir:toolOutput${operation}`)({}, payload);
    assert.equal((await original("PersistenceStatus")).durable, true);

    const record = makeRecord("rust-port", "chat-保存");
    const saved = await save(record);
    assert.equal(await original("Read", { path: saved.path }), content);
    assert.equal(await call("readToolOutputTemp", saved.path), content);
    for (const request of [
      { mode: "head", maxChars: 2 }, { mode: "tail", maxChars: 1 },
      { mode: "range", offset: 2, maxChars: 2 },
      { mode: "search", query: "match", maxChars: 5 },
      { mode: "search", query: "match", offset: 9, maxChars: 100 },
    ]) {
      assert.deepEqual(await call("readToolOutputTemp", saved.path, request), await original("Read", { path: saved.path, request }));
    }

    const legacy = makeRecord("original-app", "chat-other", content, "terminal-one");
    const fromOriginal = await original("Write", { record: legacy, content });
    assert.equal(fromOriginal.ok, true, fromOriginal.error);
    const restored = await call("restoreToolOutputTemp", legacy.handleId, legacy.chatSessionId);
    assert.equal(restored.path, fromOriginal.path);
    assert.equal(restored.record.preview, legacy.preview);
    assert(restored.record.accessedAt >= legacy.accessedAt);
    assert.deepEqual(await call("restoreToolOutputTemp", legacy.handleId, record.chatSessionId), null);
    assert.equal(await call("readToolOutputTemp", fromOriginal.path), content);

    const changed = await save(makeRecord("changed-bytes", "chat-other"));
    const fileStat = await stat(changed.path);
    await writeFile(changed.path, Buffer.from(content.replace("MATCH", "MMMMM"), "utf16le"));
    await utimes(changed.path, fileStat.atime, fileStat.mtime);
    assert.equal(await call("readToolOutputTemp", changed.path), null);
    await Promise.all([isMissing(changed.path), isMissing(changed.manifestPath)]);

    const replacement = await save(makeRecord("edited-owner", "chat-保存"));
    const invalid = JSON.parse(await readFile(replacement.manifestPath, "utf8"));
    invalid.record.chatSessionId = legacy.chatSessionId;
    await writeFile(replacement.manifestPath, JSON.stringify(invalid));
    assert.equal(await call("restoreToolOutputTemp", "edited-owner", legacy.chatSessionId), null);
    assert.equal(await call("readToolOutputTemp", replacement.path), null);

    const hardlinked = await save(makeRecord("source-hard-link", "chat-links"));
    const outside = path.join(profile, "outside-tool-output.log");
    await link(hardlinked.path, outside);
    assert.equal(await call("readToolOutputTemp", hardlinked.path), null);
    assert.equal(await readFile(outside, "utf16le"), content);
    const unrelated = path.join(directory, "unrelated.txt");
    await writeFile(unrelated, "retained", { flag: "wx" });
    assert.deepEqual(await call("deleteToolOutputTemp", unrelated), { ok: false });
    assert.equal(await readFile(unrelated, "utf8"), "retained");

    const expired = await save(makeRecord("expired-record", "chat-other", content, null, Date.now() - 31 * 86400 * 1000));
    assert.equal(await call("restoreToolOutputTemp", "expired-record", "chat-other"), null);
    await Promise.all([isMissing(expired.path), isMissing(expired.manifestPath)]);

    assert.deepEqual(await call("deleteChatToolOutputsTemp", record.chatSessionId), { deletedCount: 2 });
    assert.equal(await call("restoreToolOutputTemp", record.handleId, record.chatSessionId), null);
    assert.equal(await call("readToolOutputTemp", fromOriginal.path), content);
    const elsewhere = await save(makeRecord("terminal-same-other-chat", "chat-elsewhere", content, "terminal-one"));
    assert.deepEqual(await call("deleteTerminalToolOutputsTemp", legacy.chatSessionId, "terminal-one"), { deletedCount: 1 });
    await isMissing(fromOriginal.path);
    assert.deepEqual(await call("deleteTerminalToolOutputsEverywhereTemp", "terminal-one"), { deletedCount: 1 });
    await isMissing(elsewhere.path);
    const rejected = await call("writeToolOutputTemp", makeRecord("closed-terminal", "chat-new", content, "terminal-one"), content);
    assert.deepEqual(rejected, { ok: false, error: "Terminal session is already closed." });
    assert.deepEqual(await readFile(keyFile), keyBlob);
    console.log("Authenticated tool output matched Electron in both directions and rejected modified bytes, forged metadata and hard links. Retention and chat/terminal deletion preserved unrelated files.");
  } finally {
    if (previous.isCustom) await call("setCustomTempDir", previous.path);
    else await call("resetCustomTempDir");
  }
}
