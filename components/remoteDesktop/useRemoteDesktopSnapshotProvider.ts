import { useLayoutEffect } from 'react';
import type { MonitorVirtualRect } from '../../domain/remoteDesktop';
import {
  clearCapturedRemoteDesktopFramesForSession,
  registerRemoteDesktopSnapshotProvider,
  type RemoteDesktopSnapshotProvider,
} from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';

/** Each displayed region owns its pending captures and its cached frames. */
export function useRemoteDesktopSnapshotProvider(
  sessionId: string,
  captureFrame: RemoteDesktopSnapshotProvider,
  viewport: (MonitorVirtualRect & { id: number | 'all' }) | null,
  resetSelection: () => void,
) {
  const { id, left, top, width, height } = viewport ?? {};
  useLayoutEffect(() => {
    resetSelection();
    if (id === undefined) {
      clearCapturedRemoteDesktopFramesForSession(sessionId);
      return;
    }
    // The registry compares provider identity after awaiting a capture. Even
    // returning to the same monitor must give it a new identity before paint.
    return registerRemoteDesktopSnapshotProvider(sessionId, req => captureFrame(req));
  }, [sessionId, captureFrame, id, left, top, width, height, resetSelection]);
}
