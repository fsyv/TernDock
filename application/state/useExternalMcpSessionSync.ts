import { useEffect, useMemo, useRef, useState } from 'react';

import { buildAITerminalSessionInfo } from '../../domain/buildAITerminalSessionInfo';
import { detectLocalOs } from '../../lib/localShell';
import type { Host, PortForwardingRule, TerminalSession } from '../../types';
import { STORAGE_KEY_AI_EXTERNAL_MCP_ENABLED } from '../../infrastructure/config/storageKeys';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { AI_STATE_CHANGED_EVENT } from './aiStateEvents';
import { isExternalMcpSessionSyncEnabled, readExternalMcpStoredEnabled } from './useExternalMcpToggleState';
import { windowRoute } from '../windowRoute';

const EXTERNAL_MCP_CHAT_SESSION_ID = '__external_mcp__';

type UseExternalMcpSessionSyncOptions = {
  sessions: TerminalSession[];
  sessionHostsMap?: Map<string, Host>;
  hosts: Host[];
  portForwardingRules: PortForwardingRule[];
};

export function createLatestPayloadSync<T>(
  send: (payload: T) => Promise<unknown>,
) {
  let desired: { serialized: string; payload: T } | null = null;
  let acknowledged = '';
  let inFlight: Promise<void> | null = null;
  let cancelled = false;

  const pump = async () => {
    while (!cancelled && desired && desired.serialized !== acknowledged) {
      const target = desired;
      try {
        const result = await send(target.payload);
        if (cancelled) break;
        if (result && typeof result === 'object' && 'ok' in result && (result as { ok?: boolean }).ok === false) {
          if (desired === target) break;
          continue;
        }
        acknowledged = target.serialized;
      } catch {
        if (desired === target) break;
      }
    }
    // Release in the same turn as the final comparison. A queued .finally()
    // would leave a gap where a disconnect joins an already finished send.
    inFlight = null;
  };

  return {
    push(payload: T, serialized = JSON.stringify(payload)): Promise<void> {
      if (cancelled) return Promise.resolve();
      desired = { payload, serialized };
      if (inFlight) return inFlight;
      if (serialized === acknowledged) return Promise.resolve();

      // Publish the pending promise before send() can throw or synchronously
      // trigger another update. All callers then wait for the same drain.
      let finish!: () => void;
      const pending = new Promise<void>(resolve => { finish = resolve; });
      inFlight = pending;
      void pump().then(finish);
      return pending;
    },
    cancel(): void {
      cancelled = true;
      desired = null;
    },
  };
}

function isMainAppWindow(): boolean {
  // Auxiliary windows see only a partial set of live sessions.
  return typeof window !== 'undefined' && windowRoute() === 'main';
}

/**
 * Keep the reserved External MCP scope aligned with every live terminal
 * session, independent of whether the Catty AI side panel / TerminalLayer
 * has mounted yet.
 */
export function useExternalMcpSessionSync({
  sessions,
  sessionHostsMap,
  hosts,
  portForwardingRules,
}: UseExternalMcpSessionSyncOptions) {
  const [enabledTick, setEnabledTick] = useState(0);
  const enabled = useMemo(() => {
    void enabledTick;
    // Only main runs the startup restore. Detached windows follow the
    // current switch and may publish only desktops they actually own.
    return windowRoute() === 'session-window' ? readExternalMcpStoredEnabled() : isExternalMcpSessionSyncEnabled();
  }, [enabledTick]);

  useEffect(() => {
    const bump = () => {
      // Reset immediately on disable, even if React batches a quick off/on.
      // A temporary/persistent change keeps the same live scope.
      if (!readExternalMcpStoredEnabled()) {
        externalSyncRef.current?.cancel();
        externalSyncRef.current = null;
      }
      setEnabledTick((value) => value + 1);
    };
    const handleStorage = (event: StorageEvent) => {
      if (event.key !== STORAGE_KEY_AI_EXTERNAL_MCP_ENABLED) return;
      bump();
    };
    const handleLocalStateChanged = (event: Event) => {
      const detail = (event as CustomEvent<{ key?: string }>).detail;
      if (detail?.key && detail.key !== STORAGE_KEY_AI_EXTERNAL_MCP_ENABLED) return;
      bump();
    };
    window.addEventListener('storage', handleStorage);
    window.addEventListener(AI_STATE_CHANGED_EVENT, handleLocalStateChanged as EventListener);
    return () => {
      window.removeEventListener('storage', handleStorage);
      window.removeEventListener(AI_STATE_CHANGED_EVENT, handleLocalStateChanged as EventListener);
    };
  }, []);

  const payload = useMemo(() => {
    const localOs = detectLocalOs(navigator.userAgent || navigator.platform);
    const hostById = new Map(hosts.map((host) => [host.id, host]));
    return sessions.map((session) => {
      const host = sessionHostsMap?.get(session.id)
        || (session.hostId ? hostById.get(session.hostId) : undefined);
      return buildAITerminalSessionInfo(session, host, localOs, {
        allHosts: hosts,
        portForwardingRules,
      });
    });
  }, [sessions, sessionHostsMap, hosts, portForwardingRules]);

  const liveSyncRef = useRef<ReturnType<typeof createLatestPayloadSync<typeof payload>> | null>(null);
  const externalSyncRef = useRef<ReturnType<typeof createLatestPayloadSync<typeof payload>> | null>(null);

  useEffect(() => {
    if (!isMainAppWindow()) return;
    const bridge = netcattyBridge.get();
    if (!bridge?.aiMcpUpdateLiveSessions) return;
    const serialized = JSON.stringify(payload);
    liveSyncRef.current ??= createLatestPayloadSync((nextPayload) => (
      Promise.resolve(bridge.aiMcpUpdateLiveSessions?.(nextPayload))
    ));
    void liveSyncRef.current.push(payload, serialized);
  }, [payload]);

  useEffect(() => {
    const peer = windowRoute() === 'session-window';
    if (!peer && !isMainAppWindow()) return;
    if (!enabled) {
      // Recreate the synchronizer after re-enabling because disabling can
      // clear the main-process scope even when the renderer payload is equal.
      externalSyncRef.current?.cancel();
      externalSyncRef.current = null;
      return;
    }
    const bridge = netcattyBridge.get();
    if (!bridge?.aiMcpUpdateSessions) return;

    // A continuously changing terminal list must not postpone the first
    // publication indefinitely. The synchronizer already coalesces updates.
    const current = peer ? payload.filter(s => s.connected && (s.protocol === 'rdp' || s.protocol === 'vnc')) : payload;
    const serialized = JSON.stringify(current);
    externalSyncRef.current ??= createLatestPayloadSync(nextPayload => (
      Promise.resolve(bridge.aiMcpUpdateSessions?.(nextPayload, EXTERNAL_MCP_CHAT_SESSION_ID))
    ));
    void externalSyncRef.current.push(current, serialized);
  }, [enabled, enabledTick, payload]);
}
