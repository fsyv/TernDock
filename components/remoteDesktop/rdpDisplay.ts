import { watchWindowDpr } from '../terminal/runtime/rendererDprWatch';
import type { RemoteDesktopDisplayMode, RemoteDesktopLocalDisplay } from './remoteDesktopHelpers';

type DesktopSize = { width: number; height: number };
type DisplayRequest = DesktopSize & { scaleFactor: number };
type Viewport = DesktopSize & { dpr: number };

// A secondary screen may be unplugged without any resize/DPR event on the
// primary. Only monitor continuously while "Match local displays" is active.
export function observeLocalDisplays(win: Window, matchLocal: boolean,
  read: () => Promise<RemoteDesktopLocalDisplay[]>, changed: (displays: RemoteDesktopLocalDisplay[]) => void,
) {
  let disposed = false;
  let timer: number | undefined;
  let revision = 0;
  let previous = '';
  const refresh = async () => {
    if (disposed || win.document.hidden) return;
    const request = ++revision;
    try {
      const displays = await read();
      if (disposed || request !== revision || !Array.isArray(displays) || !displays.length) return;
      // Virtual side-by-side mode follows the pane's current screen even
      // when all local displays remained plugged in and unchanged.
      const signature = JSON.stringify([win.devicePixelRatio, displays]);
      if (signature !== previous) {
        previous = signature;
        changed(displays);
      }
    } catch {
      // Keep the last usable topology during docking and transient IPC errors.
    } finally {
      if (matchLocal && !disposed && request === revision) timer = win.setTimeout(refresh, 3000);
    }
  };
  const schedule = () => {
    ++revision;
    if (timer !== undefined) win.clearTimeout(timer);
    timer = win.document.hidden ? undefined : win.setTimeout(refresh, 300);
  };
  win.addEventListener('focus', schedule);
  win.document.addEventListener('visibilitychange', schedule);
  // Screen change events are optional in embedded webviews.
  const screen: Screen & Partial<EventTarget> = win.screen;
  screen?.addEventListener?.('change', schedule);
  const stop = watchWindowDpr(win, schedule);
  void refresh();
  return () => {
    disposed = true;
    if (timer !== undefined) win.clearTimeout(timer);
    stop?.();
    screen?.removeEventListener?.('change', schedule);
    win.document.removeEventListener('visibilitychange', schedule);
    win.removeEventListener('focus', schedule);
  };
}

// The framebuffer is measured in physical pixels. Only use smooth fitting
// when the server actually sent a different size. Even a one-pixel stretch
// over the full width makes strokes land between pixels at fractional DPI.
export function rdpNativeCanvasSize(
  mode: RemoteDesktopDisplayMode,
  frame: DesktopSize,
  viewport: Viewport,
): DesktopSize | null {
  if (mode === 'stretch' || frame.width <= 0 || frame.height <= 0) return null;
  const dpr = Number.isFinite(viewport.dpr) && viewport.dpr > 0 ? viewport.dpr : 1;
  if (mode !== 'actual') {
    const extraX = Math.round(viewport.width * dpr) - frame.width;
    const extraY = Math.round(viewport.height * dpr) - frame.height;
    // Leave alignment padding at the edges. We request even dimensions,
    // but a server can round down further to an 8-pixel boundary.
    const padding = mode === 'dynamic' ? 7 : 1;
    if (extraX < 0 || extraY < 0 || extraX > padding || extraY > padding) return null;
  }
  return { width: frame.width / dpr, height: frame.height / dpr };
}

export function rdpDisplayScale(highDpi: boolean, devicePixelRatio: number) {
  const ratio = highDpi && Number.isFinite(devicePixelRatio) ? Math.min(5, Math.max(1, devicePixelRatio)) : 1;
  return { ratio, scaleFactor: Math.round(ratio * 100) };
}

function evenPixels(raw: number, limit = 8192) {
  const value = Math.min(limit, Math.max(200, Math.round(raw)));
  return value - (value % 2);
}

export function rdpDynamicSize(rect: DesktopSize, highDpi: boolean, devicePixelRatio: number): DisplayRequest | null {
  // WebView2 can shrink to an empty or tiny client area before visibilitychange.
  // Clamping that to 320 x 240 would resize the actual Windows desktop on minimize.
  if (!Number.isFinite(rect.width) || !Number.isFinite(rect.height) || rect.width < 320 || rect.height < 240) {
    return null;
  }
  // Keep the existing 4K bounds, but constrain both axes by the same
  // ratio. A 225% or 250% laptop can still fit inside those bounds.
  const { ratio } = rdpDisplayScale(highDpi, devicePixelRatio);
  const portrait = rect.height > rect.width;
  const maxWidth = portrait ? 2160 : 3840;
  const maxHeight = portrait ? 3840 : 2160;
  const effective = Math.min(ratio, maxWidth / rect.width, maxHeight / rect.height);
  return {
    width: evenPixels(rect.width * effective, maxWidth),
    height: evenPixels(rect.height * effective, maxHeight),
    scaleFactor: Math.max(100, Math.round(effective * 100)),
  };
}

export function rdpInitialSize(options: {
  viewport: DesktopSize | null;
  configured: DesktopSize;
  fixed: boolean;
  preset: DesktopSize | null;
  highDpi: boolean;
  devicePixelRatio: number;
}): DisplayRequest {
  const { viewport, configured, fixed, preset, highDpi, devicePixelRatio } = options;
  if (viewport && !fixed && !preset) {
    const target = rdpDynamicSize(viewport, highDpi, devicePixelRatio);
    if (target) return target;
  }
  // A session can start in the background. Configured dimensions are already
  // physical pixels, not a substitute CSS viewport to multiply by DPR again.
  const size = preset ?? configured;
  return {
    width: evenPixels(size.width || 1920),
    height: evenPixels(size.height || 1080),
    scaleFactor: rdpDisplayScale(highDpi && !fixed, devicePixelRatio).scaleFactor,
  };
}

