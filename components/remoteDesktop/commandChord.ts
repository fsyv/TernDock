import { isMacPlatform } from '../../lib/utils';

// macOS can omit the letter keyup in a Command shortcut. The pressed
// collections preserve insertion order, so leave keys held before Command
// and independent modifiers alone. Real keyups already removed their keys.
export function pendingCommandKeys(released: string, held: Iterable<string>): string[] {
  if ((released !== 'MetaLeft' && released !== 'MetaRight') || !isMacPlatform()) return [];
  const pending: string[] = [];
  let inChord = false;
  for (const code of held) {
    if (code === released) inChord = true;
    else if (inChord && !/^(Shift|Control|Alt|Meta)(Left|Right)$/.test(code)) pending.push(code);
  }
  return pending;
}
