import { useLayoutEffect, useState, useSyncExternalStore } from 'react';
import { getAvailableRemoteDesktopProtocols } from '../../domain/remoteDesktop';
import { getAppSessionRuntime, getAppVaultRuntime, subscribeAppSessionRuntime, subscribeAppVaultRuntime } from './appRuntimeBridge';
import { activeTabStore } from './activeTabStore';

type PairState =
  | { phase: 'login'; returnToSession: () => void }
  | { phase: 'pending'; name: string; code: string }
  | { phase: 'paired' }
  | { phase: 'failed'; retry: () => void };

// Window-local only. Never put a pairing code in a saved host, session, tab title or event.
type Ticket = PairState & { tab: string; rdp: string };
const tickets = new Map<string, Ticket>();
const listeners = new Set<() => void>();
const notify = () => listeners.forEach(listener => listener());
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function matchingRdp(address: string) {
  const sessions = getAppSessionRuntime()?.sessions;
  if (!address || !sessions) return;
  const sameHost = (h: { hostname: string }) => h.hostname.trim().toLowerCase() === address.toLowerCase();
  const live = sessions.filter(s => s.protocol === 'rdp' && s.status !== 'disconnected' && sameHost(s));
  // Never guess between multiple remote desktops on the same address.
  if (live.length) {
    const [s] = live;
    if (live.length === 1 && s.status === 'connected' && !s.poppedOut && !s.workspaceId && !s.hiddenFromTabs)
      return s;
    return;
  }
  const saved = getAppVaultRuntime()?.hosts.filter(h =>
    sameHost(h) && getAvailableRemoteDesktopProtocols(h).includes('rdp'));
  return saved?.length === 1 ? saved[0] : undefined;
}

function subscribeHosts(listener: () => void) {
  const sessions = subscribeAppSessionRuntime(listener);
  const hosts = subscribeAppVaultRuntime(listener);
  return () => { sessions(); hosts(); };
}

export function usePairingHandoff(tab: string | undefined, address: string, pending: {
  name: string; code: string;
} | undefined, paired: boolean, retry: (() => void) | undefined) {
  const target = useSyncExternalStore(subscribeHosts,
    () => tab ? matchingRdp(address) : undefined, () => undefined);
  const rdp = target && 'status' in target ? target.id : undefined;
  useLayoutEffect(() => {
    if (!tab || !rdp || (!paired && !retry && !pending)) return;
    const state: PairState = paired ? { phase: 'paired' } : retry ? { phase: 'failed', retry }
      : { phase: 'pending', ...pending! };
    tickets.set(tab, { tab, rdp, ...state });
    notify();
    return () => {
      tickets.delete(tab);
      notify();
    };
  }, [tab, rdp, pending, paired, retry]);
  if (!target) return;
  return {
    connected: !!rdp,
    label: 'status' in target ? target.hostLabel : target.label,
    open() {
      const current = matchingRdp(address);
      if (!current || current.id !== target.id) return;
      if ('status' in current) activeTabStore.setActiveTabId(current.id);
      else getAppSessionRuntime()?.connectToHostRemoteDesktop(current, 'rdp');
    },
  };
}

/** Only an explicit user action opens the existing RDP provider. No login
 * information, keyboard input or pairing codes cross between the providers. */
export function useRdpLogin(tab: string | undefined, address: string, retry?: () => void) {
  const target = useSyncExternalStore(subscribeHosts,
    () => tab ? matchingRdp(address) : undefined, () => undefined);
  const [requested, setRequested] = useState<string>();
  const active = target && 'status' in target && requested === target.id;
  useLayoutEffect(() => {
    if (!tab || !requested || !active) return;
    const returnToSession = () => {
      // Recheck the exact handoff. Never switch a different tab, submit a
      // password or close RDP when the user returns to Remote.
      const ticket = tickets.get(tab);
      if (ticket?.phase !== 'login' || ticket.returnToSession !== returnToSession
        || matchingRdp(address)?.id !== requested) return;
      setRequested(undefined);
      activeTabStore.setActiveTabId(tab);
      retry?.();
    };
    tickets.set(tab, { phase: 'login', rdp: requested, tab, returnToSession });
    notify();
    return () => {
      tickets.delete(tab);
      notify();
    };
  }, [tab, requested, active, address, retry]);
  if (!target) return;
  return {
    connected: 'status' in target,
    label: 'status' in target ? target.hostLabel : target.label,
    open() {
      const current = matchingRdp(address);
      if (!current || target.id !== current.id) return;
      if ('status' in current) {
        setRequested(current.id);
        activeTabStore.setActiveTabId(current.id);
      } else setRequested(getAppSessionRuntime()?.connectToHostRemoteDesktop(current, 'rdp'));
    },
  };
}

export function useRdpPairing(rdp: string) {
  return useSyncExternalStore(subscribe, () => {
    const matches = Array.from(tickets.values()).filter(t => t.rdp === rdp);
    return matches.length === 1 ? matches[0] : undefined;
  }, () => undefined);
}
