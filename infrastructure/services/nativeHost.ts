import { validHostEvent, type HostCommand, type HostEvent } from '../../domain/nativeHost';

type HostEnvelope = { pluginId: string; event: unknown };
interface SettingsBridge {
  core: { invoke(command: 'native_host', args: { pluginId: string; command: HostCommand }): Promise<void> };
  webviewWindow: {
    getCurrentWebviewWindow(): {
      label: string;
      listen(name: 'td-native-host', handler: (message: { payload: HostEnvelope }) => void): Promise<() => void>;
    };
  };
}

function settingsWindow() {
  const api = (window as Window & { __TAURI__?: SettingsBridge }).__TAURI__;
  const current = api?.webviewWindow?.getCurrentWebviewWindow();
  if (!api || current?.label !== 'settings') throw new Error('Open Host in the TernDock settings window.');
  return { api, current };
}

// No caller-supplied plugin or window id. The native handler binds the
// review and decision to the current window and one pending offer.
export async function reviewHostOffer(command: HostCommand | { type: 'review' }) {
  const api = (window as Window & { __TAURI__?: {
    core: { invoke(name: string, args: unknown): Promise<unknown> };
  } }).__TAURI__;
  if (!api) throw new Error('Host review unavailable');
  return api.core.invoke('native_host_consent', { command });
}

export const nativeHost = {
  async subscribe(pluginId: string, handler: (event: HostEvent) => void) {
    return settingsWindow().current.listen('td-native-host', ({ payload }) => {
      if (payload?.pluginId !== pluginId) return;
      handler(validHostEvent(payload.event) ? payload.event : { type: 'error', message: 'Invalid Host response' });
    });
  },
  async send(pluginId: string, command: HostCommand) {
    await settingsWindow().api.core.invoke('native_host', { pluginId, command });
  },
};
