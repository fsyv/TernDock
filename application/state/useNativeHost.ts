import { useCallback, useEffect, useRef, useState } from 'react';
import { nativeHost } from '../../infrastructure/services/nativeHost';
import { hostEvent, type HostCommand, type HostView } from '../../domain/nativeHost';
import type { TransferRequest } from '../../domain/nativeWorkspace';

export function useNativeHost(pluginId: string) {
  const [view, setView] = useState<HostView>({});
  const [pending, setPending] = useState<HostCommand['type']>();
  const [retry, setRetry] = useState(0);
  const [unavailable, setUnavailable] = useState(false);
  const [timedOut, setTimedOut] = useState(false);
  const waiting = useRef<Pick<HostCommand, 'type'> | null>(null);
  const statusRetry = useRef<number | undefined>(undefined);
  const timer = useRef<number | undefined>(undefined);
  const settle = useCallback(() => {
    waiting.current = null;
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
      // Withdraw just this offer or stop listening entirely, even if the
      // peer has left its confirmation page open.
      if (waiting.current.type !== 'approve'
        || (command.type !== 'disconnect' && command.type !== 'stopSharing')) return;
      window.clearTimeout(timer.current);
    }
    // Keep the request identity, not the form contents or access password.
    const request = { type: command.type };
    waiting.current = request;
    setTimedOut(false);
    setPending(command.type);
    setView(previous => ({ ...previous, error: undefined, peerCancelled: false }));
    timer.current = window.setTimeout(() => {
      if (waiting.current !== request) return;
      settle();
      setTimedOut(true);
    }, command.type === 'standby' || command.type === 'approve' || command.type === 'applications'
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
    void nativeHost.subscribe(pluginId, event => {
      if (disposed) return;
      if ((event.type !== 'discovery' && event.type !== 'transfer' && event.type !== 'applications' && event.type !== 'micOutput' && event.type !== 'power')
        || event.type === waiting.current?.type) settle();
      setView(previous => hostEvent(previous, event));
    }).then(stop => {
      if (disposed) { stop(); return; }
      unsubscribe = stop;
      void send({ type: 'status' });
    }).catch(error => {
      if (disposed) return;
      setUnavailable(true);
      setView({ error: error instanceof Error ? error.message : String(error) });
    });
    return () => {
      disposed = true;
      unsubscribe?.();
      waiting.current = null;
      window.clearTimeout(statusRetry.current);
      window.clearTimeout(timer.current);
    };
  }, [pluginId, retry, send, settle]);

  const refresh = () => unavailable ? setRetry(n => n + 1) : void send({ type: 'status' });
  // Transfers can involve many chunks. A failure must reject immediately to
  // stop staging, and the host can pause or disconnect at any time.
  const transfer = useCallback((command: TransferRequest) => nativeHost.send(pluginId, command), [pluginId]);
  return { ...view, send, transfer, refresh, pending, timedOut };
}
