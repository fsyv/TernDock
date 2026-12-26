import { useCallback, useEffect, useRef, useState } from 'react';
import type { Host } from '../../domain/models';
import { clipboardSyncDirections, extraGrant, validGrant } from '../../domain/nativeGrants';
import { viewOnly } from '../../domain/nativeHost';
import { mergeTransfers, validWorkspaceEvent, type DisplayLayout, type Transfer } from '../../domain/nativeWorkspace';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { desktopPluginId, desktopPort, isLanAddress } from '../../domain/nativeDesktop';
import { isValidPort } from '../../domain/protocols/builtins';
import { parseWindowState, type RemoteWindowState } from '../../domain/desktopSurfaces';
import { parseSurfaceCatalog, parseSurfaceFeatures, validSurfaceTarget, type DesktopSurface, type NativeSurfaceTarget } from '../../domain/desktopSurfaces';
import { getSunshinePort, normalizeStreamPreferences, VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { sunshine, type NativeApproval, type NativePermissions, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { validPowerEvent, type PowerEvent } from '../../domain/nativePower';
import { BOOT_WINDOW_MS, bootDelay, isUnanswered, mayAutoWake, type BootProgress, type BootReason } from '../../domain/nativeBoot';
import { wakeAdapterChanged, wakeMac } from './nativeWake';
import { nativeLan } from '../../infrastructure/services/nativeLan';
import { terminalReconnectRegistry } from './terminalReconnectRegistry';

export type SunshineSessionStatus = 'connecting' | 'connected' | 'disconnected';
type Phase = 'idle' | 'probing' | 'pairing' | 'starting' | 'playing' | 'failed';
export type NativeStage = 'endpoint' | 'connecting' | 'approval' | 'firstFrame' | 'playing' | 'recovering';

type NativeState = {
  peerId?: string;
  windowState?: RemoteWindowState;
  transfers?: Transfer[];
  microphone?: boolean;
  power?: PowerEvent;
  layout?: DisplayLayout;
  granted?: boolean;
  surfaces?: readonly DesktopSurface[];
  features?: readonly string[];
  selected?: string;
  approval?: NativeApproval;
  permissions: NativePermissions;
  video?: boolean;
  followWindow?: boolean;
  paused?: boolean;
  recovering?: boolean;
  waitingDesktop?: boolean;
};
const initialNative: NativeState = { permissions: viewOnly };

type Options = {
  nativeTarget?: NativeSurfaceTarget;
  nativeCatalog?: boolean;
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
  const [bootProgress, setBootProgress] = useState<BootProgress>();
  const boot = useRef<{ reason: BootReason; until: number; tries: number; timer?: number } | undefined>(undefined);
  // Only an actual handoff can explain a disconnect. Starting or cancelling
  // a countdown never arms a restart or changes a later failure message.
  const handoff = useRef<{ action: PowerEvent['action']; until: number } | undefined>(undefined);
  const [failureCode, setFailureCode] = useState<string>();
  const triedWake = useRef(false);
  const stopBoot = useCallback(() => {
    window.clearTimeout(boot.current?.timer);
    boot.current = undefined;
    handoff.current = undefined;
    setBootProgress(undefined);
  }, []);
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
    triedWake.current = false;
    stopBoot();
    setHasFrame(false);
    setNativeState(initialNative);
    return () => {
      edits.current = {};
      window.clearTimeout(boot.current?.timer);
      boot.current = undefined;
      stage.current = { phase: 'idle' };
    };
  }, [sessionId, host.id, host.hostname, port, nativePluginId, stopBoot]);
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

  const fail = useCallback((reason: unknown, code?: SunshineEvent['startCode'], cause?: string) => {
    setFailureCode(cause);
    virtualRetry.current = false;
    stopBoot();
    setFailedAt(nativeProgress.current);
    setHasFrame(false);
    setNativeState(initialNative);
    setStartCode(code);
    setDetail(reason instanceof Error ? reason.message : String(reason ?? ''));
    transition('failed');
  }, [transition, stopBoot]);

  // The timer belongs to this particular session and endpoint. It never
  // outlives cancellation, approval, a changed address or a closed window.
  const scheduleBoot = useCallback((reason: BootReason, first = false) => {
    const { host, nativeTarget } = latest.current;
    if (!nativePluginId || nativeTarget) return false;
    if (first) {
      if (boot.current) return false;
      stopBoot();
      boot.current = { reason, until: Date.now() + BOOT_WINDOW_MS, tries: 0 };
      triedWake.current = true;
    }
    const job = boot.current;
    if (!job || job.reason !== reason) return false;
    // Ignore a duplicate network notification for the attempt that already
    // finished. In particular it must not bypass an in-flight wake request.
    if (job.timer !== undefined) return true;
    const delay = bootDelay(reason, job.tries, job.until - Date.now());
    if (delay === undefined) {
      fail('', undefined, 'boot_timeout');
      return true;
    }
    const attempt = ++job.tries;
    const { until } = job;
    transition('starting');
    setHasFrame(false);
    setNativeState(initialNative);
    setDetail('');
    // A suspended WebView may deliver a timer or wake reply minutes later.
    // An expired attempt must not start a new connection on resume.
    const expired = () => {
      if (boot.current !== job) return true;
      if (Date.now() < job.until) return false;
      fail('', undefined, 'boot_timeout');
      return true;
    };
    const queue = () => {
      if (expired()) return;
      window.clearTimeout(job.timer);
      const nextAt = Math.min(Date.now() + delay, until);
      const connectNow = () => {
        if (job.tries !== attempt || job.timer === undefined || expired()) return;
        window.clearTimeout(job.timer);
        job.timer = undefined;
        setBootProgress({ reason, until, state: 'connecting', attempt });
        setAttempt(count => count + 1);
      };
      job.timer = window.setTimeout(connectNow, nextAt - Date.now());
      setBootProgress({ reason, until, state: 'waiting', attempt, nextAt, connectNow });
    };
    if (first && reason === 'wake') {
      setBootProgress({ reason, until, state: 'waking' });
      job.timer = window.setTimeout(() => {
        if (boot.current === job) fail('', undefined, 'boot_timeout');
      }, job.until - Date.now());
      void nativeLan.wake(nativePluginId, host.hostname, wakeMac(host), !host.desktopWakeMac).then(queue, error => {
        if (!expired()) fail(wakeAdapterChanged(error)
          ? '这台电脑的网卡已变更。请先核对主机地址。' : '未能发送唤醒请求。请确认两台电脑在同一局域网。');
      });
    } else queue();
    return true;
  }, [nativePluginId, stopBoot, transition, fail]);

  useEffect(() => sunshine.subscribe(sessionId, event => {
    if (event.hostId !== latest.current.host.id || event.sessionId !== latest.current.sessionId) return;
    switch (event.type) {
      case 'approval':
        if (!nativePluginId || stage.current.phase === 'failed') break;
        stopBoot();
        nativeProgress.current = 'approval';
        if (typeof event.peerId !== 'string' || !event.peerId.trim()
          || typeof event.code !== 'string' || !event.code.trim()
          || typeof event.address !== 'string' || !event.address.trim() || !validGrant(event.permissions)) {
          fail('无法核对远程设备信息，请重新连接。');
          break;
        }
        setHasFrame(false);
        transition('starting');
        setNativeState({ ...initialNative, approval: {
          code: event.code, peerId: event.peerId, address: event.address,
          hostDecides: nativePluginId === 'terndock.remote' && event.hostDecides === true,
          passwordRequired: nativePluginId === 'terndock.remote' && event.passwordRequired === true,
          waitingForHost: nativePluginId === 'terndock.remote' && event.waitingForHost === true,
          unattendedAvailable: event.unattendedAvailable === true,
          identityChanged: event.identityChanged === true, needsRepair: event.needsRepair === true,
          known: event.known === true,
          label: typeof event.label === 'string' ? event.label.trim() : undefined,
          permissions: event.permissions,
        } });
        break;
      case 'grant':
        if (nativePluginId && stage.current.phase !== 'failed') {
          stopBoot();
          const grant = event.permissions;
          if (!validGrant(grant)) {
            fail('无法核对本次连接权限，请重新连接。');
            break;
          }
          nativeProgress.current = 'firstFrame';
          setNativeState(state => ({ ...state, approval: undefined, granted: true,
            peerId: typeof event.peerId === 'string' && /^[a-f0-9]{64}$/.test(event.peerId) ? event.peerId : undefined,
            permissions: grant }));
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
      case 'power':
        if (!nativePluginId || latest.current.nativeTarget || boot.current || stage.current.phase === 'failed' || !validPowerEvent(event)) break;
        handoff.current = event.state === 'confirming' || event.state === 'requested'
          ? { action: event.action, until: Date.now() + 30000 } : undefined;
        setNativeState(state => ({ ...state, power: event }));
        if (event.state === 'failed' && event.error) notify(event.error);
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
        if (nativePluginId && stage.current.phase !== 'failed') setNativeState(state => ({ ...state, video: true,
          followWindow: event.followWindow === true && latest.current.nativeTarget?.nativeSurfaceId.startsWith('app:') }));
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
            ...(paused && { microphone: false, power: undefined }),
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
        if (boot.current) stopBoot();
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
      case 'error': {
        if (nativePluginId && stage.current.phase === 'failed') break;
        if (nativePluginId && !latest.current.nativeTarget) {
          const sent = handoff.current;
          // A recent restart alone is not a reason to re-request access.
          // Require the adapter to confirm the transport actually timed out.
          if (sent && sent.until > Date.now() && event.code === 'power_disconnected') {
            if (sent.action === 'restart' && scheduleBoot('restart', true)) break;
            if (sent.action !== 'restart') {
              fail('', undefined, sent.action === 'shutdown' ? 'shutdown_sent' : 'sleep_sent');
              break;
            }
          }
          const job = boot.current;
          if (job && isUnanswered(event.code) && (job.timer !== undefined || nativeProgress.current === 'connecting')) {
            if (scheduleBoot(job.reason)) break;
          } else if (!job && !triedWake.current && !latest.current.detached &&
            mayAutoWake(event.code, latest.current.host.desktopAutoWake === true,
              latest.current.isVisible && !latest.current.restoredDisconnected && !reusePlayer,
              nativeProgress.current, !!wakeMac(latest.current.host)) && scheduleBoot('wake', true)) break;
        }
        fail(event.message, event.startCode, event.code);
        break;
      }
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
  }), [sessionId, fail, notify, confirmConfig, configure, transition, nativePluginId, normalize, scheduleBoot, stopBoot, reusePlayer]);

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
      setFailureCode(undefined);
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
        if (peer.pairingRejected) {
          fail('', undefined, 'pairing_rejected');
          return;
        }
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
      // The user has requested the app catalog for this connection. The
      // Host still decides whether to share apps. Do not modify saved grants.
      const stream = { ...latest.current.host, sunshineConfig: latest.current.nativeCatalog
        ? { ...sunshineConfig, extra: { ...extraGrant(sunshineConfig.extra), applications: true } }
        : sunshineConfig };
      if (nativeTarget) await sunshine.start(sessionId, stream, nativeTarget);
      else if (latest.current.nativeCatalog) await sunshine.start(sessionId, stream, undefined, true);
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

  const afterLogin = useCallback(() => {
    if (stage.current.phase === 'failed' || stage.current.phase === 'idle') scheduleBoot('login', true);
  }, [scheduleBoot]);

  // A boot can be initiated outside TD. Wait for this endpoint without
  // sending a wake packet, opening an RDP session or assuming it's logged out.
  const failedRequest = stage.current;
  const waitForHost = nativePluginId === 'terndock.remote' && !options.nativeTarget
    && !options.nativeCatalog && phase === 'failed'
    && (failureCode === 'boot_timeout' || (failedAt === 'connecting' && isUnanswered(failureCode)))
    ? () => {
      if (failedRequest === stage.current && stage.current.phase === 'failed') scheduleBoot('ready', true);
    } : undefined;

  const status = native?.recovering ? 'connecting' : playing || (options.nativeCatalog && native?.surfaces && native.granted && phase !== 'failed') ? 'connected' : phase === 'failed' || phase === 'idle' ? 'disconnected' : 'connecting';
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
    phase, playing, reconfiguring: hasFrame && phase === 'starting', detail, native, failedAt, failureCode,
    nativePreferences: native ? config : undefined,
    // Per-connection grants never become saved preferences or implicit consent on reconnect.
    config: native ? {
      ...config, viewOnly: config.viewOnly || !native.permissions.input || !!native.paused,
      audio: config.audio && native.permissions.sound && !native.paused,
      clipboard: config.clipboard && !native.paused && !!clipboardSyncDirections(config.extra, native.permissions.extra),
      gamepad: config.gamepad && native.permissions.gamepad && !native.paused,
      rumble: config.rumble && native.permissions.gamepad && !native.paused,
      microphone: native.microphone === true && !!native.permissions.extra?.microphone && !native.paused,
      ...(usesSunshineWebInput() && { codec: config.codec === 'av1' ? 'auto' as const : config.codec,
        channels: 2 as const, hdr: false, chroma444: false }),
    } : config,
    configure, stats, displays, notify, notice, reconnect, booting: bootProgress?.reason, bootProgress,
    wakeAndConnect: () => {
      if (stage.current.phase === 'failed' && !latest.current.detached && wakeMac(latest.current.host)) {
        scheduleBoot('wake', true);
      }
    },
    cancelBoot: () => {
      // Invalidate the timer before asynchronously leaving fullscreen.
      // The owning tab closes the transport, just as for a normal connection.
      if (!boot.current) return false;
      stopBoot();
      transition('idle');
      return true;
    },
    afterLogin, waitForHost,
    waitForLogin: bootProgress?.state === 'waiting' ? (open: () => boolean | void) => {
      // Never race a live approval or sign-in with a concurrent attempt.
      const job = boot.current;
      if (job?.timer === undefined || job.tries !== bootProgress.attempt || job.until !== bootProgress.until) return;
      if (open() === false || job !== boot.current) return;
      stopBoot();
      transition('idle');
    } : undefined,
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
