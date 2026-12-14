import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import path from "node:path";
import originalRdpdr from "../test-support/bridges/remoteDesktopRdpdrBridge.cjs";

const { createRemoteDesktopRdpdrBridge, NTSTATUS, CREATE_OPTIONS, DESIRED_ACCESS,
  CREATE_DISPOSITION, FILE_INFO_CLASS, FS_INFO_CLASS, unixMsToFiletimeString } = originalRdpdr;

export async function checkRedirectedDrives({ evaluate }, profile) {
  const roots = [path.join(profile, "rdpdr-electron"), path.join(profile, "rdpdr-rust")];
  await Promise.all(roots.map((root) => mkdir(root)));
  const original = createRemoteDesktopRdpdrBridge();
  const session = "fixture-redirected-drive";
  const deviceId = 10;
  const otherDeviceId = 11;
  const name = "Fixture";
  let completionId = 0;
  const js = JSON.stringify;
  const register = async (readOnly, remove = false) => {
    const config = (root) => remove ? [] : [{ deviceId, name, path: root, readOnly }];
    const [expected, actual] = await Promise.all([
      original.registerDrives(session, config(roots[0])),
      evaluate(`window.netcatty.remoteDesktop.rdpdrRegisterDrives(${js(session)}, ${js(config(roots[1]))})`),
    ]);
    const result = (response) => ({ ...response, registered: response.registered.map(({ deviceId, name, readOnly }) => ({ deviceId, name, readOnly })) });
    assert.equal(actual.ok, true);
    assert.deepEqual(actual.rejected, []);
    assert.deepEqual(result(actual), result(expected));
  };
  const op = async (operation, fields = {}, expectedStatus = NTSTATUS.SUCCESS) => {
    const request = { deviceId, ...fields, op: operation, completionId: ++completionId };
    const expected = await original.handleOp(session, request);
    const actual = await evaluate(`(async () => {
      const request = ${js(request)};
      if (Array.isArray(request.data)) request.data = Uint8Array.from([99, ...request.data, 99]).subarray(1, -1);
      const response = await window.netcatty.remoteDesktop.rdpdrOp(${js(session)}, request);
      if (response.data instanceof Uint8Array) response.data = Array.from(response.data);
      return response;
    })()`);
    const comparable = (response) => {
      const { data, entry, basic, volume, ...rest } = response;
      if (data !== undefined) rest.data = Array.from(data);
      if (entry) {
        const { fileName, endOfFile, allocationSize, fileAttributes } = entry;
        rest.entry = { fileName, endOfFile, allocationSize, fileAttributes };
      }
      if (basic) rest.basic = { lastWriteTime: basic.lastWriteTime, fileAttributes: basic.fileAttributes };
      if (volume) {
        const { label, serialNumber, supportsObjects } = volume;
        rest.volume = { label, serialNumber, supportsObjects };
      }
      return rest;
    };
    assert.equal(actual.status, expectedStatus, operation + " " + js(fields));
    assert.deepEqual(comparable(actual), comparable(expected), operation + " " + js(fields));
    return actual;
  };

  try {
    await register(false);
    const disposition = CREATE_DISPOSITION.FILE_CREATE;
    const { fileId: directory } = await op("create", { path: "\\目录", createDisposition: disposition,
      createOptions: CREATE_OPTIONS.FILE_DIRECTORY_FILE });
    const { fileId } = await op("create", { path: "\\目录\\测试.txt", createDisposition: disposition,
      createOptions: CREATE_OPTIONS.FILE_NON_DIRECTORY_FILE, desiredAccess: DESIRED_ACCESS.GENERIC_WRITE | DESIRED_ACCESS.DELETE });
    const payload = [...Buffer.from("共享文件，Netcatty\n\u0000", "utf8")];
    assert.equal((await op("write", { fileId, offset: 0, data: payload })).bytesWritten, payload.length);
    assert.deepEqual((await op("read", { fileId, offset: 2, length: 9 })).data, payload.slice(2, 11));
    await op("flush", { fileId });
    const stamp = unixMsToFiletimeString(Date.UTC(2024, 3, 13, 10, 11, 12));
    await op("set_information", { fileId, informationClass: FILE_INFO_CLASS.BASIC, lastWriteTime: stamp });
    assert.equal((await op("query_information", { fileId, informationClass: FILE_INFO_CLASS.BASIC })).basic.lastWriteTime, stamp);
    await op("query_information", { fileId, informationClass: FILE_INFO_CLASS.STANDARD });
    await op("query_volume_information", { fileId, informationClass: FS_INFO_CLASS.VOLUME });
    await op("query_volume_information", { fileId, informationClass: FS_INFO_CLASS.ATTRIBUTE });
    const query = { fileId: directory, informationClass: 3, path: "*.TXT", initialQuery: true };
    assert.equal((await op("query_directory", query)).entry.fileName, "测试.txt");
    await op("query_directory", { ...query, initialQuery: false }, NTSTATUS.NO_MORE_FILES);
    await op("set_information", { fileId, informationClass: FILE_INFO_CLASS.END_OF_FILE, eofSize: 7 });
    for (const root of roots) assert.deepEqual([...await readFile(path.join(root, "目录", "测试.txt"))], payload.slice(0, 7));

    await register(true);
    await op("write", { fileId, offset: 0, data: [0] }, NTSTATUS.MEDIA_WRITE_PROTECTED);
    await op("query_volume_information", { fileId, informationClass: FS_INFO_CLASS.ATTRIBUTE });
    assert.deepEqual((await op("read", { fileId, offset: 0, length: 7 })).data, payload.slice(0, 7));
    await register(false);
    await op("set_information", { fileId, informationClass: FILE_INFO_CLASS.DISPOSITION, deleteOnClose: true });
    await op("close", { fileId });
    for (const root of roots) await assert.rejects(readFile(path.join(root, "目录", "测试.txt")), { code: "ENOENT" });
    await op("read", { fileId, deviceId: otherDeviceId, offset: 0, length: 1 }, NTSTATUS.NO_SUCH_FILE);
    await op("device_control", { fileId: directory }, NTSTATUS.NOT_SUPPORTED);
    await op("reset");
    await op("query_information", { fileId: directory, informationClass: FILE_INFO_CLASS.STANDARD }, NTSTATUS.NO_SUCH_FILE);
    await register(false, true);
    await op("create", { path: "\\", createDisposition: CREATE_DISPOSITION.FILE_OPEN }, NTSTATUS.NO_SUCH_FILE);
    console.log("The WebView2 RDP drive bridge matched the original backend for Unicode paths, byte ranges, metadata, read-only changes, delete-on-close, and reset.");
  } finally {
    await original.cleanupSession(session);
    assert.deepEqual(await evaluate(`window.netcatty.remoteDesktop.rdpdrCleanup(${js(session)})`), { ok: true });
  }
}
