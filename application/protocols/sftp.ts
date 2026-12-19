import { openSessionSftp, withSessionSftp } from "../../infrastructure/services/sessionSftp";

// SFTP contributes a file service over SSH, not another persisted host type.
// The host keeps ownership of credentials, host-key prompts and transport leases.
interface SftpOpenRequest {
  bridge: Partial<Pick<NetcattyBridge, "openSftp" | "openSftpForSession">> | null | undefined;
  sourceSessionId?: string;
  requireSourceSessionReuse?: boolean;
  openOptions: NetcattySSHOptions;
  purpose?: "browse" | "transfer" | "resume";
}

async function open({
  bridge, sourceSessionId, requireSourceSessionReuse, openOptions, purpose = "browse",
}: SftpOpenRequest): Promise<string> {
  const dedicated = purpose === "resume" || openOptions.reuseTransport === false;
  const pinned = requireSourceSessionReuse || openOptions.requireExactSourceSession || openOptions.reuseExactSessionOnly;
  const source = sourceSessionId ?? openOptions.sourceSessionId;
  if (pinned) {
    if (dedicated || !source || !bridge?.openSftpForSession) {
      throw new Error("The requested terminal connection is no longer available");
    }
    return openSessionSftp(bridge, source, { ...openOptions, requireExactSourceSession: true });
  }
  if (!dedicated && source && bridge?.openSftpForSession) {
    try {
      return await openSessionSftp(bridge, source, openOptions);
    } catch (error) {
      if (!bridge.openSftp) throw error;
    }
  }
  if (!bridge?.openSftp) throw new Error("SFTP bridge unavailable");
  // Only the browser has a verifier UI. A background transfer cannot wait for
  // a prompt that nobody owns. The SSH driver handles MFA and retries once.
  const id = await bridge.openSftp(purpose === "browse" ? openOptions : {
    ...openOptions,
    hostKeyUnattended: true,
    ...(dedicated ? { reuseTransport: false } : {}),
  });
  if (!id) throw new Error("Failed to open SFTP session");
  return id;
}

export const sftpProvider = Object.freeze({ id: "sftp", transport: "ssh", open, openSession: openSessionSftp, withSession: withSessionSftp } as const);
