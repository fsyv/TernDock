import type { RemoteDesktopAction } from './remoteDesktopActionCodec';

// The foreground and MCP paths use the same Unicode and CRLF boundaries.
export const RDP_TEXT_PAUSE_MS = 5;

// In a hidden WKWebView the full step (send, native delay and dispatch
// back to JS) took ~16 ms per scalar. Budget 20 ms, not just the timer.
const RDP_MCP_STEP_BUDGET_MS = RDP_TEXT_PAUSE_MS + 15;

export function rdpTextUnits(text: string): string[] {
  return Array.from(text.replace(/\r\n?/g, '\n'));
}

// The external MCP host gives an action sequence 75s. Keep a margin for
// scheduler and bridge latency, key releases, pointer movement and replies.
// Don't start a paste that would predictably time out halfway through.
export function rdpTextFitsDeadline(actions: readonly RemoteDesktopAction[], availableMs = 75_000): boolean {
  let typing = 0;
  let waiting = 0;
  for (const action of actions) {
    if (action.type === 'wait') waiting += action.ms;
    if (action.type !== 'type') continue;
    const count = rdpTextUnits(action.text).length;
    if (count > 1) typing += count * RDP_MCP_STEP_BUDGET_MS;
  }
  return !typing || waiting + typing <= 0.9 * Math.min(75_000, availableMs);
}
