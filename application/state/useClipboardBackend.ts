import { useCallback } from "react";
import { netcattyBridge } from "../../infrastructure/services/netcattyBridge";
import { isMacPlatform } from "../../lib/utils";

export function usesNativeMacClipboard(): boolean {
  return Boolean(netcattyBridge.get()) && (
    isMacPlatform() || (typeof navigator !== "undefined" && /Macintosh|Mac OS X/.test(navigator.userAgent))
  );
}

export const useClipboardBackend = () => {
  const readClipboardText = useCallback(async (): Promise<string> => {
    const bridge = netcattyBridge.get();
    if (!bridge?.readClipboardText) throw new Error("clipboard bridge unavailable");

    const text = await bridge.readClipboardText();
    return typeof text === "string" ? text : "";
  }, []);

  const writeClipboardText = useCallback(async (text: string): Promise<boolean> => {
    const bridge = netcattyBridge.get();
    if (!bridge?.writeClipboardText) return false;
    return await bridge.writeClipboardText(text) === true;
  }, []);

  // A WebKit DOM read on focus can open a modal Paste menu. Desktop Mac
  // sessions must stay on the lock-aware native path, even on rejection.
  const readClipboardTextForSync = useCallback(async (): Promise<string> => {
    if (usesNativeMacClipboard()) return readClipboardText();
    return await navigator.clipboard?.readText() ?? "";
  }, [readClipboardText]);

  const readClipboardImagePng = useCallback(async (): Promise<Uint8Array | null> => {
    const bridge = netcattyBridge.get();
    if (bridge?.readClipboardImagePng) return await bridge.readClipboardImagePng();
    if (usesNativeMacClipboard()) return null;

    // Browser fallback when the native clipboard bridge is unavailable.
    const items = await navigator.clipboard?.read();
    for (const item of items ?? []) {
      if (!item.types.includes("image/png")) continue;
      const blob = await item.getType("image/png");
      return new Uint8Array(await blob.arrayBuffer());
    }
    return null;
  }, []);

  return { readClipboardText, writeClipboardText, readClipboardImagePng, readClipboardTextForSync };
};
