// Read-only installed-app acceptance. Keep frame data and identifiers in memory.
import { spawnSync } from "node:child_process";
import { Buffer } from "node:buffer";

export function frameTarget(views, protocol, hostname) {
  const matches = views.filter(v => v.connected && v.protocol === protocol && v.hostname === hostname);
  if (matches.length !== 1 || !matches[0].sessionId) {
    throw new Error("Expected exactly one connected desktop matching the protocol and hostname");
  }
  return matches[0];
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
