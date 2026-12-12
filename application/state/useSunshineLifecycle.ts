import { useEffect, useRef } from 'react';
import type { Host } from '../../domain/models';
import { getSunshinePort, hasSunshine, normalizeSunshineConfig, sunshinePeer } from '../../domain/sunshine';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { isSunshineAvailable } from '../../infrastructure/sunshine/availability';
import { forgetSunshinePrivacy } from '../../infrastructure/sunshine/desktopController';
import type { useAppVaultRuntime, AppSessionRuntime } from './appRuntimeBridge';
import { activeTabStore } from './activeTabStore';
import { getConnectionLogsActions, getConnectionLogsSnapshot } from './connectionLogsStore';

// The shell owns a stream for the whole tab lifetime. A pane may unmount when
// moved to another window, so only the shell can determine when to stop it.
export function useSunshineLifecycle(vault: ReturnType<typeof useAppVaultRuntime>, runtime: AppSessionRuntime,
  connect: (host: Host, alreadyEffective: boolean) => string | null | undefined) {
  const latest = useRef({ vault, runtime, connect });
  latest.current = { vault, runtime, connect };
  const existing = useRef(new Set<string>());
  const opened = useRef(new Set<string>());
  const extensions = useRef(new Set<string>());
  const known = useRef(new Map<string, Host>());
  // Config events already came from this player. Echoing a saved change as a
  // fresh sync can undo the next edit while the native queue is still busy.
  const accepted = useRef(new WeakSet<object>());

  useEffect(() => sunshine.subscribeAll(event => {
    const { runtime, vault } = latest.current;
    const { sessionId: id, hostId, type } = event;
    const session = runtime.sessions.find(s => s.id === id && s.hostId === hostId && s.protocol === 'sunshine');
    if (!session) return;
    if (type === 'openPeer' && event.peerPort && vault.isInitialized) {
      const source = vault.hosts.find(h => h.id === hostId && hasSunshine(h));
      if (!source) return;
      const target = sunshinePeer(source, vault.hosts, event.peerPort);
      if (!target) return;
      const running = runtime.sessions.find(s => s.protocol === 'sunshine' && s.hostId === target.id);
      if (running?.poppedOut) {
        void sunshine.activate(running.id).catch(console.error);
        return;
      }
      if (!vault.hosts.some(h => h.id === target.id)) {
        vault.updateHosts(previous => [...previous, target]);
      }
      const next = latest.current.connect(target, true);
      if (next) extensions.current.add(next);
      else if (running && !running.workspaceId && running.status === 'connected') {
        void sunshine.detach(running.id).catch(console.error);
      } else if (running && !running.workspaceId) {
        opened.current.delete(running.id);
        extensions.current.add(running.id);
      }
      return;
    }
    if (type === 'closed') runtime.closeSession(id);
    if (type === 'detached') {
      runtime.setSessionPoppedOut(id, true);
      if (activeTabStore.getActiveTabId() === id) activeTabStore.setActiveTabId('vault');
    }
    if (type === 'attached') {
      runtime.setSessionPoppedOut(id, false);
      activeTabStore.setActiveTabId(id);
    }
    if (session.poppedOut) {
      if (type === 'ready') runtime.updateSessionStatus(id, 'connected');
      if (type === 'reconnecting') runtime.updateSessionStatus(id, 'connecting');
      if (type === 'error') runtime.updateSessionStatus(id, 'disconnected');
    }
    if (type === 'ready' && !opened.current.has(id)) {
      opened.current.add(id);
      const config = vault.hosts.find(h => h.id === hostId)?.sunshineConfig ?? session.sunshineConfig;
      if ((extensions.current.delete(id) || config?.openMode === 'window') && !session.workspaceId && !session.poppedOut) {
        void sunshine.detach(id).catch(console.error);
      }
    }
    if ((type === 'patch' || (type === 'config' && event.save)) && event.patch) {
      vault.updateHosts(previous => previous.map(host => {
        if (host.id !== hostId || !hasSunshine(host)) return host;
        const sunshineConfig = normalizeSunshineConfig({
          ...host.sunshineConfig, port: getSunshinePort(host), ...event.patch,
        });
        if (type === 'config') accepted.current.add(sunshineConfig);
        return { ...host, sunshineConfig };
      }));
    }
  }), []);

  const { sessions, closeSession } = runtime;
  useEffect(() => {
    if (!isSunshineAvailable()) return;
    const streams = sessions.filter(s => s.protocol === 'sunshine');
    const current = new Set(streams.map(s => s.id));
    for (const id of existing.current) {
      if (current.has(id)) continue;
      opened.current.delete(id);
      forgetSunshinePrivacy(id);
      void sunshine.command(id, 'stop').catch(console.error);
      extensions.current.delete(id);
      const log = getConnectionLogsSnapshot().connectionLogs.find(l => l.sessionId === id && !l.endTime);
      if (log) void getConnectionLogsActions()?.updateConnectionLog(log.id, { endTime: Date.now() });
    }
    existing.current = current;
    if (!vault.isInitialized) return;
    const hosts = new Map(vault.hosts.filter(hasSunshine).map(host => [host.id, host]));
    for (const [hostId, previous] of known.current) {
      const host = hosts.get(hostId);
      if (!host) void sunshine.forget(hostId).catch(console.error);
      if (previous === host) continue;
      const session = streams.find(s => s.hostId === hostId);
      if (!session) continue;
      if (!host || previous.hostname !== host.hostname || getSunshinePort(previous) !== getSunshinePort(host)) {
        closeSession(session.id);
      } else if (previous.sunshineConfig !== host.sunshineConfig
        && (!host.sunshineConfig || !accepted.current.has(host.sunshineConfig))) {
        void sunshine.sync(session.id, host).catch(console.error);
      }
    }
    known.current = hosts;
  }, [sessions, closeSession, vault.hosts, vault.isInitialized]);
}
