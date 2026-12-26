import { useLayoutEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { isPrivateLanAddress } from '../../domain/nativeDesktop';
import type { Host } from '../../domain/models';
import { builtins } from '../../domain/protocols/builtins';
import { buildStandaloneRdpHost, getAvailableRemoteDesktopProtocols, getHostProtocolPort } from '../../domain/remoteDesktop';
import { getAppHandlers } from '../app/appHandlersBridge';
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

function rdpMatches(address: string, sessions = getAppSessionRuntime()?.sessions, hosts = getAppVaultRuntime()?.hosts) {
  if (!address || !sessions) return;
  const sameHost = (h: { hostname: string }) => h.hostname.trim().toLowerCase() === address.toLowerCase();
  const live = sessions.filter(s => s.protocol === 'rdp' && s.status !== 'disconnected' && sameHost(s));
  // Never guess between multiple remote desktops on the same address.
  const session = live.length ? live[0] : undefined;
  if (session && (live.length > 1 || session.status !== 'connected' || session.poppedOut
    || session.workspaceId || session.hiddenFromTabs)) return;
  const saved = hosts?.filter(h => sameHost(h) && getAvailableRemoteDesktopProtocols(h).includes('rdp')) ?? [];
  return { session, saved };
}

function matchingRdp(address: string) {
  const match = rdpMatches(address);
  return match?.session ?? (match?.saved.length === 1 ? match.saved[0] : undefined);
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

function isDesktop(config: Host['rdpConfig']) {
  return !config?.remoteApplicationMode && !config?.loadBalanceInfo && !config?.alternateShell;
}

type LoginRequest = { tab: string; key: string; rdp: string; temporaryId?: string; returned?: boolean };

// A temporary tab is eligible only for the exact handoff that opened it.
function loginTargets(address: string, request?: LoginRequest,
  sessions = getAppSessionRuntime()?.sessions, hosts = getAppVaultRuntime()?.hosts) {
  if (!isPrivateLanAddress(address)) return [];
  const match = rdpMatches(address.trim(), sessions, hosts);
  if (!match || !isDesktop(match.session?.rdpConfig)) return [];
  const { session, saved } = match;
  const temporaryId = session && request?.rdp === session.id ? request.temporaryId : undefined;
  if (session && (temporaryId ? !session.ephemeralHost || session.hostId !== temporaryId : session.ephemeralHost)) return [];
  if (session?.remoteDesktopCompanion && session.rdpConfig?.tunnelViaHostSsh !== false) return [];
  const choices = saved.flatMap(savedHost => {
    // The SSH endpoint can match while the tunnel or broker leads to another machine.
    if (savedHost.ephemeral || builtins.rdp.choice.viaSsh(savedHost) || !isDesktop(savedHost.rdpConfig)) return [];
    const port = getHostProtocolPort(savedHost, 'rdp');
    const key = JSON.stringify([address, savedHost.id, port]);
    if (session && (session.port !== port || (temporaryId ? request?.key !== key : session.hostId !== savedHost.id))) return [];
    const label = savedHost.label.trim() || savedHost.hostname;
    return [{ label, port, key, rdp: session?.id, temporaryId }];
  });
  // Only show ports to disambiguate duplicate names. Never pick between identical entries.
  return choices.flatMap(choice => {
    const sameName = choices.filter(other => other.label === choice.label);
    if (sameName.length === 1) return [choice];
    if (sameName.some(other => other !== choice && other.port === choice.port)) return [];
    return [{ ...choice, label: `${choice.label} · ${choice.port}` }];
  });
}

/** Only an explicit user action opens the existing RDP provider. No login
 * information, keyboard input or pairing codes cross between the providers. */
export function useRdpLogin(tab: string | undefined, address: string, retry?: () => void) {
  const hosts = useSyncExternalStore(subscribeAppVaultRuntime,
    () => tab ? getAppVaultRuntime()?.hosts : undefined, () => undefined);
  const sessions = useSyncExternalStore(subscribeAppSessionRuntime,
    () => tab ? getAppSessionRuntime()?.sessions : undefined, () => undefined);
  const [request, setRequested] = useState<LoginRequest>();
  const requested = request?.tab === tab ? request : undefined;
  const targets = useMemo(() => hosts && sessions ? loginTargets(address, requested, sessions, hosts) : [],
    [hosts, sessions, address, requested]);
  const active = requested && !requested.returned
    && targets.some(t => t.key === requested.key && t.rdp === requested.rdp);
  useLayoutEffect(() => {
    if (!tab || !requested || !active) return;
    const returnToSession = () => {
      // Recheck the exact handoff. Never switch a different tab, submit a
      // password or close RDP when the user returns to Remote.
      const ticket = tickets.get(tab);
      if (ticket?.phase !== 'login' || ticket.returnToSession !== returnToSession
        || !loginTargets(address, requested).some(t => t.key === requested.key && t.rdp === requested.rdp)) return;
      setRequested(requested.temporaryId ? { ...requested, returned: true } : undefined);
      activeTabStore.setActiveTabId(tab);
      retry?.();
    };
    tickets.set(tab, { phase: 'login', rdp: requested.rdp, tab, returnToSession });
    notify();
    return () => {
      tickets.delete(tab);
      notify();
    };
  }, [tab, requested, active, address, retry]);
  return targets.map(({ key, label, rdp }) => ({
    key, label, connected: !!rdp,
    open() {
      const current = loginTargets(address, requested).find(t => t.key === key && t.label === label && t.rdp === rdp);
      if (!tab || !current) return false;
      if (rdp) {
        setRequested({ tab, key, rdp, temporaryId: current.temporaryId });
        activeTabStore.setActiveTabId(rdp);
      } else {
        // A saved ID would resolve credentials from the vault again. Register
        // a fresh, session-only destination through the normal quick-connect flow.
        const connect = getAppHandlers()?.handleConnectToHost;
        if (typeof connect !== 'function') return false;
        const host = buildStandaloneRdpHost({
          hostname: address.trim(), port: current.port, label, ephemeral: true, savePassword: false,
        });
        const id = connect(host, true);
        if (typeof id !== 'string' || !id) return false;
        setRequested({ tab, key, rdp: id, temporaryId: host.id });
      }
      return true;
    },
  }));
}

export function useRdpPairing(rdp: string) {
  return useSyncExternalStore(subscribe, () => {
    const matches = Array.from(tickets.values()).filter(t => t.rdp === rdp);
    return matches.length === 1 ? matches[0] : undefined;
  }, () => undefined);
}
