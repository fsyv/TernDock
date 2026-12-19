import type { Terminal as XTerm } from "@xterm/xterm";
import type { TerminalSessionStartersContext } from "./createTerminalSessionStarters.types";
import { attachSessionToTerminal } from "./terminalSessionAttachment";
import { createTerminalServices } from "./providers/services";
import { createSSHStarter } from "./providers/ssh";
import { createTelnetStarter } from "./providers/telnet";
import { createMoshStarter } from "./providers/mosh";
import { createEtStarter } from "./providers/et";
import { createPluginConnectionStarter } from "./providers/extension";
import { createLocalStarter } from "./providers/local";
import { createSerialStarter } from "./providers/serial";

export type {
  PendingAuth,
  SessionLogConfig,
  TerminalSessionDataMeta,
  TerminalSessionStartersContext,
} from "./createTerminalSessionStarters.types";
export { normalizeStartupCommandDelay, splitStartupCommandLines } from "./terminalStartupCommands";
export { getMissingChainHostIds, type TerminalSessionStartOptions } from "./providers/services";
export { isAuthFailureMessage } from "./providers/ssh";

export const createTerminalSessionStarters = (ctx: TerminalSessionStartersContext) => {
  const services = createTerminalServices(ctx);
  const { resolveSudoAutofillCandidates } = services;
  const { startTelnet, attachTelnetEchoMode } = createTelnetStarter(services);

  const reattachSession = (term: XTerm) => {
    const id = ctx.sessionRef.current;
    if (!id) return false;
    ctx.disposeDataRef.current?.();
    ctx.disposeDataRef.current = null;
    ctx.disposeExitRef.current?.();
    ctx.disposeExitRef.current = null;
    const isSerial = ctx.host.protocol === "serial" || ctx.host.id?.startsWith("serial-");
    attachSessionToTerminal(ctx, term, id, {
      convertLfToCrlf: isSerial,
      sudoAutofillPassword: ctx.sudoAutofillPassword,
      sudoAutofillCandidates: resolveSudoAutofillCandidates(),
    });
    attachTelnetEchoMode(id, { resetLocalEcho: false });
    ctx.hasConnectedRef.current = true;
    return true;
  };

  return {
    startSSH: createSSHStarter(services),
    startTelnet,
    startMosh: createMoshStarter(services),
    startEt: createEtStarter(services),
    startPluginConnection: createPluginConnectionStarter(services),
    startLocal: createLocalStarter(services),
    startSerial: createSerialStarter(services),
    reattachSession,
  };
};
