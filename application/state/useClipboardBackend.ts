import { useCallback } from "react";
import { netcattyBridge } from "../../infrastructure/services/netcattyBridge";
import { readTerminalClipboardText, writeTerminalClipboardText } from "../../infrastructure/services/terminalClipboard";

export function usesNativeClipboard(): boolean {
  return !!netcattyBridge.get()?.readClipboardText;
}

export const useClipboardBackend = () => {
  const readClipboardText = readTerminalClipboardText;
  const writeClipboardText = useCallback(async (text: string): Promise<boolean> => {
    await writeTerminalClipboardText(text);
    return true;
  }, []);

  // Native reads are not subject to the WebView's focused-document guard.
  const readClipboardTextForSync = useCallback(async (): Promise<string> => {
    if (typeof document !== "undefined" && (document.hidden || !document.hasFocus())) return "";
    const bridge = netcattyBridge.get();
    if (bridge?.readClipboardForSync) return (await bridge.readClipboardForSync(false)).text;
    return readTerminalClipboardText();
  }, []);

  const readClipboardImagePng = useCallback(async (): Promise<Uint8Array | null> => {
    const bridge = netcattyBridge.get();
    if (bridge?.readClipboardImagePng) return await bridge.readClipboardImagePng();
    if (bridge) return null;

    // Browser fallback when the native clipboard bridge is unavailable.
    const items = await navigator.clipboard?.read();
    for (const item of items ?? []) {
      if (!item.types.includes("image/png")) continue;
      const blob = await item.getType("image/png");
      return new Uint8Array(await blob.arrayBuffer());
    }
    return null;
  }, []);

  const readClipboardForSync = useCallback(async () => {
    if (typeof document !== "undefined" && (document.hidden || !document.hasFocus())) {
      return { text: "", pngBytes: null, failed: false };
    }
    // A Mac pasteboard may expose several representations of one private
    // item. The native reader classifies it once. Never retry a refusal.
    const bridge = netcattyBridge.get();
    if (bridge?.readClipboardForSync) {
      return { ...await bridge.readClipboardForSync(true), failed: false };
    }
    const [text, image] = await Promise.allSettled([readClipboardTextForSync(), readClipboardImagePng()]);
    return {
      text: text.status === "fulfilled" ? text.value : null,
      pngBytes: image.status === "fulfilled" ? image.value : null,
      failed: text.status === "rejected" || image.status === "rejected",
    };
  }, [readClipboardTextForSync, readClipboardImagePng]);

  return { readClipboardText, writeClipboardText, readClipboardImagePng, readClipboardTextForSync, readClipboardForSync };
};
