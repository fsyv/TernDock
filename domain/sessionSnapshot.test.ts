import assert from "node:assert/strict";
import test from "node:test";

import { createClosedSessionEntry, materializeClosedTabEntry } from "./closedTabHistory";
import { BUILT_IN_HOST_PROTOCOLS } from "./models/connection";
import type { TerminalSession } from "./models";
import { buildSessionRestorePayload, sanitizeSessionRestorePayload } from "./sessionRestore";
import { pruneSnapshotRoot } from "./sessionSnapshot";

const base: TerminalSession = {
  id: "s1", hostId: "h1", hostLabel: "Test", hostname: "test.example",
  username: "user", status: "connected", protocol: "ssh",
};

function snapshotBoth(session: TerminalSession) {
  const payload = buildSessionRestorePayload({
    sessions: [session], workspaces: [], activeTabId: session.id, tabOrder: [session.id],
  });
  const closed = createClosedSessionEntry(session);
  assert.ok(closed);
  const reopened = materializeClosedTabEntry(closed, { createId: () => "new" });
  assert.equal(reopened?.kind, "session");
  return [payload.sessions[0], closed.session, reopened.session] as const;
}

test("restart and reopen agree on protocol, intentional false values and fresh transport", () => {
  for (const protocol of [...BUILT_IN_HOST_PROTOCOLS, "plugin:org.example.terminal"] as const) {
    const snapshots = snapshotBoth({
      ...base, protocol, requireFreshConnection: true, fontSizeOverride: false,
      reuseConnectionFromSessionId: "stale", startupCommand: "one-shot",
    });
    for (const snapshot of snapshots) {
      assert.equal(snapshot.protocol, protocol);
      assert.equal(snapshot.requireFreshConnection, true);
      assert.equal(snapshot.fontSizeOverride, false);
      assert.equal("reuseConnectionFromSessionId" in snapshot, false);
      assert.equal("startupCommand" in snapshot, false);
    }
    assert.equal(snapshots[0].status, "disconnected");
    assert.equal(snapshots[2].status, "connecting");
    assert.notEqual(snapshots[0].id, snapshots[2].id);
  }
});

test("both paths copy only recognized serial settings and preserve legacy absence", () => {
  const serialConfig = { path: "COM3", baudRate: 115200, localEcho: false, extra: "ignored" };
  const snapshots = snapshotBoth({ ...base, protocol: "serial", serialConfig });
  serialConfig.path = "COM4";
  for (const snapshot of snapshots) {
    assert.deepEqual(snapshot.serialConfig, { path: "COM3", baudRate: 115200, localEcho: false });
  }
});

test("reading stored data filters transient sessions and keeps the first visible tab for each ID", () => {
  const result = sanitizeSessionRestorePayload({
    sessions: [
      { id: base.id, hostId: null },
      { ...base, ephemeralHost: true },
      { ...base, hiddenFromTabs: true },
      { ...base, hiddenFromTabs: true, poppedOut: true, workspaceId: "w" },
      { ...base, hostname: "duplicate" },
    ],
    workspaces: [{
      id: "w", title: { corrupt: true }, snippetId: 123, focusSessionOrder: { corrupt: true },
      root: { type: "pane", id: "p", sessionId: "s1" },
    }, {
      id: "w", title: "Duplicate", root: { type: "split", children: [] },
    }],
    tabOrder: [false, null, "w", "w", "missing"],
  });
  assert.equal(result.sessions.length, 1);
  assert.equal(result.sessions[0].hostname, base.hostname);
  assert.equal(result.workspaces.length, 1);
  assert.equal(result.workspaces[0].title, "");
  assert.equal("snippetId" in result.workspaces[0], false);
  assert.deepEqual(result.workspaces[0].focusSessionOrder, []);
  assert.deepEqual(result.tabOrder, ["w"]);
});

test("pruning invalid panes preserves the relative sizes of the survivors", () => {
  const root = pruneSnapshotRoot({
    id: "split", type: "split", direction: "horizontal", sizes: [1, 5, 3],
    children: ["a", "b", "c"].map(id => ({ id, type: "pane", sessionId: id })),
  }, new Set(["a", "c"]));
  assert.equal(root?.type, "split");
  assert.deepEqual(root.sizes, [0.25, 0.75]);
});
