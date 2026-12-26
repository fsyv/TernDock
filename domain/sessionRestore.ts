import type { TerminalSession, Workspace, WorkspaceNode } from "./models";
import { collectSessionIds, createEmptyWorkspaceRoot } from "./workspace";
import { pruneSnapshotRoot, snapshotSessionSettings, uniqueSnapshotIds, type SessionSnapshotSettings } from "./sessionSnapshot";

export const SESSION_RESTORE_VERSION = 1 as const;

export type RestoredTerminalSession = SessionSnapshotSettings & {
  id: string;
  hostId: string;
  hostLabel: string;
  hostname: string;
  username: string;
  status: "disconnected";
  workspaceId?: string;
  lastCwd?: string;
  restoreState: "restored-disconnected";
};

export type SessionRestorePayload = {
  version: typeof SESSION_RESTORE_VERSION;
  savedAt: number;
  activeTabId: string;
  tabOrder: string[];
  sessions: RestoredTerminalSession[];
  workspaces: Workspace[];
};

export type BuildSessionRestorePayloadInput = {
  sessions: TerminalSession[];
  workspaces: Workspace[];
  tabOrder: string[];
  activeTabId: string;
  now?: number;
};

const isRecord = (value: unknown): value is Record<string, unknown> => (
  value !== null && typeof value === "object" && !Array.isArray(value)
);

function restoreSession(value: Record<string, unknown>, id: string): RestoredTerminalSession | null {
  const { hostId, hostLabel, hostname, username, workspaceId, lastCwd } = value;
  if (typeof hostId !== "string" || !hostId || typeof hostLabel !== "string" || !hostLabel
    || typeof hostname !== "string" || !hostname || typeof username !== "string") return null;

  return {
    id, hostId, hostLabel, hostname, username,
    ...snapshotSessionSettings(value),
    ...(typeof workspaceId === "string" && workspaceId ? { workspaceId } : {}),
    ...(typeof lastCwd === "string" && lastCwd ? { lastCwd } : {}),
    status: "disconnected",
    restoreState: "restored-disconnected",
  };
}

export const isRestoredDisconnectedSession = (
  session: Pick<TerminalSession, "status"> & { restoreState?: string },
): boolean => session.status === "disconnected" && session.restoreState === "restored-disconnected";

type RestoreCwdSession = Pick<TerminalSession, "status"> & {
  restoreState?: string;
  protocol?: TerminalSession["protocol"];
  shellType?: TerminalSession["shellType"];
  lastCwd?: string;
  moshEnabled?: boolean;
  etEnabled?: boolean;
  requireFreshConnection?: boolean;
};

const isRestoreCwdPathEligible = (cwd: string | undefined): cwd is string => {
  if (!cwd) return false;
  const trimmed = cwd.trim();
  if (!trimmed) return false;
  if (/^[A-Za-z]:[\\/]/.test(trimmed)) return false;
  return trimmed.startsWith("/") || trimmed === "~" || trimmed.startsWith("~/");
};

export function shouldAttemptRestoreCwd({
  enabled,
  session,
  isNetworkDevice,
}: {
  enabled: boolean;
  session: RestoreCwdSession;
  isNetworkDevice: boolean;
}): boolean {
  if (!enabled) return false;
  if (!isRestoredDisconnectedSession(session)) return false;
  // Restored duplicates still perform a fresh remote login, which may stop
  // at a bastion selector rather than the previous target's shell.
  if (session.requireFreshConnection === true && session.protocol !== "local") return false;
  return isCwdInjectionEligible({ session: { ...session, cwd: session.lastCwd }, isNetworkDevice });
}

export function quoteRestoreCwdForShell(cwd: string): string {
  return `'${cwd.replace(/'/g, "'\\''")}'`;
}

function quoteRestoreCwdArgument(cwd: string): string {
  if (cwd === "~") return "~";
  if (cwd.startsWith("~/")) {
    const suffix = cwd.slice(2);
    return suffix ? `~/${quoteRestoreCwdForShell(suffix)}` : "~";
  }
  return quoteRestoreCwdForShell(cwd);
}

