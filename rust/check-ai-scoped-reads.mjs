import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const invoke = (evaluate, method, ...args) => evaluate(`window.netcatty.${method}(...${JSON.stringify(args)})`);

export async function checkAiScopedTerminal(evaluate, terminalId, eventually) {
  const chat = "catty-scoped-terminal-fixture";
  const outside = "catty-empty-terminal-fixture";
  const call = (method, params = {}, scope = chat) => invoke(evaluate, "aiCapability", method, params, scope);
  const sessions = [{ sessionId: terminalId, connected: true, protocol: "local", os: "windows" }];
  try {
    await assert.rejects(invoke(evaluate, "aiMcpUpdateSessions", sessions, chat, "synthetic-delegation"), /delegated/);
    assert.equal((await invoke(evaluate, "aiMcpUpdateSessions", sessions, chat)).ok, true);
    assert.equal((await invoke(evaluate, "aiMcpUpdateSessions", [], outside)).ok, true);
    const env = await call("netcatty/getContext");
    assert.equal(env.hostCount, 1);
    assert.equal(env.hosts[0].sessionId, terminalId);
    const context = await call("netcatty/readContext", { range: "viewport", maxLines: 80 });
    assert.equal(context.ok, true, context.error);
    assert.equal(context.sessionId, terminalId);
    assert.match(context.content, /界面输入成功/);
    assert.equal((await call("netcatty/readContext", { sessionId: terminalId }, outside)).ok, false);
    assert.equal((await call("netcatty/readRemoteScreen", { sessionId: terminalId })).ok, false);
    const filename = "会话附件.json";
    const text = '{"内容":"验收"}';
    const encoded = Buffer.from(text).toString("base64");
    assert.equal((await invoke(evaluate, "aiMcpUpdateAttachments", [
      { filename, mediaType: "application/json", base64Data: encoded },
    ], chat)).ok, true);
    assert.deepEqual((await call("netcatty/listAttachments", {}, outside)).attachments, []);
    assert.equal((await call("netcatty/readAttachment", { filename }, outside)).ok, false);
    assert.deepEqual((await call("netcatty/listAttachments")).attachments, [
      { filename, mediaType: "application/json", sizeBytes: Buffer.byteLength(text) },
    ]);
    const attachment = await call("netcatty/readAttachment", { filename, maxBytes: Buffer.byteLength(text) });
    assert.equal(attachment.text, text);
    assert.equal(attachment.base64Data, encoded);
    assert.match((await call("netcatty/readAttachment", { filename, maxBytes: Buffer.byteLength(text) - 1 })).error, /size limit/);
    if (process.argv.includes("--ai-vault")) await checkVaultReads(evaluate, call, eventually);
  } finally {
    await invoke(evaluate, "aiPrivacyClearSession", chat);
    await invoke(evaluate, "aiPrivacyClearSession", outside);
  }
  assert.equal((await call("netcatty/getContext")).ok, false);
  assert.equal((await call("netcatty/readAttachment", { filename: "会话附件.json" })).ok, false);
  console.log("The built-in AI capability bridge read the original scoped PowerShell terminal and attachments and kept separate chats isolated.");
}

async function checkVaultReads(evaluate, call, eventually) {
  const hostKey = "netcatty_hosts_v1";
  const noteKey = "netcatty_notes_v1";
  const saved = await evaluate(`Object.fromEntries(${JSON.stringify([hostKey, noteKey])}.map(key => [key, localStorage.getItem(key)]))`);
  const host = { id: "catty-vault-query-host", label: "测试项 清单", hostname: "vault-read.invalid",
    protocol: "ssh", username: "fixture", password: "fixture-credential", port: 22 };
  const note = { id: "catty-vault-query-note", title: "Vault 读取", content: "验收内容",
    createdAt: Date.now(), updatedAt: Date.now() };
  const set = (items) => evaluate(`(() => {
    for (const [key, newValue] of Object.entries(${JSON.stringify(items)})) {
      const oldValue = localStorage.getItem(key);
      if (newValue === null) localStorage.removeItem(key);
      else localStorage.setItem(key, newValue);
      window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
    }
  })()`);
  try {
    await set({ [hostKey]: JSON.stringify([...(JSON.parse(saved[hostKey]) ?? []), host]),
      [noteKey]: JSON.stringify([...(JSON.parse(saved[noteKey]) ?? []), note]) });
    await eventually(() => call("vault/hosts/list", { query: "vault-read.invalid" }),
      (result) => result.hosts?.some((entry) => entry.id === host.id), "the original Vault to publish the scoped host");
    const selected = await call("vault/host/get", { hostId: host.id });
    assert.equal(selected.host?.hostname, host.hostname, selected.error);
    assert.equal(selected.host.password, undefined);
    const content = await eventually(() => call("vault/notes/get", { noteId: note.id, maxChars: 2 }),
      (result) => result.ok === true, "the original Vault to publish the scoped note");
    assert.equal(content.note?.content, "验收", content.error);
    assert.equal((await call("portforward/rules/list")).ok, true);
    assert.equal((await call("portforward/tunnels/list")).ok, true);
    assert.equal((await call("vault/host/get", {})).ok, false);
    console.log("The built-in AI capability bridge used the original Vault, note and forwarding read operations.");
  } finally {
    await set(saved);
  }
}

