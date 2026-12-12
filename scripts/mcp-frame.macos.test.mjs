import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { frameTarget, measureFrame } from "./macos-mcp-frame.mjs";

const target = { sessionId: "test-session", connected: true, protocol: "sunshine", hostname: "host.invalid" };
const frame = {
  ok: true, sessionId: target.sessionId, connectionId: "test-link", protocol: target.protocol,
  naturalWidth: 320, naturalHeight: 180, mediaType: "image/jpeg", byteLength: 1,
};
const image = { type: "image", mimeType: frame.mediaType, data: "AA==" };

test("live frame read requires one exact connected host and protocol", () => {
  const choose = views => frameTarget(views, target.protocol, target.hostname);
  const others = [{ ...target, connected: false }, { ...target, protocol: "rdp" }, { ...target, hostname: "other.invalid" }];
  assert.equal(choose([...others, target]), target);
  assert.throws(() => choose(others), /exactly one/);
  assert.throws(() => choose([target, { ...target, sessionId: "another" }]), /exactly one/);
  assert.throws(() => choose([{ ...target, sessionId: "" }]), /exactly one/);
});

test("failed, cropped, truncated or mismatched replies are rejected before decoding", () => {
  for (const change of [
    { ok: false }, { sessionId: "other" }, { connectionId: "" }, { protocol: "rdp" },
    { crop: { x: 0 } }, { mediaType: "image/png" }, { naturalWidth: 0 }, { naturalHeight: null },
  ]) {
    assert.throws(() => measureFrame(target, { ...frame, ...change }, image), /mismatched/);
  }
  assert.throws(() => measureFrame(target, { ...frame, byteLength: 2 }, image), /length/);
});

test("FFmpeg measures real black JPEG and white PNG without returning identifying data", t => {
  if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg not installed");
  for (const [color, codec, mediaType, gray] of [["black", "mjpeg", "image/jpeg", 0], ["white", "png", "image/png", 255]]) {
    const fixture = spawnSync("ffmpeg", [
      "-v", "error", "-f", "lavfi", "-i", "color=c=" + color + ":s=320x180",
      "-frames:v", "1", "-c:v", codec, "-threads", "1", "-f", "image2pipe", "pipe:1",
    ]);
    assert.equal(fixture.status, 0);
    const sample = measureFrame(target, { ...frame, mediaType, byteLength: fixture.stdout.length },
      { ...image, mimeType: mediaType, data: fixture.stdout.toString("base64") });
    assert.deepEqual(sample, { protocol: "sunshine", width: 320, height: 180, minGray: gray, maxGray: gray });
  }
});
