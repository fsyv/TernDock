import { useLayoutEffect, useRef } from 'react';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { watchWindowDpr } from '../terminal/runtime/rendererDprWatch';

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

// The video is a native view above the WebView. Keep transparent corners
// showing video, including when the menu extends outside the video bounds.
function overlayBounds(box: DOMRect, style: CSSStyleDeclaration) {
  const bounds = physicalBounds(box);
  const corners = [style.borderTopLeftRadius, style.borderTopRightRadius,
    style.borderBottomRightRadius, style.borderBottomLeftRadius];
  // Sunshine surfaces use circular, uniform CSS radii. Preserve rectangular
  // clipping for unrelated overlays with mixed corners or percentage values.
  const value = corners[0];
  if (!value?.endsWith('px') || !corners.every(corner => corner === value)) return bounds;
  const radius = Math.min(Math.round(parseFloat(value) * (window.devicePixelRatio || 1)),
    Math.floor(Math.min(bounds.width, bounds.height) / 2));
  return radius > 0 ? { ...bounds, radius } : bounds;
}

interface LayoutOptions {
  sessionId: string;
  visible: boolean;
  focused: boolean;
  fullscreen: boolean;
  onError: (message: string) => void;
  releaseInput?: { current: (() => void) | null };
  afterFocus?: { current: (() => void) | null };
}

export function useSunshineLayout({ sessionId, visible, focused, fullscreen, onError, afterFocus, releaseInput }: LayoutOptions) {
  const surface = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const target = surface.current;
    // A toolbar panel removes input focus. Consume an explicit action only
    // on the very next layout, never after returning from another tab.
    let action = afterFocus?.current;
    if (afterFocus) afterFocus.current = null;
    const webInput = usesSunshineWebInput();
    const cancelAction = () => {
      action = null;
      if (afterFocus) afterFocus.current = null;
    };
    if (!target) return;
    let frame = 0;
    let previous = '';
    let revision = 0;
    let disposed = false;
    const tracked = new Set<Element>();
    const schedule = () => {
      if (!disposed && !frame) frame = requestAnimationFrame(() => update());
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
      let blocked = !!document.querySelector(
        '[data-sunshine-select][role="listbox"]:not([data-state="closed"]), [data-sunshine-display-menu][data-state="open"]',
      );
      for (const node of overlays) {
        if (node.contains(target) || node.closest('[hidden], [inert], [data-state="closed"]')) continue;
        // Popper's wrapper can differ from the painted menu by a CSS offset.
        const box = node.getBoundingClientRect();
        if (box.width <= 0 || box.height <= 0 || box.right <= rect.x || box.bottom <= rect.y
          || box.left >= rect.right || box.top >= rect.bottom) continue;
        const style = getComputedStyle(node);
        if (style.visibility === 'hidden' || style.display === 'none' || style.opacity === '0') continue;
        cutouts.push(overlayBounds(box, style));
        if (!node.hasAttribute('data-sunshine-overlay')) blocked = true;
      }
      const layout = {
        ...physicalBounds(rect), visible: active, focused: active && focused && !blocked, cutouts,
      };
      // Resize can replace a pending layout. Losing focus cancels any
      // deferred shortcut or paste, even if focus returns before the reply.
      if (!layout.focused) {
        action = null;
        // The player releases controls even for menus that don't move DOM focus.
        // Clear the WebKit owner's cursor and held inputs in the same update.
        releaseInput?.current?.();
      }
      const next = JSON.stringify(layout);
      if (next !== previous) {
        previous = next;
        const request = ++revision;
        void sunshine.layout(sessionId, layout).then(() => {
          if (disposed || request !== revision || !action) return;
          const run = action;
          action = null;
          if (target?.isConnected && !document.hidden && !target.closest('[inert]')
            && (!webInput || document.hasFocus())) run();
        }).catch(reason => {
          if (disposed || request !== revision) return;
          action = null;
          if (active) onError(String(reason));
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
      attributeFilter: ['style', 'hidden', 'inert', 'data-state', 'data-composing', 'aria-modal', 'data-native-view-occluder'],
    });
    // A minimized WebView may not deliver another animation frame until
    // restored. Release local focus immediately while the decoder stays live.
    const visibilityChanged = () => {
      if (frame) cancelAnimationFrame(frame);
      update();
    };
    // WebKit can reactivate a window before delivering the next resize or
    // animation frame. Remeasure now, still respecting every occlusion guard.
    // Do not reissue an unchanged layout or a cancelled focus action.
    window.addEventListener('focus', visibilityChanged);
    // Switching apps can leave the window visible. A pending menu action
    // belongs to this focus interval, even if focus returns before the reply.
    if (webInput) window.addEventListener('blur', cancelAction);
    window.addEventListener('pageshow', visibilityChanged);
    // Moving the same logical window between screens can leave the CSS box
    // untouched. Recompute the video, input and menu masks in one IPC update.
    const stopWatchingScale = watchWindowDpr(window, visibilityChanged);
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
      stopWatchingScale?.();
      document.removeEventListener('scroll', schedule, true);
      document.removeEventListener('visibilitychange', visibilityChanged);
      document.removeEventListener('transitionend', schedule, true);
      document.removeEventListener('animationend', schedule, true);
      window.removeEventListener('resize', schedule);
      window.removeEventListener('focus', visibilityChanged);
      if (webInput) window.removeEventListener('blur', cancelAction);
      window.removeEventListener('pageshow', visibilityChanged);
    };
  }, [sessionId, visible, focused, fullscreen, onError, afterFocus, releaseInput]);

  useLayoutEffect(() => () => {
    void sunshine.layout(sessionId, {
      visible: false, focused: false, x: 0, y: 0, width: 0, height: 0,
    }).catch(() => {});
  }, [sessionId]);

  return surface;
}