export async function checkAiVaultWrites(evaluate, terminalId, eventually) {
  const chat = "catty-vault-write-fixture";
  const call = (method, args = {}) => invoke(evaluate, "aiCapability", method, args, chat);
  const mode = (value) => invoke(evaluate, "aiMcpSetPermissionMode", value);
  const noteKey = "netcatty_notes_v1";
  const groupKey = "netcatty_groups_v1";
  const saved = await evaluate(`Object.fromEntries(${JSON.stringify([noteKey, groupKey])}.map(key => [key, localStorage.getItem(key)]))`);
  const dialog = (text, choices = []) => evaluate(`(() => {
    const host = document.querySelector('[data-testid="external-mcp-approvals-host"]');
    if (!host?.textContent.includes(${JSON.stringify(text)})) return false;
    const labels = ${JSON.stringify(choices)};
    if (!labels.length) return true;
    const button = [...host.querySelectorAll('button')].find(item => labels.includes(item.textContent.trim()));
    button?.click();
    return Boolean(button);
  })()`);
  const review = async (method, args, text, allow = true) => {
    const pending = call(method, args);
    pending.catch(() => {});
    await eventually(() => dialog(text, allow ? ["Once", "允许", "允許"] : ["Reject", "拒绝", "拒絕"]),
      Boolean, "the original native Vault review card");
    return pending;
  };
  await invoke(evaluate, "aiMcpUpdateSessions", [{ sessionId: terminalId, protocol: "local", connected: true }], chat);
  try {
    const title = "Catty 笔记验收";
    const notes = "vault/notes/";
    await mode("observer");
    assert.match((await call(notes + "create", { title, content: "观察模式" })).error, /Observer/);
    await mode("confirm");
    assert.match((await review(notes + "create", { title, content: "拒绝条目" }, title, false)).error, /denied/);
    assert(!(await call(notes + "list", { query: title })).notes.some((note) => note.title === title));
    const created = await review(notes + "create", { title, content: "原始正文" }, title);
    assert.equal(created.ok, true, JSON.stringify(created));
    const noteId = created.note.id;
    const updated = await review(notes + "update", { noteId, content: "新的正文" }, "新的正文");
    assert.equal(updated.ok, true, JSON.stringify(updated));
    assert.equal((await call(notes + "get", { noteId })).note.content, "新的正文");

    const staleText = "过时的更新";
    const stale = call(notes + "update", { noteId, content: staleText });
    stale.catch(() => {});
    await eventually(() => dialog(staleText), Boolean, "the Vault update awaiting review");
    await evaluate(`(() => {
      const key = ${JSON.stringify(noteKey)};
      const oldValue = localStorage.getItem(key);
      const newValue = JSON.stringify(JSON.parse(oldValue).map(note => note.id === ${JSON.stringify(noteId)}
        ? { ...note, content: '另一处编辑', updatedAt: Math.max(Date.now(), note.updatedAt + 1) } : note));
      localStorage.setItem(key, newValue);
      window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
    })()`);
    await eventually(() => call(notes + "get", { noteId }), (result) => result.note?.content === "另一处编辑",
      "the original Vault to publish an edit made during review");
    await eventually(() => dialog(staleText, ["Once", "允许", "允許"]), Boolean, "the stale Vault review card");
    assert.match((await stale).error, /changed during review/);
    assert.equal((await call(notes + "get", { noteId })).note.content, "另一处编辑");

    const stoppedTitle = "取消中的笔记";
    const pending = call(notes + "create", { title: stoppedTitle, content: "不能保存" });
    pending.catch(() => {});
    await eventually(() => dialog(stoppedTitle), Boolean, "a Vault change awaiting approval");
    assert.equal((await invoke(evaluate, "aiSetChatSessionCancelled", chat, true)).ok, true);
    assert.match((await pending).error, /stopped/);
    await eventually(() => dialog(stoppedTitle), (visible) => !visible, "the cancelled Vault approval to disappear");
    await invoke(evaluate, "aiSetChatSessionCancelled", chat, false);
    assert(!(await call(notes + "list", { query: stoppedTitle })).notes.some((note) => note.title === stoppedTitle));

    const groups = "vault/groups/";
    await mode("auto");
    const imported = await call(notes + "import", { fileName: "自动导入.md", content: "# 自动导入\n\n验收内容" });
    assert.equal(imported.importedCount, 1, JSON.stringify(imported));
    assert.equal((await call(notes + "get", { noteId: imported.notes[0].id })).note.content.trim(), "# 自动导入\n\n验收内容");
    assert.equal((await call(notes + "delete", { noteId: imported.notes[0].id })).ok, true);
    const group = "Catty 验收组";
    assert.equal((await review(groups + "create", { path: group }, group)).ok, true);
    assert((await call(groups + "list")).groups.some((entry) => entry.path === group));
    assert.equal((await review(groups + "delete", { path: group }, group)).ok, true);
    await mode("confirm");
    assert.equal((await review(notes + "delete", { noteId }, title)).ok, true);
    if (process.argv.includes("--ai-vault-note-grants")) {
      const savedGrants = await evaluate("JSON.parse(localStorage.getItem('netcatty_ai_permission_grants_v1')) ?? []");
      const sync = (grants) => invoke(evaluate, "aiMcpSyncPermissionGrants", grants);
      const grantedTitle = "仅授权这条笔记";
      const grants = [{ id: "fixture-note-rule", capabilityId: "vault.note.create", sessionPattern: "*",
        argsPattern: { title: grantedTitle }, createdAt: Date.now() }];
      try {
        assert.deepEqual(await sync(grants), { ok: true, count: 1 });
        await mode("observer");
        assert.match((await call(notes + "create", { title: grantedTitle, content: "观察模式" })).error, /Observer/);
        await mode("confirm");
        assert.match((await review(notes + "create", { title: "授权范围外的笔记", content: "应继续审批" }, "授权范围外的笔记", false)).error, /denied/);
        const permitted = await call(notes + "create", { title: grantedTitle, content: "已明确授权" });
        assert.equal(permitted.ok, true, JSON.stringify(permitted));
        assert.equal((await call(notes + "get", { noteId: permitted.note.id })).note.content, "已明确授权");
        assert.deepEqual(await sync([]), { ok: true, count: 0 });
        assert.match((await review(notes + "create", { title: grantedTitle, content: "授权已经撤销" }, "授权已经撤销", false)).error, /denied/);
      } finally {
        await sync(savedGrants);
      }
    }
    console.log("The built-in AI used the original Vault mutations, note import and approval cards, and honored Observer mode, conflicting edits and chat cancellation.");
  } finally {
    await invoke(evaluate, "aiPrivacyClearSession", chat);
    await mode("confirm");
    await evaluate(`(() => {
      for (const [key, newValue] of Object.entries(${JSON.stringify(saved)})) {
        const oldValue = localStorage.getItem(key);
        if (newValue === null) localStorage.removeItem(key);
        else localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea: localStorage }));
      }
    })()`);
  }
}

