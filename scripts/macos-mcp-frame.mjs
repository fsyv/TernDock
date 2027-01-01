// Read-only installed-app acceptance. Keep frame data and identifiers in memory.
import { spawnSync } from "node:child_process";
import { Buffer } from "node:buffer";

// Keep the installed-app check usable with a standalone Node installation.
// A terminal plugin must never be accepted as an authorized TD Remote view.
const tdRemote = "plugin:terndock.remote.nativeDesktop";
const builtins = ["rdp", "vnc", "sunshine"];
const kinds = ["desktop", "display", "application", "window"];

export function isDesktopView(view) {
  return view?.connected === true && (builtins.includes(view.protocol)
    || (view.protocol === tdRemote && kinds.includes(view.view?.kind)));
}

export function frameSelector(args) {
  const [flag, name, hostname, kind] = args;
  if (flag !== "--frame" || !hostname?.trim() || args.length > 4) return null;
  const protocol = name === "td-remote" ? tdRemote : name;
  if (!builtins.includes(protocol) && protocol !== tdRemote) return null;
  if (kind !== undefined && (protocol !== tdRemote || !kinds.includes(kind))) return null;
  return { protocol, hostname, kind };
}

export function frameTarget(views, protocol, hostname, kind) {
  const matches = views.filter(v => isDesktopView(v) && v.protocol === protocol && v.hostname === hostname
    && (kind === undefined || v.view?.kind === kind));
  if (matches.length !== 1 || !matches[0].sessionId) {
    throw new Error("Expected exactly one connected desktop matching the protocol and hostname");
  }
  return matches[0];
}

export function statsSelector(args) {
  const [flag, count, ...selector] = args;
  if (flag !== "--stats" || !/^[1-9][0-9]{0,2}$/.test(count) || Number(count) > 300) return null;
  const target = frameSelector(["--frame", ...selector]);
  if (!target || ![tdRemote, "sunshine"].includes(target.protocol)) return null;
  return { ...target, count: Number(count) };
}

// The MCP clock is relative to the last update, not a frame timestamp.
// Project only documented numbers and flags. Keep missing counters absent,
// especially when the system cannot report actual presentation.
const metrics = [
  "width", "height", "receivedFps", "decodedFps", "submittedFps", "renderedFps",
  "rendererDrops", "decodeMs", "rttMs", "receivedMbps", "targetMbps", "videoGapPct",
  "skipped", "droppedBeforeDecode", "captureMs", "encodeMs", "uploadMs",
  "hostPipelineMs", "hostSampleCount", "hostQueueDrops",
];

export function streamSampler(views, { protocol, hostname, kind }) {
  const target = frameTarget(views, protocol, hostname, kind);
  let lastUpdate = -Infinity;
  return (current, elapsedMs) => {
    const { sessionId, view } = frameTarget(current, protocol, hostname, kind);
    if (sessionId !== target.sessionId || view?.kind !== target.view?.kind) {
      throw new Error("The sampled desktop changed");
    }
    const row = { elapsedMs: Math.round(elapsedMs) };
    for (const key of ["clientVisible", "clientFocused", "detached"]) {
      if (typeof view?.[key] === "boolean") row[key] = view[key];
    }
    const stats = view?.stats;
    if (!Number.isSafeInteger(stats?.ageMs) || stats.ageMs < 0) return { ...row, status: "missing" };
    row.ageMs = stats.ageMs;
    if (stats.ageMs > 1500) return { ...row, status: "stale" };
    // Updates arrive about once a second. Allow for scheduling and IPC jitter
    // without reporting the same update twice when the client is throttled.
    const update = elapsedMs - stats.ageMs;
    if (update - lastUpdate < 500) return { ...row, status: "unchanged" };
    const data = {};
    for (const key of metrics) {
      if (Number.isFinite(stats[key]) && stats[key] >= 0) data[key] = stats[key];
    }
    if (!Object.keys(data).some(key => key.endsWith("Fps"))) return { ...row, status: "missing" };
    lastUpdate = update;
    return { ...row, status: "sample", ...data };
  };
}

function decodePixels(bytes, codec) {
  const result = spawnSync("ffmpeg", [
    "-v", "error", "-protocol_whitelist", "pipe", "-f", "image2pipe", "-c:v", codec, "-i", "pipe:0",
    "-frames:v", "1", "-vf", "scale=256:144:flags=area,format=gray", "-f", "rawvideo", "pipe:1",
  ], { input: bytes, timeout: 10_000, maxBuffer: 128 * 1024, stdio: ["pipe", "pipe", "ignore"] });
  if (result.error || result.status !== 0 || result.stdout.length !== 256 * 144) {
    throw new Error("Could not decode one remote frame with FFmpeg");
  }
  return result.stdout;
}

export function measureFrame(target, frame, image) {
  if (!frame?.ok || !frame.connectionId || frame.sessionId !== target.sessionId
      || frame.protocol !== target.protocol || frame.crop
      || ![frame.naturalWidth, frame.naturalHeight].every(n => Number.isInteger(n) && n > 0)
      || image?.type !== "image" || !image.data || frame.mediaType !== image.mimeType
      || !["image/jpeg", "image/png"].includes(frame.mediaType)) {
    throw new Error("Missing or mismatched desktop frame");
  }
  const bytes = Buffer.from(image.data, "base64");
  if (!bytes.length || bytes.length !== frame.byteLength) throw new Error("Invalid frame length");
  const gray = decodePixels(bytes, frame.mediaType === "image/png" ? "png" : "mjpeg");
  return {
    protocol: target.protocol,
    width: frame.naturalWidth,
    height: frame.naturalHeight,
    minGray: Math.min(...gray),
    maxGray: Math.max(...gray),
  };
}
