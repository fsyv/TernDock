import { useEffect, useRef } from 'react';
import type { Host, TerminalSession } from '../../domain/models';
import { getSunshinePort, hasSunshine, normalizeSunshineConfig } from '../../domain/sunshine';
import { desktopPluginId, desktopPort, desktopPreferences, withNativeDesktop } from '../../domain/nativeDesktop';
import { applicationKey } from '../../domain/remoteApplications';
import { isGameWindow, parseDesktopSurface, sameDesktopGroup } from '../../domain/desktopSurfaces';
import { patchPrefs, selectedHost, clearApplicationCache } from '../../infrastructure/sunshine/applications';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { isSunshineAvailable } from '../../infrastructure/sunshine/availability';
import { forgetSunshinePrivacy } from '../../infrastructure/sunshine/desktopController';
import type { useAppVaultRuntime, AppSessionRuntime } from './appRuntimeBridge';
import { activeTabStore } from './activeTabStore';
import { forgetApplicationEndpoint, forgetQuickLaunch, updateQuickLaunch } from './nativeQuickLaunch';
import { forgetWake, learnWake, wakeEndpoint } from './nativeWake';
import { rememberViewSettings } from './nativeViewSettings';
import { getConnectionLogsActions, getConnectionLogsSnapshot } from './connectionLogsStore';

function visibleParent(session: TerminalSession, sessions: readonly TerminalSession[]) {
  if (!session.desktopView) return;
  // Launching from a detached app can add another level between the new
  // window and its catalog. Never substitute a sibling or another connection.
  const group = new Map(sessions.filter(s => s.id !== session.id && sameDesktopGroup(s, session))
    .map(s => [s.id, s]));
  let parent = group.get(session.desktopView.nativeParentSessionId);
  while (parent) {
    if (!parent.poppedOut && !parent.hiddenFromTabs) return parent;
    group.delete(parent.id);
    parent = parent.desktopView && group.get(parent.desktopView.nativeParentSessionId);
  }
  // An intermediate window may already have closed before detach completed.
  const root = group.get(session.desktopView.groupId);
  if (root && !root.desktopView && !root.poppedOut && !root.hiddenFromTabs) return root;
}

