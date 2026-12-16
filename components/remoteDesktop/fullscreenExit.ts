// The canvas cancels browser defaults when forwarding input. Reserve local
// fullscreen exits in capture phase, including the release after fullscreen ends.
export function bindFullscreenExit(
  target: Window,
  ownsFullscreen: () => boolean,
  escapeInUse: () => boolean,
  exit: () => void,
) {
  const held = new Set<string>();
  const onKey = (event: KeyboardEvent) => {
    const key = event.code || event.key;
    const down = event.type === 'keydown';
    if (!held.has(key)) {
      // IME cancellation can reach window capture before the canvas sees
      // the key. WebKit may clear isComposing before dispatching Escape.
      if (!down || !ownsFullscreen() || event.defaultPrevented || event.isComposing
        || event.keyCode === 229 || (event.target as HTMLElement | null)?.dataset?.composing === 'true'
        || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
        || (key !== 'F11' && key !== 'Escape')
        || (key === 'Escape' && escapeInUse())) return;
      held.add(key);
    }
    event.preventDefault();
    event.stopImmediatePropagation();
    if (!down) held.delete(key);
    else if (!event.repeat) exit();
  };
  const reset = () => held.clear();
  target.addEventListener('keydown', onKey, true);
  target.addEventListener('keyup', onKey, true);
  target.addEventListener('blur', reset);
  return () => {
    target.removeEventListener('keydown', onKey, true);
    target.removeEventListener('keyup', onKey, true);
    target.removeEventListener('blur', reset);
  };
}
