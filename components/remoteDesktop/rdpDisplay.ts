import { watchDevicePixelRatio } from '../terminal/runtime/rendererDprWatch';

type DesktopSize = { width: number; height: number };
type DisplayRequest = DesktopSize & { scaleFactor: number };

export function rdpDisplayScale(highDpi: boolean, devicePixelRatio: number) {
  const ratio = highDpi ? Math.min(2, Math.max(1, devicePixelRatio || 1)) : 1;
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
  const { ratio, scaleFactor } = rdpDisplayScale(highDpi, devicePixelRatio);
  return {
    width: evenPixels(rect.width * ratio, 3840),
    height: evenPixels(rect.height * ratio, 2160),
    scaleFactor,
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
  resize: (request: DisplayRequest) => void;
}) {
  const { container, canvas } = options;
  const doc = canvas.ownerDocument;
  const win = doc.defaultView!;
  let confirmed = options.initialSize;
  let lastScale = options.initialScaleFactor;
  let requested: DisplayRequest | undefined;
  let timer: number | undefined;

  const resize = () => {
    timer = undefined;
    const dynamic = options.dynamicOptions();
    if (!dynamic || doc.hidden || !container.isConnected) return;
    const target = rdpDynamicSize(container.getBoundingClientRect(), dynamic.highDpi, win.devicePixelRatio);
    if (!target) return;
    if (
      target.scaleFactor === lastScale
      && Math.abs(target.width - canvas.width) <= 8
      && Math.abs(target.height - canvas.height) <= 8
    ) {
      requested = undefined;
      return;
    }
    // A server can choose a different resolution. Never loop on its own response.
    if (requested?.width === target.width && requested.height === target.height && requested.scaleFactor === target.scaleFactor) return;
    try {
      options.resize(target);
      requested = target;
      lastScale = target.scaleFactor;
    } catch {
      // Display Control may not yet be available. Its capabilities event retries.
    }
  };

  const schedule = () => {
    if (timer !== undefined) win.clearTimeout(timer);
    timer = !doc.hidden && options.dynamicOptions() ? win.setTimeout(resize, 200) : undefined;
  };
  const refresh = () => {
    requested = undefined;
    schedule();
  };

  // The bundled IronRDP implements canvas_resized_callback as a no-op. It does
  // set both backing-store attributes on reactivation and EGFX ResetGraphics.
  // A ResizeObserver alone misses changes when the CSS rectangle stays fixed.
  const framebuffer = new win.MutationObserver(() => {
    const { width, height } = canvas;
    if (!width || !height || (confirmed.width === width && confirmed.height === height)) return;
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
  const stopWatchingScale = typeof win.matchMedia === 'function'
    ? watchDevicePixelRatio({
        getDevicePixelRatio: () => win.devicePixelRatio,
        matchMedia: (query) => win.matchMedia(query),
        onChange: refresh,
      })
    : undefined;
  win.addEventListener('resize', refresh);
  win.addEventListener('focus', refresh);
  doc.addEventListener('visibilitychange', refresh);
  refresh();
  return {
    refresh,
    dispose() {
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