export async function checkAiReviewedCommand(evaluate, terminalId, eventually) {
  const chat = "catty-own-command-fixture";
  const other = "catty-other-command-fixture";
  const call = (command, scope = chat) => invoke(evaluate, "aiExec", terminalId, command, scope);
  const sessions = [{ sessionId: terminalId, connected: true, protocol: "local", os: "windows", label: "验收终端" }];
  await invoke(evaluate, "aiMcpUpdateSessions", sessions, chat);
  await invoke(evaluate, "aiMcpUpdateSessions", [], other);
  try {
    await invoke(evaluate, "aiMcpSetPermissionMode", "observer");
    assert.match((await call("Write-Output 'test'")).error, /Observer/);
    await invoke(evaluate, "aiMcpSetPermissionMode", "confirm");
    assert.match((await call("Write-Output 'test'", other)).error, /in this scope/);
    const reviewed = async (command, approve) => {
      let result;
      const pending = call(command).then((value) => { result = value; return value; });
      pending.catch(() => {});
      const labels = approve ? ["Once", "允许", "允許"] : ["Reject", "拒绝", "拒絕"];
      try {
        await eventually(() => evaluate(`(() => {
          const host = document.querySelector('[data-testid="external-mcp-approvals-host"]');
          const button = [...host?.querySelectorAll('button') ?? []].find(button => ${JSON.stringify(labels)}.includes(button.textContent.trim()));
          button?.click();
          return Boolean(button);
        })()`), Boolean, "the original command review card");
      } catch (error) {
        const context = await invoke(evaluate, "aiCapability", "netcatty/readContext", { includeReadinessContext: true }, chat);
        const directory = await evaluate(`window.__TAURI__.core.invoke('local_session_pwd', {sessionId:${JSON.stringify(terminalId)}})`);
        throw Error(`Native command review was unavailable: ${JSON.stringify({ result,
          terminal: { ready: context.cursorAtLineEnd, prompt: context.readinessContext?.split("\n").at(-1) },
          directory: directory.directoryState ?? directory.error,
          dialogError: String(error.stderr || error.message).slice(-1600) })}`);
      }
      return pending;
    };
    assert.match((await reviewed("Write-Output 'REVIEW_DENIED_COMMAND'", false)).error, /cancelled/);
    const captured = await reviewed("Write-Output ('受审' + '命令')", true);
    assert.equal(captured.ok, true, JSON.stringify(captured));
    assert.equal(captured.exitCode, 0);
    assert.equal(captured.stdout, "受审命令");
    const after = await invoke(evaluate, "aiCapability", "netcatty/readContext", { range: "viewport" }, chat);
    assert.match(after.content, /受审命令/);
    assert.doesNotMatch(after.content, /__NCMCP_|REVIEW_DENIED_COMMAND/);
    console.log("A one-time Windows review ran a single command in the scoped terminal and preserved its output and exit status.");
  } finally {
    await invoke(evaluate, "aiPrivacyClearSession", chat);
    await invoke(evaluate, "aiPrivacyClearSession", other);
  }
}

