const transport = window.chrome.webview;
const channel = new MessageChannel();

transport.addEventListener("message", (event) => {
  if (event.data?.netcattyGuest) channel.port1.postMessage(event.data.netcattyGuest);
});
channel.port1.addEventListener("message", (event) => {
  const message = event.data;
  if (message?.frame?.data?.encoding === "transfer" && message.transfer instanceof ArrayBuffer) {
    const bytes = new Uint8Array(message.transfer);
    const chunks = [];
    for (let offset = 0; offset < bytes.length; offset += 0x8000) {
      chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + 0x8000)));
    }
    transport.postMessage({ netcattyGuest: { frame: { ...message.frame, data: {
      encoding: "base64", value: btoa(chunks.join("")), byteLength: bytes.byteLength,
    } } } });
  } else {
    transport.postMessage({ netcattyGuest: message });
  }
});
channel.port1.start();

function handshake(event) {
  if (event.source !== window || event.data?.runtimeToken !== location.hostname) return;
  if (event.data.type === "netcatty-plugin:runtime-ready") {
    window.postMessage({
      type: "netcatty-plugin:connect",
      runtimeToken: location.hostname,
    }, location.origin, [channel.port2]);
  } else if (event.data.type === "netcatty-plugin:runtime-connected") {
    window.removeEventListener("message", handshake);
    transport.postMessage({ netcattyGuest: { type: "ready" } });
  }
}

window.addEventListener("message", handshake);
try {
  await import("../../../../electron/plugins/runtime/browserRuntime.mjs");
} catch (error) {
  transport.postMessage({ netcattyGuest: { type: "load-error", message: String(error).slice(0, 1024) } });
}
