import type { SftpPane } from "./types";
import { netcattyBridge } from "../../../infrastructure/services/netcattyBridge";
import { isSameSftpPath } from "./utils";
import { SftpNameConflict } from "./errors";

// Bind all checks and writes to one endpoint, even if the active tab changes.
export function fileMutations(pane: SftpPane, sessions: Map<string, string>) {
  const bridge = netcattyBridge.get();
  const connection = pane.connection;
  if (!connection || !bridge) throw new Error("SFTP session unavailable");
  const id = connection.isLocal ? undefined : sessions.get(connection.id);
  if (!connection.isLocal && !id) throw new Error("SFTP session not found");
  const encoding = pane.filenameEncoding;
  const inspect = async (path: string) => {
    const result = id ? await bridge.lstatSftp?.(id, path, encoding) : await bridge.lstatLocal?.(path);
    if (result === undefined) throw new Error("Cannot check destination");
    return result;
  };
  return {
    async create(path: string, overwrite: boolean) {
      const existing = await inspect(path);
      if (existing && (!overwrite || existing.type !== "file")) throw new SftpNameConflict(existing.type);
      if (!existing) {
        // Never use a truncating write for a new name, including in a stale listing.
        if (id && bridge.createEmptySftp) return bridge.createEmptySftp(id, path, encoding);
        if (!id && bridge.createEmptyLocal) return bridge.createEmptyLocal(path);
      } else {
        if (id && bridge.writeSftpBinary) return bridge.writeSftpBinary(id, path, new ArrayBuffer(0), encoding);
        if (id && bridge.writeSftp) return bridge.writeSftp(id, path, "", encoding);
        if (!id && bridge.writeLocalFile) return bridge.writeLocalFile(path, new ArrayBuffer(0));
      }
      throw new Error("File creation unavailable");
    },
    async rename(from: string, to: string) {
      if (from === to) return;
      if (!isSameSftpPath(from, to)) {
        const existing = await inspect(to);
        if (existing) throw new SftpNameConflict(existing.type);
      }
      if (id && bridge.renameSftp) return bridge.renameSftp(id, from, to, encoding);
      if (!id && bridge.renameLocalFile) return bridge.renameLocalFile(from, to);
      throw new Error("File rename unavailable");
    },
  };
}
