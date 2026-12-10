import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { readFile, readdir, unlink } from "node:fs/promises";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import originalWebm from "../electron/bridges/webmDurationPatch.cjs";

const { encodeVintSize, patchWebmDuration, readWebmDurationMs } = originalWebm;
const json = JSON.stringify;

export async function checkRecordingBridge({ evaluate }) {
  const call = (method, options = {}) => evaluate(`window.netcatty.remoteDesktopRecordings.${method}(${json(options)})`);
  const entry = (id, data) => Buffer.concat([Buffer.from(id), encodeVintSize(data.length), data]);
  const ebml = entry([0x1a, 0x45, 0xdf, 0xa3], entry([0x42, 0x82], Buffer.from("webm")));
  const scale = entry([0x2a, 0xd7, 0xb1], Buffer.from([0x0f, 0x42, 0x40]));
  const cluster = entry([0x1f, 0x43, 0xb6, 0x75], randomBytes(142330));
  const info = entry([0x15, 0x49, 0xa9, 0x66], scale);
  const segment = entry([0x18, 0x53, 0x80, 0x67], Buffer.concat([info, cluster]));
  const sample = Buffer.concat([ebml, segment]);
  const durationMs = 4356;
  const expected = patchWebmDuration(sample, durationMs);
  const { recordingId } = await call("begin", { protocol: "rdp" });
  const initial = await call("getPlaybackUrl", { recordingId });
  assert.deepEqual(initial, { url: null, exists: false });
  try {
    let written = 0;
    for (let offset = 0; offset < sample.length; offset += 32000) {
      const bytes = sample.subarray(offset, offset + 32000);
      const encoded = bytes.toString("base64");
      written += bytes.length;
      const result = await evaluate(`window.netcatty.remoteDesktopRecordings.append({
        recordingId: ${json(recordingId)}, chunk: Uint8Array.from(atob(${json(encoded)}), byte => byte.charCodeAt(0))
      })`);
      assert.deepEqual(result, { bytesWritten: written });
    }
    const complete = await call("finish", { recordingId, durationMs });
    assert.equal(complete.durationMs, durationMs);
    assert.equal(complete.bytes, expected.length);
    const url = new URL(complete.playbackUrl);
    assert.equal(url.hostname, "127.0.0.1");
    assert.deepEqual(await call("getPlaybackUrl", { recordingId }), {
      url: complete.playbackUrl, bytes: expected.length, exists: true,
    });
    const response = await fetch(url);
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("content-type"), "video/webm");
    const actual = Buffer.from(await response.arrayBuffer());
    assert.deepEqual(actual, expected);
    assert.equal(readWebmDurationMs(actual), durationMs);
    const partial = await evaluate(`(async () => {
      try {
        const response = await fetch(${json(url.href)}, { headers: { Range: "bytes=9-31" } });
        return { status: response.status, range: response.headers.get("Content-Range"),
          data: Array.from(new Uint8Array(await response.arrayBuffer())) };
      } catch (error) {
        return { error: String(error), message: error?.message };
      }
    })()`);
    assert.deepEqual(partial, { status: 206, range: `bytes 9-31/${expected.length}`, data: [...expected.subarray(9, 32)] });
    assert.equal((await fetch(url, { headers: { Range: "bytes=999999999-" } })).status, 416);
    const head = await fetch(url, { method: "HEAD" });
    assert.equal(head.headers.get("content-length"), String(expected.length));
    url.searchParams.set("token", "invalid");
    assert.equal((await fetch(url)).status, 403);
    assert.equal((await fetch(complete.playbackUrl, { headers: { Origin: "https://example.invalid" } })).status, 403);
    const thumbnail = await evaluate(`window.netcatty.remoteDesktopRecordings.saveThumbnail({
      id: ${json(recordingId)}, data: Uint8Array.of(255, 216, 255, 217)
    })`);
    assert.equal(thumbnail.ok, true);
    const image = await fetch(thumbnail.url);
    assert.equal(image.headers.get("content-type"), "image/jpeg");
    assert.deepEqual([...new Uint8Array(await image.arrayBuffer())], [255, 216, 255, 217]);
  } finally {
    await call("delete", { recordingId });
  }
  assert.deepEqual(await call("getPlaybackUrl", { recordingId }), { url: null, exists: false });
  assert.deepEqual(await call("getThumbnailUrl", { id: recordingId }), { url: null, exists: false });
  const aborted = await call("begin", { protocol: "vnc" });
  assert.deepEqual(await call("abort", aborted), { ok: true });
  await assert.rejects(call("finish", { ...aborted, durationMs }));
  console.log("The Rust recording bridge matched the original WebM bytes and verified browser range reads, playback credentials, thumbnails, abort, and deletion.");
}

