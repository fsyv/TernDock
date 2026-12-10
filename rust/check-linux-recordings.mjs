import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { resolve, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { checkRecordingBridge } from "./check-recordings.mjs";

async function availablePort() {
  const server = createServer().listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

const binary = process.env.NETCATTY_TEST_EXECUTABLE
  ? resolve(process.env.NETCATTY_TEST_EXECUTABLE)
  : fileURLToPath(new URL("./app/target/debug/netcatty-desktop", import.meta.url));
const profile = await mkdtemp(join(tmpdir(), "netcatty-webkit-recording-"));
const port = await availablePort();
const nativePort = await availablePort();
const driver = spawn("tauri-driver", ["--port", String(port), "--native-port", String(nativePort), "--native-host", "127.0.0.1"], {
  env: { ...process.env, XDG_DATA_HOME: profile, XDG_CONFIG_HOME: profile, XDG_CACHE_HOME: profile },
  stdio: ["ignore", "inherit", "inherit"],
});
const exited = once(driver, "exit");
const command = async (route, method = "GET", data) => {
  const response = await fetch(`http://127.0.0.1:${port}${route}`, {
    method,
    headers: { "Content-Type": "application/json" },
    body: data === undefined ? undefined : JSON.stringify(data),
    signal: AbortSignal.timeout(16000),
  });
  const body = await response.json();
  if (!response.ok) throw new Error(body.value?.message || JSON.stringify(body));
  return body.value;
};
let session;
try {
  for (let attempt = 0; ; attempt++) {
    try { await command("/status"); break; }
    catch (error) {
      if (attempt >= 30 || driver.exitCode !== null) throw error;
      await delay(150);
    }
  }
  const opened = await command("/session", "POST", {
    capabilities: { alwaysMatch: { "tauri:options": { application: binary } } },
  });
  session = "/session/" + opened.sessionId;
  await command(session + "/timeouts", "POST", { script: 14000 });
  const evaluate = async (expression) => {
    const result = await command(session + "/execute/async", "POST", {
      script: `const finish = arguments[arguments.length - 1];
        Promise.resolve().then(() => (${expression})).then(value => finish({ value }),
          error => finish({ error: String(error), detail: error?.message }));`,
      args: [],
    });
    if (result.error) throw new Error(result.detail || result.error);
    return result.value;
  };
  for (let attempt = 0; ; attempt++) {
    if (await evaluate("Boolean(window.netcatty && document.querySelector('#root button'))")) break;
    assert(attempt < 80, "the original WebKitGTK application did not become ready");
    await delay(100);
  }
  await checkRecordingBridge({ evaluate });
  const result = await evaluate(`(async () => {
    const mimeType = ["video/webm;codecs=vp8", "video/webm", "video/mp4;codecs=avc1.4d002a", "video/mp4"]
      .find(candidate => MediaRecorder.isTypeSupported(candidate));
    if (!mimeType) throw new Error("WebKitGTK cannot encode WebM or MP4");
    const bridge = window.netcatty.remoteDesktopRecordings;
    const canvas = document.createElement("canvas");
    canvas.width = 256;
    canvas.height = 144;
    const ctx = canvas.getContext("2d");
    const stream = canvas.captureStream(10);
    const media = new MediaRecorder(stream, { mimeType });
    const { recordingId } = await bridge.begin({ protocol: "rdp" });
    let append = Promise.resolve();
    const complete = new Promise((resolve, reject) => {
      media.onerror = event => reject(event.error || new Error("MediaRecorder failed"));
      media.onstop = resolve;
      media.ondataavailable = event => {
        append = append.then(async () => {
          if (event.data.size) await bridge.append({ recordingId, chunk: new Uint8Array(await event.data.arrayBuffer()) });
        });
      };
    });
    let index = 0;
    const paint = () => {
      ctx.fillStyle = index++ % 2 ? "darkblue" : "darkgreen";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
    };
    const animation = setInterval(paint, 100);
    try {
      media.start(250);
      paint();
      await new Promise(resolve => setTimeout(resolve, 3400));
      media.stop();
      await complete;
      await append;
      const finished = await bridge.finish({ recordingId, durationMs: 3400 });
      if (mimeType.startsWith("video/mp4") && finished.mimeType !== "video/webm") {
        throw new Error("The WebKitGTK MP4 recording was not converted to WebM");
      }
      return await new Promise((resolve, reject) => {
        const video = document.createElement("video");
        const timeout = setTimeout(() => { video.remove(); reject(new Error("WebKitGTK playback timed out")); }, 8000);
        video.onloadedmetadata = () => {
          const result = { mimeType, width: video.videoWidth, height: video.videoHeight, duration: video.duration };
          clearTimeout(timeout);
          video.remove();
          resolve(result);
        };
        video.onerror = () => {
          clearTimeout(timeout);
          const error = video.error;
          video.remove();
          reject(new Error(error?.message || "WebKitGTK could not load the WebM"));
        };
        video.preload = "metadata";
        video.src = finished.playbackUrl;
        document.body.append(video);
      });
    } finally {
      clearInterval(animation);
      stream.getTracks().forEach(track => track.stop());
      await bridge.delete({ recordingId });
    }
  })()`);
  assert.deepEqual([result.width, result.height], [256, 144]);
  assert(result.duration >= 2.5 && result.duration <= 4, JSON.stringify(result));
  console.log("WebKitGTK recorded a canvas with " + result.mimeType + " and played the finished WebM through the Rust media server.");
} finally {
  if (session) await command(session, "DELETE").catch(() => {});
  if (driver.exitCode === null && driver.signalCode === null) {
    driver.kill();
    await exited;
  }
}

