export type BootReason = 'wake' | 'restart' | 'login' | 'ready';
export const BOOT_WINDOW_MS = 120_000;
export type BootProgress = { reason: BootReason; until: number } & (
  | { state: 'waking' }
  | { state: 'waiting'; attempt: number; nextAt: number; connectNow: () => void }
  | { state: 'connecting'; attempt: number }
);

export function isUnanswered(code?: string) {
  return code === 'network_timeout' || code === 'network_unreachable';
}

// Wake once. Subsequent attempts are ordinary connections with fresh grants.
// A Host answering with any other outcome (including busy) ends the loop.
export function bootDelay(reason: BootReason, retries: number, remaining: number) {
  // Keep the same upper bound even if someone repeatedly skips the wait
  // or the wall clock moves backwards during startup.
  if (retries >= 12) return;
  const delay = retries === 0 ? { wake: 6500, restart: 15000, login: 1500, ready: 3000 }[reason]
    : Math.min(12000, 3000 * retries);
  return remaining > delay ? delay : undefined;
}

export function mayAutoWake(code: string | undefined, optedIn: boolean, manualOpen: boolean,
  stage: string, available: boolean) {
  return optedIn && manualOpen && stage === 'connecting' && available && isUnanswered(code);
}
