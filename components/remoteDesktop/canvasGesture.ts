import { useRef, type MouseEvent as ReactMouseEvent, type PointerEvent as ReactPointerEvent } from 'react';

// Keep the remainder of the opening click on the local side. The host list
// can unmount synchronously and a different element can receive the next
// press. Listen in the originating document, never across detached windows.
export function guardHostActivation(click: ReactMouseEvent) {
  if (click.button !== 0 || click.detail === 0) return; // Keyboard activation.
  const doc = click.currentTarget.ownerDocument;
  const win = doc.defaultView;
  if (!win) return;
  const { clientX, clientY, timeStamp } = click;
  const metrics = win.netcatty?.doubleClickMetrics;
  const cancel = new win.AbortController();
  const stop = () => cancel.abort();
  const options = { capture: true, signal: cancel.signal };
  const guard = (down: MouseEvent) => {
    if (down.button !== 0 || !(down.target instanceof win.HTMLCanvasElement)
      || !down.target.hasAttribute('data-desktop-input')) {
      stop();
      return;
    }
    // MouseEvent.detail follows the platform click group. WebView2 may
    // restart the count at 1 after the target changes, so also compare the
    // actual system double-click rectangle and interval on Windows.
    const samePoint = metrics && down.timeStamp >= timeStamp && down.timeStamp - timeStamp <= metrics[0]
      && Math.abs(down.clientX - clientX) * win.devicePixelRatio <= metrics[1] / 2
      && Math.abs(down.clientY - clientY) * win.devicePixelRatio <= metrics[2] / 2;
    if (samePoint || down.detail > 1) {
      down.preventDefault();
      down.stopPropagation();
    }
    if (down.type === 'mousedown') stop();
  };
  doc.addEventListener('pointerdown', guard, options);
  doc.addEventListener('mousedown', guard, options);
  doc.addEventListener('pointerup', stop, options);
  doc.addEventListener('pointercancel', stop, options);
  doc.addEventListener('keydown', stop, options);
  win.addEventListener('blur', stop, { signal: cancel.signal });
}

// Radix dismisses a portaled panel on document pointerdown. Let that event
// bubble, but keep its compatibility mousedown out of both protocol senders.
export function useCanvasGesture() {
  const dismissButton = useRef<number | null>(null);
  const toolbarOpen = (canvas: HTMLCanvasElement) =>
    !!canvas.ownerDocument.querySelector('[data-desktop-toolbar] [aria-expanded="true"]');
  const clear = () => { dismissButton.current = null; };
  return {
    'data-desktop-input': '',
    onPointerDownCapture(event: ReactPointerEvent<HTMLCanvasElement>) {
      clear();
      if (toolbarOpen(event.currentTarget)) {
        dismissButton.current = event.button;
        event.preventDefault();
      }
    },
    onPointerUpCapture: clear,
    onPointerCancelCapture: clear,
    onMouseDownCapture(event: ReactMouseEvent<HTMLCanvasElement>) {
      if (dismissButton.current === event.button || toolbarOpen(event.currentTarget)) {
        event.preventDefault();
        event.stopPropagation();
      }
    },
  };
}
