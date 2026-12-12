import { inBounds, validGeometry, type VncScreen, type VncViewport } from '../../domain/vncDisplays';

export function decodeVncScreens(value: unknown, width: number, height: number): VncScreen[] | null {
  if (!value || typeof value !== 'object') return null;
  const layout = value as { width?: unknown; height?: unknown; screens?: unknown };
  if (width !== layout.width || height !== layout.height) return null;
  return validGeometry(layout.screens, { width, height }) ? layout.screens : null;
}

function context(canvas: HTMLCanvasElement) {
  return canvas.getContext('2d', { alpha: false }) ?? canvas.getContext('2d');
}

function setSize(canvas: HTMLCanvasElement, width: number, height: number) {
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
}

// The DOM canvas always represents exactly what can be viewed, clicked,
// recorded or captured. Only cropped sessions need a second, full framebuffer
// to retain off-screen changes and CopyRect sources across monitor boundaries.
export class VncFramebuffer {
  private readonly output: CanvasRenderingContext2D | null;
  private backing: HTMLCanvasElement | null = null;
  private backingContext: CanvasRenderingContext2D | null = null;
  viewport: VncViewport;

  constructor(private readonly canvas: HTMLCanvasElement) {
    // A reconnect can reuse a canvas with identical dimensions. Discard the
    // previous session's pixels before any crop or capture of the new one.
    canvas.width = 0;
    this.output = context(canvas);
    this.viewport = { x: 0, y: 0, width: 0, height: 0 };
  }

  select(width: number, height: number, selection?: VncViewport | null) {
    const next = selection && inBounds(selection, width, height)
      ? selection : { x: 0, y: 0, width, height };
    const prev = this.viewport;
    const source = this.backing ?? this.canvas;
    const resized = width !== source.width || height !== source.height;
    if (!resized && prev.x === next.x && prev.y === next.y
      && prev.width === next.width && prev.height === next.height) return false;
    if (next.width !== width || next.height !== height) {
      if (!this.backing) {
        this.backing = this.canvas.ownerDocument.createElement('canvas');
        setSize(this.backing, width, height);
        this.backingContext = context(this.backing);
        if (!resized) this.backingContext?.drawImage(this.canvas, 0, 0);
      } else if (resized) {
        setSize(this.backing, width, height);
      }
      setSize(this.canvas, next.width, next.height);
      this.output?.drawImage(this.backing, next.x, next.y, next.width, next.height, 0, 0, next.width, next.height);
    } else {
      setSize(this.canvas, width, height);
      if (this.backing) {
        if (!resized) this.output?.drawImage(this.backing, 0, 0);
        else this.output?.clearRect(0, 0, width, height);
        this.dispose();
      }
    }
    this.viewport = { x: next.x, y: next.y, width: next.width, height: next.height };
    return true;
  }

  private intersects(x: number, y: number, width: number, height: number) {
    const v = this.viewport;
    return x < v.x + v.width && x + width > v.x && y < v.y + v.height && y + height > v.y;
  }

  // Replay dirty patches onto the visible canvas directly. This avoids a
  // full-frame canvas snapshot after each RAW strip or JPEG tile.
  raw(data: ImageData, x: number, y: number) {
    this.backingContext?.putImageData(data, x, y);
    if (!this.backing || this.intersects(x, y, data.width, data.height)) {
      this.output?.putImageData(data, x - this.viewport.x, y - this.viewport.y);
    }
  }

  jpeg(image: ImageBitmap, x: number, y: number, width: number, height: number) {
    this.backingContext?.drawImage(image, x, y, width, height);
    if (!this.backing || this.intersects(x, y, width, height)) {
      this.output?.drawImage(image, x - this.viewport.x, y - this.viewport.y, width, height);
    }
  }

  copy(srcX: number, srcY: number, x: number, y: number, width: number, height: number) {
    const source = this.backing ?? this.canvas;
    if (this.backing && this.intersects(x, y, width, height)) {
      // Copy from the unmodified source first, including for overlapping moves.
      this.output?.drawImage(source, srcX, srcY, width, height, x - this.viewport.x, y - this.viewport.y, width, height);
    }
    (this.backingContext ?? this.output)?.drawImage(source, srcX, srcY, width, height, x, y, width, height);
  }

  dispose() {
    if (this.backing) this.backing.width = 0;
    this.backing = null;
    this.backingContext = null;
  }
}