async function waitFor(test, description, timeout = 12000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await test();
    if (result) return result;
    await delay(100);
  }
  assert.fail("Timed out waiting for " + description);
}

export async function checkLiveRecording({ evaluate }, hostId) {
  const record = (state, press = false) => evaluate(`(() => {
    const button = [...document.querySelectorAll('[data-recording=${state}]')].find(node => !node.disabled && node.getBoundingClientRect().width);
    if (${press}) button?.click();
    return Boolean(button);
  })()`);
  const getLog = `JSON.parse(localStorage.getItem('netcatty_connection_logs_v1') || '[]').find(log => log.hostId === ${json(hostId)} && log.recordingId)`;
  await waitFor(() => record("false", true), "the original start recording button");
  await waitFor(() => record("true"), "the active recording pill");
  await delay(2000);
  await waitFor(() => record("true", true), "the original stop recording button");
  return waitFor(() => evaluate(`(${getLog})?.recordingId`), "the recording to be attached to the original connection log");
}

export async function checkRecordingLogView({ evaluate }, recordingId, { profile, acceptWindowsSaveDialog }) {
  const selectButton = (labels) => evaluate(`(() => {
    const labels = ${json(labels)};
    const button = [...document.querySelectorAll('button')].find(node => !node.disabled && node.getBoundingClientRect().width &&
      [node.title, node.getAttribute('aria-label'), node.textContent.trim()].some(label => labels.includes(label)));
    button?.click();
    return Boolean(button);
  })()`);
  await waitFor(() => selectButton(["Logs", "日志", "日誌"]), "the original Logs navigation");
  await waitFor(() => evaluate(`(() => {
    const badge = document.querySelector('[data-recording-badge="${recordingId}"]');
    badge?.click();
    return Boolean(badge);
  })()`), "the original recording in the connection logs");
  const video = await waitFor(() => evaluate(`(() => {
    const video = document.querySelector('[data-recording-player="${recordingId}"]');
    return video?.readyState >= 1 ? { url: video.src, poster: video.poster, duration: video.duration,
      width: video.videoWidth, height: video.videoHeight } : null;
  })()`), "the original connection-log player to open the WebM");
  assert(video.duration >= 1 && video.width >= 600 && video.height >= 480, json(video));
  assert(video.poster);
  assert.equal(await evaluate(`new Promise((resolve) => {
    const image = new Image();
    image.onload = () => resolve(image.naturalWidth > 0 && image.naturalHeight > 0);
    image.onerror = () => resolve(false);
    image.src = ${json(video.poster)};
  })`), true);
  const directories = [...new Set([profile, process.cwd()])];
  const exportedPaths = async () => (await Promise.all(directories.map(async (directory) =>
    (await readdir(directory)).filter(name => /^Netcatty_RDP_Fixture_rdp_.*\.webm$/.test(name))
      .map(name => path.join(directory, name))))).flat();
  const previous = new Set(await exportedPaths());
  await waitFor(() => selectButton(["Download .webm", "下载 .webm", "下載 .webm"]), "the original recording download button");
  await acceptWindowsSaveDialog();
  const exported = await waitFor(async () => (await exportedPaths()).find(file => !previous.has(file)),
    "the native dialog to save the exported recording");
  try {
    assert.deepEqual(await readFile(exported), Buffer.from(await (await fetch(video.url)).arrayBuffer()));
  } finally {
    if (path.dirname(exported) !== profile) await unlink(exported);
  }
  await evaluate(`document.querySelector('[data-tab-type=logView][data-state=active] button[aria-label]')?.click()`);
  await waitFor(() => selectButton(["Hosts", "主机", "主機"]), "returning to the original Hosts view");
  console.log("The original toolbar recorded a live xrdp canvas. The original connection log played the WebM, displayed its JPEG poster, and exported the exact file.");
}

