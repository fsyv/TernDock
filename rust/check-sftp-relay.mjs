import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile, readdir, writeFile } from "node:fs/promises";
import path from "node:path";
import ssh2 from "ssh2";

export async function checkSftpRelay({ evaluate, eventually, profile, sourceId, sourceStorage, source, hostKey, contents, serveFiles }) {
  const sourcePath = "/resume/源文件.bin";
  const targetPath = "/resume/跨主机.bin";
  const sourceMtime = 1_555_000_001;
  const previous = Buffer.from("previous destination");
  const targetStorage = {
    files: new Map([[targetPath, previous]]), directories: new Set(["/", "/resume"]),
    modes: new Map([[targetPath, 0o100640]]), resumeWrites: [], resumeWriteDelay: 200,
  };
  const clients = new Set();
  const server = new ssh2.Server({ hostKeys: [hostKey] }, (client) => {
    clients.add(client);
    client.on("error", () => {});
    client.once("close", () => clients.delete(client));
    client.on("authentication", (ctx) => {
      if (ctx.method === "password" && ctx.username === "relay-fixture" && ctx.password === "relay-password") ctx.accept();
      else ctx.reject(["password"]);
    });
    client.on("ready", () => client.on("session", (accept) => {
      accept().on("sftp", (acceptSftp) => serveFiles(acceptSftp(), targetStorage));
    }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const port = server.address().port;
  const temporary = path.join(profile, "relay-temp");
  const previousTemp = await evaluate("netcatty.getTempDirInfo()");
  const call = (name, ...args) => evaluate(`netcatty[${JSON.stringify(name)}](...${JSON.stringify(args)})`);
  const openTarget = () => call("openSftp", {
    hostname: "127.0.0.1", port, username: "relay-fixture", authMethod: "password", password: "relay-password",
    knownHosts: [{ ...source.knownHosts[0], port }],
  });
  const id = "cross-host-relay";
  let targetId;
  let reconnectedSourceId;
  const events = () => evaluate("window.relayEvents");
  const start = (options) => evaluate(`void (window.relayTransfer = netcatty.startStreamTransfer(${JSON.stringify(options)}))`);
  const activeProgress = (stage) => eventually(events, (rows) => rows.some((event) =>
    event.transferId === id && event.type === "progress" && event.resumeStage === stage && event.checkpointBytes > 0
  ), `relay ${stage} checkpoint`);
  const spool = async (directory) => {
    const files = (await readdir(directory)).filter((name) => name.startsWith("relay-"));
    assert.equal(files.length, 1);
    return path.join(directory, files[0]);
  };
  try {
    const temp = await call("setCustomTempDir", temporary);
    assert.equal(temp.ok, true, temp.error);
    await evaluate(`(() => {
      window.relayEvents = [];
      window.releaseRelayEvents = netcatty.onGlobalSftpTransferEvent(event => window.relayEvents.push(event));
    })()`);
    targetId = await openTarget();
    sourceStorage.files.set(sourcePath, contents);
    sourceStorage.mtimes.set(sourcePath, sourceMtime);
    sourceStorage.downloadProbe = { name: sourcePath, opens: 0, failAt: 1_200_000 };
    const options = {
      transferId: id, sourceType: "sftp", targetType: "sftp", sourcePath, targetPath,
      sourceSftpId: sourceId, targetSftpId: targetId, totalBytes: contents.length, resumable: true,
    };
    await start(options);
    const firstProgress = await eventually(events, (rows) => rows.some((event) =>
      event.transferId === id && event.type === "progress" && event.checkpointBytes > 0
    ), "first cross-host checkpoint");
    assert.equal(firstProgress.find((row) => row.transferId === id && row.type === "progress" && row.checkpointBytes > 0).resumeStage, "download");
    const pausedDownload = await call("pauseTransfer", id);
    assert.equal(pausedDownload.success, true, pausedDownload.reason);
    assert.equal(pausedDownload.resumeStage, "download");
    assert.equal(pausedDownload.downloadCheckpointBytes, pausedDownload.checkpointBytes);
    assert.equal(pausedDownload.uploadCheckpointBytes, 0);
    const staged = await spool(temp.path);
    assert.deepEqual(await readFile(staged), contents.subarray(0, pausedDownload.checkpointBytes));
    assert.deepEqual(targetStorage.resumeWrites, []);
    assert.deepEqual(targetStorage.files.get(targetPath), previous);
    assert.equal((await call("resumeTransfer", id)).success, true);

    const downloadFailure = await evaluate("window.relayTransfer");
    assert.match(downloadFailure.error, /temporary test read failure|failure/i);
    assert.equal(downloadFailure.resumeStage, "download");
    assert(downloadFailure.downloadCheckpointBytes >= pausedDownload.downloadCheckpointBytes);
    assert(downloadFailure.downloadCheckpointBytes < contents.length);
    assert.equal(downloadFailure.uploadCheckpointBytes, 0);
    assert.deepEqual(targetStorage.resumeWrites, []);
    assert.deepEqual(targetStorage.files.get(targetPath), previous);
    sourceStorage.downloadProbe = undefined;
    reconnectedSourceId = await call("openSftp", source);
    const downloadEventStart = (await events()).length;
    await start({ ...options, ...downloadFailure, sourceSftpId: reconnectedSourceId });
    const resumedDownload = await eventually(events, (rows) => rows.slice(downloadEventStart).some((event) =>
      event.transferId === id && event.type === "progress" && event.resumeStage === "download"
    ), "relayed download restarting at its saved checkpoint");
    assert.equal(resumedDownload.slice(downloadEventStart).find((event) =>
      event.transferId === id && event.type === "progress" && event.resumeStage === "download"
    ).checkpointBytes, downloadFailure.downloadCheckpointBytes);

    await activeProgress("upload");
    const pausedUpload = await call("pauseTransfer", id);
    if (!pausedUpload.success) {
      assert.fail(`${pausedUpload.reason}: ${JSON.stringify(await evaluate("window.relayTransfer"))}`);
    }
    assert.equal(pausedUpload.resumeStage, "upload");
    assert.equal(pausedUpload.downloadCheckpointBytes, contents.length);
    assert.equal(pausedUpload.uploadCheckpointBytes, pausedUpload.checkpointBytes);
    assert.deepEqual(await readFile(staged), contents);
    targetStorage.resumeFailureAfter = Math.max(1_200_000, pausedUpload.uploadCheckpointBytes);
    assert.equal((await call("resumeTransfer", id)).success, true);
    const interrupted = await evaluate("window.relayTransfer");
    assert.match(interrupted.error, /temporary test write failure|failure/i);
    assert.equal(interrupted.resumeStage, "upload");
    assert.equal(interrupted.downloadCheckpointBytes, contents.length);
    assert(interrupted.uploadCheckpointBytes >= pausedUpload.uploadCheckpointBytes);
    assert(interrupted.uploadCheckpointBytes < contents.length);
    assert.deepEqual(targetStorage.files.get(targetPath), previous);
    assert.deepEqual(await readFile(staged), contents);

    await call("closeSftp", targetId);
    targetId = await openTarget();
    targetStorage.resumeFailureAfter = undefined;
    targetStorage.resumeWriteDelay = undefined;
    targetStorage.resumeWrites.length = 0;
    sourceStorage.downloadProbe = undefined;
    const resume = { ...options, ...interrupted, sourceSftpId: reconnectedSourceId, targetSftpId: targetId };
    const corrupted = Buffer.from(contents);
    corrupted[0] ^= 255;
    await writeFile(staged, corrupted);
    const rejected = await call("startStreamTransfer", resume);
    assert.match(rejected.error, /source changed/);
    assert.deepEqual(targetStorage.resumeWrites, []);
    assert.deepEqual(targetStorage.files.get(targetPath), previous);

    await writeFile(staged, contents);
    const eventStart = (await events()).length;
    const result = await call("startStreamTransfer", resume);
    assert.deepEqual(result, { transferId: id, totalBytes: contents.length });
    const resumed = (await events()).slice(eventStart).filter((row) => row.transferId === id && row.type === "progress");
    assert(resumed.length > 0 && resumed.every((row) => row.resumeStage === "upload"));
    assert.equal(targetStorage.resumeWrites[0], interrupted.uploadCheckpointBytes);
    assert.deepEqual(targetStorage.files.get(targetPath), contents);
    assert.equal(targetStorage.modes.get(targetPath), 0o100640);
    assert.equal(targetStorage.mtimes.get(targetPath), sourceMtime);
    assert(!(await readdir(temp.path)).some((name) => name.startsWith("relay-")));

    const cancelId = "cancel-cross-host-relay";
    targetStorage.resumeWrites.length = 0;
    sourceStorage.downloadProbe = { name: sourcePath, opens: 0, failAt: Infinity };
    await start({ ...options, transferId: cancelId, sourceSftpId: reconnectedSourceId, targetSftpId: targetId });
    await eventually(events, (rows) => rows.some((event) => event.transferId === cancelId
      && event.type === "progress" && event.resumeStage === "download" && event.checkpointBytes > 0
    ), "download checkpoint before cancellation");
    assert.equal((await call("pauseTransfer", cancelId)).success, true);
    assert.equal((await call("cancelTransfer", cancelId)).success, true);
    assert.equal((await evaluate("window.relayTransfer")).cancelled, true);
    assert.deepEqual(targetStorage.resumeWrites, []);
    assert.deepEqual(targetStorage.files.get(targetPath), contents);
    assert(!(await readdir(temp.path)).some((name) => name.startsWith("relay-")));
    console.log("Cross-host SFTP paused and reconnected both stages at separate checkpoints, rejected corrupted relay data, and preserved destination permissions.");
  } finally {
    sourceStorage.downloadProbe = undefined;
    if (targetId) await call("closeSftp", targetId).catch(() => {});
    if (reconnectedSourceId) await call("closeSftp", reconnectedSourceId).catch(() => {});
    if (previousTemp.isCustom) await call("setCustomTempDir", previousTemp.path).catch(() => {});
    else await call("resetCustomTempDir").catch(() => {});
    await evaluate("window.releaseRelayEvents?.()").catch(() => {});
    for (const client of clients) client.end();
    server.close();
  }
}
