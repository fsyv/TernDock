import { useCallback, useEffect, useRef, useState } from 'react';
import { deviceChecks, type DeviceCheck, type DeviceSample } from '../../infrastructure/services/nativeDeviceChecks';

export type { ControllerSample } from '../../infrastructure/services/nativeDeviceChecks';

export function useDisplayDriver(zh: boolean, refresh: () => void) {
  const [result, setResult] = useState<string>();
  const current = useRef(true);
  useEffect(() => {
    current.current = true;
    return () => { current.current = false; };
  }, []);
  async function stage() {
    if (result === 'pending') return;
    setResult('pending');
    try {
      const status = await deviceChecks.addDisplayDriver(zh);
      if (!current.current) return;
      setResult(status === 'cancelled' ? undefined : status);
      if (status === 'staged') refresh();
    } catch (error) {
      if (current.current) setResult(String(error));
    }
  }
  return { stage, result };
}

// Checks run only in the main window and end in the native worker after 15s.
// Ignore the last queued sample if a previous check has already stopped.
let nextCheck = 0;

export function useNativeDeviceChecks() {
  const active = useRef<number | undefined>(undefined);
  const [device, setDevice] = useState<DeviceCheck>();
  const [sample, setSample] = useState<DeviceSample>();
  const [error, setError] = useState<string>();
  const [finished, setFinished] = useState(false);

  const stop = useCallback(() => {
    const id = active.current;
    if (id === undefined) return;
    active.current = undefined;
    setDevice(undefined);
    setSample(undefined);
    setFinished(false);
    void deviceChecks.stop(id).catch(() => {});
  }, []);
  useEffect(() => {
    function checkVisibility() {
      if (document.hidden) stop();
    }
    window.addEventListener('blur', stop);
    document.addEventListener('visibilitychange', checkVisibility);
    return () => {
      window.removeEventListener('blur', stop);
      document.removeEventListener('visibilitychange', checkVisibility);
      stop();
    };
  }, [stop]);

  async function start(kind: DeviceCheck) {
    if (active.current !== undefined) return;
    const id = ++nextCheck;
    active.current = id;
    setDevice(kind);
    setFinished(false);
    setError(undefined);
    setSample(undefined);
    try {
      await deviceChecks.start(id, kind, value => {
        if (active.current === id) setSample(value);
      });
      if (active.current === id) setFinished(true);
    } catch (reason) {
      if (active.current === id) setError(String(reason));
    } finally {
      if (active.current === id) {
        active.current = undefined;
        setSample(undefined);
        setDevice(undefined);
      }
    }
  }

  async function vibrate(slot: number) {
    const id = active.current;
    if (id === undefined || device !== 'gamepad') return;
    setError(undefined);
    try {
      await deviceChecks.vibrate(id, slot);
    } catch {
      if (active.current === id) setError('vibration');
    }
  }
  return { device, start, stop, sample, vibrate, error, finished };
}
