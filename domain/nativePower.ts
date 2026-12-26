export const powerActions = ['sleep', 'restart', 'shutdown'] as const;
export type PowerAction = typeof powerActions[number];
export type PowerRequest = { action: PowerAction } | { action: 'cancel'; requestId: number };
export type PowerEvent = {
  type: 'power';
  action: PowerAction;
  requestId: number;
  state: 'pending' | 'confirming' | 'cancelled' | 'requested' | 'failed';
  seconds: number;
  deadline?: number;
  error?: string;
};

export function validPowerEvent(value: unknown): value is PowerEvent {
  if (!value || typeof value !== 'object') return false;
  const e = value as PowerEvent;
  return e.type === 'power' && powerActions.includes(e.action)
    && ['pending', 'confirming', 'cancelled', 'requested', 'failed'].includes(e.state)
    && Number.isInteger(e.requestId) && e.requestId > 0 && e.requestId <= 0xffffffff
    && Number.isInteger(e.seconds) && e.seconds >= 0 && e.seconds <= 15
    && (e.state === 'pending' || e.seconds === 0)
    && (e.state === 'pending'
      ? typeof e.deadline === 'number' && Number.isSafeInteger(e.deadline) && e.deadline > 0
      : e.deadline === undefined)
    && (e.error === undefined || (typeof e.error === 'string' && e.error.length <= 512));
}
