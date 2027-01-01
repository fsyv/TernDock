import { netcattyBridge } from '../services/netcattyBridge';

// WKWebView clamps repeated short timers to hundreds of milliseconds in the
// background, even with suspension disabled. Only send the delay to the native
// timer. Input and cancellation stay with the controller that owns the session.
export function scheduleRemoteInput(callback: () => void, ms: number): () => void {
  const nativeDelay = netcattyBridge.get()?.remoteDesktop?.delayInput;
  if (!nativeDelay || ms > 250) {
    const timer = setTimeout(callback, ms);
    return () => clearTimeout(timer);
  }

  let cancelled = false;
  const deliver = () => { if (!cancelled) callback(); };
  void nativeDelay(Math.max(1, Math.ceil(ms))).then(deliver, () => {
    if (!cancelled) setTimeout(deliver, ms);
  });
  return () => { cancelled = true; };
}

export function waitForRemoteInput(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0 || signal?.aborted) return Promise.resolve();
  return new Promise(resolve => {
    const finish = () => {
      cancel();
      signal?.removeEventListener('abort', finish);
      resolve();
    };
    const cancel = scheduleRemoteInput(finish, ms);
    signal?.addEventListener('abort', finish, { once: true });
  });
}
