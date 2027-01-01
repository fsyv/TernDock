import { useCallback, useEffect, useRef, useState } from 'react';
import { nativeHost } from '../../infrastructure/services/nativeHost';
import { hostEvent, type HostCommand, type HostView } from '../../domain/nativeHost';
import type { TransferRequest } from '../../domain/nativeWorkspace';

type PendingRequest = { type: HostCommand['type']; steamId?: string; reading: boolean };

export function useNativeHost(pluginId: string, onOpen?: () => void) {
  const openHost = useRef(onOpen);
  useEffect(() => { openHost.current = onOpen; }, [onOpen]);
  const [view, setView] = useState<HostView>({});
  const [pending, setPending] = useState<PendingRequest>();
  const [retry, setRetry] = useState(0);
  const [unavailable, setUnavailable] = useState(false);
  const [timedOut, setTimedOut] = useState(false);
  const waiting = useRef<PendingRequest | null>(null);
  const missedStatus = useRef(false);
  const statusRetry = useRef<number | undefined>(undefined);
  const timer = useRef<number | undefined>(undefined);
  const settle = useCallback(() => {
    waiting.current = null;
    missedStatus.current = false;
    window.clearTimeout(statusRetry.current);
    window.clearTimeout(timer.current);
    setPending(undefined);
    setTimedOut(false);
  }, []);
  const send = useCallback(async (command: HostCommand) => {
    // Never drop cancellation behind an unrelated settings reply. The Host
    // checks the live connection and the exact pending request ID again.
    if (command.type === 'power') return nativeHost.send(pluginId, command);
    if (waiting.current) {
      // A slow list refresh must never prevent a user from pausing or ending sharing.
      const current = waiting.current;
      const stop = command.type === 'disconnect' || command.type === 'stopSharing';
      const pause = command.type === 'pause' && command.paused;
      if (!(stop && (current.type === 'approve' || current.reading || current.steamId))
        && !(pause && current.reading)) return;
      window.clearTimeout(statusRetry.current);
      window.clearTimeout(timer.current);
    }
    // Keep the request identity, not the form contents or access password.
    const request = {
      type: command.type,
      reading: command.type === 'status' || (command.type === 'applications' && command.action === 'read'),
      steamId: command.type === 'applications' && command.action === 'steamGames' ? command.id : undefined,
    };
    waiting.current = request;
    missedStatus.current = false;
    setTimedOut(false);
    setPending(request);
    setView(previous => ({
      ...previous, error: undefined, peerCancelled: false,
      applications: command.type === 'applications' && previous.applications?.error
        ? { ...previous.applications, error: undefined } : previous.applications,
    }));
    timer.current = window.setTimeout(() => {
      if (waiting.current !== request) return;
      settle();
      missedStatus.current = request.type === 'status';
      setTimedOut(true);
    }, command.type === 'standby' || command.type === 'approve' || (command.type === 'applications' && !request.reading && !request.steamId)
      || command.type === 'transfer' ? 90_000 : 12_000);
    try {
      await nativeHost.send(pluginId, command);
      if (waiting.current !== request) return;
      if (command.type === 'status') {
        // A freshly started Host may be ready before the first state reaches
        // this window. Retry only the read, once within the original deadline.
        statusRetry.current = window.setTimeout(() => {
          if (waiting.current !== request) return;
          void nativeHost.send(pluginId, { type: 'status' }).catch(() => {
            // The original reply may still arrive before the timeout.
          });
        }, 5_000);
      }
      if (command.type === 'transfer') settle();
      if (command.type === 'approve' || command.type === 'deny') {
        setView(previous => ({ ...previous, approval: undefined }));
      }
    } catch (error) {
      if (waiting.current !== request) return;
      settle();
      setView(previous => ({ ...previous, error: error instanceof Error ? error.message : String(error) }));
    }
  }, [pluginId, settle]);

  useEffect(() => {
    let disposed = false;
    let unsubscribe: (() => void) | undefined;
    setUnavailable(false);
    // After a sleep or a network change retry a lost status read once.
    // Never replay a grant, install, or other user action.
    const resume = () => {
      if (missedStatus.current && !waiting.current && !document.hidden) void send({ type: 'status' });
    };
    void nativeHost.subscribe(pluginId, event => {
      if (disposed) return;
      if (event.type === 'openSettings') {
        openHost.current?.();
        return;
      }
      // Connection status and pause events never acknowledge a Steam permission change.
      const statusWhileSaving = waiting.current?.steamId
        && (event.type === 'state' || event.type === 'sharing' || event.type === 'pause');
      const unrelatedPause = event.type === 'pause' && (waiting.current?.type === 'status' || missedStatus.current);
      if (!statusWhileSaving && !unrelatedPause && ((event.type !== 'discovery' && event.type !== 'transfer' && event.type !== 'applications' && event.type !== 'micOutput' && event.type !== 'power')
        || event.type === waiting.current?.type)) settle();
      setView(previous => hostEvent(previous, event));
    }).then(stop => {
      if (disposed) { stop(); return; }
      unsubscribe = stop;
      document.addEventListener('visibilitychange', resume);
      window.addEventListener('online', resume);
      window.addEventListener('focus', resume);
      void send({ type: 'status' });
    }).catch(error => {
      if (disposed) return;
      setUnavailable(true);
      setView({ error: error instanceof Error ? error.message : String(error) });
    });
    return () => {
      disposed = true;
      document.removeEventListener('visibilitychange', resume);
      window.removeEventListener('online', resume);
      window.removeEventListener('focus', resume);
      unsubscribe?.();
      waiting.current = null;
      missedStatus.current = false;
      window.clearTimeout(statusRetry.current);
      window.clearTimeout(timer.current);
    };
  }, [pluginId, retry, send, settle]);

  const refresh = () => unavailable ? setRetry(n => n + 1) : void send({ type: 'status' });
  // Transfers can involve many chunks. A failure must reject immediately to
  // stop staging, and the host can pause or disconnect at any time.
  const transfer = useCallback((command: TransferRequest) => nativeHost.send(pluginId, command), [pluginId]);
  return { ...view, send, transfer, refresh, pending: pending?.type, reading: pending?.reading, savingSteamGames: pending?.steamId, timedOut };
}
