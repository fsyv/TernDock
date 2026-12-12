import { sunshineInputSteps, type SunshineDesktopInput } from '../../domain/sunshineDesktopInput';
import { SUNSHINE_DESKTOP_PRIVACY_PREFIX } from '../config/storageKeys';
import { localStorageAdapter } from '../persistence/localStorageAdapter';
import {
  preemptRemoteDesktopControl,
  registerRemoteDesktopController,
} from '../remoteDesktop/remoteDesktopControlRegistry';
import {
  captureFrameFromCanvas,
  clearCapturedRemoteDesktopFramesForSession,
  isRemoteDesktopAiReadBlocked,
  registerRemoteDesktopSnapshotProvider,
  setRemoteDesktopAiReadBlocked,
} from '../remoteDesktop/remoteDesktopSnapshotRegistry';
import { sunshine } from './bridge';

export function forgetSunshinePrivacy(id: string) {
  try { localStorageAdapter.remove(SUNSHINE_DESKTOP_PRIVACY_PREFIX + id); } catch { /* closed profile */ }
}

export function setSunshinePrivacy(id: string, blocked: boolean) {
  setRemoteDesktopAiReadBlocked(id, blocked);
  if (blocked) clearCapturedRemoteDesktopFramesForSession(id);
  // Transferred sessions require an explicit unlocked marker. If storage is
  // full, removing a stale marker keeps the receiving WebView locked.
  try {
    if (localStorageAdapter.writeBoolean(SUNSHINE_DESKTOP_PRIVACY_PREFIX + id, blocked)) return;
  } catch { /* storage unavailable */ }
  forgetSunshinePrivacy(id);
}

export function restoreSunshinePrivacy(id: string, transferred: boolean) {
  // Only the live tab can transfer this lock to another WebView. The shell
  // forgets it on session close, not on a detach or reconnect.
  try {
    return isRemoteDesktopAiReadBlocked(id)
      || (localStorageAdapter.readBoolean(SUNSHINE_DESKTOP_PRIVACY_PREFIX + id) ?? transferred);
  } catch {
    return true;
  }
}

async function decodePng(png: string) {
  const decoder = Uint8Array as typeof Uint8Array & { fromBase64?: (value: string) => Uint8Array<ArrayBuffer> };
  let bytes: Uint8Array<ArrayBuffer>;
  if (decoder.fromBase64) bytes = decoder.fromBase64(png);
  else {
    const raw = atob(png);
    bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  }
  return createImageBitmap(new Blob([bytes], { type: 'image/png' }));
}

export function registerSunshineDesktop(sessionId: string, hostLabel: string, hostname: string,
  state: () => { width: number; height: number; viewOnly?: boolean }) {
  let attached = true;
  const snapshot = registerRemoteDesktopSnapshotProvider(sessionId, async options => {
    const response = await sunshine.desktopRequest(sessionId, 'snapshot');
    if (!response.ok || !response.png || !attached || isRemoteDesktopAiReadBlocked(sessionId)) return null;
    const bitmap = await decodePng(response.png);
    try {
      if (!attached || isRemoteDesktopAiReadBlocked(sessionId)) return null;
      return captureFrameFromCanvas(bitmap, { ...options, protocol: 'sunshine', hostLabel, hostname });
    } finally {
      bitmap.close();
    }
  });

  // Never let a late release from a cancelled drag interrupt the next run.
  let queue = Promise.resolve();
  const send = (event?: SunshineDesktopInput, signal?: AbortSignal) => {
    const task = queue.then(async () => {
      if (event && (!attached || signal?.aborted || state().viewOnly || isRemoteDesktopAiReadBlocked(sessionId))) {
        throw new Error('Sunshine input interrupted.');
      }
      const result = await sunshine.desktopRequest(sessionId, event ? 'input' : 'release', event);
      if (!result.ok) throw new Error('Sunshine input was not accepted.');
    });
    queue = task.catch(() => {});
    return task;
  };
  const unregister = registerRemoteDesktopController(sessionId, {
    getState: () => {
      const { width, height, viewOnly = false } = state();
      return { connected: attached, viewOnly, protocol: 'sunshine', hostLabel, hostname,
        desktopWidth: width, desktopHeight: height };
    },
    releaseAllInputs: () => { void send(); },
    performAction: async (action, options) => {
      for (const step of sunshineInputSteps(action)) {
        if (!attached || options?.signal?.aborted) return;
        if (step.type === 'wait') await new Promise(resolve => setTimeout(resolve, step.ms));
        else await send(step, options?.signal);
      }
    },
  });
  const unsubscribe = sunshine.subscribe(sessionId, event => {
    if (event.type === 'desktopPreempt') preemptRemoteDesktopControl(sessionId, 'pointer');
  });
  return () => {
    attached = false;
    unsubscribe();
    unregister();
    snapshot();
    clearCapturedRemoteDesktopFramesForSession(sessionId);
  };
}
