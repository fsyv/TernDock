import { localStorageAdapter } from '../infrastructure/persistence/localStorageAdapter';

// A new settings webview may not have subscribed yet. Consume once on mount
// or via the storage event if the settings window is already open.
const key = 'terndock.openSyncSettings';

export function requestSyncSettings() {
  localStorageAdapter.write(key, Date.now());
}

export function listenForSyncSettings(open: () => void) {
  const consume = () => {
    const requestedAt = localStorageAdapter.read<number>(key);
    if (requestedAt == null) return;
    localStorageAdapter.remove(key);
    const age = Date.now() - requestedAt;
    if (age >= 0 && age < 30_000) open();
  };
  const onStorage = (event: StorageEvent) => {
    if (event.key === key && event.newValue) consume();
  };
  window.addEventListener('storage', onStorage);
  consume();
  return () => window.removeEventListener('storage', onStorage);
}
