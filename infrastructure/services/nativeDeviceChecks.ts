export interface ControllerSample {
  slot: number;
  buttons: number;
  triggers: [number, number];
  axes: [number, number, number, number];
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

export const deviceChecks = {
  async addDisplayDriver(zh: boolean) {
    return bridge().invoke<'cancelled' | 'restart' | 'staged'>('stage_display_driver', { zh });
  },
  async start(id: number, device: DeviceCheck, onSample: (sample: DeviceSample) => void) {
    const api = bridge();
    return api.invoke('check_local_device', { id, device, output: new api.Channel(onSample) });
  },
  async stop(id: number) {
    await bridge().invoke('control_local_check', { id, slot: null });
  },
  async vibrate(id: number, slot: number) {
    await bridge().invoke('control_local_check', { id, slot });
  },
};
