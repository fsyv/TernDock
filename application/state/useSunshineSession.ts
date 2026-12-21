import { useCallback, useEffect, useRef, useState } from 'react';
import type { Host } from '../../domain/models';
import { extraGrant } from '../../domain/nativeGrants';
import { mergeTransfers, validWorkspaceEvent, type DisplayLayout, type Transfer } from '../../domain/nativeWorkspace';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { desktopPluginId, desktopPort, isLanAddress } from '../../domain/nativeDesktop';
import { isValidPort } from '../../domain/protocols/builtins';
import { parseWindowState, type RemoteWindowState } from '../../domain/desktopSurfaces';
import { parseSurfaceCatalog, parseSurfaceFeatures, validSurfaceTarget, type DesktopSurface, type NativeSurfaceTarget } from '../../domain/desktopSurfaces';
import { getSunshinePort, normalizeStreamPreferences, VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { sunshine, type NativeApproval, type NativePermissions, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { terminalReconnectRegistry } from './terminalReconnectRegistry';

export type SunshineSessionStatus = 'connecting' | 'connected' | 'disconnected';
type Phase = 'idle' | 'probing' | 'pairing' | 'starting' | 'playing' | 'failed';
export type NativeStage = 'endpoint' | 'connecting' | 'approval' | 'firstFrame' | 'playing' | 'recovering';

function permissions(value?: NativePermissions): NativePermissions {
  return {
    input: value?.input === true,
    sound: value?.sound === true,
    clipboard: value?.clipboard === true,
    assistant: value?.input === true && value.assistant === true,
    gamepad: value?.input === true && value.gamepad === true,
    ...(value?.extra && { extra: extraGrant(value.extra, value.clipboard === true) }),
  };
}

type NativeState = {
  peerId?: string;
  windowState?: RemoteWindowState;
  transfers?: Transfer[];
  microphone?: boolean;
  layout?: DisplayLayout;
  granted?: boolean;
  surfaces?: readonly DesktopSurface[];
  features?: readonly string[];
  selected?: string;
  approval?: NativeApproval;
  permissions: NativePermissions;
  video?: boolean;
  paused?: boolean;
  recovering?: boolean;
  waitingDesktop?: boolean;
};
const initialNative: NativeState = { permissions: permissions() };

type Options = {
  nativeTarget?: NativeSurfaceTarget;
  sessionId: string;
  host: Host;
  detached?: boolean;
  resumeExisting?: boolean;
  isVisible: boolean;
  restoredDisconnected?: boolean;
  onStatusChange?: (status: SunshineSessionStatus) => void;
  onAction: (event: SunshineEvent) => void;
};

export function useSunshineSession(options: Options) {
  const { sessionId, host, isVisible, restoredDisconnected } = options;
  // Both directions of a window transfer reuse a live player. The status reported
  // after mount must not restart negotiation or alter this initial decision.
  const [reusePlayer] = useState(() => Boolean(options.detached || options.resumeExisting));
  const latest = useRef(options);
  latest.current = options;
  const [phase, setPhase] = useState<Phase>('idle');
  // The player can reply before a pending IPC call settles or React renders.
  // Each transition owns its replies, even across two consecutive starts.
  const stage = useRef<{ phase: Phase }>({ phase: 'idle' });
  const transition = useCallback((phase: Phase) => {
    stage.current = { phase };
    setPhase(phase);
    return stage.current;
  }, []);
  const [attempt, setAttempt] = useState(0);
  const [detail, setDetail] = useState('');
  // Failure clears all grant and media state. Keep only the last reached
  // milestone so that users know which step to check.
  const nativeProgress = useRef<NativeStage>('connecting');
  const [failedAt, setFailedAt] = useState<NativeStage>('connecting');
  const [stats, setStats] = useState<SunshineEvent>();
  const [displays, setDisplays] = useState<{ id: string; name: string }[]>([]);
  const [startCode, setStartCode] = useState<SunshineEvent['startCode']>();
  const [virtualAvailable, setVirtualAvailable] = useState(false);
  const virtualRetry = useRef(false);
  const nativePluginId = desktopPluginId(host);
  const [nativeState, setNativeState] = useState<NativeState>(initialNative);
  const native = nativePluginId ? nativeState : undefined;
  const port = nativePluginId ? desktopPort(host) : getSunshinePort(host);
  const normalize = useCallback((source: SunshineConfig) => normalizeStreamPreferences(source, !!nativePluginId), [nativePluginId]);
  const [config, setConfig] = useState(() => normalize({ ...host.sunshineConfig, port }));
  // A detached window receives a one-time host snapshot. Keep its confirmed
  // preferences separate from optimistic edits until the native event arrives.
  const confirmedConfig = useRef(config);
  const edits = useRef<{ sending?: SunshineConfig; queued?: SunshineConfig }>({});
  const confirmConfig = useCallback((next: Required<SunshineConfig>) => {
    confirmedConfig.current = next;
    const { sending, queued } = edits.current;
    setConfig(sending || queued ? normalize({ ...next, ...sending, ...queued }) : next);
  }, [normalize]);
  const [notice, setNotice] = useState('');
  const noticeTimer = useRef<number | undefined>(undefined);
  const playing = phase === 'playing';
  const [hasFrame, setHasFrame] = useState(false);

  const notify = useCallback((message: string) => {
    window.clearTimeout(noticeTimer.current);
    setNotice(message);
    noticeTimer.current = window.setTimeout(() => setNotice(''), 3400);
  }, []);

  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);
  useEffect(() => {
    edits.current = {};
    setHasFrame(false);
    setNativeState(initialNative);
    return () => {
      edits.current = {};
      stage.current = { phase: 'idle' };
    };
  }, [sessionId, host.id, host.hostname, port, nativePluginId]);
  useEffect(() => {
    confirmConfig(normalize({ ...host.sunshineConfig, port }));
  }, [sessionId, host.id, host.hostname, host.sunshineConfig, port, confirmConfig, normalize]);

  const configure = useCallback((patch: SunshineConfig) => {
    const batch = edits.current;
    batch.queued = { ...batch.queued, ...patch };
    confirmConfig(confirmedConfig.current);
    if (batch.sending) return;
    // Keep just the latest unsent value for each control (e.g. a volume
    // slider). Rebase after each player reply, including rejected changes.
    const flush = async () => {
      while (batch.queued && batch === edits.current) {
        batch.sending = batch.queued;
        batch.queued = undefined;
        const next = normalize({ ...confirmedConfig.current, ...batch.sending });
        try {
          await sunshine.configure(sessionId, host.id, batch.sending, next);
          if (batch !== edits.current) return;
          confirmedConfig.current = next;
        } catch (reason) {
          if (batch !== edits.current) return;
          notify(String(reason));
        }
        batch.sending = undefined;
        confirmConfig(confirmedConfig.current);
      }
    };
    void flush();
  }, [sessionId, host.id, notify, confirmConfig, normalize]);

  useEffect(() => {
    virtualRetry.current = false;
    setVirtualAvailable(false);
  }, [sessionId, host.id, host.hostname, port]);

  const fail = useCallback((reason: unknown, code?: SunshineEvent['startCode']) => {
    virtualRetry.current = false;
    setFailedAt(nativeProgress.current);
    setHasFrame(false);
    setNativeState(initialNative);
    setStartCode(code);
    setDetail(reason instanceof Error ? reason.message : String(reason ?? ''));
    transition('failed');
  }, [transition]);

  useEffect(() => sunshine.subscribe(sessionId, event => {
    if (event.hostId !== latest.current.host.id || event.sessionId !== latest.current.sessionId) return;
    switch (event.type) {
      case 'approval':
        if (!nativePluginId || stage.current.phase === 'failed') break;
        nativeProgress.current = 'approval';
        if (typeof event.peerId !== 'string' || !event.peerId.trim()
          || typeof event.code !== 'string' || !event.code.trim()
          || typeof event.address !== 'string' || !event.address.trim()) {
          fail('无法核对远程设备信息，请重新连接。');
          break;
        }
        setHasFrame(false);
        transition('starting');
        setNativeState({ ...initialNative, approval: {
          code: event.code, peerId: event.peerId, address: event.address,
          unattendedAvailable: event.unattendedAvailable === true,
          identityChanged: event.identityChanged === true, needsRepair: event.needsRepair === true,
          known: event.known === true,
          label: typeof event.label === 'string' ? event.label.trim() : undefined,
          permissions: permissions(event.permissions),
        } });
        break;
      case 'grant':
        if (nativePluginId && stage.current.phase !== 'failed') {
          nativeProgress.current = 'firstFrame';
          setNativeState(state => ({ ...state, approval: undefined, granted: !!event.permissions,
            peerId: typeof event.peerId === 'string' && /^[a-f0-9]{64}$/.test(event.peerId) ? event.peerId : undefined,
            permissions: permissions(event.permissions) }));
        }
        break;
      case 'surfaces':
        if (nativePluginId && stage.current.phase !== 'failed') {
          const surfaces = parseSurfaceCatalog(event.surfaces);
          const features = parseSurfaceFeatures(event.capabilities);
          setNativeState(state => ({ ...state, surfaces, features }));
        }
        break;
      case 'windowState': {
        const windowState = parseWindowState(event.windowState);
        if (nativePluginId && latest.current.nativeTarget && windowState && stage.current.phase !== 'failed') {
          setNativeState(state => ({ ...state, windowState }));
        }
        break;
      }
      case 'openNativeSurface':
        // The root shell owns new windows, even when requested by a detached player.
        break;
      case 'transfer':
      case 'microphone':
      case 'displayLayout': {
        if (!nativePluginId || stage.current.phase === 'failed' || !validWorkspaceEvent(event)) break;
        if (event.type === 'transfer') setNativeState(state => ({ ...state, transfers: mergeTransfers(state.transfers, event) }));
        if (event.type === 'displayLayout') setNativeState(state => ({ ...state, layout: event }));
        if (event.type === 'microphone') {
          setNativeState(state => ({ ...state, microphone: event.enabled }));
          if (event.error) notify(event.error);
        }
        break;
      }
      case 'video':
        // The native surface must be attached before the player can present a frame.
        if (nativePluginId && stage.current.phase !== 'failed') setNativeState(state => ({ ...state, video: true }));
        break;
      case 'pause':
        if (nativePluginId && stage.current.phase !== 'failed') {
          const paused = event.paused === true;
          const recovering = paused && event.recovering === true;
          if (recovering) {
            nativeProgress.current = 'recovering';
            setStats(undefined);
            setDisplays([]);
          }
          setNativeState(state => ({
            ...state, paused, recovering, waitingDesktop: recovering && event.waitingDesktop === true,
            ...(paused && { microphone: false }),
            ...(recovering && { surfaces: undefined, features: undefined, selected: undefined, layout: undefined }),
          }));
        }
        break;
      case 'reconnecting':
        if (stage.current.phase === 'failed') break;
        if (stage.current.phase !== 'starting') setDetail('');
        transition('starting');
        setStats(undefined);
        setNativeState(initialNative);
        break;
      case 'ready':
        if (stage.current.phase === 'failed') break;
        if (nativePluginId) nativeProgress.current = 'playing';
        setHasFrame(true);
        if (virtualRetry.current) {
          // Native ready requires a verified capture and a decoded first frame.
          // Only an explicit selection is saved. Automatic fallback is temporary.
          virtualRetry.current = false;
          configure({ displayId: VIRTUAL_SECONDARY_ID });
        }
        transition('playing');
        setDetail('');
        break;
      case 'error':
        fail(event.message, event.startCode);
        break;
      case 'status':
        if (!event.message) break;
        // Progress belongs to the connection screen. A timed copy would
        // cover the first decoded frame with a stale connecting message.
        if (stage.current.phase === 'playing') notify(event.message);
        else if (stage.current.phase === 'starting' || stage.current.phase === 'probing') setDetail(event.message);
        break;
      case 'stats':
        setStats(event);
        break;
      case 'displays':
        if (nativePluginId) {
          const list = Array.isArray(event.displays) && event.displays.length <= 16 &&
            event.displays.every(d => typeof d?.id === 'string' && /^(?:[1-9]|1[0-6])$/.test(d.id)) &&
            new Set(event.displays.map(d => d.id)).size === event.displays.length ? event.displays : [];
          const selected = list.find(d => d.id === event.selected)?.id;
          setDisplays(list);
          setNativeState(state => ({ ...state, selected }));
          break;
        }
        if (event.displays) setDisplays(event.displays);
        setVirtualAvailable(event.vddState === 'ready' && !event.captureOutputId);
        break;
      case 'config':
      case 'patch': {
        const update = event.type === 'config' ? event.config : event.patch;
        if (update) confirmConfig(normalize({ ...confirmedConfig.current, ...update }));
        break;
      }
      default:
        if (latest.current.isVisible) latest.current.onAction(event);
    }
  }), [sessionId, fail, notify, confirmConfig, configure, transition, nativePluginId, normalize]);

  useEffect(() => {
    if (isVisible && !restoredDisconnected && !attempt && stage.current.phase === 'idle') {
      transition(reusePlayer || nativePluginId ? 'starting' : 'probing');
      setAttempt(1);
    }
  }, [attempt, reusePlayer, isVisible, restoredDisconnected, transition, nativePluginId]);

  useEffect(() => {
    if (!attempt) return;
    let closed = false;
    let request = stage.current;
    const connect = async () => {
      setDetail('');
      setStartCode(undefined);
      setStats(undefined);
      const { nativeTarget } = latest.current;
      nativeProgress.current = 'connecting';
      if (nativePluginId && (!isLanAddress(host.hostname) || !isValidPort(port))) {
        nativeProgress.current = 'endpoint';
        fail('请检查被控端显示的局域网 IPv4 地址和端口。');
        return;
      }
      if (nativeTarget && (!nativePluginId || !validSurfaceTarget(nativeTarget))) {
        fail('无法识别远程视图，请从仍在连接的窗口中重新打开。');
        return;
      }
      if (!nativePluginId && (!reusePlayer || attempt > 1)) {
        request = transition('probing');
        const peer = await sunshine.probe(host.id, host.hostname, port);
        if (closed || request !== stage.current) return;
        setDisplays(peer.displays ?? []);
        const supported = peer.vddState === 'ready' && !peer.captureOutputId;
        setVirtualAvailable(supported);
        if (!peer.paired) {
          virtualRetry.current = false;
          transition('pairing');
          return;
        }
        if (virtualRetry.current && !supported) {
          fail('主机的虚拟屏幕已不可用，请检查显示驱动和采集设置。', 'DISPLAY_UNAVAILABLE');
          return;
        }
      }
      request = transition('starting');
      const sunshineConfig = virtualRetry.current
        ? { ...confirmedConfig.current, displayId: VIRTUAL_SECONDARY_ID }
        : confirmedConfig.current;
      const stream = { ...latest.current.host, sunshineConfig };
      if (nativeTarget) await sunshine.start(sessionId, stream, nativeTarget);
      else await sunshine.start(sessionId, stream);
    };
    void connect().catch(reason => {
      if (!closed && request === stage.current) fail(reason);
    });
    return () => { closed = true; };
  }, [sessionId, host.id, host.hostname, port, attempt, reusePlayer, fail, transition, nativePluginId]);

  const reconnect = useCallback(() => {
    const current = stage.current.phase;
    if (current === 'playing') {
      // The native transport manages its own recovery. A Sunshine reconnect
      // cannot restart it and would discard the current session grant.
      if (nativePluginId) return;
      const request = transition('starting');
      setDetail('');
      setStats(undefined);
      setNativeState(initialNative);
      void sunshine.command(sessionId, 'reconnect').catch(reason => {
        if (request === stage.current) fail(reason);
      });
    } else if (current === 'failed' || current === 'idle' || current === 'pairing') {
      transition(nativePluginId ? 'starting' : 'probing');
      setAttempt(count => count + 1);
    }
  }, [sessionId, fail, transition, nativePluginId]);

  const status = native?.recovering ? 'connecting' : playing ? 'connected' : phase === 'failed' || phase === 'idle' ? 'disconnected' : 'connecting';
  const lastReported = useRef<SunshineSessionStatus | undefined>(undefined);
  const reportStatus = phase !== 'idle' || restoredDisconnected || attempt > 0;
  useEffect(() => {
    if (!reportStatus || lastReported.current === status) return;
    if (reusePlayer && !lastReported.current && status === 'connecting') return;
    lastReported.current = status;
    latest.current.onStatusChange?.(status);
  }, [reportStatus, reusePlayer, status]);

  useEffect(() => {
    const unregister = terminalReconnectRegistry.register(sessionId, reconnect);
    terminalReconnectRegistry.setActive(sessionId, status === 'connecting');
    return unregister;
  }, [status, sessionId, reconnect]);

  const displayIssue = startCode === 'DISPLAY_CONFIG_DEFERRED' || startCode === 'NO_ACTIVE_DISPLAY'
    || startCode === 'NO_FIRST_FRAME' || startCode === 'DISPLAY_UNAVAILABLE';
  const offerVirtual = !native && phase === 'failed' && displayIssue && virtualAvailable && config.displayId !== VIRTUAL_SECONDARY_ID;

  return {
    phase, playing, reconfiguring: hasFrame && phase === 'starting', detail, native, failedAt,
    nativePreferences: native ? config : undefined,
    // Per-connection grants never become saved preferences or implicit consent on reconnect.
    config: native ? {
      ...config, viewOnly: config.viewOnly || !native.permissions.input || !!native.paused,
      audio: config.audio && native.permissions.sound && !native.paused,
      clipboard: config.clipboard && (native.permissions.clipboard || !!native.permissions.extra?.clipboard.toHost ||
        !!native.permissions.extra?.clipboard.toViewer) && !native.paused,
      gamepad: config.gamepad && native.permissions.gamepad && !native.paused,
      rumble: config.rumble && native.permissions.gamepad && !native.paused,
      microphone: native.microphone === true && !!native.permissions.extra?.microphone && !native.paused,
      ...(usesSunshineWebInput() && { codec: config.codec === 'av1' ? 'auto' as const : config.codec,
        channels: 2 as const, hdr: false, chroma444: false }),
    } : config,
    configure, stats, displays, notify, notice, reconnect,
    startCode, offerVirtual,
    retryVirtual: () => {
      if (!offerVirtual || virtualRetry.current) return;
      virtualRetry.current = true;
      reconnect();
    },
    pair: () => { transition('pairing'); },
    cancelPair: () => { transition('idle'); },
  };
}
