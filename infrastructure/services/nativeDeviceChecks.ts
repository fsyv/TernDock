import { resolveSettingsPlatform } from '../../domain/settingsSearchCatalog';
import { controllerSlots, sunshinePad } from '../../domain/sunshineWebInput';
import { netcattyBridge } from './netcattyBridge';

export interface ControllerSample {
  slot: number;
  buttons: number;
  triggers: [number, number];
  axes: [number, number, number, number];
  vibration?: boolean;
}
export type DeviceSample = { name: string; level: number } | { controllers: ControllerSample[] };
export type DeviceCheck = 'gamepad' | 'microphone';

type DeviceBridge = {
  core: {
    Channel: new (onMessage: (value: DeviceSample) => void) => unknown;
    invoke<T = void>(command: 'check_local_device' | 'control_local_check' | 'stage_display_driver', args: object): Promise<T>;
  };
};

function bridge() {
  const api = (window as Window & { __TAURI__?: DeviceBridge }).__TAURI__?.core;
  if (!api) throw new Error('unavailable');
  return api;
}

// Test the same API, slot order and dead zones that WebKit uses in a live
// session. Device names and raw controller IDs stay inside this local check.
let localPads: { id: number; stop(): void; vibrate(slot: number): Promise<void> } | undefined;

function checkWebKitPads(id: number, onSample: (sample: DeviceSample) => void): Promise<void> {
  if (localPads) return Promise.reject('busy');
  if (!navigator.getGamepads) return Promise.reject('gamepad');
  return new Promise((resolve, reject) => {
    const until = Date.now() + 15_000;
    let locked = false;
    const ready = () => !locked && !document.hidden && document.hasFocus() && Date.now() < until;
    let slots: (number | undefined)[] = [];
    let devices: (Gamepad | undefined)[] = [];
    let previous = '';
    const motors = new Set<GamepadHapticActuator>();
    const unregister = netcattyBridge.get()?.onAppLockRuntimeStateChanged?.(state => {
      locked = state.locked;
      if (locked) stop();
    });
    function stop(error?: string) {
      if (localPads?.id !== id) return;
      localPads = undefined;
      window.clearInterval(timer);
      unregister?.();
      for (const motor of motors) void motor.reset?.().catch(() => {});
      if (error) reject(error);
      else resolve();
    }
    function sample() {
      if (localPads?.id !== id) return;
      if (!ready()) return stop();
      try {
        ({ slots, devices } = controllerSlots(slots, Array.from(navigator.getGamepads()), 4));
        const controllers: ControllerSample[] = [];
        devices.forEach((device, slot) => {
          if (!device) return;
          const pad = sunshinePad(device);
          controllers.push({ slot, buttons: pad.buttons, triggers: [pad.leftTrigger, pad.rightTrigger],
            axes: [pad.leftX, pad.leftY, pad.rightX, pad.rightY], vibration: !!device.vibrationActuator?.playEffect });
        });
        const key = JSON.stringify(controllers);
        if (key !== previous) { onSample({ controllers }); previous = key; }
      } catch { stop('gamepad'); }
    }
    const timer = window.setInterval(sample, 32);
    localPads = {
      id, stop,
      async vibrate(slot) {
        const device = devices[slot];
        const current = ready() && device && navigator.getGamepads()[device.index];
        if (!current || !current.connected || current.id !== device?.id || !current.vibrationActuator?.playEffect) {
          throw new Error('vibration');
        }
        const motor = current.vibrationActuator;
        motors.add(motor);
        await motor.playEffect('dual-rumble', { duration: 250, strongMagnitude: 0.27, weakMagnitude: 0.18 });
      },
    };
    sample();
  });
}

export const deviceChecks = {
  async addDisplayDriver(zh: boolean) {
    return bridge().invoke<'cancelled' | 'restart' | 'staged'>('stage_display_driver', { zh });
  },
  async start(id: number, device: DeviceCheck, onSample: (sample: DeviceSample) => void) {
    if (device === 'gamepad' && resolveSettingsPlatform() === 'mac') return checkWebKitPads(id, onSample);
    const api = bridge();
    return api.invoke('check_local_device', { id, device, output: new api.Channel(onSample) });
  },
  async stop(id: number) {
    if (localPads?.id === id) return localPads.stop();
    await bridge().invoke('control_local_check', { id, slot: null });
  },
  async vibrate(id: number, slot: number) {
    if (localPads?.id === id) return localPads.vibrate(slot);
    await bridge().invoke('control_local_check', { id, slot });
  },
};
