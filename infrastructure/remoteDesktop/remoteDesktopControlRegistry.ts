import { waitForRemoteInput } from './remoteInputTiming';
import type { DesktopControlProtocol, RemoteDesktopAction } from '../../domain/remoteDesktopActionCodec';
import {
  isRemoteDesktopAiReadBlocked, onRemoteDesktopViewportChange, subscribeRemoteDesktopAiReadBlocked,
} from './remoteDesktopSnapshotRegistry';

export type RemoteDesktopControlErrorCode =
  | 'AI_READ_BLOCKED'
  | 'SESSION_VIEW_ONLY'
  | 'SESSION_DISCONNECTED'
  | 'SCREEN_CHANGED'
  | 'UNAVAILABLE'
  | 'USER_PREEMPTED'
  | 'ABORTED'
  | 'INVALID_ACTIONS'
  | 'TARGET_NOT_FOREGROUND'
  | 'OUTSIDE_TARGET'
  | 'ACTION_FAILED';

// Do not forward host-provided text into MCP replies or activity logs.
export class RemoteDesktopInputRejection extends Error {
  constructor(readonly reason: 'background' | 'outside' | 'inactive') {
    super('The host rejected input for the requested view.');
  }
}

export interface RemoteDesktopControllerState {
  connected: boolean;
  viewOnly: boolean;
  localInputHeld?: boolean;
  protocol: DesktopControlProtocol;
  hostLabel?: string;
  hostname?: string;
  desktopWidth: number;
  desktopHeight: number;
}

export interface RemoteDesktopPerformActionOptions {
  signal?: AbortSignal;
}

export interface RemoteDesktopController {
  performAction: (
    action: RemoteDesktopAction,
    options?: RemoteDesktopPerformActionOptions,
  ) => Promise<void> | void;
  releaseAllInputs: () => void;
  getState: () => RemoteDesktopControllerState;
}

export interface RemoteDesktopAiControlState {
  sessionId: string;
  aiControlling: boolean;
  chatSessionId?: string;
  startedAt?: number;
  currentActionIndex?: number;
  totalActions?: number;
  currentAction?: RemoteDesktopAction;
}

export interface RemoteDesktopActionEvent {
  id: string;
  sessionId: string;
  action: RemoteDesktopAction;
  index: number;
  total: number;
  phase: 'start' | 'end' | 'preempted';
  timestamp: number;
}

export interface ExecuteRemoteDesktopActionsOptions {
  abortSignal?: AbortSignal;
  chatSessionId?: string;
  /** Inter-action pacing delay in ms (default 20; pass 0 for fast tests). */
  interActionDelayMs?: number;
}

export type ExecuteRemoteDesktopActionsResult =
  | {
      ok: true;
      sessionId: string;
      protocol: DesktopControlProtocol;
      hostLabel?: string;
      hostname?: string;
      completedActions: number;
      totalActions: number;
      durationMs: number;
    }
  | {
      ok: false;
      code: RemoteDesktopControlErrorCode;
      error: string;
      sessionId: string;
      protocol?: DesktopControlProtocol;
      hostLabel?: string;
      hostname?: string;
      completedActions: number;
      totalActions: number;
      durationMs: number;
      preemptReason?: string;
    };

interface ActiveControlRun {
  stop: (code: RemoteDesktopControlErrorCode, error: string, reason?: string) => void;
  chatSessionId?: string;
  startedAt: number;
  totalActions: number;
  currentActionIndex?: number;
  currentAction?: RemoteDesktopAction;
}

const DEFAULT_INTER_ACTION_DELAY_MS = 20;

const controllers = new Map<string, RemoteDesktopController>();
const activeRuns = new Map<string, ActiveControlRun>();
const controlStateListeners = new Map<string, Set<(state: RemoteDesktopAiControlState) => void>>();
const actionEventListeners = new Map<string, Set<(event: RemoteDesktopActionEvent) => void>>();

let actionEventSeq = 0;