// The shell owns a stream for the whole tab lifetime. A pane may unmount when
// moved to another window, so only the shell can determine when to stop it.
export function useSunshineLifecycle(vault: ReturnType<typeof useAppVaultRuntime>, runtime: AppSessionRuntime, onWindowUnavailable?: () => void) {
  const latest = useRef({ vault, runtime, onWindowUnavailable });
  latest.current = { vault, runtime, onWindowUnavailable };
  const existing = useRef(new Set<string>());
  const opened = useRef(new Set<string>());
  const known = useRef(new Map<string, Host>());
  // Config events already came from this player. Echoing a saved change as a
  // fresh sync can undo the next edit while the native queue is still busy.
  const accepted = useRef(new WeakSet<object>());

  useEffect(() => sunshine.subscribeAll(event => {
    const { runtime, vault } = latest.current;
    const { sessionId: id, hostId, type } = event;
    const session = runtime.sessions.find(s => s.id === id && s.hostId === hostId && (s.protocol === 'sunshine' || desktopPluginId(s)));
    if (!session) return;
    updateQuickLaunch(session, event);
    if (type === 'openNativeSurface') {
      const surface = parseDesktopSurface(event.surface);
      const adapter = desktopPluginId(session);
      if (surface && surface.id === event.id && adapter) {
        const host = vault.hosts.find(h => h.id === hostId && h.hostname === session.hostname);
        const activation = runtime.openNativeSurface(id, surface, host?.desktopPreferences?.[adapter], {
          newInstance: event.newInstance === true, peerId: event.peerId, viewOnly: event.viewOnly === true,
        });
        void Promise.resolve(activation).catch(() => latest.current.onWindowUnavailable?.());
      }
      return;
    }
    if (type === 'closed') {
      // A user may have visited unrelated tabs between launch and exit.
      // Return only from the still-selected game, never on background close.
      if (!session.poppedOut && activeTabStore.getActiveTabId() === id && isGameWindow(session.desktopView?.nativeSurfaceId)) {
        const parent = visibleParent(session, runtime.sessions);
        if (parent && parent.status !== 'disconnected') {
          activeTabStore.setActiveTabId(parent.workspaceId || parent.id, { recordPrevious: false });
        }
      }
      runtime.closeSession(id);
    }
    if (type === 'detached') {
      const wasActive = activeTabStore.getActiveTabId() === id;
      // The visible catalog owns the authorization between app windows.
      // Only closing its tab (or disconnecting) ends that lane.
      runtime.setSessionPoppedOut(id, true);
      if (wasActive) {
        const parent = visibleParent(session, runtime.sessions);
        activeTabStore.setActiveTabId(parent?.workspaceId || parent?.id || 'vault');
      }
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
    if (type === 'approval' && event.identityChanged && !session.desktopView && desktopPluginId(session)) {
      const host = vault.hosts.find(h => h.id === hostId && h.hostname === session.hostname);
      if (host) forgetWake(host);
    }
    if (type === 'ready' && !session.desktopView && desktopPluginId(session)) {
      const plugin = desktopPluginId(session);
      const port = desktopPort(session);
      const currentTarget = () => {
        const saved = latest.current.vault.hosts.find(h => h.id === hostId && h.hostname === session.hostname);
        return saved && wakeEndpoint(saved, plugin, port);
      };
      const target = currentTarget();
      if (target) void learnWake(target, id, () => {
        const current = currentTarget();
        return current?.key === target.key && !current.manual &&
          latest.current.runtime.sessions.some(s => s.id === id && s.hostId === hostId && s.hostname === target.address
            && desktopPluginId(s) === plugin && desktopPort(s) === port && s.status !== 'disconnected');
      });
    }
    if (type === 'ready' && !opened.current.has(id)) {
      opened.current.add(id);
      const appHost = vault.hosts.find(h => h.id === hostId);
      const native = desktopPluginId(session);
      const config = (native ? appHost?.desktopPreferences?.[native] : appHost?.sunshineConfig) ?? session.sunshineConfig;
      if (session.sunshineApp && appHost) patchPrefs(applicationKey(appHost, session.sunshineApp),{recent:Date.now()});
      if (!session.nativeCatalog && (session.desktopView || session.sunshineApp || config?.openMode === 'window') && !session.workspaceId && !session.poppedOut) {
        void sunshine.detach(id).catch(console.error);
      }
    }
    if ((type === 'patch' || (type === 'config' && event.save)) && event.patch) {
      let patch = event.patch;
      if (session.desktopView) {
        rememberViewSettings(session, patch);
        runtime.patchNativeView(id, patch);
        return;
      }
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
        if (host.id !== hostId) return host;
        const native = desktopPluginId(session);
        if (native) {
          if (host.hostname !== session.hostname) return host;
          const settings = normalizeSunshineConfig({
            ...desktopPreferences(host, native, desktopPort(session), session.sunshineConfig), ...patch,
            port: desktopPort(session), enabled: false, defaultConnect: false,
          });
          if (type === 'config') accepted.current.add(settings);
          return { ...host, desktopPreferences: { ...host.desktopPreferences, [native]: settings } };
        }
        if (!hasSunshine(host)) return host;
        const sunshineConfig = normalizeSunshineConfig({
          ...host.sunshineConfig, ...patch, port: getSunshinePort(host),
        });
        if (type === 'config') accepted.current.add(sunshineConfig);
        return { ...host, sunshineConfig };
      }));
    }
  }), []);

  useEffect(() => {
    const live = existing;
    return () => {
      for (const id of live.current) forgetQuickLaunch(id);
    };
  }, []);

  const { sessions, closeSession } = runtime;
  useEffect(() => {
    if (!isSunshineAvailable()) return;
    const streams = sessions.filter(s => s.protocol === 'sunshine' || desktopPluginId(s));
    const current = new Set(streams.map(s => s.id));
    for (const id of existing.current) {
      if (current.has(id)) continue;
      opened.current.delete(id);
      forgetQuickLaunch(id);
      forgetSunshinePrivacy(id);
      void sunshine.command(id, 'stop').catch(console.error);
      const log = getConnectionLogsSnapshot().connectionLogs.find(l => l.sessionId === id && !l.endTime);
      if (log) void getConnectionLogsActions()?.updateConnectionLog(log.id, { endTime: Date.now() });
    }
    existing.current = current;
    if (!vault.isInitialized) return;
    const hosts = new Map(vault.hosts.map(host => [host.id, host]));
    for (const [hostId, previous] of known.current) {
      const host = hosts.get(hostId);
      if (previous === host) continue;
      const changed = !host || previous.hostname !== host.hostname;
      const changedEndpoint = !host || changed || desktopPluginId(previous) !== desktopPluginId(host)
        || desktopPort(previous) !== desktopPort(host);
      if (changedEndpoint) forgetApplicationEndpoint(previous);
      if (changedEndpoint || host?.desktopWakeMac !== previous.desktopWakeMac) {
        forgetWake(previous);
      }
      const removed = !host || !hasSunshine(host);
      const changedSunshine = hasSunshine(previous) &&
        (changed || removed || getSunshinePort(previous) !== getSunshinePort(host));
      if (changedSunshine) {
        void clearApplicationCache(hostId).catch(console.error);
        if (removed) void sunshine.forget(hostId).catch(console.error);
      }
      for (const session of streams) {
        if (session.hostId !== hostId) continue;
        const id = desktopPluginId(session);
        // The failed tab's inline editor updates the session and vault
        // together. Preserve only a snapshot that already matches the edit.
        if (id && host && desktopPluginId(host) === id && desktopPluginId(previous) === id
          && (changed || desktopPort(previous) !== desktopPort(host))
          && host.hostname === session.hostname && desktopPort(host) === desktopPort(session)) continue;
        if (!host || changed || (id ? desktopPluginId(previous) === id &&
          (desktopPluginId(host) !== id || desktopPort(host) !== desktopPort(session)) : changedSunshine)) {
          closeSession(session.id);
          continue;
        }
        if (session.desktopView || session.nativeCatalog) continue;
        const before = id ? previous.desktopPreferences?.[id] : previous.sunshineConfig;
        const after = id ? host.desktopPreferences?.[id] : host.sunshineConfig;
        if (before === after || after && accepted.current.has(after)) continue;
        const updated = id ? { ...withNativeDesktop(host, id, desktopPort(session)), sunshineConfig: after }
          : session.sunshineApp ? selectedHost(host,session.sunshineApp) : host;
        void sunshine.sync(session.id, updated).catch(console.error);
      }
    }
    known.current = hosts;
  }, [sessions, closeSession, vault.hosts, vault.isInitialized]);
}
