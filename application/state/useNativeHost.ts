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
  const waiting = useRef<HostCommand | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const settle = useCallback(() => {
    waiting.current = null;
    window.clearTimeout(timer.current);
    setPending(undefined);
    setTimedOut(false);
  }, []);
  const send = useCallback(async (command: HostCommand) => {
    if (waiting.current) {
      // Withdraw just this offer or stop listening entirely, even if the
      // peer has left its confirmation page open.
      if (waiting.current.type !== 'approve'
        || (command.type !== 'disconnect' && command.type !== 'stopSharing')) return;
      window.clearTimeout(timer.current);
    }
    waiting.current = command;
    setPending(command.type);
    setView(previous => ({ ...previous, error: undefined, peerCancelled: false }));
    timer.current = window.setTimeout(() => {
      settle();
      setTimedOut(true);
    }, command.type === 'standby' || command.type === 'approve' || command.type === 'applications'
      || command.type === 'transfer' ? 90_000 : 12_000);
    try {
      await nativeHost.send(pluginId, command);
      if (waiting.current === command && command.type === 'transfer') settle();
      if (waiting.current === command && (command.type === 'approve' || command.type === 'deny')) {
        setView(previous => ({ ...previous, approval: undefined }));
      }
    } catch (error) {
      if (waiting.current !== command) return;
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
      if ((event.type !== 'discovery' && event.type !== 'transfer' && event.type !== 'applications' && event.type !== 'micOutput')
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
      window.clearTimeout(timer.current);
    };
  }, [pluginId, retry, send, settle]);

  const refresh = () => unavailable ? setRetry(n => n + 1) : void send({ type: 'status' });
  // Transfers can involve many chunks. A failure must reject immediately to
  // stop staging, and the host can pause or disconnect at any time.
  const transfer = useCallback((command: TransferRequest) => nativeHost.send(pluginId, command), [pluginId]);
  return { ...view, send, transfer, refresh, pending, timedOut };
}
