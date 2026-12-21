import type { NativeDesktopGrant } from '@netcatty/plugin-contract';
import { providerCatalog } from '../../packages/plugin-sdk/src/providers';
import type { DesktopProtocol } from './builtins';

export type DesktopAdapter = DesktopProtocol | 'native';

export interface DesktopRuntime {
  grant?: NativeDesktopGrant;
  paused?: boolean;
  hasInventory?: boolean;
  childView?: boolean;
  dynamicResize?: boolean;
  webInput?: boolean;
  features?: readonly string[];
}

const common = {
  input: true, sound: true, clipboard: true, assistant: true, gamepad: false,
  highDpi: false, dynamicResize: false, multiMonitor: false, canvasScreens: false,
  folders: false, usb: false, secureAttention: false, reconnect: true,
  applications: false, displayManager: false, switchDisplay: false, independentViews: false,
  windowActions: false,
  paste: true, microphone: false, nativeTransfers: false, nativeDisplays: false, nativePrivacy: false, nativeCurtain: false,
};
export type DesktopCapabilities = Readonly<typeof common>;

// Built-ins are composed from TD's own adapters. An extension must additionally
// receive the active session's grants. Inventory hints cannot grant access.
export const desktopProviders = providerCatalog({
  rdp: () => ({
    ...common, highDpi: true, dynamicResize: true, multiMonitor: true, folders: true, secureAttention: true,
  }),
  vnc: (runtime: DesktopRuntime) => ({
    ...common, sound: false, dynamicResize: runtime.dynamicResize === true, canvasScreens: true,
  }),
  sunshine: (runtime: DesktopRuntime) => ({
    ...common, gamepad: true, applications: true, displayManager: true, secureAttention: true, microphone: true,
    dynamicResize: true, folders: true, usb: !runtime.webInput,
  }),
  native: (runtime: DesktopRuntime) => {
    const grant = runtime.paused ? undefined : runtime.grant;
    const input = grant?.input === true;
    const extra = grant?.extra;
    const transfer = [extra?.images, extra?.files].some(d => d?.toHost || d?.toViewer);
    const has = (feature: string) => runtime.features?.includes(feature) === true;
    return {
      ...common, input, sound: grant?.sound === true,
      clipboard: grant?.clipboard === true || !!extra?.clipboard.toHost || !!extra?.clipboard.toViewer,
      paste: input && (grant?.clipboard === true || !!extra?.clipboard.toHost),
      microphone: !!extra?.microphone && has('microphone'),
      nativeTransfers: transfer && has('transfers'),
      nativeDisplays: !!extra?.virtualDisplays && has('displayManager'),
      nativeCurtain: input && extra?.curtain === true && has('curtain'),
      nativePrivacy: !!extra?.virtualDisplays && !!extra.privacy && has('privacy'),
      assistant: input && grant?.assistant === true, gamepad: input && grant?.gamepad === true,
      reconnect: false, dynamicResize: !!grant, switchDisplay: !!grant && !runtime.childView,
      independentViews: !!grant && runtime.hasInventory === true,
      windowActions: input && !!extra?.applications && !!runtime.childView && has('window'),
    };
  },
} satisfies Record<DesktopAdapter, (runtime: DesktopRuntime) => DesktopCapabilities>);

export function desktopCapabilities(adapter: DesktopAdapter, runtime: DesktopRuntime = {}): DesktopCapabilities {
  return desktopProviders[adapter](runtime);
}
