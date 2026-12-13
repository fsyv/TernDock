import { useEffect, useRef, useState } from 'react';
import { VIRTUAL_SECONDARY_ID } from '../../domain/sunshine';
import { sunshine, type SunshineDisplays } from '../../infrastructure/sunshine/bridge';
import { useSunshineText } from './useSunshineText';

// /displays can lag behind the current capture for three seconds at sign-in.
const INVENTORY_RECHECK_MS = 3100;

function capturedDisplay(inventory: SunshineDisplays) {
  const { currentId, captureOutputId, displays } = inventory;
  if (!currentId || (captureOutputId && captureOutputId !== currentId)) return;
  // A driver can reuse the same output ID while the cached list still
  // describes the old monitor. Do not offer another VDD on a conflicting ID.
  return displays.find(d => d.id === currentId && d.active !== false && d.selectable !== false
    && (inventory.currentVirtual == null || d.isVirtual == null || inventory.currentVirtual === d.isVirtual));
}

/** One inventory and one set of in-flight operations for the strip and panel. */
export function useSunshineDisplays(sessionId: string, playing: boolean, displayId: string, panelOpen: boolean) {
  const text = useSunshineText();
  const [revision, setRevision] = useState(0);
  const [snapshot, setSnapshot] = useState<{ sessionId: string; displayId: string; data: SunshineDisplays }>();
  const inventory = playing && snapshot?.sessionId === sessionId && snapshot.displayId === displayId ? snapshot.data : undefined;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const generation = useRef(0);
  const lastRead = useRef(0);
  const wasOpen = useRef(false);

  useEffect(() => {
    if (!playing) {
      setSnapshot(undefined);
      setError('');
      setMessage('');
      setBusy(true);
      return;
    }
    const token = ++generation.current;
    let timer: ReturnType<typeof setTimeout> | undefined;
    setBusy(true);
    setError('');
    async function read(allowRetry: boolean) {
      if (token !== generation.current) return;
      try {
        const value = await sunshine.displays(sessionId);
        if (token !== generation.current) return;
        lastRead.current = Date.now();
        setSnapshot({ sessionId, displayId, data: value });
        if (allowRetry && !capturedDisplay(value)) {
          timer = setTimeout(() => void read(false), INVENTORY_RECHECK_MS);
          return;
        }
      } catch (reason) {
        if (token !== generation.current) return;
        setSnapshot(undefined);
        setError(String(reason));
      }
      setBusy(false);
    }
    // Skip superseded mounts before starting a native request.
    void Promise.resolve().then(() => read(true));
    return () => {
      generation.current = token + 1;
      clearTimeout(timer);
    };
  }, [revision, sessionId, displayId, playing]);

  function refresh() {
    setMessage('');
    setRevision(n => n + 1);
  }
  useEffect(() => {
    if (panelOpen && !wasOpen.current && playing && !busy
        && ((!inventory && error) || (inventory && !error && Date.now() - lastRead.current >= INVENTORY_RECHECK_MS))) {
      refresh();
    }
    wasOpen.current = panelOpen;
  }, [panelOpen, playing, inventory, busy, error]);

  async function act(operation: () => Promise<string | void>): Promise<boolean | undefined> {
    if (!playing || busy) return;
    const token = generation.current;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      const result = await operation();
      if (token !== generation.current) return;
      if (result) {
        setMessage(result);
        setRevision(n => n + 1);
      }
      return true;
    } catch (reason) {
      if (token !== generation.current) return;
      setError(String(reason));
      return false;
    } finally {
      if (token === generation.current) setBusy(false);
    }
  }

  const fixed = inventory?.captureOutputId;
  const output = inventory && capturedDisplay(inventory);
  const liveCapture = inventory?.currentId && (!fixed || fixed === inventory.currentId)
    ? inventory.currentName : undefined;
  const active = inventory?.displays.filter(d => d.active !== false) ?? [];
  const selectable = active.filter(d => d.selectable !== false);
  const primary = selectable.find(d => d.primary && !d.isVirtual);
  const returnTarget = !fixed && output?.isVirtual && primary ? primary.id : undefined;
  const canRequestVirtual = !!output && !fixed && !output.isVirtual && inventory?.vddState === 'ready'
    && active.length === selectable.length && !active.some(d => d.isVirtual) && displayId !== VIRTUAL_SECONDARY_ID;

  return {
    inventory, output, active, selectable, fixed, liveCapture, returnTarget, canRequestVirtual,
    busy: !playing || busy, error, message, refresh,
    setScale: (scale: number) => act(async () => {
      if ((!output && !liveCapture) || !inventory?.currentId || !inventory.scales?.includes(scale)) return;
      const result = await sunshine.displayScale(sessionId, inventory.currentId, scale);
      return result.effective ? text('缩放已生效', 'Scaling applied')
        : result.restartRequired ? text('主机提示需要重新登录。', 'The host requires a new sign-in.')
          : text('已请求更改，尚未确认生效。', 'Requested. The change is not confirmed yet.');
    }),
  };
}

export type SunshineDisplayState = ReturnType<typeof useSunshineDisplays>;
