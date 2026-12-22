import type { Host, TerminalSession } from '../../domain/models';
import { desktopPluginId, desktopPort, isLanAddress, withNativeDesktop } from '../../domain/nativeDesktop';
import { isValidPort } from '../../domain/protocols/builtins';
import { getAppSessionRuntime, getAppVaultRuntime } from './appRuntimeBridge';

function sameEndpoint(a: Host | TerminalSession, b: Host) {
  return a.hostname === b.hostname && desktopPluginId(a) === desktopPluginId(b) && desktopPort(a) === desktopPort(b);
}

function findEndpoint(sessionId: string, previous: Host) {
  const runtime = getAppSessionRuntime();
  const session = runtime?.sessions.find(s => s.id === sessionId);
  if (!runtime || !session || session.hostId !== previous.id || session.status !== 'disconnected'
    || session.desktopView || session.poppedOut || !sameEndpoint(session, previous)) return;
  const vault = getAppVaultRuntime();
  const saved = vault?.hosts.find(h => h.id === previous.id);
  // A companion launch can share an SSH/RDP host ID. Never rewrite that
  // record or redirect another open view to a different computer.
  const persist = !!saved && sameEndpoint(saved, previous)
    && !runtime.sessions.some(s => s.id !== sessionId && s.hostId === previous.id);
  return { runtime, vault, session, persist };
}

export function editNativeEndpoint(sessionId: string, previous: Host) {
  const adapter = desktopPluginId(previous);
  const plan = findEndpoint(sessionId, previous);
  if (!adapter || !plan) return;
  const persist = plan.persist;
  return {
    persist,
    apply(rawAddress: string, port: number) {
      const hostname = rawAddress.trim();
      if (!isLanAddress(hostname) || !isValidPort(port)) return false;
      const current = findEndpoint(sessionId, previous);
      if (!current || (persist && !current.persist)) return false;
      const next = withNativeDesktop({ ...previous, hostname,
        ...(previous.hostname.trim() !== hostname && { desktopWakeMac: undefined, desktopAutoWake: undefined }) }, adapter, port);
      // The session snapshot drives useSunshineSession. Updating it restarts
      // negotiation once, without cloning a tab or reusing a previous grant.
      current.runtime.repairNativeEndpoint(current.session, next);
      if (persist) current.vault!.updateHosts(hosts => hosts.map(host => {
        if (host.id !== previous.id || !sameEndpoint(host, previous)) return host;
        return withNativeDesktop({
          ...host, hostname,
          desktopAutoWake: host.hostname.trim() === hostname ? host.desktopAutoWake : undefined,
          desktopWakeMac: host.hostname.trim() === hostname ? host.desktopWakeMac : undefined,
        }, adapter, port);
      }));
      return true;
    },
  };
}
