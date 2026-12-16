import { useEffect, useRef } from 'react';
import type { Host } from '../../domain/models';
import { getSunshinePort, hasSunshine, normalizeSunshineConfig } from '../../domain/sunshine';
import { applicationKey } from '../../domain/remoteApplications';
import { patchPrefs, selectedHost, clearApplicationCache } from '../../infrastructure/sunshine/applications';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { isSunshineAvailable } from '../../infrastructure/sunshine/availability';
import { forgetSunshinePrivacy } from '../../infrastructure/sunshine/desktopController';
import type { useAppVaultRuntime, AppSessionRuntime } from './appRuntimeBridge';
import { activeTabStore } from './activeTabStore';
import { getConnectionLogsActions, getConnectionLogsSnapshot } from './connectionLogsStore';

// The shell owns a stream for the whole tab lifetime. A pane may unmount when
// moved to another window, so only the shell can determine when to stop it.
export function useSunshineLifecycle(vault: ReturnType<typeof useAppVaultRuntime>, runtime: AppSessionRuntime) {
  const latest = useRef({ vault, runtime });
  latest.current = { vault, runtime };
  const existing = useRef(new Set<string>());
  const opened = useRef(new Set<string>());
  const known = useRef(new Map<string, Host>());
  // Config events already came from this player. Echoing a saved change as a
  // fresh sync can undo the next edit while the native queue is still busy.
  const accepted = useRef(new WeakSet<object>());

  useEffect(() => sunshine.subscribeAll(event => {
    const { runtime, vault } = latest.current;
    const { sessionId: id, hostId, type } = event;
    const session = runtime.sessions.find(s => s.id === id && s.hostId === hostId && s.protocol === 'sunshine');
    if (!session) return;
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
      const appHost = vault.hosts.find(h => h.id === hostId);
      if (session.sunshineApp && appHost) patchPrefs(applicationKey(appHost, session.sunshineApp),{recent:Date.now()});
      if ((session.sunshineApp || config?.openMode === 'window') && !session.workspaceId && !session.poppedOut) {
        void sunshine.detach(id).catch(console.error);
      }
    }
    if ((type === 'patch' || (type === 'config' && event.save)) && event.patch) {
      let patch = event.patch;
      if(session.sunshineApp) {
        const appHost = vault.hosts.find(h => h.id === hostId);
        patch = {...patch};
        for (const key of ['scaling', 'windowToolbarPinned', 'toolbarPinned'] as const) {
          if (appHost && patch[key] !== undefined) {
            patchPrefs(applicationKey(appHost, session.sunshineApp), { [key]: patch[key] });
          }
          delete patch[key];
        }
        delete patch.openMode;
        delete patch.rememberWindow;
        if(!Object.keys(patch).length) return;
      }
      vault.updateHosts(previous => previous.map(host => {
        if (host.id !== hostId || !hasSunshine(host)) return host;
        const sunshineConfig = normalizeSunshineConfig({
          ...host.sunshineConfig, port: getSunshinePort(host), ...patch,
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
      const log = getConnectionLogsSnapshot().connectionLogs.find(l => l.sessionId === id && !l.endTime);
      if (log) void getConnectionLogsActions()?.updateConnectionLog(log.id, { endTime: Date.now() });
    }
    existing.current = current;
    if (!vault.isInitialized) return;
    const hosts = new Map(vault.hosts.filter(hasSunshine).map(host => [host.id, host]));
    for (const [hostId, previous] of known.current) {
      const host = hosts.get(hostId);
      if (!host || previous.hostname !== host.hostname || getSunshinePort(previous) !== getSunshinePort(host)) {
        void clearApplicationCache(hostId).catch(console.error);
      }
      if (!host) void sunshine.forget(hostId).catch(console.error);
      if (previous === host) continue;
      const session = streams.find(s => s.hostId === hostId);
      if (!session) continue;
      if (!host || previous.hostname !== host.hostname || getSunshinePort(previous) !== getSunshinePort(host)) {
        closeSession(session.id);
      } else if (previous.sunshineConfig !== host.sunshineConfig
        && (!host.sunshineConfig || !accepted.current.has(host.sunshineConfig))) {
        void sunshine.sync(session.id, session.sunshineApp ? selectedHost(host,session.sunshineApp) : host).catch(console.error);
      }
    }
    known.current = hosts;
  }, [sessions, closeSession, vault.hosts, vault.isInitialized]);
}
