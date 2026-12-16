import { useCallback } from "react";
import { netcattyBridge } from "../../infrastructure/services/netcattyBridge";

export function ownsPaneFullscreen(root: HTMLElement): boolean {
  return document.fullscreenElement === root || root.hasAttribute("data-pane-fullscreen");
}

export async function setPaneFullscreen(root: HTMLElement, enabled: boolean): Promise<void> {
  const native = netcattyBridge.get()?.windowSetPaneFullscreen;
  if (native && typeof root.showPopover === "function") return native(root, enabled);
  if (enabled) await root.requestFullscreen();
  else if (document.fullscreenElement === root) await document.exitFullscreen();
}

// The browser can miss the final movement if Windows owns the top border.
// Require two consecutive samples and never overlap IPC or reuse a late reply.
export function watchPaneTopEdge(onDwell: () => void, dwellMs: number, centerOnly = false): () => void {
  const atTop = netcattyBridge.get()?.windowPointerAtPaneTop;
  if (!atTop) return () => {};
  let timer: ReturnType<typeof setTimeout>;
  let stopped = false;
  let samples = 0;
  const sample = async () => {
    const hit = !document.hidden && await atTop(centerOnly).catch(() => false);
    if (stopped) return;
    samples = hit ? samples + 1 : 0;
    // The floating bar starts below the edge. Keep it reachable even when
    // the cursor is stationary in that gap and no mouseenter can fire.
    if (samples >= 2) onDwell();
    timer = setTimeout(sample, dwellMs);
  };
  timer = setTimeout(sample, dwellMs);
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}

export function subscribeWindowFullscreenChanged(
  cb: (isFullscreen: boolean) => void,
): () => void {
  try {
    return netcattyBridge.get()?.onWindowFullScreenChanged?.(cb) ?? (() => {});
  } catch {
    return () => {};
  }
}

export const useWindowControls = () => {
  const onMaximizeChanged = useCallback((cb: (maximized: boolean) => void) =>
    netcattyBridge.get()?.onWindowMaximizeChanged?.(cb) ?? (() => {}), []);
  const notifyRendererReady = useCallback(() => {
    try {
      netcattyBridge.get()?.rendererReady?.();
    } catch {
      // ignore
    }
  }, []);

  const closeSettingsWindow = useCallback(async () => {
    const bridge = netcattyBridge.get();
    await bridge?.closeSettingsWindow?.();
  }, []);

  const openSettingsWindow = useCallback(async () => {
    const bridge = netcattyBridge.get();
    if (!bridge?.openSettingsWindow) return false;
    try {
      return await bridge.openSettingsWindow();
    } catch (error) {
      console.warn("Failed to open settings window", error);
      return false;
    }
  }, []);

  const minimize = useCallback(async () => {
    const bridge = netcattyBridge.get();
    await bridge?.windowMinimize?.();
  }, []);

  const maximize = useCallback(async () => {
    const bridge = netcattyBridge.get();
    return bridge?.windowMaximize?.();
  }, []);

  const close = useCallback(async () => {
    const bridge = netcattyBridge.get();
    await bridge?.windowClose?.();
  }, []);

  const isMaximized = useCallback(async () => {
    const bridge = netcattyBridge.get();
    return bridge?.windowIsMaximized?.();
  }, []);

  const isFullscreen = useCallback(async () => {
    const bridge = netcattyBridge.get();
    return bridge?.windowIsFullscreen?.() ?? false;
  }, []);

  const onFullscreenChanged = useCallback(subscribeWindowFullscreenChanged, []);

  const onWindowCommandCloseRequested = useCallback((cb: () => void) => {
    const bridge = netcattyBridge.get();
    return bridge?.onWindowCommandCloseRequested?.(cb) ?? (() => {});
  }, []);

  return {
    notifyRendererReady,
    closeSettingsWindow,
    openSettingsWindow,
    minimize,
    maximize,
    close,
    isMaximized,
    onMaximizeChanged,
    isFullscreen,
    onFullscreenChanged,
    onWindowCommandCloseRequested,
  };
};
