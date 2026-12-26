import type { DesktopProtocol } from './builtins';
import { builtins } from './builtins';

export function desktopPresentation(protocol: DesktopProtocol | 'native', pane: {
  poppedOut?: boolean;
  visible: boolean;
  obscured: boolean;
  split: boolean;
  focused: boolean;
}) {
  // A detached native player owns the stream. A second surface must never
  // race it for the viewport or tear down its session on unmount.
  if ((protocol === 'native' || builtins[protocol].kind === 'stream') && pane.poppedOut) return null;
  return {
    isVisible: pane.visible && !pane.obscured,
    isFocused: !pane.split || pane.focused,
  };
}
