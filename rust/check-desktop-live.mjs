// Opt-in Windows acceptance against an already connected desktop. Never
// persist frames, credentials or session IDs. No keyboard or pointer input.
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { performance } from "node:perf_hooks";
import { setTimeout as pause } from "node:timers/promises";
import process from "node:process";
import console from "node:console";

const [protocol, host, seconds = "60", mode] = process.argv.slice(2);
const protocols = protocol === "rdp+sunshine" ? ["rdp", "sunshine"] : [protocol];
if (!protocols.every(name => ["rdp", "vnc", "sunshine"].includes(name)) || !host || !/^\d+$/.test(seconds)
    || Number(seconds) > 43200 || (mode && mode !== "--verify-wait")) {
  throw new Error("Usage: node rust/check-desktop-live.mjs rdp|vnc|sunshine|rdp+sunshine hostname [0..43200] [--verify-wait]");
}
const transport = new StdioClientTransport({
  command: process.env.TERNDOCK_INSTALLED_EXE || join(process.env.LOCALAPPDATA, "Programs", "TernDock", "terndock.exe"),
  args: ["--desktop-mcp-stdio", join(process.env.APPDATA, "app.terndock.desktop", "external-mcp", "discovery.json")],
  stderr: "ignore",
});
const client = new Client({ name: "terndock-live-check", version: "1.0.0" }, { capabilities: {} });
let stage = "connect";
const call = async (name, args = {}) => {
  stage = name;
  const result = await client.callTool({ name, arguments: args }, undefined, { timeout: 15000 });
  if (result.isError) throw new Error(name + " failed");
  const body = JSON.parse(result.content[0].text);
  if (body.ok === false) throw new Error(name + " rejected");
  return [body, result.content[1]];
};

async function readFrame({ sessionId, protocol }) {
  const start = performance.now();
  const [frame, image] = await call("remote_desktop_read_screen", { sessionId });
  stage = "verify screenshot";
  const readMs = Math.round(performance.now() - start);
  if (frame.sessionId !== sessionId || frame.protocol !== protocol || !frame.connectionId || !frame.captureId
      || !(frame.naturalWidth > 0 && frame.naturalHeight > 0) || image?.type !== "image" || !image.data) {
    throw new Error("Missing or mismatched frame");
  }
  return { frame, image, readMs };
}

async function verifyReceipt({ frame }) {
  const { sessionId, protocol } = frame;
  const [receipt, returned] = await call("remote_desktop_act", {
    sessionId, actions: JSON.stringify([{ type: "wait", ms: 100 }]), settleMs: 100,
  });
  stage = "verify action receipt";
  if (receipt.completedActions !== 1 || receipt.capture?.connectionId !== frame.connectionId
      || receipt.capture?.sessionId !== sessionId || receipt.capture?.protocol !== protocol || !receipt.capture?.captureId
      || receipt.capture.captureId === frame.captureId || returned?.type !== "image" || !returned.data) {
    throw new Error("Missing or mismatched follow-up frame");
  }
}

async function sample() {
  const [env] = await call("get_environment");
  stage = "match connected host";
  const targets = protocols.map(name => {
    const matches = env.hosts.filter(h => h.connected && h.protocol === name && h.hostname === host);
    if (matches.length !== 1 || !matches[0].sessionId) throw new Error("Need one matching desktop per protocol");
    return matches[0];
  });
  if (new Set(targets.map(h => h.sessionId)).size !== targets.length) throw new Error("Shared session ID");
  const frames = await Promise.all(targets.map(readFrame));
  stage = "verify distinct connections";
  if (new Set(frames.map(({ frame }) => frame.connectionId)).size !== targets.length) throw new Error("Shared connection");
  if (mode) {
    // Query again between reads and actions. Listing hosts must not invalidate either frame.
    await call("get_environment");
    await Promise.all(frames.map(verifyReceipt));
  }
  return {
    connection: JSON.stringify(frames.map(({ frame }) => frame.connectionId)),
    size: frames.map(({ frame }) => frame.naturalWidth + "x" + frame.naturalHeight).join(" + "),
    hash: frames.map(({ image }) => createHash("sha256").update(image.data).digest("hex")).join("/"),
    readMs: Math.max(...frames.map(f => f.readMs)),
  };
}

try {
  await client.connect(transport);
  const start = performance.now();
  const metrics = { protocol, samples: 0, failures: 0, reconnects: 0, visualChanges: 0, maxReadMs: 0 };
  // Preserve aggregate progress on long runs. Distinguish time spent
  // asleep or unavailable from time actually covered by samples.
  let previous;
  let previousStart;
  let nextReport = 60_000;
  metrics.maxSampleGapMs = 0;
  for (;;) {
    const sampleStart = Date.now();
    if (previousStart !== undefined) {
      metrics.maxSampleGapMs = Math.max(metrics.maxSampleGapMs, Math.round(sampleStart - previousStart));
    }
    const interrupted = previousStart !== undefined && (sampleStart < previousStart || metrics.maxSampleGapMs >= 60000);
    previousStart = sampleStart;
    try {
      if (interrupted) {
        stage = "sampling gap or clock change";
        throw new Error(stage);
      }
      const current = await sample();
      metrics.samples++;
      metrics.maxReadMs = Math.max(metrics.maxReadMs, current.readMs);
      if (previous && current.connection !== previous.connection) metrics.reconnects++;
      if (previous && current.hash !== previous.hash) metrics.visualChanges++;
      if (previous?.size !== current.size) console.log("Desktop size", current.size);
      previous = current;
    } catch {
      metrics.failures++;
      metrics.failedStage = stage;
      // Stop on the first error. Never replay a command with unknown outcome.
      process.exitCode = 1;
      break;
    }
    const elapsedMs = Math.round(performance.now() - start);
    if (elapsedMs >= nextReport && Number(seconds) >= 300) {
      console.log(JSON.stringify({ ...metrics, elapsedMs, progress: true }));
      nextReport = elapsedMs + 60_000;
    }
    const remaining = Number(seconds) * 1000 - elapsedMs;
    if (remaining <= 0) break;
    await pause(Math.min(5000, remaining));
  }
  console.log(JSON.stringify({ ...metrics, elapsedMs: Math.round(performance.now() - start) }));
} finally {
  await client.close();
}
