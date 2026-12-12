import { isMacPlatform } from "../../lib/utils";
import { netcattyBridge } from "./netcattyBridge";

// WKWebView can lose browser clipboard access while an asynchronous file or
// image lookup runs. The native bridge enforces the app lock, so a rejection
// must propagate instead of falling through to another clipboard provider.
export async function readTerminalClipboardText(): Promise<string> {
  const bridge = isMacPlatform() ? netcattyBridge.get() : undefined;
  if (bridge?.readClipboardText) return bridge.readClipboardText();
  return navigator.clipboard.readText();
}

export async function writeTerminalClipboardText(text: string): Promise<void> {
  const bridge = isMacPlatform() ? netcattyBridge.get() : undefined;
  if (bridge?.writeClipboardText) {
    if (!await bridge.writeClipboardText(text)) throw new Error("Clipboard write failed");
    return;
  }
  await navigator.clipboard.writeText(text);
}
