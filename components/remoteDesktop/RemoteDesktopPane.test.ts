import { desktopPresentation } from '../../domain/protocols/presentation';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const source = readFileSync(new URL('./RemoteDesktopPane.tsx', import.meta.url), 'utf8');

test('desktop providers agree on focus, visibility and ownership in detached windows', () => {
  const pane = { visible: true, obscured: false, split: false, focused: false };
  for (const protocol of ['rdp', 'vnc', 'sunshine'] as const) {
    assert.deepEqual(desktopPresentation(protocol, pane), { isVisible: true, isFocused: true });
    assert.equal(desktopPresentation(protocol, { ...pane, split: true })?.isFocused, false);
    assert.equal(desktopPresentation(protocol, { ...pane, split: true, focused: true })?.isFocused, true);
    assert.equal(desktopPresentation(protocol, { ...pane, obscured: true })?.isVisible, false);
    assert.equal(desktopPresentation(protocol, { ...pane, visible: false })?.isVisible, false);
  }
  assert.equal(desktopPresentation('sunshine', { ...pane, poppedOut: true }), null);
  assert.match(source, /ownsEscape=\{isVisible && isFocused\}/);
});

test('RemoteDesktopPane releases keyboard grab for an unfocused split sibling, hidden, disconnected, or view-only pane', () => {
  assert.match(
    source,
    /useEffect\(\(\) => \{\s*if \(\(!isVisible \|\| !isFocused \|\| status !== 'connected' \|\| viewOnly\) && keyboardGrabActive\) \{\s*releaseKeyboardGrab\(\);\s*\}\s*\}, \[isFocused, isVisible, keyboardGrabActive, releaseKeyboardGrab, status, viewOnly\]\)/,
  );
});

test('RemoteDesktopPane scopes all pane UI portals to the pane only in session fullscreen', () => {
  assert.match(source, /import \{ PortalContainerProvider \} from '\.\.\/ui\/portal-container'/);
  assert.match(source, /const \[portalContainer, setPortalContainer\] = useState<HTMLDivElement \| null>\(null\)/);
  assert.match(source, /const paneContent = \([\s\S]*<RemoteDesktopToolbar[\s\S]*<RemoteDesktopAuditDialog/);
  assert.match(
    source,
    /<PortalContainerProvider container=\{isFullscreen \? portalContainer : null\}>\s*\{paneContent\}\s*<\/PortalContainerProvider>/,
  );
});

test('RemoteDesktopPane uses the same root for fullscreen ownership and the portal container', () => {
  assert.match(
    source,
    /const setPaneRoot = useCallback\(\(node: HTMLDivElement \| null\) => \{\s*paneRootRef.current = node;\s*setPortalContainer\(node\);\s*\}, \[\]\)/,
  );
  assert.match(source, /const paneContent = \(\s*<div\s+ref=\{setPaneRoot\}/);
  assert.match(
    source,
    /const active = Boolean\(root && ownsPaneFullscreen\(root\)\);[\s\S]*setIsFullscreen\(active\)/,
  );
  assert.match(source, /document.addEventListener\('fullscreenchange', handleFsChange\)/);
  assert.match(source, /document.removeEventListener\('fullscreenchange', handleFsChange\)/);
  assert.match(source, /const root = paneRootRef.current;[\s\S]*setPaneFullscreen\(root, true\)/);
});
