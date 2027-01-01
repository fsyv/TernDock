import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { frameSelector, frameTarget, isDesktopView, measureFrame, statsSelector, streamSampler } from "./macos-mcp-frame.mjs";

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

test("macOS live probe selects a TD Remote view without guessing between windows", () => {
  const protocol = "plugin:terndock.remote.nativeDesktop";
  const main = { ...target, protocol, view: { kind: "desktop" } };
  const app = { ...main, sessionId: "editor", view: { kind: "application" } };
  const args = ["--frame", "td-remote", target.hostname];
  const selector = frameSelector([...args, "application"]);
  assert.deepEqual(selector, { protocol, hostname: target.hostname, kind: "application" });
  assert.equal(frameTarget([target, main, app], selector.protocol, selector.hostname, selector.kind), app);
  assert.throws(() => frameTarget([main, app], protocol, target.hostname), /exactly one/);
  assert.throws(() => frameTarget([app, { ...app, sessionId: "another" }], protocol, target.hostname, "application"), /exactly one/);
  for (const kind of ["desktop", "application", "window", "display"]) {
    assert.equal(isDesktopView({ ...main, view: { kind } }), true);
  }
  for (const change of [{ view: null }, { connected: false }, { protocol: "plugin:terndock.remote.terminal" }]) {
    assert.equal(isDesktopView({ ...app, ...change }), false);
  }
  for (const invalid of [[...args, "guess"], [...args, "window", "extra"], ["--frame", "vnc", "host", "application"]]) {
    assert.equal(frameSelector(invalid), null);
  }
});

test("stream samples never substitute submissions for presentation or print personal metadata", () => {
  const selection = statsSelector(["--stats", "30", "td-remote", target.hostname, "window"]);
  const app = { ...target, protocol: selection.protocol, view: { kind: "window" } };
  const sample = streamSampler([app], selection);
  const rows = (stats, visible = true) => [{ ...app, view: { ...app.view, stats, clientVisible: visible } }];
  const stats = { ageMs: 25, width: 1920, receivedFps: 60, decodedFps: 59, submittedFps: 58,
    displayedFps: 58, renderedFps: null, decodeMs: -2, host: "private", sessionId: 1, rttMs: Infinity };
  assert.deepEqual(sample(rows(stats), 0), { elapsedMs: 0, clientVisible: true, status: "sample",
    ageMs: 25, width: 1920, receivedFps: 60, decodedFps: 59, submittedFps: 58 });
  assert.equal(sample(rows({ ...stats, ageMs: 1021 }), 1000).status, "unchanged");
  assert.equal(sample(rows({ ...stats, ageMs: 2021 }), 2000).status, "stale");
  assert.equal(sample(rows(null), 3000).status, "missing");
  assert.equal(sample(rows({ ageMs: 10, width: 1920 }), 4000).status, "missing");
  assert.deepEqual(sample(rows({ ageMs: 0, renderedFps: 0 }, false), 5000),
    { elapsedMs: 5000, status: "sample", ageMs: 0, clientVisible: false, renderedFps: 0 });
  assert.throws(() => sample([], 6000), /exactly one/);
  assert.throws(() => sample([{ ...app, sessionId: "new" }], 6000), /changed/);
  assert.throws(() => sample([app, app], 6000), /exactly one/);
});

test("sampling requires a bounded number of requests and a supported stream protocol", () => {
  const args = ["sunshine", target.hostname];
  assert.deepEqual(statsSelector(["--stats", "300", ...args]),
    { protocol: "sunshine", hostname: target.hostname, kind: undefined, count: 300 });
  for (const n of ["0", "1.1", "-2", "301", "1e2", ""]) {
    assert.equal(statsSelector(["--stats", n, ...args]), null);
  }
  for (const rest of [["rdp", target.hostname], ["td-remote"], [...args, "window"], [...args, "", "x"]]) {
    assert.equal(statsSelector(["--stats", "1", ...rest]), null);
  }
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
