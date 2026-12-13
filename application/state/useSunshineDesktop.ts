import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import {
  getRemoteDesktopAiControlState, preemptRemoteDesktopControl, subscribeRemoteDesktopAiControlState,
} from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import {
  clearRemoteDesktopSessionState,
  subscribeRemoteDesktopAiReadBlocked, subscribeRemoteDesktopCaptureEvents,
} from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';
import {
  registerSunshineDesktop, restoreSunshinePrivacy, setSunshinePrivacy,
} from '../../infrastructure/sunshine/desktopController';

export function useSunshineDesktop(sessionId: string, playing: boolean, label: string, hostname: string,
  width: number, height: number, transferred: boolean, viewOnly = false) {
  const state = useRef({ width, height, viewOnly });
  const [blocked, setBlocked] = useState(() => restoreSunshinePrivacy(sessionId, transferred));
  const [controlling, setControlling] = useState(false);
  const [viewing, setViewing] = useState(false);
  const stop = useCallback(() => preemptRemoteDesktopControl(sessionId, 'stop-button'), [sessionId]);

  useLayoutEffect(() => {
    state.current = { width, height, viewOnly };
    if (viewOnly) preemptRemoteDesktopControl(sessionId, 'view-only');
  }, [sessionId, width, height, viewOnly]);

  useLayoutEffect(() => {
    const initial = restoreSunshinePrivacy(sessionId, transferred);
    setSunshinePrivacy(sessionId, initial);
    setBlocked(initial);
    const unsubscribe = subscribeRemoteDesktopAiReadBlocked(sessionId, setBlocked);
    return () => {
      unsubscribe();
      clearRemoteDesktopSessionState(sessionId);
    };
  }, [sessionId, transferred]);

  useLayoutEffect(() => {
    setViewing(false);
    if (!playing) {
      setControlling(false);
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    const dispose = registerSunshineDesktop(sessionId, label, hostname, () => state.current);
    setControlling(getRemoteDesktopAiControlState(sessionId).aiControlling);
    const control = subscribeRemoteDesktopAiControlState(sessionId, state => setControlling(state.aiControlling));
    const capture = subscribeRemoteDesktopCaptureEvents(sessionId, event => {
      if (event.source !== 'ai-tool') return;
      clearTimeout(timer);
      setViewing(true);
      timer = setTimeout(() => setViewing(false), 2000);
    });
    return () => {
      clearTimeout(timer);
      control();
      capture();
      dispose();
    };
  }, [sessionId, playing, label, hostname, width, height]);

  return { blocked, controlling, viewing, stop, toggle: () => setSunshinePrivacy(sessionId, !blocked) };
}
