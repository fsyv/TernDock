export interface NavigatorKeyboardLike {
  lock?: (keyCodes?: string[]) => Promise<void>;
  unlock?: () => void;
}

export const REMOTE_DESKTOP_FULLSCREEN_LOCKED_KEYS = ['Escape'] as const;

// One browser keyboard can outlive several panes. A late resolution for a
// released owner must not unlock a newer pane's request.
const owners = new WeakMap<NavigatorKeyboardLike, object>();

/**
 * Lock Escape while a remote desktop pane owns HTML5 fullscreen so a normal
 * Escape keypress is forwarded to the remote host instead of exiting fullscreen.
 * Chromium still preserves press-and-hold Escape as a browser-level safety exit,
 * and the toolbar provides an explicit Exit Fullscreen control.
 *
 * Returns a cleanup callback that unlocks the keyboard, including when the
 * asynchronous lock() call settles after fullscreen has already ended.
 */
export function acquireFullscreenEscapeLock(
  keyboard: NavigatorKeyboardLike | null | undefined,
): () => void {
  if (!keyboard || typeof keyboard.lock !== 'function') {
    return () => {};
  }

  const owner = {};
  owners.set(keyboard, owner);
  let released = false;
  const unlock = () => {
    if (owners.get(keyboard) !== owner || typeof keyboard.unlock !== 'function') return;
    try {
      keyboard.unlock();
    } catch {
      // Ignore unlock errors during teardown or non-fullscreen transitions
    }
  };

  try {
    const lockPromise = keyboard.lock([...REMOTE_DESKTOP_FULLSCREEN_LOCKED_KEYS]);
    void Promise.resolve(lockPromise)
      .then(() => {
        if (released) {
          unlock();
        }
      })
      .catch(() => {
        // Keyboard Lock may be unsupported or rejected if fullscreen already exited
      });
  } catch {
    // Ignore synchronous errors from stubbed/unsupported navigator.keyboard implementations
  }

  return () => {
    if (released) return;
    released = true;
    unlock();
  };
}
