// Adapted from Netcatty v1.2.4, #4831. The RDP display observer owns DPI changes.
function normalizeHotspot(value?: number): number {
  return Number.isFinite(value) ? Math.round(value!) : 0;
}

function formatCursorCss(cursorData: string, hotspotX?: number, hotspotY?: number): string {
  const wrapped = cursorData.startsWith('url(') ? cursorData : `url("${cursorData}")`;
  return `${wrapped} ${normalizeHotspot(hotspotX)} ${normalizeHotspot(hotspotY)}, auto`;
}

/**
 * Computes CSS-pixel cursor dimensions and hotspot for HiDPI displays (dpr > 1)
 * so the pointer and its click position scale together.
 */
export function computeScaledRdpCursorMetrics(
  width: number,
  height: number,
  hotspotX: number | undefined,
  hotspotY: number | undefined,
  devicePixelRatio: number,
) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return null;
  }

  const baseWidth = Math.max(1, Math.round(width));
  const baseHeight = Math.max(1, Math.round(height));
  const dpr = Number.isFinite(devicePixelRatio) && devicePixelRatio > 0 ? devicePixelRatio : 1;
  const targetWidth = dpr > 1 ? Math.max(1, Math.floor(width / dpr)) : baseWidth;
  const targetHeight = dpr > 1 ? Math.max(1, Math.floor(height / dpr)) : baseHeight;
  if (targetWidth === baseWidth && targetHeight === baseHeight) {
    return {
      width: baseWidth,
      height: baseHeight,
      hotspotX: normalizeHotspot(hotspotX),
      hotspotY: normalizeHotspot(hotspotY),
      scaled: false,
    };
  }

  const rawHx = Number.isFinite(hotspotX) ? hotspotX! : 0;
  const rawHy = Number.isFinite(hotspotY) ? hotspotY! : 0;
  return {
    width: targetWidth,
    height: targetHeight,
    hotspotX: Math.max(0, Math.min(targetWidth - 1, Math.round(rawHx * (targetWidth / width)))),
    hotspotY: Math.max(0, Math.min(targetHeight - 1, Math.round(rawHy * (targetHeight / height)))),
    scaled: true,
  };
}

async function rescaleCursorCss(
  cursorData: string,
  hotspotX: number | undefined,
  hotspotY: number | undefined,
  dpr: number,
): Promise<string | null> {
  if (typeof Image === 'undefined' || typeof document === 'undefined') return null;

  try {
    // IronRDP may supply either a data URI or a CSS url(...) value.
    const source = /^url\(\s*(["']?)(.*?)\1\s*\)$/i.exec(cursorData)?.[2] ?? cursorData;
    if (!source.startsWith('data:image/') && !source.startsWith('blob:')) return null;
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const image = new Image();
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error('Failed to decode cursor image'));
      image.src = source;
    });

    const metrics = computeScaledRdpCursorMetrics(
      img.naturalWidth || img.width,
      img.naturalHeight || img.height,
      hotspotX,
      hotspotY,
      dpr,
    );
    if (!metrics) return null;
    if (!metrics.scaled) return formatCursorCss(cursorData, metrics.hotspotX, metrics.hotspotY);

    const canvas = document.createElement('canvas');
    canvas.width = metrics.width;
    canvas.height = metrics.height;
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;

    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(img, 0, 0, metrics.width, metrics.height);

    const scaledDataUrl = canvas.toDataURL('image/png');
    return scaledDataUrl.startsWith('data:image/')
      ? formatCursorCss(scaledDataUrl, metrics.hotspotX, metrics.hotspotY)
      : null;
  } catch {
    return null;
  }
}

type CursorImage = { data: string; x?: number; y?: number };

export function createRdpCursorStyleHandler(apply: (css: string) => void, initialDpr: number) {
  let dpr = initialDpr;
  let current: CursorImage | undefined;
  let disposed = false;

  const render = (cursor: CursorImage) => {
    const { data, x, y } = cursor;
    const scale = dpr;
    const original = formatCursorCss(data, x, y);
    if (scale <= 1) {
      apply(original);
      return;
    }
    void rescaleCursorCss(data, x, y, scale).then(css => {
      // A hidden cursor, a different shape, or a monitor change wins over a late decode.
      if (current === cursor && dpr === scale) apply(css ?? original);
    });
  };

  return {
    handleCursorStyle(kind: string, data?: string, x?: number, y?: number) {
      if (disposed) return;
      if (kind !== 'url' || !data) {
        current = undefined;
        apply(kind === 'hidden' ? 'none' : 'default');
        return;
      }
      if (current?.data === data && current.x === x && current.y === y) return;
      current = { data, x, y };
      render(current);
    },
    setDevicePixelRatio(next: number) {
      if (disposed || dpr === next) return;
      dpr = next;
      if (current) render(current);
    },
    dispose() {
      disposed = true;
      current = undefined;
    },
  };
}