/** Keep the negotiated desktop and the live framebuffer separate from requested dimensions. */
export function observeRdpDisplay(options: {
  container: HTMLElement;
  canvas: HTMLCanvasElement;
  initialSize: DesktopSize;
  initialScaleFactor: number;
  dynamicOptions: () => { highDpi: boolean } | null;
  onDesktopResize: (size: DesktopSize) => void;
  onViewportChange?: (viewport: Viewport) => void;
  resize: (request: DisplayRequest) => void;
}) {
  const { container, canvas } = options;
  const doc = canvas.ownerDocument;
  const win = doc.defaultView!;
  let confirmed = options.initialSize;
  let lastScale: number | undefined = options.initialScaleFactor;
  // A scale-only request has no framebuffer size change to acknowledge it.
  // Keep its pre-channel status even after the timeout or a focus refresh.
  let scaleBeforeReady: 'initial' | 'sent' | 'ready' = 'initial';
  let requested: DisplayRequest | undefined;
  let timer: number | undefined;
  // While the server deactivates/reactivates the desktop, a second display
  // request can interrupt the handshake with another Deactivate All PDU.
  // Keep just the newest viewport and wait for the actual framebuffer.
  let acknowledgement: number | undefined;
  let retryOnTimeout = false;
  const clearAcknowledgement = () => {
    retryOnTimeout = false;
    if (acknowledgement !== undefined) win.clearTimeout(acknowledgement);
    acknowledgement = undefined;
  };

  const resize = () => {
    timer = undefined;
    const dynamic = options.dynamicOptions();
    if (!dynamic || doc.hidden || !container.isConnected) return;
    const target = rdpDynamicSize(container.getBoundingClientRect(), dynamic.highDpi, win.devicePixelRatio);
    if (!target || acknowledgement !== undefined) return;
    if (
      target.scaleFactor === lastScale
      && target.width === canvas.width
      && target.height === canvas.height
    ) {
      requested = undefined;
      return;
    }
    // A server can choose a different resolution. Never loop on its own response.
    if (requested?.width === target.width && requested.height === target.height && requested.scaleFactor === target.scaleFactor) return;
    try {
      options.resize(target);
      requested = target;
      if (scaleBeforeReady === 'initial' && target.scaleFactor !== lastScale) scaleBeforeReady = 'sent';
      lastScale = target.scaleFactor;
      // Servers may ignore a request or change only the scale. Don't block
      // future layouts indefinitely or resend the same unsupported size.
      acknowledgement = win.setTimeout(() => {
        if (retryOnTimeout) {
          requested = undefined;
          lastScale = undefined;
        }
        retryOnTimeout = false;
        acknowledgement = undefined;
        schedule();
      }, 2500);
    } catch {
      // Display Control may not yet be available. Its capabilities event retries.
    }
  };

  const schedule = () => {
    if (timer !== undefined) win.clearTimeout(timer);
    timer = !doc.hidden && options.dynamicOptions() ? win.setTimeout(resize, 200) : undefined;
  };
  const refresh = () => {
    if (options.onViewportChange && !doc.hidden && container.isConnected) {
      const { width, height } = container.getBoundingClientRect();
      if (width > 0 && height > 0) {
        options.onViewportChange({ width, height, dpr: win.devicePixelRatio || 1 });
      }
    }
    if (acknowledgement === undefined) requested = undefined;
    schedule();
  };

  // The bundled IronRDP implements canvas_resized_callback as a no-op. It does
  // set both backing-store attributes on reactivation and EGFX ResetGraphics.
  // A ResizeObserver alone misses changes when the CSS rectangle stays fixed.
  const framebuffer = new win.MutationObserver(() => {
    const { width, height } = canvas;
    if (!width || !height || (confirmed.width === width && confirmed.height === height)) return;
    clearAcknowledgement();
    if (scaleBeforeReady === 'sent') scaleBeforeReady = 'initial';
    confirmed = { width, height };
    options.onDesktopResize(confirmed);
    // A late acknowledgement may land after the window has already been restored.
    schedule();
  });
  framebuffer.observe(canvas, { attributes: true, attributeFilter: ['width', 'height'] });
  const viewport = win.ResizeObserver ? new win.ResizeObserver(refresh) : undefined;
  viewport?.observe(container);
  // Moving between Retina and standard displays can change only the backing
  // scale. A CSS resize or focus event is not guaranteed on that transition.
  const stopWatchingScale = watchWindowDpr(win, refresh);
  win.addEventListener('resize', refresh);
  win.addEventListener('focus', refresh);
  doc.addEventListener('visibilitychange', refresh);
  refresh();
  return {
    refresh,
    controlReady() {
      // A request queued before Display Control was available may never
      // reach the server. Acknowledge a late frame first if one arrives.
      if (scaleBeforeReady === 'ready') {
        schedule();
        return;
      }
      if (acknowledgement !== undefined) retryOnTimeout = true;
      else if (scaleBeforeReady === 'sent') lastScale = undefined;
      scaleBeforeReady = 'ready';
      refresh();
    },
    dispose() {
      clearAcknowledgement();
      framebuffer.disconnect();
      viewport?.disconnect();
      stopWatchingScale?.();
      win.removeEventListener('resize', refresh);
      win.removeEventListener('focus', refresh);
      doc.removeEventListener('visibilitychange', refresh);
      if (timer !== undefined) win.clearTimeout(timer);
    },
  };
}