export async function checkAiScopedDesktop(evaluate, sessionId) {
  const chat = "catty-scoped-rdp-fixture-" + sessionId;
  const screenshot = (id) => invoke(evaluate, "aiCapability", "netcatty/readRemoteScreen", { sessionId: id, quality: "standard" }, chat);
  assert.equal((await invoke(evaluate, "aiMcpUpdateSessions", [{ sessionId, connected: true, protocol: "rdp" }], chat)).ok, true);
  try {
    assert.equal((await screenshot("unrelated-rdp-id")).ok, false);
    const frame = await screenshot(sessionId);
    assert.equal(frame.ok, true, frame.error);
    assert.equal(frame.sessionId, sessionId);
    assert.equal(frame.protocol, "rdp");
    assert(frame.width >= 600 && frame.height >= 350);
    assert.match(frame.mediaType, /^image\/(jpeg|png)$/);
    assert.equal(Buffer.from(frame.base64Data, "base64").length, frame.byteLength);
  } finally {
    await invoke(evaluate, "aiPrivacyClearSession", chat);
  }
  console.log("The built-in AI capability bridge captured a real scoped RDP frame through the original snapshot service.");
}

export async function checkAiScopedSftp(evaluate, sessionId) {
  const chat = "catty-scoped-sftp-fixture";
  const call = (operation, params) => invoke(evaluate, "aiCapability", `netcatty/sftp/${operation}`, params, chat);
  const remote = "/原文件.txt";
  const visible = { sessionId, path: remote };
  assert.equal((await invoke(evaluate, "aiMcpUpdateSessions", [{ sessionId, connected: true, protocol: "ssh" }], chat)).ok, true);
  try {
    assert.equal((await call("read", { sessionId: "outside-catty-sftp", path: remote })).ok, false);
    const listed = await call("list", { sessionId, path: "/" });
    assert.equal(listed.ok, true, listed.error);
    assert(listed.entries.some((entry) => entry.name === "原文件.txt"));
    assert.deepEqual(await call("read", visible), { ok: true, path: remote, content: "原始文件\n" });
    const status = await call("stat", visible);
    assert.equal(status.ok, true, status.error);
    assert.equal(status.stat.size, Buffer.byteLength("原始文件\n"));
    assert.deepEqual(await call("home", { sessionId }), { ok: true, homeDir: "/" });
    const refreshed = await invoke(evaluate, "aiMcpUpdateLiveSessions", [
      { sessionId, connected: false, protocol: "ssh", label: "连接正在恢复", savedHostId: "saved-fixture" },
      { sessionId: "unscoped-live-tab", connected: true, protocol: "ssh" },
    ]);
    assert.deepEqual(refreshed, { ok: true, count: 2 });
    const updated = await invoke(evaluate, "aiCapability", "netcatty/getContext", {}, chat);
    assert.equal(updated.hostCount, 1);
    assert.equal(updated.hosts[0].label, "连接正在恢复");
    assert.equal(updated.hosts[0].savedHostId, "saved-fixture");
    assert.equal((await call("stat", visible)).ok, false);
  } finally {
    await invoke(evaluate, "aiPrivacyClearSession", chat);
  }
  console.log("The built-in AI SFTP tools read the file, directory, metadata and home through the scoped SSH transport.");
}