/** True when a path contains C0/DEL bytes that interactive readline would act on. */
function pathHasInteractivePtyControlBytes(path: string): boolean {
  for (let i = 0; i < path.length; i++) {
    const code = path.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

/** Build a user-initiated `cd` for an absolute/home path (SFTP -> terminal). */
export function resolveInteractiveTerminalCdIntent(
  cwd: string | null | undefined,
): { cwd: string; command: string } | null {
  // Eligibility uses a normalized view; keep the exact path for quoting so
  // trailing whitespace in POSIX names is preserved.
  if (!isRestoreCwdPathEligible(cwd)) return null;
  // Shell quoting does not protect tab/ESC/Ctrl-U while readline processes keystrokes.
  if (pathHasInteractivePtyControlBytes(cwd)) return null;
  return { cwd, command: `cd -- ${quoteRestoreCwdArgument(cwd)}` };
}

export function resolveRestoreCwdIntent(options: {
  enabled: boolean;
  session: RestoreCwdSession;
  isNetworkDevice: boolean;
}): { cwd: string; command: string } | null {
  if (!shouldAttemptRestoreCwd(options)) return null;
  const cwd = options.session.lastCwd!.trim();
  return {
    cwd,
    command: `cd -- ${quoteRestoreCwdArgument(cwd)}`,
  };
}

export function isCwdInjectionEligible({
  session,
  isNetworkDevice,
}: {
  session: RestoreCwdSession & { cwd?: string };
  isNetworkDevice: boolean;
}): boolean {
  if (isNetworkDevice) return false;
  if (!isRestoreCwdPathEligible(session.cwd)) return false;
  if (session.moshEnabled || session.etEnabled) return false;
  const protocol = session.protocol ?? "ssh";
  if (protocol === "local" && (session.shellType === "powershell" || session.shellType === "cmd")) {
    return false;
  }
  return protocol === "ssh" || protocol === "local" || protocol === undefined;
}

export function resolveInheritedCwdIntent(options: {
  session: Pick<TerminalSession, "protocol" | "shellType" | "moshEnabled" | "etEnabled"> & { cwd?: string };
  isNetworkDevice: boolean;
}): { cwd: string; command: string } | null {
  if (!isCwdInjectionEligible({
    session: {
      status: "connecting",
      protocol: options.session.protocol,
      shellType: options.session.shellType,
      moshEnabled: options.session.moshEnabled,
      etEnabled: options.session.etEnabled,
      cwd: options.session.cwd,
    },
    isNetworkDevice: options.isNetworkDevice,
  })) {
    return null;
  }
  const cwd = options.session.cwd!.trim();
  return { cwd, command: `cd -- ${quoteRestoreCwdArgument(cwd)}` };
}

type WorkspaceRecord = Record<string, unknown> & { id: string };

const restoreWorkspace = (workspace: WorkspaceRecord, root: WorkspaceNode, sessionIds: readonly string[]): Workspace => {
  const sessionIdSet = new Set(sessionIds);
  return {
    id: workspace.id,
    title: typeof workspace.title === "string" ? workspace.title : "",
    root,
    ...(workspace.viewMode === "focus" || workspace.viewMode === "split" ? { viewMode: workspace.viewMode } : {}),
    ...(typeof workspace.focusedSessionId === "string" && sessionIdSet.has(workspace.focusedSessionId)
      ? { focusedSessionId: workspace.focusedSessionId }
      : sessionIds.length > 0
        ? { focusedSessionId: sessionIds[0] }
        : {}),
    focusSessionOrder: uniqueSnapshotIds(workspace.focusSessionOrder).filter((id) => sessionIdSet.has(id)),
    // Issue #4098 phase 2: the anchor chat id survives restart so the restored
    // workspace re-links its AI chats by id. It cannot be validated here (AI
    // sessions live in a separate store); consumers re-check liveness.
    ...(typeof workspace.anchorChatId === "string" && workspace.anchorChatId.length > 0
      ? { anchorChatId: workspace.anchorChatId }
      : {}),
    ...(typeof workspace.snippetId === "string" && workspace.snippetId ? { snippetId: workspace.snippetId } : {}),
    // Preserve explicit-title state across restore; the boolean guard keeps a
    // deliberate `autoTitle: false` (a user-named workspace) from being dropped.
    ...(typeof workspace.autoTitle === "boolean" ? { autoTitle: workspace.autoTitle } : {}),
    ...(workspace.generatedTitle === true ? { generatedTitle: true } : {}),
  };
};

export function resolveRestoredActiveTabId(
  activeTabId: string,
  tabOrder: readonly string[],
  sessions: readonly Pick<TerminalSession, "id" | "workspaceId">[],
  workspaces: readonly Pick<Workspace, "id">[],
): string {
  const valid = new Set([
    "vault",
    ...sessions.filter((session) => !session.workspaceId).map((session) => session.id),
    ...workspaces.map((workspace) => workspace.id),
  ]);
  if (valid.has(activeTabId)) return activeTabId;
  const fallback = tabOrder.find((id) => valid.has(id));
  return fallback ?? "vault";
}

const isWorkspaceRecord = (value: unknown): value is WorkspaceRecord => (
  isRecord(value) && typeof value.id === "string" && Boolean(value.id) && "root" in value
);

/**
 * A genuinely empty workspace root: issue #4098 phase 2 persists workspaces
 * whose members all closed with this placeholder so the workspace id (and its
 * anchored AI chats) survive restart.
 */
const isEmptyWorkspaceRoot = (value: unknown): boolean => (
  isRecord(value)
  && value.type === "split"
  && Array.isArray(value.children)
  && value.children.length === 0
);

export function sanitizeSessionRestorePayload(payload: unknown): SessionRestorePayload {
  const record = isRecord(payload) ? payload : {};
  const rawSessions = Array.isArray(record.sessions) ? record.sessions : [];
  const rawWorkspaces = Array.isArray(record.workspaces) ? record.workspaces : [];
  const sessions: RestoredTerminalSession[] = [];
  const seen = new Set<string>();
  const members = new Map<string, Set<string>>();
  for (const raw of rawSessions) {
    if (!isRecord(raw) || typeof raw.id !== "string" || !raw.id || seen.has(raw.id)) continue;
    // One-time credentials and hidden MCP terminals never survive a restart.
    // Popped-out user tabs are hidden in the main window but remain restorable.
    if (raw.nativeCatalog || raw.desktopView || raw.ephemeralHost || (raw.hiddenFromTabs && !raw.poppedOut)) continue;
    const session = restoreSession(raw, raw.id);
    if (!session) continue;
    seen.add(session.id);
    sessions.push(session);
    if (session.workspaceId) {
      let ids = members.get(session.workspaceId);
      if (!ids) {
        ids = new Set();
        members.set(session.workspaceId, ids);
      }
      ids.add(session.id);
    }
  }
  const workspaces: Workspace[] = [];
  const workspaceRootSessionIds = new Map<string, Set<string>>();
  for (const workspace of rawWorkspaces) {
    if (!isWorkspaceRecord(workspace) || workspaceRootSessionIds.has(workspace.id)) continue;
    const root = pruneSnapshotRoot(workspace.root, members.get(workspace.id) ?? new Set<string>());
    if (!root) {
      // Issue #4098 phase 2: a workspace closed down to zero members persists
      // an empty root and must restore with the same id so its dangling AI
      // chats re-link. A root that pruned to null because its member sessions
      // are gone/unrestorable is still dropped — that workspace was not
      // empty at save time, its members just cannot come back.
      if (!isEmptyWorkspaceRoot(workspace.root)) continue;
      workspaces.push(restoreWorkspace(workspace, createEmptyWorkspaceRoot(), []));
      workspaceRootSessionIds.set(workspace.id, new Set());
      continue;
    }
    const sessionIds = collectSessionIds(root);
    workspaceRootSessionIds.set(workspace.id, new Set(sessionIds));
    workspaces.push(restoreWorkspace(workspace, root, sessionIds));
  }

  const sanitizedSessions = sessions.filter((session) => (
    !session.workspaceId || workspaceRootSessionIds.get(session.workspaceId)?.has(session.id)
  ));
  const validTabIds = new Set([
    ...sanitizedSessions.filter((session) => !session.workspaceId).map((session) => session.id),
    ...workspaces.map((workspace) => workspace.id),
  ]);
  const tabOrder = uniqueSnapshotIds(record.tabOrder).filter((id) => validTabIds.has(id));
  const activeTabId = resolveRestoredActiveTabId(
    typeof record.activeTabId === "string" ? record.activeTabId : "vault",
    tabOrder,
    sanitizedSessions,
    workspaces,
  );

  return {
    version: SESSION_RESTORE_VERSION,
    savedAt: Number.isFinite(record.savedAt) ? record.savedAt as number : Date.now(),
    activeTabId,
    tabOrder,
    sessions: sanitizedSessions,
    workspaces,
  };
}

export function buildSessionRestorePayload(input: BuildSessionRestorePayloadInput): SessionRestorePayload {
  return sanitizeSessionRestorePayload({
    version: SESSION_RESTORE_VERSION,
    savedAt: input.now ?? Date.now(),
    activeTabId: input.activeTabId,
    tabOrder: input.tabOrder,
    sessions: input.sessions,
    workspaces: input.workspaces,
  });
}
