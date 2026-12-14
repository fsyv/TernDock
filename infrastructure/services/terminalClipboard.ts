import { netcattyBridge } from "./netcattyBridge";

// Desktop clipboard commands enforce the app lock. Only standalone browser
// previews lack the bridge. Never retry a native denial through the WebView.
export async function readTerminalClipboardText(): Promise<string> {
  const bridge = netcattyBridge.get();
  if (bridge?.readClipboardText) return bridge.readClipboardText();
  if (bridge) throw new Error("Native clipboard read unavailable");
  return navigator.clipboard.readText();
}

export async function writeTerminalClipboardText(text: string): Promise<void> {
  const bridge = netcattyBridge.get();
  if (bridge?.writeClipboardText) {
    if (!await bridge.writeClipboardText(text)) throw new Error("Clipboard write failed");
    return;
  }
  if (bridge) throw new Error("Native clipboard write unavailable");
  await navigator.clipboard.writeText(text);
}