function nextActionEventId(): string {
  actionEventSeq += 1;
  return `rdact-${Date.now().toString(36)}-${actionEventSeq}`;
}

function buildAiControlState(sessionId: string): RemoteDesktopAiControlState {
  const run = activeRuns.get(sessionId);
  if (!run) {
    return {
      sessionId,
      aiControlling: false,
    };
  }
  return {
    sessionId,
    aiControlling: true,
    chatSessionId: run.chatSessionId,
    startedAt: run.startedAt,
    currentActionIndex: run.currentActionIndex,
    totalActions: run.totalActions,
    currentAction: run.currentAction,
  };
}

function emitControlState(sessionId: string): void {
  const listeners = controlStateListeners.get(sessionId);
  if (!listeners || listeners.size === 0) return;
  const snapshot = buildAiControlState(sessionId);
  for (const listener of listeners) {
    try {
      listener(snapshot);
    } catch {
      // UI listener errors must never break AI control cleanup.
    }
  }
}

function emitActionEvent(event: RemoteDesktopActionEvent): void {
  const listeners = actionEventListeners.get(event.sessionId);
  if (!listeners || listeners.size === 0) return;
  for (const listener of listeners) {
    try {
      listener(event);
    } catch {
      // Ignore UI subscriber errors.
    }
  }
}

function safeReleaseAllInputs(controller: RemoteDesktopController | undefined): void {
  if (!controller) return;
  try {
    controller.releaseAllInputs();
  } catch {
    // Best-effort input release; never throw during abort/preempt cleanup.
  }
}

/**
 * Register the input controller for a live RDP, VNC or Sunshine session.
 * Returns an unsubscribe function that cleans up only if this controller is still active.
 */
export function registerRemoteDesktopController(
  sessionId: string,
  controller: RemoteDesktopController,
): () => void {
  if (controllers.get(sessionId) !== controller) {
    activeRuns.get(sessionId)?.stop('SESSION_DISCONNECTED', 'Remote desktop controller changed.');
  }
  controllers.set(sessionId, controller);
  return () => {
    if (controllers.get(sessionId) === controller) {
      activeRuns.get(sessionId)?.stop('SESSION_DISCONNECTED', 'Remote desktop controller detached.');
      controllers.delete(sessionId);
    }
  };
}

export function hasRemoteDesktopController(sessionId: string): boolean {
  return controllers.has(sessionId);
}

export function getRemoteDesktopControllerState(sessionId: string): RemoteDesktopControllerState | null {
  const controller = controllers.get(sessionId);
  if (!controller) return null;
  try {
    return controller.getState();
  } catch {
    return null;
  }
}

export function getRemoteDesktopAiControlState(sessionId: string): RemoteDesktopAiControlState {
  return buildAiControlState(sessionId);
}

export function isRemoteDesktopAiControlling(sessionId: string): boolean {
  return activeRuns.has(sessionId);
}

export function subscribeRemoteDesktopAiControlState(
  sessionId: string,
  listener: (state: RemoteDesktopAiControlState) => void,
): () => void {
  let set = controlStateListeners.get(sessionId);
  if (!set) {
    set = new Set();
    controlStateListeners.set(sessionId, set);
  }
  set.add(listener);
  return () => {
    const current = controlStateListeners.get(sessionId);
    if (!current) return;
    current.delete(listener);
    if (current.size === 0) controlStateListeners.delete(sessionId);
  };
}

export function subscribeRemoteDesktopActionEvents(
  sessionId: string,
  listener: (event: RemoteDesktopActionEvent) => void,
): () => void {
  let set = actionEventListeners.get(sessionId);
  if (!set) {
    set = new Set();
    actionEventListeners.set(sessionId, set);
  }
  set.add(listener);
  return () => {
    const current = actionEventListeners.get(sessionId);
    if (!current) return;
    current.delete(listener);
    if (current.size === 0) actionEventListeners.delete(sessionId);
  };
}

/**
 * Called by `RemoteDesktopPane` / `RemoteDesktopAiOverlay` when the human user
 * clicks, moves, presses a key, or hits Stop while AI is controlling the session.
 * Immediately releases all held inputs and flags the active action sequence to stop.
 */
