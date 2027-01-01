import { useCallback, useLayoutEffect, useRef } from 'react';

// The toolbar starts a read on click, after the triggering key/pointer down.
// Watch only until the canvas gets the text. Returning focus from the toolbar
// is expected, so listen for window blur, not blur on individual controls.
export function useRemoteDesktopClipboardTyping() {
  const pending = useRef<AbortController | null>(null);
  const cancel = useCallback(() => {
    pending.current?.abort();
    pending.current = null;
  }, []);
  useLayoutEffect(() => cancel, [cancel]);

  const type = useCallback(async (
    read: () => Promise<string>,
    onText: (text: string) => void,
    onFailure: () => void,
  ) => {
    cancel();
    const request = new window.AbortController();
    pending.current = request;
    const { signal } = request;
    const capture = { capture: true, signal };
    window.addEventListener('blur', cancel, { signal });
    document.addEventListener('visibilitychange', cancel, { signal });
    window.addEventListener('pointerdown', cancel, capture);
    window.addEventListener('wheel', cancel, { ...capture, passive: true });
    window.addEventListener('keydown', event => {
      cancel();
      if (event.key === 'Escape' && !event.isComposing && event.keyCode !== 229) {
        event.preventDefault();
        event.stopPropagation();
      }
    }, capture);
    try {
      const text = await read();
      if (!signal.aborted && !document.hidden && document.hasFocus()) onText(text);
    } catch {
      if (!signal.aborted) onFailure();
    } finally {
      if (pending.current === request) cancel();
    }
  }, [cancel]);
  return { type, cancel, pending };
}
