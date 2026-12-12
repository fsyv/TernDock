import { useLayoutEffect, useRef } from 'react';
import { sunshine } from '../../infrastructure/sunshine/bridge';

const overlaySelector = [
  '[data-sunshine-overlay]', '[data-native-view-occluder]', '[role="dialog"]',
  '[role="alertdialog"]', '[role="menu"][data-state="open"]', '[data-radix-popper-content-wrapper] > *',
].join(', ');

function physicalBounds(rect: DOMRect) {
  const scale = window.devicePixelRatio || 1;
  const x = Math.round(rect.left * scale);
  const y = Math.round(rect.top * scale);
  return {
    x, y,
    width: Math.round(rect.right * scale) - x,
    height: Math.round(rect.bottom * scale) - y,
  };
}

interface LayoutOptions {
  sessionId: string;
  visible: boolean;
  focused: boolean;
  fullscreen: boolean;
  onError: (message: string) => void;
}

export function useSunshineLayout({ sessionId, visible, focused, fullscreen, onError }: LayoutOptions) {
  const surface = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const target = surface.current;
    if (!target) return;
    let frame = 0;
    let previous = '';
    let disposed = false;
    const tracked = new Set<Element>();
    const schedule = () => {
      if (!disposed && !frame) frame = requestAnimationFrame(update);
    };
    const observer = new ResizeObserver(schedule);
    function update() {
      frame = 0;
      if (disposed || !target?.isConnected) return;
      const rect = target.getBoundingClientRect();
      const active = visible && !document.hidden && !target.closest('[inert]')
        && !document.querySelector('[data-app-lock-overlay], [aria-modal="true"], [role="alertdialog"], [role="dialog"][data-state="open"]')
        && rect.width > 0 && rect.height > 0;
      const overlays = active ? Array.from(document.querySelectorAll(overlaySelector)) : [];
      const cutouts = [];
      // A select can own keyboard navigation before Popper has measured
      // its portal, or when the list fits entirely above the video.
      let blocked = !!document.querySelector('[data-sunshine-select][role="listbox"]:not([data-state="closed"])');
      for (const node of overlays) {
        if (node.contains(target) || node.closest('[hidden], [inert], [data-state="closed"]')) continue;
        // The list itself scales during its opening animation. Its positioned
        // wrapper already has the final size needed for the native cutout.
        const bounds = node.matches('[data-sunshine-select]')
          ? node.closest('[data-radix-popper-content-wrapper]') ?? node : node;
        const box = bounds.getBoundingClientRect();
        if (box.width <= 0 || box.height <= 0 || box.right <= rect.x || box.bottom <= rect.y
          || box.left >= rect.right || box.top >= rect.bottom || getComputedStyle(node).visibility === 'hidden') continue;
        cutouts.push(physicalBounds(box));
        if (!node.hasAttribute('data-sunshine-overlay')) blocked = true;
      }
      const layout = {
        ...physicalBounds(rect), visible: active, focused: active && focused && !blocked, cutouts,
      };
      const next = JSON.stringify(layout);
      if (next !== previous) {
        previous = next;
        void sunshine.layout(sessionId, layout).catch(reason => {
          if (!disposed && previous === next && active) onError(String(reason));
        });
      }
      if (!visible) return;
      const targets = new Set<Element>(overlays);
      for (let node: Element | null = target; node; node = node.parentElement) targets.add(node);
      for (const node of tracked) {
        if (!targets.has(node)) {
          observer.unobserve(node);
          tracked.delete(node);
        }
      }
      for (const node of targets) {
        if (tracked.has(node)) continue;
        tracked.add(node);
        observer.observe(node);
      }
    }
    update();
    if (!visible) return () => { disposed = true; };
    const mutations = new MutationObserver(schedule);
    mutations.observe(document.documentElement, {
      subtree: true, childList: true, attributes: true,
      attributeFilter: ['style', 'hidden', 'inert', 'data-state', 'aria-modal', 'data-native-view-occluder'],
    });
    // A minimized WebView may not deliver another animation frame until
    // restored. Release local focus immediately while the decoder stays live.
    const visibilityChanged = () => {
      if (frame) cancelAnimationFrame(frame);
      update();
    };
    document.addEventListener('scroll', schedule, true);
    document.addEventListener('visibilitychange', visibilityChanged);
    document.addEventListener('transitionend', schedule, true);
    document.addEventListener('animationend', schedule, true);
    window.addEventListener('resize', schedule);
    return () => {
      disposed = true;
      if (frame) cancelAnimationFrame(frame);
      observer.disconnect();
      mutations.disconnect();
      document.removeEventListener('scroll', schedule, true);
      document.removeEventListener('visibilitychange', visibilityChanged);
      document.removeEventListener('transitionend', schedule, true);
      document.removeEventListener('animationend', schedule, true);
      window.removeEventListener('resize', schedule);
    };
  }, [sessionId, visible, focused, fullscreen, onError]);

  useLayoutEffect(() => () => {
    void sunshine.layout(sessionId, {
      visible: false, focused: false, x: 0, y: 0, width: 0, height: 0,
    }).catch(() => {});
  }, [sessionId]);

  return surface;
}
