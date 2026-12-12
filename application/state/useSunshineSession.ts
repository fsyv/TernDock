import { useCallback, useEffect, useRef, useState } from 'react';
import type { Host } from '../../domain/models';
import { getSunshinePort, normalizeSunshineConfig, VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { terminalReconnectRegistry } from './terminalReconnectRegistry';

export type SunshineSessionStatus = 'connecting' | 'connected' | 'disconnected';
type Phase = 'idle' | 'probing' | 'pairing' | 'starting' | 'playing' | 'failed';

type Options = {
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
  const [stats, setStats] = useState<SunshineEvent>();
  const [displays, setDisplays] = useState<{ id: string; name: string }[]>([]);
  const [startCode, setStartCode] = useState<SunshineEvent['startCode']>();
  const [virtualAvailable, setVirtualAvailable] = useState(false);
  const virtualRetry = useRef(false);
  const port = getSunshinePort(host);
  const [config, setConfig] = useState(() => normalizeSunshineConfig({ ...host.sunshineConfig, port }));
  // A detached window receives a one-time host snapshot. Keep its confirmed
  // preferences separate from optimistic edits until the native event arrives.
  const confirmedConfig = useRef(config);
  const edits = useRef<{ sending?: SunshineConfig; queued?: SunshineConfig }>({});
  const confirmConfig = useCallback((next: Required<SunshineConfig>) => {
    confirmedConfig.current = next;
    const { sending, queued } = edits.current;
    setConfig(sending || queued ? normalizeSunshineConfig({ ...next, ...sending, ...queued }) : next);
  }, []);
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
    return () => {
      edits.current = {};
      stage.current = { phase: 'idle' };
    };
  }, [sessionId, host.id, host.hostname, port]);
  useEffect(() => {
    confirmConfig(normalizeSunshineConfig({ ...host.sunshineConfig, port }));
  }, [sessionId, host.id, host.hostname, host.sunshineConfig, port, confirmConfig]);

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
        const next = normalizeSunshineConfig({ ...confirmedConfig.current, ...batch.sending });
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
  }, [sessionId, host.id, notify, confirmConfig]);

  useEffect(() => {
    virtualRetry.current = false;
    setVirtualAvailable(false);
  }, [sessionId, host.id, host.hostname, port]);

  const fail = useCallback((reason: unknown, code?: SunshineEvent['startCode']) => {
    virtualRetry.current = false;
    setHasFrame(false);
    setStartCode(code);
    setDetail(reason instanceof Error ? reason.message : String(reason ?? ''));
    transition('failed');
  }, [transition]);

  useEffect(() => sunshine.subscribe(sessionId, event => {
    if (event.hostId !== latest.current.host.id || event.sessionId !== latest.current.sessionId) return;
    switch (event.type) {
      case 'reconnecting':
        if (stage.current.phase === 'failed') break;
        if (stage.current.phase !== 'starting') setDetail('');
        transition('starting');
        setStats(undefined);
        break;
      case 'ready':
        if (stage.current.phase === 'failed') break;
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
        if (event.displays) setDisplays(event.displays);
        setVirtualAvailable(event.vddState === 'ready' && !event.captureOutputId);
        break;
      case 'config':
      case 'patch': {
        const update = event.type === 'config' ? event.config : event.patch;
        if (update) confirmConfig(normalizeSunshineConfig({ ...confirmedConfig.current, ...update }));
        break;
      }
      default:
        if (latest.current.isVisible) latest.current.onAction(event);
    }
  }), [sessionId, fail, notify, confirmConfig, configure, transition]);

  useEffect(() => {
    if (isVisible && !restoredDisconnected && !attempt && stage.current.phase === 'idle') {
      transition(reusePlayer ? 'starting' : 'probing');
      setAttempt(1);
    }
  }, [attempt, reusePlayer, isVisible, restoredDisconnected, transition]);

  useEffect(() => {
    if (!attempt) return;
    let closed = false;
    let request = stage.current;
    const connect = async () => {
      setDetail('');
      setStartCode(undefined);
      setStats(undefined);
      if (!reusePlayer || attempt > 1) {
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
      await sunshine.start(sessionId, { ...latest.current.host, sunshineConfig });
    };
    void connect().catch(reason => {
      if (!closed && request === stage.current) fail(reason);
    });
    return () => { closed = true; };
  }, [sessionId, host.id, host.hostname, port, attempt, reusePlayer, fail, transition]);

  const reconnect = useCallback(() => {
    const current = stage.current.phase;
    if (current === 'playing') {
      const request = transition('starting');
      setDetail('');
      setStats(undefined);
      void sunshine.command(sessionId, 'reconnect').catch(reason => {
        if (request === stage.current) fail(reason);
      });
    } else if (current === 'failed' || current === 'idle' || current === 'pairing') {
      transition('probing');
      setAttempt(count => count + 1);
    }
  }, [sessionId, fail, transition]);

  const status = playing ? 'connected' : phase === 'failed' || phase === 'idle' ? 'disconnected' : 'connecting';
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
  const offerVirtual = phase === 'failed' && displayIssue && virtualAvailable && config.displayId !== VIRTUAL_SECONDARY_ID;

  return {
    phase, playing, reconfiguring: hasFrame && phase === 'starting', detail, config, configure, stats, displays, notify, notice, reconnect,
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
