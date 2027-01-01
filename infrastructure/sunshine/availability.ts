import { netcattyBridge } from '../services/netcattyBridge';

/** Keep synced host data intact. Only the running desktop knows whether it
 * can start a stream. Older builds did not publish this flag. */
export function isSunshineAvailable(): boolean {
  return netcattyBridge.get()?.sunshineAvailable !== false;
}

export function hasNativeAv1Decoder(): boolean {
  return netcattyBridge.get()?.nativeAv1 === true;
}

export function usesSunshineWebInput(): boolean {
  return netcattyBridge.get()?.sunshineWebInput === true;
}

export function usesNativeMouseCapture(): boolean {
  return netcattyBridge.get()?.sunshineMouseCapture === true;
}