export async function checkAiScopedSftpWrites(evaluate, sessionId, eventually, profile) {
  const chat = "catty-sftp-write-fixture";
  const mode = (value) => invoke(evaluate, "aiMcpSetPermissionMode", value);
  const call = (op, args) => invoke(evaluate, "aiCapability", `netcatty/sftp/${op}`, { sessionId, ...args }, chat);
  const change = async (op, args, exact, allow = true) => {
    const pending = call(op, args);
    pending.catch(() => {});
    const names = allow ? ["Once", "允许", "允許"] : ["Reject", "拒绝", "拒絕"];
    await eventually(() => evaluate(`(() => {
      const area = document.querySelector('[data-testid="external-mcp-approvals-host"]');
      if (!area?.textContent.includes(${JSON.stringify(exact)})) return false;
      const button = [...area.querySelectorAll('button')].find(item => ${JSON.stringify(names)}.includes(item.textContent.trim()));
      button?.click();
      return Boolean(button);
    })()`), Boolean, "the original SFTP approval for " + op);
    const result = await pending;
    if (allow) assert.equal(result.ok, true, `${op} ${exact}: ${JSON.stringify(result)}`);
    return result;
  };
  assert.equal((await invoke(evaluate, "aiMcpUpdateSessions", [{ sessionId, protocol: "ssh", connected: true }], chat)).ok, true);
  const directory = "/Catty 文件操作";
  const source = directory + "/新建.txt";
  const destination = directory + "/改名.txt";
  const binary = directory + "/附件.bin";
  const localSource = join(profile, "Catty 上传.bin");
  const localTarget = join(profile, "Catty 下载.bin");
  try {
    await mode("observer");
    assert.match((await call("mkdir", { path: directory })).error, /Observer/);
    await mode("confirm");
    assert.match((await call("mkdir", { sessionId: "outside-catty-sftp", path: directory })).error, /outside.*scope/);
    await change("mkdir", { path: directory }, directory);
    await change("write", { path: source, content: "内置 SFTP 中文\r\n" }, source);
    await change("rename", { oldPath: source, newPath: destination }, destination);
    await change("chmod", { path: destination, mode: "640" }, destination);
    assert.match((await change("delete", { path: destination }, destination, false)).error, /denied/);
    assert.equal((await call("read", { path: destination })).content, "内置 SFTP 中文\n");
    assert.equal((await call("stat", { path: destination })).stat.permissions, "640");
    await mode("auto");
    const payload = Buffer.concat([Buffer.from("内置 SFTP 文件\n"), Buffer.of(0xff, 0x00)]);
    await writeFile(localSource, payload);
    await change("upload", { localPath: localSource, remotePath: binary }, binary);
    await change("download", { localPath: localTarget, remotePath: binary }, binary);
    assert.deepEqual(await readFile(localTarget), payload);
    for (const path of [destination, binary, directory]) await change("delete", { path }, path);
    assert.equal((await call("stat", { path: directory })).ok, false);
    console.log("The built-in AI used the original SFTP review and transfer queue for a scoped SSH session, with exact downloaded bytes.");
  } finally {
    await mode("confirm");
    await invoke(evaluate, "aiPrivacyClearSession", chat);
  }
}
