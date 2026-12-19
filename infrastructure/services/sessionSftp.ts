// This capability has no way to authenticate or open a new transport.
type BoundBridge = Pick<NetcattyBridge, "openSftpForSession"> &
  Partial<Pick<NetcattyBridge, "closeSftp">>;

export async function openSessionSftp(
  bridge: BoundBridge | null | undefined,
  sessionId: string,
  options?: NetcattySSHOptions,
): Promise<string> {
  if (!bridge?.openSftpForSession) throw new Error("Session-backed SFTP open is unavailable");
  if (!sessionId || (options?.sourceSessionId && options.sourceSessionId !== sessionId)) {
    throw new Error("The requested terminal connection is no longer available");
  }
  const id = await bridge.openSftpForSession(sessionId, options);
  if (!id) throw new Error("The requested terminal connection is no longer available");
  return id;
}

// For short-lived consumers only. Browsers and resumed transfers own their
// channels across operations and close them through their existing lifecycle.
export async function withSessionSftp<T>(
  bridge: BoundBridge,
  sessionId: string,
  run: (id: string) => Promise<T>,
  options?: NetcattySSHOptions,
): Promise<T> {
  const id = await openSessionSftp(bridge, sessionId, options);
  try {
    return await run(id);
  } finally {
    await bridge.closeSftp?.(id).catch(() => undefined);
  }
}