export function preemptRemoteDesktopControl(sessionId: string, reason?: string): boolean {
  const run = activeRuns.get(sessionId);
  if (!run) return false;
  run.stop('USER_PREEMPTED', 'User took control of the remote desktop. AI action sequence paused.', reason);
  return true;
}

/**
 * Execute a validated sequence of AI Computer Use actions against a registered
 * VNC, RDP or Sunshine session controller, enforcing privacy lock, view-only lock,
 * connection state, abort signal, and physical user preemption between every action.
 */
export async function executeRemoteDesktopActions(
  sessionId: string,
  actions: readonly RemoteDesktopAction[],
  options?: ExecuteRemoteDesktopActionsOptions,
): Promise<ExecuteRemoteDesktopActionsResult> {
  const startedAt = Date.now();
  const totalActions = actions.length;

  if (isRemoteDesktopAiReadBlocked(sessionId)) {
    return {
      ok: false,
      code: 'AI_READ_BLOCKED',
      error: 'AI control is blocked for this remote desktop session by the privacy lock.',
      sessionId,
      completedActions: 0,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  }

  const controller = controllers.get(sessionId);
  if (!controller) {
    return {
      ok: false,
      code: 'UNAVAILABLE',
      error: 'Remote desktop input controller is unavailable for this session. Ensure the desktop tab is connected.',
      sessionId,
      completedActions: 0,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  }

  const state = controller.getState();
  if (!state.connected) {
    return {
      ok: false,
      code: 'SESSION_DISCONNECTED',
      error: 'Remote desktop session is disconnected. Ask the user to reconnect it first.',
      sessionId,
      protocol: state.protocol,
      hostLabel: state.hostLabel,
      hostname: state.hostname,
      completedActions: 0,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  }

  if (state.viewOnly) {
    return {
      ok: false,
      code: 'SESSION_VIEW_ONLY',
      error: 'Remote desktop session is in view-only mode. Ask the user to disable view-only mode before controlling the desktop.',
      sessionId,
      protocol: state.protocol,
      hostLabel: state.hostLabel,
      hostname: state.hostname,
      completedActions: 0,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  }

  if (totalActions === 0) {
    return {
      ok: false,
      code: 'INVALID_ACTIONS',
      error: 'At least one remote desktop action is required.',
      sessionId,
      protocol: state.protocol,
      hostLabel: state.hostLabel,
      hostname: state.hostname,
      completedActions: 0,
      totalActions: 0,
      durationMs: Date.now() - startedAt,
    };
  }

  if (state.localInputHeld) {
    return {
      ok: false,
      code: 'USER_PREEMPTED',
      error: 'The user is holding a mouse button or key on this desktop.',
      sessionId,
      protocol: state.protocol,
      completedActions: 0,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  }

  const abortSignal = options?.abortSignal;
  const interActionDelayMs = typeof options?.interActionDelayMs === 'number'
    && Number.isFinite(options.interActionDelayMs)
    ? Math.max(0, options.interActionDelayMs)
    : DEFAULT_INTER_ACTION_DELAY_MS;

  // Preempt any overlapping active run for this session before starting a new one.
  if (activeRuns.has(sessionId)) {
    preemptRemoteDesktopControl(sessionId, 'superseded');
  }

  let completedActions = 0;
  let failure: Extract<ExecuteRemoteDesktopActionsResult, { ok: false }> | undefined;
  const runAbortController = new AbortController();
  const { signal } = runAbortController;
  const run: ActiveControlRun = {
    chatSessionId: options?.chatSessionId,
    startedAt,
    totalActions,
    // Release synchronously and only once. After takeover the user's own
    // mouse or keyboard events may already have started a new gesture.
    stop(code, error, reason) {
      if (failure) return;
      failure = {
        ok: false,
        code,
        error,
        sessionId,
        protocol: state.protocol,
        hostLabel: state.hostLabel,
        hostname: state.hostname,
        completedActions,
        totalActions,
        durationMs: Date.now() - startedAt,
        ...(reason ? { preemptReason: reason } : {}),
      };
      runAbortController.abort(reason || code);
      if (activeRuns.get(sessionId) === run && reason !== 'local-held') safeReleaseAllInputs(controller);
    },
  };
  activeRuns.set(sessionId, run);
  const onAbort = () => run.stop('ABORTED', 'AI remote desktop action sequence was aborted.');
  abortSignal?.addEventListener('abort', onAbort, { once: true });
  const stopWatchingViewport = onRemoteDesktopViewportChange(sessionId, () => {
    run.stop('SCREEN_CHANGED', 'The visible display changed. Read the current screen before continuing.');
  });
  const unsubscribe = subscribeRemoteDesktopAiReadBlocked(sessionId, (blocked) => {
    if (blocked) run.stop('AI_READ_BLOCKED', 'The session privacy lock stopped AI control.');
  });

  try {
    if (abortSignal?.aborted) onAbort();
    emitControlState(sessionId);
    for (let i = 0; i < actions.length; i += 1) {
      if (failure) return failure;
      const liveState = getRemoteDesktopControllerState(sessionId);
      if (!liveState?.connected) {
        run.stop('SESSION_DISCONNECTED', 'Remote desktop session disconnected during AI control.');
      } else if (liveState.viewOnly) {
        run.stop('SESSION_VIEW_ONLY', 'Remote desktop session switched to view-only mode during AI control.');
      } else if (liveState.localInputHeld) {
        run.stop('USER_PREEMPTED', 'The user is holding a mouse button or key on this desktop.', 'local-held');
      }
      if (failure) return failure;

      const action = actions[i];
      run.currentActionIndex = i;
      run.currentAction = action;
      emitControlState(sessionId);
      const publish = (phase: RemoteDesktopActionEvent['phase']) => emitActionEvent({
        id: nextActionEventId(), sessionId, action, index: i, total: totalActions, phase, timestamp: Date.now(),
      });
      if (failure) return failure;
      publish('start');
      if (!signal.aborted) {
        try {
          if (action.type === 'wait') {
            await waitForRemoteInput(action.ms, signal);
          } else {
            await controller.performAction(action, { signal });
          }
        } catch (err) {
          if (err instanceof RemoteDesktopInputRejection) {
            const caution = 'Some input may have taken effect. Read the screen and verify the target before continuing. Do not replay automatically.';
            switch (err.reason) {
              case 'background':
                run.stop('TARGET_NOT_FOREGROUND', 'The target app is not in the foreground on the host. ' + caution);
                break;
              case 'outside':
                run.stop('OUTSIDE_TARGET', 'The pointer is outside the target window. ' + caution);
                break;
              default:
                run.stop('SCREEN_CHANGED', 'The target view or its permissions changed. ' + caution);
            }
          } else {
            run.stop('ACTION_FAILED', err instanceof Error ? err.message : 'Failed to execute remote desktop action.');
          }
        }
      }
      if (failure) {
        if (failure.code === 'USER_PREEMPTED') publish('preempted');
        return failure;
      }
      completedActions += 1;
      publish('end');
      if (i < actions.length - 1 && interActionDelayMs > 0) {
        await waitForRemoteInput(interActionDelayMs, signal);
      }
    }

    return {
      ok: true,
      sessionId,
      protocol: state.protocol,
      hostLabel: state.hostLabel,
      hostname: state.hostname,
      completedActions,
      totalActions,
      durationMs: Date.now() - startedAt,
    };
  } finally {
    stopWatchingViewport();
    unsubscribe();
    abortSignal?.removeEventListener('abort', onAbort);
    if (activeRuns.get(sessionId) === run) {
      activeRuns.delete(sessionId);
    }
    emitControlState(sessionId);
  }
}

export function resetRemoteDesktopControlRegistryForTests(): void {
  controllers.clear();
  activeRuns.clear();
  controlStateListeners.clear();
  actionEventListeners.clear();
}
